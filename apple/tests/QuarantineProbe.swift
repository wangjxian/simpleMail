import Darwin
import Foundation

// Compile with QuarantineHelper.swift and run from a signed, quarantining sandbox.
@main
struct QuarantineProbe {
    static func main() {
        let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        let result = root.appendingPathComponent("quarantine-result.txt")
        do {
            try verify(in: root).write(to: result, atomically: true, encoding: .utf8)
        } catch {
            try? "Failed: \(error.localizedDescription)\n".write(to: result, atomically: true, encoding: .utf8)
            exit(1)
        }
    }

    private static func verify(in root: URL) throws -> String {
        let created = root.appendingPathComponent("quarantine-created-\(UUID()).txt")
        let untagged = root.appendingPathComponent("quarantine-untagged.txt")
        let files = FileManager.default
        defer { try? files.removeItem(at: created) }
        guard files.createFile(atPath: created.path, contents: Data("attachment".utf8)),
              let original = quarantineAttribute(created),
              quarantineAttribute(untagged) == nil else {
            throw AppError("Expected a sandbox-created file and an untagged fixture")
        }
        try QuarantineHelper.apply(to: created)
        try QuarantineHelper.apply(to: untagged)
        guard quarantineAttribute(created) == original, let added = quarantineAttribute(untagged) else {
            throw AppError("The quarantine attributes were not preserved and set")
        }
        return "Preserved \(original)\nAdded \(added)\n"
    }

    private static func quarantineAttribute(_ url: URL) -> String? {
        var bytes = [UInt8](repeating: 0, count: 512)
        let count = getxattr(url.path, "com.apple.quarantine", &bytes, bytes.count, 0, XATTR_NOFOLLOW)
        guard count >= 0 else { return nil }
        return String(decoding: bytes.prefix(count), as: UTF8.self)
    }
}

struct AppError: LocalizedError {
    var errorDescription: String?
    init(_ message: String) { errorDescription = message }
}
