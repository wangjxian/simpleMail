import Foundation
import NaturalLanguage
#if os(iOS)
import Observation
import SwiftUI
#endif
import SimpleMailCore
import Translation

func languageName(_ code: String) -> String {
    Locale(identifier: "zh-Hans").localizedString(forIdentifier: code) ?? code
}

private func appleSourceLanguage(_ text: String) -> String? {
    let recognizer = NLLanguageRecognizer()
    recognizer.processString(text)
    guard let (language, confidence) = recognizer.languageHypotheses(withMaximum: 1).first,
          confidence >= 0.65, language != .undetermined else { return nil }
    return language.rawValue
}

#if os(macOS)
final class AppleTranslationBridge: AppleTranslatorBridge {
    func detectSourceLanguage(text: String) -> String? { appleSourceLanguage(text) }

    @available(macOS 26.0, *)
    func translateTexts(sourceLang: String, targetLang: String, texts: [String]) async throws -> [String] {
        let source = Locale.Language(identifier: sourceLang)
        let target = Locale.Language(identifier: targetLang)
        let session = TranslationSession(installedSource: source, target: target)
        let requests = texts.enumerated().map {
            TranslationSession.Request(sourceText: $0.element, clientIdentifier: String($0.offset))
        }
        do {
            let results = try await session.translations(from: requests)
            var translated: [Int: String] = [:]
            for response in results {
                if let id = response.clientIdentifier.flatMap(Int.init) {
                    translated[id] = response.targetText
                }
            }
            guard translated.count == texts.count else {
                throw MailError.Failed(message: "Apple 翻译返回的文本数量有误")
            }
            return try texts.indices.map { id in
                guard let text = translated[id] else { throw MailError.Failed(message: "Apple 翻译缺少文本") }
                return text
            }
        } catch TranslationError.notInstalled {
            throw MailError.LanguagePackMissing(sourceLang: sourceLang, targetLang: targetLang)
        } catch TranslationError.unsupportedSourceLanguage, TranslationError.unsupportedTargetLanguage, TranslationError.unsupportedLanguagePairing {
            throw MailError.Failed(message: "Apple 翻译不支持从\(languageName(sourceLang))译到\(languageName(targetLang))")
        } catch let error as MailError {
            throw error
        } catch {
            throw MailError.Failed(message: error.localizedDescription)
        }
    }
}

#else
@MainActor @Observable
final class AppleTranslationBridge: AppleTranslatorBridge {
    private(set) var configuration: TranslationSession.Configuration?
    private(set) var requestID: UUID?
    private var texts: [String] = []
    @ObservationIgnored private var continuation: CheckedContinuation<[String], any Error>?

    nonisolated func detectSourceLanguage(text: String) -> String? { appleSourceLanguage(text) }

    func translateTexts(sourceLang: String, targetLang: String, texts: [String]) async throws -> [String] {
        guard continuation == nil else { throw MailError.Failed(message: "正在进行另一项 Apple 翻译") }
        let id = UUID()
        return try await withTaskCancellationHandler {
            try Task.checkCancellation()
            return try await withCheckedThrowingContinuation { continuation in
                self.continuation = continuation
                self.texts = texts
                requestID = id
                let source = Locale.Language(identifier: sourceLang)
                let target = Locale.Language(identifier: targetLang)
                configuration = .init(source: source, target: target)
            }
        } onCancel: {
            Task { @MainActor in
                finish(id, result: .failure(MailError.Failed(message: "翻译已取消")))
            }
        }
    }

    func pendingTexts(for id: UUID) -> [String]? { requestID == id ? texts : nil }

    func finish(_ id: UUID, result: Result<[String], any Error>) {
        guard requestID == id else { return }
        let pending = continuation
        continuation = nil
        requestID = nil
        configuration = nil
        texts = []
        pending?.resume(with: result)
    }
}

extension View {
    @MainActor
    func phoneTranslation(_ bridge: AppleTranslationBridge) -> some View {
        let id = bridge.requestID
        return translationTask(bridge.configuration) { @Sendable session in
            guard let id, let texts = await bridge.pendingTexts(for: id) else { return }
            do {
                let requests = texts.enumerated().map { TranslationSession.Request(sourceText: $0.element, clientIdentifier: String($0.offset)) }
                let responses = try await session.translations(from: requests)
                let ordered = responses.sorted { (Int($0.clientIdentifier ?? "") ?? -1) < (Int($1.clientIdentifier ?? "") ?? -1) }
                guard ordered.map(\.clientIdentifier) == texts.indices.map({ Optional(String($0)) }) else {
                    throw MailError.Failed(message: "Apple 翻译返回的文本数量有误")
                }
                await bridge.finish(id, result: .success(ordered.map(\.targetText)))
            } catch {
                await bridge.finish(id, result: .failure(MailError.Failed(message: error.localizedDescription)))
            }
        }
    }
}
#endif
