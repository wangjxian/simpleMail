import Foundation
import NaturalLanguage
import SimpleMailCore
import Translation

final class AppleTranslationBridge: AppleTranslatorBridge {
    func detectSourceLanguage(text: String) -> String? {
        let recognizer = NLLanguageRecognizer()
        recognizer.processString(text)
        guard let (language, confidence) = recognizer.languageHypotheses(withMaximum: 1).first,
              confidence >= 0.65, language != .undetermined else { return nil }
        return language.rawValue
    }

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
