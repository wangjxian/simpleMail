import Foundation
import SimpleMailCore

func validEmail(_ value: String) -> Bool {
    value.range(of: #"^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$"#, options: .regularExpression) != nil
}

func escapeHTML(_ value: String) -> String {
    value.replacingOccurrences(of: "&", with: "&amp;")
        .replacingOccurrences(of: "<", with: "&lt;")
        .replacingOccurrences(of: ">", with: "&gt;")
        .replacingOccurrences(of: "\"", with: "&quot;")
}

func splitAddresses(_ value: String) -> [FfiAddress] {
    value.split(whereSeparator: { ",;，；\n".contains($0) }).compactMap {
        let text = $0.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        if let start = text.firstIndex(of: "<"), text.hasSuffix(">") {
            return FfiAddress(email: String(text[text.index(after: start)..<text.index(before: text.endIndex)]), name: String(text[..<start]).trimmingCharacters(in: .whitespaces))
        }
        return FfiAddress(email: text, name: "")
    }
}

func prefixedMailSubject(_ subject: String, prefix: String) -> String {
    subject.lowercased().hasPrefix(prefix.lowercased()) ? subject : "\(prefix) \(subject)"
}
