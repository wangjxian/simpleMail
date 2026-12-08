import AppKit
import Foundation
import Observation
import SimpleMailCore

enum ProxyKind: String, CaseIterable, Identifiable {
    case direct = "直连"
    case socks5 = "SOCKS5"
    case connect = "HTTP CONNECT"
    case system = "系统代理"

    var id: Self { self }
}

struct DebugProxy {
    var kind: ProxyKind = .direct
    var address = "127.0.0.1:7890"
    var username = ""
    var password = ""

    var options: ProxyOptions {
        switch kind {
        case .direct: .direct
        case .system: .system
        case .socks5, .connect:
            .explicit(url: "\(kind == .socks5 ? "socks5" : "http")://\(address.trimmed)",
                      username: username, password: password)
        }
    }
}

enum DebugMode: String, CaseIterable, Identifiable {
    case direct = "直连邮箱"
    case google = "Google OAuth"
    var id: Self { self }
}

@MainActor @Observable
final class DebugSession {
    private let engine = SimpleMailEngine(resolver: SystemProxyBridge())
    private let settings = UserDefaults.standard
    private var googleAccess: (clientID: String, value: String, expiresAt: Date)?

    var mode: DebugMode = .direct
    var directProxy = DebugProxy()
    var googleProxy = DebugProxy(kind: .socks5)
    var profiles: [ProviderProfile] = []
    var providerID = "qq"
    var email = ""
    var password = ""
    var displayName = ""
    var senderName = ""
    var showPassword = false
    var imap = Endpoint(host: "", port: 993, starttls: false)
    var smtp = Endpoint(host: "", port: 465, starttls: false)

    var draftClientID = ""
    var clientID = ""
    var googleEmail = ""
    var boundClientID = ""
    var authorizedAt: Date?
    var refreshedAt: Date?

    var folderID = "INBOX"
    var folders: [Folder] = []
    var headers: [Header] = []
    var status = ""
    var busy = false

    init() {
        clientID = settings.string(forKey: "google.clientID") ?? ""
        draftClientID = clientID
        googleEmail = settings.string(forKey: "google.email") ?? ""
        boundClientID = settings.string(forKey: "google.boundClientID") ?? ""
        authorizedAt = settings.object(forKey: "google.authorizedAt") as? Date
        refreshedAt = settings.object(forKey: "google.refreshedAt") as? Date
    }

    var redirectURI: String { (try? googleRedirectUri(clientId: draftClientID.trimmed)) ?? "" }
    var googleLinked: Bool { !googleEmail.isEmpty && clientID == boundClientID }
    var directKey: String { "imap/" + email.trimmed.lowercased() }
    var gmailKey: String { "gmail/" + googleEmail.lowercased() + "/" + boundClientID }

    func loadProfiles() async { profiles = await providerProfiles() }

    func resetResults() {
        folders = []
        headers = []
        folderID = "INBOX"
        status = ""
    }

    func run(_ action: @escaping @MainActor () async throws -> String) {
        guard !busy else { return }
        busy = true
        status = "正在执行…"
        Task {
            defer { busy = false }
            do { status = try await action() }
            catch let MailError.Failed(message) { status = message }
            catch { status = error.localizedDescription }
        }
    }

    func saveDirectPassword() throws -> String {
        try checkDirectEmail()
        guard !password.isEmpty else { throw DebugError("请输入授权码") }
        try KeychainStore.set(password, for: directKey)
        password = ""
        return "授权码已存入本机钥匙串"
    }

    func readDirectPassword() throws -> String {
        try checkDirectEmail()
        guard let saved = try KeychainStore.get(directKey), !saved.isEmpty else {
            throw DebugError("钥匙串中没有此邮箱的授权码")
        }
        return "已从本机钥匙串读取授权码"
    }

    func removeDirectPassword() throws -> String {
        guard !email.trimmed.isEmpty else { throw DebugError("请输入邮箱地址") }
        try KeychainStore.remove(directKey)
        password = ""
        return "已移除该邮箱的钥匙串授权码"
    }

    private func checkDirectEmail() throws {
        let parts = email.trimmed.split(separator: "@", omittingEmptySubsequences: false)
        guard parts.count == 2, !parts[0].isEmpty, !parts[1].isEmpty,
              !email.trimmed.contains(where: \.isWhitespace) else { throw DebugError("请输入完整邮箱地址") }
        guard email.trimmed.caseInsensitiveCompare(googleEmail) != .orderedSame else {
            throw DebugError("该邮箱已通过 Google OAuth 接入，请在 Google OAuth 中使用")
        }
    }

    private func directAccount() throws -> ImapAccount {
        try checkDirectEmail()
        let secret = try password.isEmpty ? KeychainStore.get(directKey) ?? "" : password
        return try engine.directAccount(
            settings: DirectSettings(profileId: providerID, email: email.trimmed, senderName: senderName,
                                     password: secret, imap: imap, smtp: smtp),
            proxy: directProxy.options
        )
    }

