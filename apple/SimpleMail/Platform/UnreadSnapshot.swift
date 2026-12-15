import Foundation
import WidgetKit

enum UnreadSnapshot {
    static let kind = "SimpleMailUnread"
    static let compose = URL(string: "simplemail://compose")!
    static var container: URL? {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: "group.dev.wangjx.SimpleMail.unread")
    }

    static func read(in root: URL) -> Int64? {
        let fd = open(root.appendingPathComponent("unread").path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { return nil }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? file.close() }
        guard let bytes = try? file.read(upToCount: 20), bytes.count <= 19, let value = Int64(String(decoding: bytes, as: UTF8.self)), value >= 0 else { return nil }
        return value
    }

    @discardableResult
    static func write(_ count: Int64?, in root: URL) throws -> Bool {
        let file = root.appendingPathComponent("unread")
        if let count, count >= 0 {
            guard read(in: root) != count else { return false }
            try Data(String(count).utf8).write(to: file, options: [.atomic, .completeFileProtection])
        } else {
            guard FileManager.default.fileExists(atPath: file.path) else { return false }
            try FileManager.default.removeItem(at: file)
        }
        return true
    }
}
