import Foundation
import UniformTypeIdentifiers

enum ShareError: Error { case invalid, busy, gone, legacy }

struct MailShare: Codable, Equatable {
    struct File: Codable, Equatable {
        let name: String
        let data: Data

        var type: UTType? { UTType(filenameExtension: (name as NSString).pathExtension) }

        func validate() throws {
            guard name.utf8.count <= 180, !name.hasPrefix("."), !name.contains("/"),
                  !name.contains("\\"), !name.contains(":"),
                  !name.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains),
                  !data.isEmpty else { throw ShareError.invalid }
            let valid: Bool
            switch type {
            case .jpeg: valid = data.starts(with: [255, 216, 255])
            case .png: valid = data.starts(with: [137, 80, 78, 71, 13, 10, 26, 10])
            case .gif: valid = data.starts(with: "GIF87a".utf8) || data.starts(with: "GIF89a".utf8)
            case .heic, .heif:
                valid = data.dropFirst(4).starts(with: "ftyp".utf8)
                    && ["heic", "heix", "mif1"].contains(String(decoding: data.dropFirst(8).prefix(4), as: UTF8.self))
            case .pdf: valid = data.starts(with: "%PDF-".utf8)
            case .plainText, .utf8PlainText, .commaSeparatedText:
                valid = !data.contains(0) && String(data: data, encoding: .utf8) != nil
            default: valid = false
            }
            guard valid else { throw ShareError.invalid }
        }
    }

    static let limit = 8 * 1024 * 1024
    static let textLimit = 64 * 1024
    static let group = "group.dev.wangjx.SimpleMail.share"
    static var container: URL? {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group)
    }
    var text = ""
    var files: [File] = []

    func validate() throws {
        guard !files.isEmpty || !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              !text.contains("\0"), text.utf8.count <= Self.textLimit, files.count <= 8,
              files.reduce(0, { $0 + $1.data.count }) <= Self.limit else { throw ShareError.invalid }
        try files.forEach { try $0.validate() }
    }

    // Keep shared paths out of the payload and bound reads even if a provider changes the file.
    static func read(_ url: URL, limit: Int) throws -> Data {
        guard url.isFileURL, url.host == nil || url.host == "" || url.host == "localhost" else { throw ShareError.invalid }
        let fd = open(url.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { throw ShareError.invalid }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? handle.close() }
        var info = stat()
        guard fstat(fd, &info) == 0, (info.st_mode & S_IFMT) == S_IFREG,
              info.st_size > 0, info.st_size <= limit,
              let data = try handle.read(upToCount: limit + 1), data.count == info.st_size
        else { throw ShareError.invalid }
        return data
    }

    static func destination(_ root: URL, id: UUID) -> URL {
        root.appendingPathComponent(id.uuidString + ".smshare")
    }

    func publish(in root: URL, id: UUID) throws {
        try validate()
        let data = try JSONEncoder().encode(self)
        guard data.count <= Self.limit * 2 else { throw ShareError.invalid }
        let staging = root.appendingPathComponent(UUID().uuidString + ".partial")
        defer { try? FileManager.default.removeItem(at: staging) }
        try data.write(to: staging, options: [.withoutOverwriting, .completeFileProtection])
        try FileManager.default.moveItem(at: staging, to: Self.destination(root, id: id))
    }

    static func load(in root: URL, id: UUID) throws -> Self {
        let bytes = try read(destination(root, id: id), limit: limit * 2)
        let value = try JSONDecoder().decode(Self.self, from: bytes)
        try value.validate()
        return value
    }
}
