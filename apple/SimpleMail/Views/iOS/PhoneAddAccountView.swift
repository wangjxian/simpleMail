import SimpleMailCore
import SwiftUI
import UIKit

struct PhoneAddAccountView: View {
    let engine: SimpleMailEngine
    var existingAccount: FfiAccount?
    let added: (FfiAccount) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var gmail = false
    @State private var profiles: [ProviderProfile] = []
    @State private var profile = "qq"
    @State private var email = ""
    @State private var password = ""
    @State private var clientID = ""
    @State private var imap = Server(port: "993")
    @State private var smtp = Server(port: "465")
    @State private var busy = false
    @State private var error: String?

    private var isGmail: Bool { existingAccount.map { $0.transport == "gmail_api" } ?? gmail }

    private struct Server {
        var host = ""
        var port: String
        var startTLS = false

        var endpoint: Endpoint? {
            let host = host.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !host.isEmpty, let port = UInt16(port), port > 0 else { return nil }
            return Endpoint(host: host, port: port, starttls: startTLS)
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                if let existingAccount {
                    Text(existingAccount.email)
                } else {
                    Picker("登录方式", selection: $gmail) {
                        Text("IMAP/SMTP").tag(false)
                        Text("Gmail").tag(true)
                    }
                    .pickerStyle(.segmented)
                    .disabled(busy)
                }
                Group {
                    if isGmail {
                        Section {
                            TextField("iOS OAuth 客户端 ID", text: $clientID)
                                .textInputAutocapitalization(.never).autocorrectionDisabled()
                        } header: {
                            Text("Google OAuth")
                        } footer: {
                            Text("使用为此 iPhone 应用注册的 Google iOS OAuth 客户端。")
                        }
                    } else if existingAccount != nil {
                        SecureField("新的授权码或应用专用密码", text: $password).textContentType(.password)
                    } else {
                        Section {
                            Picker("邮箱服务商", selection: $profile) {
                                ForEach(profiles, id: \.id) { Text($0.name).tag($0.id) }
                                Text("其他 IMAP").tag("custom")
                            }
                            TextField("邮箱地址", text: $email)
                                .keyboardType(.emailAddress).textContentType(.username)
                                .textInputAutocapitalization(.never).autocorrectionDisabled()
                            SecureField("授权码或应用专用密码", text: $password).textContentType(.password)
                        } footer: {
                            if let hint = profiles.first(where: { $0.id == profile })?.credentialHint { Text(hint) }
                        }
                        if profile == "custom" {
                            serverSection("IMAP", server: $imap)
                            serverSection("SMTP", server: $smtp)
                        }
                    }
                }
                .disabled(busy)
                if let error { Section("无法完成授权") { Text(error).font(.callout) } }
                Section {
                    if busy { ProgressView(isGmail ? "正在完成 Google 登录…" : "正在处理邮箱授权…") }
                    else {
                        Button(isGmail ? "使用 Google 登录" : (existingAccount == nil ? "验证并添加邮箱" : "保存授权码并重试同步"),
                               action: connect)
                    }
                }
            }
            .navigationTitle(existingAccount == nil ? "添加邮箱" : "重新授权")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() }.disabled(busy) }
            }
        }
        .interactiveDismissDisabled(busy)
        .onChange(of: gmail) { _, _ in error = nil }
        .task {
            clientID = (try? engine.getGeneralSettings().googleClientId) ?? ""
            if clientID.isEmpty { clientID = existingAccount?.clientId ?? "" }
            if existingAccount == nil { profiles = await providerProfiles() }
        }
    }

    private func serverSection(_ title: String, server: Binding<Server>) -> some View {
        Section(title) {
            TextField("服务器地址", text: server.host)
                .textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
            TextField("端口", text: server.port).keyboardType(.numberPad)
            Picker("加密", selection: server.startTLS) {
                Text("TLS").tag(false)
                Text("STARTTLS").tag(true)
            }
        }
    }

    private func connect() {
        guard !busy else { return }
        busy = true
        error = nil
        Task {
            defer { busy = false }
            do {
                let account: FfiAccount
                if isGmail {
                    account = try await connectGoogle()
                } else if let existingAccount {
                    guard !password.isEmpty else { throw AppError("请填写邮箱授权码或应用专用密码。") }
                    try await engine.reauthorizeDirectAccount(accountId: existingAccount.id, password: password)
                    account = existingAccount
                } else {
                    account = try await connectDirect()
                }
                password = ""
                added(account)
                dismiss()
            } catch { self.error = phoneError(error) }
        }
    }

    private func connectDirect() async throws -> FfiAccount {
        let address = email.trimmingCharacters(in: .whitespacesAndNewlines)
        guard validEmail(address) else { throw AppError("请填写有效的邮箱地址。") }
        guard !password.isEmpty else { throw AppError("请填写邮箱授权码或应用专用密码。") }
        let custom = profile == "custom"
        let incoming = custom ? imap.endpoint : nil
        let outgoing = custom ? smtp.endpoint : nil
        if custom && (incoming == nil || outgoing == nil) { throw AppError("请填写有效的 IMAP 和 SMTP 服务器地址与端口。") }
        let settings = DirectSettings(profileId: profile, email: address, senderName: "", password: password,
                                      imap: incoming, smtp: outgoing)
        let result = try await engine.testDirectConnection(settings: settings, proxy: .direct)
        let failures = [result.imapError.map { "IMAP · \($0)" }, result.smtpError.map { "SMTP · \($0)" }].compactMap { $0 }
        guard failures.isEmpty else { throw AppError(failures.joined(separator: "\n")) }
        return try await engine.addDirectAccount(input: DirectAccountInput(profileId: profile, email: address,
            displayName: "", senderName: "", proxyId: nil, imap: incoming, smtp: outgoing), password: password)
    }

    private func connectGoogle() async throws -> FfiAccount {
        let client = clientID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let redirect = try? googleRedirectUri(clientId: client) else {
            throw AppError("请填写有效的 Google iOS OAuth 客户端 ID。")
        }
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .first { $0.activationState == .foregroundActive }
        guard let window = scene?.keyWindow else { throw AppError("无法打开 Google 登录窗口，请返回应用后重试。") }
        let authorization = try await OAuthSession(window: window).authorize(clientID: client, redirectURI: redirect)
        let tokens = try await engine.exchangeGoogleCode(proxy: .direct, clientId: client,
                                                        code: authorization.code, verifier: authorization.verifier)
        guard let refresh = tokens.refreshToken else { throw AppError("Google 未返回刷新令牌，请重新授权。") }
        let account = try engine.gmail(proxy: .direct, accessToken: tokens.accessToken)
        let address = try await account.email()
        if let existingAccount {
            guard existingAccount.email.caseInsensitiveCompare(address) == .orderedSame else {
                throw AppError("请选择要重新授权的 Google 邮箱。")
            }
            try await engine.reauthorizeGmail(accountId: existingAccount.id, clientId: client,
                                               refreshToken: refresh, accessToken: tokens.accessToken)
            return existingAccount
        }
        return try await engine.addGmailAccount(input: GmailAccountInput(email: address, displayName: "", senderName: "",
            clientId: client, proxyId: nil), refreshToken: refresh, accessToken: tokens.accessToken)
    }
}

struct PhoneAccountSettingsView: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine

    @Environment(\.dismiss) private var dismiss
    @State private var sheet: SettingsSheet?

    private enum SettingsSheet: Identifiable {
        case backup, authorize(FfiAccount)
        var id: String {
            switch self {
            case .backup: "backup"
            case .authorize(let account): account.id
            }
        }
    }

    var body: some View {
        NavigationStack {
            List {
                Button("账号备份", systemImage: "lock.doc") { sheet = .backup }
                ForEach(mailbox.accounts, id: \.id) { account in
                    Section(account.email) {
                        if let issue = mailbox.syncIssue(for: account.id) {
                            Text(issue).font(.footnote).foregroundStyle(.secondary)
                        }
                        Button("重新授权") { sheet = .authorize(account) }
                    }
                }
            }
            .navigationTitle("邮箱设置")
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("关闭") { dismiss() } } }
            .sheet(item: $sheet) { item in
                switch item {
                case .backup:
                    AccountBackupView(engine: engine, canExport: !mailbox.accounts.isEmpty, restored: mailbox.reload)
                case .authorize(let account):
                    PhoneAddAccountView(engine: engine, existingAccount: account) { _ in mailbox.reload() }
                }
            }
        }
    }
}
