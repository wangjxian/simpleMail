import Foundation
import SimpleMailCore
import UniformTypeIdentifiers

let presetVerificationNotice = "此预置邮箱保留了旧服务器设置，暂不能共享。请核对服务商，在邮箱设置中输入新授权码并保存或重新授权。IMAP 和 SMTP 登录均验证成功后，可在此手动共享。"

@MainActor
func withAccountVerification<T: Sendable>(expected: FfiAccount, _ action: @MainActor (ConfigSyncSession) async throws -> T) async throws -> T {
    let session = ConfigSyncSession.editing(expected: expected)
    return try await withTaskCancellationHandler {
        try Task.checkCancellation()
        return try await action(session)
    } onCancel: { session.invalidate() }
}

extension FfiAccount {
    func testPassword(_ engine: SimpleMailEngine) async throws -> String {
        if profileId == "custom" {
            let suffix = localPasswordRevision.map { ":" + $0 } ?? ""
            return try KeychainStore.get("account:\(id):password" + suffix) ?? ""
        }
        if requiresPresetVerification { throw AppError(presetVerificationNotice) }
        return try await engine.shareablePassword(accountId: id) ?? ""
    }
}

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

func stageComposeAttachment(_ url: URL) throws -> FfiComposeAttachment {
    let allowed = url.startAccessingSecurityScopedResource()
    defer { if allowed { url.stopAccessingSecurityScopedResource() } }
    let info = try url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .contentTypeKey])
    guard info.isRegularFile == true, info.isSymbolicLink != true,
          let size = info.fileSize, size <= 20 * 1024 * 1024 else {
        throw AppError("请选择不超过 20 MB 的普通文件")
    }
    let support = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
    let folder = support.appendingPathComponent("dev.wangjx.SimpleMail/compose-files/\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
    let local = folder.appendingPathComponent(url.lastPathComponent)
    try FileManager.default.copyItem(at: url, to: local)
    return FfiComposeAttachment(path: local.path, filename: url.lastPathComponent, mimeType: info.contentType?.preferredMIMEType ?? "application/octet-stream")
}
