import Foundation
import SimpleMailCore
import Translation

final class AppleTranslationBridge: AppleTranslatorBridge {
    @available(macOS 26.0, *)
    func translateTexts(sourceLang: String, targetLang: String, texts: [String]) async throws -> [String] {
        let source = Locale.Language(identifier: sourceLang)
        let target = Locale.Language(identifier: targetLang)
        switch await LanguageAvailability().status(from: source, to: target) {
        case .supported:
            throw MailError.LanguagePackMissing(sourceLang: sourceLang, targetLang: targetLang)
        case .installed:
            let session = TranslationSession(installedSource: source, target: target)
            let requests = texts.enumerated().map {
                TranslationSession.Request(sourceText: $0.element, clientIdentifier: String($0.offset))
            }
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
        default:
            throw MailError.Failed(message: "Apple 翻译不支持 \(sourceLang) → \(targetLang)")
        }
    }
}
