import SimpleMailCore
import SwiftUI
import UIKit

struct PhoneAddAccountView: View {
    let engine: SimpleMailEngine
    var existingAccount: FfiAccount?
    var suggested: SyncedAccount?
    let added: (FfiAccount) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var gmail = false
    @State private var profiles: [ProviderProfile] = []
    @State private var profile = "qq"
    @State private var email = ""
    @State private var password = ""
    @State private var displayName = ""
    @State private var senderName = ""
    @State private var colorHex: String?
    @State private var proxyID: String?
    @State private var proxies: [ProxyInput] = []
    @State private var clientID = ""
    @State private var imap = Server(port: "993")
    @State private var smtp = Server(port: "465")
    @State private var busy = false
    @State private var connectionTask: Task<Void, Never>?
    @State private var error: String?
    @State private var report: ConnectionTestReport?

    private var isGmail: Bool { existingAccount.map { $0.transport == "gmail_api" } ?? gmail }

    struct Server {
        var host = ""
        var port: String
        var startTLS = false

        var endpoint: Endpoint? {
            guard let port = UInt16(port), validMailServer(host: host, port: port) else { return nil }
            return Endpoint(host: host, port: port, starttls: startTLS)
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                if let existingAccount {
                    Text(existingAccount.email)
                    if existingAccount.requiresPresetVerification {
                        Text(SyncedAccount(existingAccount).connectionDescription(profiles))
                        Text(presetVerificationNotice).foregroundStyle(.orange)
                    }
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
                            .pickerStyle(.navigationLink)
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
                if existingAccount == nil {
                    Section("账户信息") {
                        TextField("显示名称", text: $displayName)
                        TextField("发件人名称", text: $senderName)
                        PhoneAccountColorPicker(selection: $colorHex)
                        ProxyPicker(proxies: proxies, selection: $proxyID)
                            .pickerStyle(.navigationLink)
                    }
                    .disabled(busy)
                }
                if let error { Section("无法完成授权") { Text(error).font(.callout) } }
                Section {
                    if busy { ProgressView(isGmail ? "正在完成 Google 登录…" : "正在处理邮箱授权…") }
                    else {
                        if !isGmail, existingAccount == nil {
                            Button("测试连接", systemImage: "network", action: testDirect)
                        }
                        Button(action: connect) {
                            Text(isGmail ? "使用 Google 登录" : (existingAccount == nil ? "验证并添加邮箱" : "保存授权码并重试同步"))
                                .font(.body.weight(.semibold))
                                .foregroundStyle(MailTheme.Colors.surfaceCanvas)
                                .frame(maxWidth: .infinity, minHeight: 44)
                        }
                        .buttonStyle(.borderedProminent)
                    }
                    if let report { PhoneConnectionResult(report: report) }
                }
            }
            .navigationTitle(existingAccount == nil ? "添加邮箱" : "重新授权")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() }.disabled(busy) }
            }
        }
        .interactiveDismissDisabled(busy)
        .onDisappear {
            if existingAccount != nil && !isGmail { connectionTask?.cancel() }
        }
        .onChange(of: gmail) { _, _ in error = nil }
        .task {
            guard profiles.isEmpty else { return }
            clientID = (try? engine.getGeneralSettings().googleClientId) ?? ""
            if clientID.isEmpty { clientID = existingAccount?.clientId ?? "" }
            do { proxies = try engine.listProxies() } catch { self.error = phoneError(error) }
            if let suggested {
                gmail = suggested.oauth
                email = suggested.email
                profile = suggested.profile
                displayName = suggested.name
                senderName = suggested.sender
                colorHex = suggested.color
                if let incoming = suggested.imap {
                    imap = Server(host: incoming.host, port: String(incoming.port), startTLS: incoming.startTLS)
                }
                if let outgoing = suggested.smtp {
                    smtp = Server(host: outgoing.host, port: String(outgoing.port), startTLS: outgoing.startTLS)
                }
            }
            if existingAccount == nil || existingAccount?.requiresPresetVerification == true { profiles = await providerProfiles() }
        }
    }

    private func serverSection(_ title: String, server: Binding<Server>) -> some View {
        Section(title) {
            TextField("服务器地址", text: server.host)
                .textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
                .phoneFieldLabel("服务器地址")
            TextField("端口号", text: server.port).keyboardType(.numberPad).phoneFieldLabel("端口")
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
        connectionTask = Task {
            defer { busy = false; connectionTask = nil }
            do {
                let account: FfiAccount
                if isGmail {
                    account = try await connectGoogle()
                } else if let existingAccount {
                    guard !password.isEmpty else { throw AppError("请填写邮箱授权码或应用专用密码。") }
                    try await withAccountVerification(expected: existingAccount) { session in
                        try await engine.reauthorizeDirectAccount(accountId: existingAccount.id, password: password, session: session)
                    }
                    try Task.checkCancellation()
                    account = try engine.listAccounts().first { $0.id == existingAccount.id } ?? existingAccount
                } else {
                    account = try await connectDirect()
                }
                password = ""
                added(account)
                dismiss()
            } catch {
                if !Task.isCancelled { self.error = phoneError(error) }
            }
        }
    }

    private func connectDirect() async throws -> FfiAccount {
        let settings = try directSettings()
        let result = try await engine.testDirectConnection(settings: settings, proxy: engine.resolveProxy(id: proxyID))
        report = result
        guard result.imapError == nil, result.smtpError == nil else {
            throw AppError("账号连接失败，请检查下方 IMAP 和 SMTP 结果。")
        }
        return try await engine.addDirectAccount(input: DirectAccountInput(profileId: profile, email: settings.email,
            displayName: displayName, senderName: senderName, proxyId: proxyID, imap: settings.imap, smtp: settings.smtp,
            colorHex: colorHex), password: password)
    }

    private func directSettings() throws -> DirectSettings {
        let address = email.trimmingCharacters(in: .whitespacesAndNewlines)
        guard validEmail(address) else { throw AppError("请填写有效的邮箱地址。") }
        guard !password.isEmpty else { throw AppError("请填写邮箱授权码或应用专用密码。") }
        let custom = profile == "custom"
        let incoming = custom ? imap.endpoint : nil
        let outgoing = custom ? smtp.endpoint : nil
        if custom && (incoming == nil || outgoing == nil) { throw AppError("请填写有效的 IMAP 和 SMTP 服务器地址与端口。") }
        return DirectSettings(profileId: profile, email: address, senderName: senderName, password: password,
                              imap: incoming, smtp: outgoing)
    }

    private func testDirect() {
        busy = true
        error = nil
        report = nil
        Task {
            defer { busy = false }
            do { report = try await engine.testDirectConnection(settings: directSettings(), proxy: engine.resolveProxy(id: proxyID)) }
            catch { self.error = phoneError(error) }
        }
    }

    private func connectGoogle() async throws -> FfiAccount {
        let client = clientID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let redirect = try? googleRedirectUri(clientId: client) else {
            throw AppError("请填写有效的 Google iOS OAuth 客户端 ID。")
        }
        let scene = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .first { $0.activationState == .foregroundActive }
        guard let window = scene?.keyWindow else { throw AppError("无法打开 Google 登录窗口，请返回应用后重试。") }
        let route = try engine.resolveProxy(id: existingAccount?.proxyId ?? proxyID)
        let session = OAuthSession(window: window)
        let authorization = try await session.authorize(clientID: client, redirectURI: redirect)
        let tokens = try await engine.exchangeGoogleCode(proxy: route, clientId: client,
                                                        code: authorization.code, verifier: authorization.verifier)
        guard let refresh = tokens.refreshToken else { throw AppError("Google 未返回刷新令牌，请重新授权。") }
        let account = try engine.gmail(proxy: route, accessToken: tokens.accessToken)
        let address = try await account.email()
        if let suggested, suggested.email.caseInsensitiveCompare(address) != .orderedSame {
            throw AppError("请选择同步配置中的 Google 邮箱。")
        }
        if let existingAccount {
            guard existingAccount.email.caseInsensitiveCompare(address) == .orderedSame else {
                throw AppError("请选择要重新授权的 Google 邮箱。")
            }
            try await engine.reauthorizeGmail(accountId: existingAccount.id, clientId: client,
                                               refreshToken: refresh, accessToken: tokens.accessToken)
            return existingAccount
        }
        return try await engine.addGmailAccount(input: GmailAccountInput(email: address, displayName: displayName, senderName: senderName,
            clientId: client, proxyId: proxyID, colorHex: colorHex), refreshToken: refresh, accessToken: tokens.accessToken)
    }
}