    func saveGoogleClient() throws -> String {
        guard !redirectURI.isEmpty else { throw DebugError("请输入有效的 iOS 类型 Google OAuth Client ID") }
        clientID = draftClientID.trimmed
        settings.set(clientID, forKey: "google.clientID")
        return "Google OAuth 配置已保存"
    }

    func authorizeGoogle() async throws -> String {
        guard let window = NSApp.keyWindow else { throw DebugError("找不到当前窗口") }
        let redirect = try googleRedirectUri(clientId: clientID)
        let (code, verifier) = try await OAuthSession(window: window).authorize(clientID: clientID, redirectURI: redirect)
        let token = try await engine.exchangeGoogleCode(proxy: googleProxy.options, clientId: clientID, code: code, verifier: verifier)
        guard let refresh = token.refreshToken, !refresh.isEmpty else {
            throw DebugError("Google 未返回 refresh token，请检查同意屏幕并重新授权")
        }
        let authorizedEmail = try await engine.gmail(proxy: googleProxy.options, accessToken: token.accessToken).email()
        guard try !KeychainStore.contains("imap/" + authorizedEmail.lowercased()) else {
            throw DebugError("该邮箱已保存直连授权码，请在直连邮箱中使用，或移除该授权码后重新授权")
        }
        let newKey = "gmail/" + authorizedEmail.lowercased() + "/" + clientID
        try KeychainStore.set(refresh, for: newKey)
        googleEmail = authorizedEmail
        boundClientID = clientID
        authorizedAt = Date()
        refreshedAt = nil
        settings.set(googleEmail, forKey: "google.email")
        settings.set(boundClientID, forKey: "google.boundClientID")
        settings.set(authorizedAt, forKey: "google.authorizedAt")
        settings.removeObject(forKey: "google.refreshedAt")
        cacheGoogleAccess(token)
        resetResults()
        return "Google 已授权 · \(googleEmail)"
    }

    private func cacheGoogleAccess(_ token: Token) {
        googleAccess = (clientID, token.accessToken, Date().addingTimeInterval(Double(token.expiresIn) - 60))
    }

    func refreshGoogle() async throws -> String {
        guard googleLinked, let secret = try KeychainStore.get(gmailKey) else {
            throw DebugError("请先完成 Google 授权")
        }
        let token = try await engine.refreshGoogleToken(proxy: googleProxy.options, clientId: clientID, refreshToken: secret)
        if let replacement = token.refreshToken, !replacement.isEmpty {
            try KeychainStore.set(replacement, for: gmailKey)
        }
        refreshedAt = Date()
        settings.set(refreshedAt, forKey: "google.refreshedAt")
        cacheGoogleAccess(token)
        return "Google refresh token 仍可用"
    }

    private func gmail() async throws -> GmailAccount {
        if googleAccess?.clientID != clientID || (googleAccess?.expiresAt ?? .distantPast) <= Date() {
            _ = try await refreshGoogle()
        }
        guard googleLinked, let access = googleAccess else { throw DebugError("请先完成 Google 授权") }
        return try engine.gmail(proxy: googleProxy.options, accessToken: access.value)
    }

    func testConnections() async throws -> String {
        if mode == .google {
            let account = try await gmail()
            let start = Date()
            let email = try await account.email()
            let elapsed = Int(Date().timeIntervalSince(start) * 1000)
            return "Gmail API ✓ \(elapsed) ms · \(email)"
        }
        let account = try directAccount()
        async let imapResult = connectionResult("IMAP", account.testImap)
        async let smtpResult = connectionResult("SMTP", account.testSmtp)
        return await "\(imapResult)\n\(smtpResult)"
    }

    private func connectionResult(_ name: String, _ operation: () async throws -> UInt64) async -> String {
        do { return try "\(name) ✓ \(await operation()) ms" }
        catch let MailError.Failed(message) { return "\(name) · \(message)" }
        catch { return "\(name) · \(error.localizedDescription)" }
    }

    func listFolders() async throws -> String {
        switch mode {
        case .direct: folders = try await directAccount().folders()
        case .google: folders = try await gmail().folders()
        }
        if !folders.contains(where: { $0.id == folderID }) { folderID = folders.first?.id ?? "INBOX" }
        return "已列出 \(folders.count) 个\(mode == .direct ? "文件夹" : "标签")"
    }

    func readHeaders() async throws -> String {
        switch mode {
        case .direct: headers = try await directAccount().headers(folder: folderID)
        case .google: headers = try await gmail().headers(folder: folderID)
        }
        return "已拉取 \(headers.count) 封邮件头"
    }

    func sendTest() async throws -> String {
        let receipt: SentReceipt
        switch mode {
        case .direct: receipt = try await directAccount().sendTest()
        case .google: receipt = try await gmail().sendTest(email: googleEmail)
        }
        return "已发送给自己 · 已发送中 \(receipt.copies) 份\n\(receipt.messageId)"
    }
}

extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
}
