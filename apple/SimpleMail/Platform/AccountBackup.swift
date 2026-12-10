import CryptoKit
import Foundation

enum AccountBackup {
    static let fileLimit = 4 * 1024 * 1024
    private static let magic = Data("SMVAULT\0".utf8)
    private static let version: UInt8 = 1
    private static let saltSize = 16
    private static let nonceSize = 12
    private static let tagSize = 16
    private static let headerSize = 9 + saltSize + nonceSize
    private static let keyName = "account-backup-recovery-v1"

    static func localRecoveryKey() throws -> String {
        if let existing = try KeychainStore.get(keyName) {
            _ = try decodeKey(existing)
            return existing
        }
        let bytes = SymmetricKey(size: .bits256).withUnsafeBytes { Array($0) }
        let groups = stride(from: 0, to: bytes.count, by: 4).map { index in
            bytes[index..<(index + 4)].map { String(format: "%02X", Int($0)) }.joined()
        }
        let key = groups.joined(separator: "-")
        try KeychainStore.set(key, for: keyName)
        return key
    }

    static func seal(_ payload: Data, recoveryKey: String) throws -> Data {
        guard payload.count <= fileLimit - headerSize - tagSize else {
            throw AppError("备份文件超过 4 MiB 限制。")
        }
        let salt = SymmetricKey(size: .bits128).withUnsafeBytes { Data($0) }
        let nonce = AES.GCM.Nonce()
        var header = magic
        header.append(version)
        header.append(salt)
        header.append(nonce.withUnsafeBytes { Data($0) })
        let key = try deriveKey(recoveryKey, salt: salt)
        let box = try AES.GCM.seal(payload, using: key, nonce: nonce, authenticating: header)
        return header + box.ciphertext + box.tag
    }

    static func open(_ file: Data, recoveryKey: String) throws -> Data {
        guard file.count <= fileLimit else { throw AppError("备份文件超过 4 MiB 限制。") }
        guard file.count > headerSize + tagSize, file.starts(with: magic) else {
            throw AppError("这不是完整的 SimpleMail 账号备份。")
        }
        let versionIndex = file.startIndex + magic.count
        let headerEnd = file.startIndex + headerSize
        guard file[versionIndex] == version else { throw AppError("此备份版本需要兼容的 SimpleMail。") }
        let salt = file[(versionIndex + 1)..<(headerEnd - nonceSize)]
        let nonce = try AES.GCM.Nonce(data: file[(headerEnd - nonceSize)..<headerEnd])
        let key = try deriveKey(recoveryKey, salt: salt)
        do {
            let box = try AES.GCM.SealedBox(nonce: nonce, ciphertext: file[headerEnd..<(file.endIndex - tagSize)],
                                            tag: file.suffix(tagSize))
            return try AES.GCM.open(box, using: key, authenticating: file.prefix(headerSize))
        } catch {
            throw AppError("恢复密钥不匹配，或备份文件已损坏。")
        }
    }

    private static func deriveKey(_ text: String, salt: Data) throws -> SymmetricKey {
        try HKDF<SHA256>.deriveKey(inputKeyMaterial: decodeKey(text), salt: salt,
                                  info: Data("SimpleMail account backup v1".utf8), outputByteCount: 32)
    }

    private static func decodeKey(_ text: String) throws -> SymmetricKey {
        let compact = Array(text.utf8.filter { ![9, 10, 13, 32, 45].contains($0) })
        let hex: (UInt8) -> UInt8? = { byte in
            switch byte {
            case 48...57: byte - 48
            case 65...70: byte - 55
            case 97...102: byte - 87
            default: nil
            }
        }
        guard compact.count == 64 else { throw AppError("请输入完整的 64 位十六进制恢复密钥。") }
        var key = Data()
        for pair in stride(from: 0, to: compact.count, by: 2) {
            guard let high = hex(compact[pair]), let low = hex(compact[pair + 1]) else {
                throw AppError("恢复密钥仅包含 0–9 和 A–F，可保留分隔符。")
            }
            key.append(high * 16 + low)
        }
        defer { key.resetBytes(in: key.indices) }
        return SymmetricKey(data: key)
    }
}

enum AccountBackupFiles {
    static func read(_ url: URL) throws -> Data {
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        let properties = try fileOperation {
            try url.resourceValues(forKeys: [.isUbiquitousItemKey, .ubiquitousItemDownloadingStatusKey])
        }
        if properties.isUbiquitousItem == true, properties.ubiquitousItemDownloadingStatus == .notDownloaded {
            throw AppError("此 iCloud 文件尚未下载。请在文件选择器中下载后重试。")
        }
        var coordinationError: NSError?
        var readResult: Result<Data, Error>?
        NSFileCoordinator().coordinate(readingItemAt: url, options: [], error: &coordinationError) { coordinated in
            readResult = Result {
                let attributes = try coordinated.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey])
                guard attributes.isRegularFile == true, attributes.isSymbolicLink != true else {
                    throw AppError("请选择一个账号备份文件。")
                }
                guard (attributes.fileSize ?? 0) <= AccountBackup.fileLimit else {
                    throw AppError("备份文件超过 4 MiB 限制。")
                }
                let file = try FileHandle(forReadingFrom: coordinated)
                defer { try? file.close() }
                var data = Data()
                while data.count <= AccountBackup.fileLimit {
                    let size = min(64 * 1024, AccountBackup.fileLimit + 1 - data.count)
                    guard let part = try file.read(upToCount: size), !part.isEmpty else { return data }
                    data.append(part)
                }
                throw AppError("备份文件超过 4 MiB 限制。")
            }
        }
        return try fileOperation {
            if let coordinationError { throw coordinationError }
            guard let readResult else { throw AppError("无法读取备份，请重新选择文件。") }
            return try readResult.get()
        }
    }

    static func write(_ ciphertext: Data, in directory: URL) throws -> String {
        try write(ciphertext, in: directory, named: "vault-\(UUID().uuidString.lowercased()).smvault")
    }

    static func write(_ ciphertext: Data, in directory: URL, named name: String) throws -> String {
        guard name.hasSuffix(".smvault"), name == (name as NSString).lastPathComponent else {
            throw AppError("无效的备份文件名。")
        }
        let access = directory.startAccessingSecurityScopedResource()
        defer { if access { directory.stopAccessingSecurityScopedResource() } }
        let properties = try fileOperation { try directory.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey]) }
        guard properties.isDirectory == true, properties.isSymbolicLink != true else {
            throw AppError("请选择可写入的文件夹。")
        }
        let url = directory.appending(path: name, directoryHint: .notDirectory)
        var coordinationError: NSError?
        var writeResult: Result<Void, Error>?
        NSFileCoordinator().coordinate(writingItemAt: url, options: .forReplacing, error: &coordinationError) { coordinated in
            writeResult = Result {
                let files = FileManager.default
                guard !files.fileExists(atPath: coordinated.path),
                      (try? files.destinationOfSymbolicLink(atPath: coordinated.path)) == nil else {
                    throw AppError("此目录已存在同名备份，原文件已保留。请重新导出。")
                }
                try ciphertext.write(to: coordinated, options: .atomic)
            }
        }
        return try fileOperation {
            if let coordinationError { throw coordinationError }
            guard let writeResult else { throw AppError("无法保存备份，请重新选择目录。") }
            try writeResult.get()
            return name
        }
    }

    private static func fileOperation<T>(_ operation: () throws -> T) throws -> T {
        do { return try operation() }
        catch let error as AppError { throw error }
        catch let error as CocoaError where error.code == .fileReadNoPermission || error.code == .fileWriteNoPermission {
            throw AppError("没有文件访问权限，请重新选择备份文件或保存目录。")
        } catch let error as CocoaError where error.code == .fileNoSuchFile || error.code == .fileReadNoSuchFile {
            throw AppError("文件不存在或尚未下载，请在文件选择器中确认后重试。")
        } catch {
            throw AppError("无法访问备份文件，请检查文件状态和可用空间后重试。")
        }
    }
}
