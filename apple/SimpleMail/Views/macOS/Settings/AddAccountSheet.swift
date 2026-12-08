import AppKit
import SimpleMailCore
import SwiftUI

struct AddAccountSheet: View {
    @State private var account: FfiAccount?

    init(account: FfiAccount?) { _account = State(initialValue: account) }
    @Environment(AppStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var profiles: [ProviderProfile] = []
    @State private var oauth = false
    @State private var profileID = "qq"
    @State private var email = ""
    @State private var password = ""
    @State private var reveal = false
    @State private var name = ""
    @State private var sender = ""
    @State private var colorHex = AppStore.accountPalette[0]
    @State private var signature = ""
    @State private var proxyID: String?
    @State private var imap = Endpoint(host: "", port: 993, starttls: false)
    @State private var smtp = Endpoint(host: "", port: 587, starttls: true)
    @State private var clientID = ""
    @State private var googleConfig = false
    @State private var feedback = ""
    @State private var report: ConnectionTestReport?
    @State private var busy = false

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text(account == nil ? "添加邮箱" : "编辑邮箱").font(.title2.bold())
                Spacer()
                Button("关闭", systemImage: "xmark") { dismiss() }.labelStyle(.iconOnly)
            }
            .padding(18)
            if account == nil {
                Picker("连接方式", selection: $oauth) {
                    Text("直连").tag(false)
                    Text("OAuth2 授权").tag(true)
                }
                .pickerStyle(.segmented).labelsHidden().padding(.horizontal, 18)
            }
            Form {
                if oauth { oauthForm } else { directForm }
                Section("账户资料") {
                    if !oauth {
                        TextField("邮箱地址", text: $email).disabled(account != nil)
                    }
                    TextField("显示名称", text: $name)
                    TextField("发件人名称", text: $sender)
                    colorPicker
                    ProxyPicker(proxies: store.proxies, selection: $proxyID)
                    if account != nil {
                        TextField("签名", text: $signature, axis: .vertical).lineLimit(2...4)
                    }
                }
            }
            .formStyle(.grouped)
            Divider()
            VStack(alignment: .leading, spacing: 8) {
                if let report {
                    Text(connection("IMAP", report.imapMs, report.imapError))
                    Text(connection("SMTP", report.smtpMs, report.smtpError))
                }
                SettingsFeedback(text: feedback, busy: busy)
                HStack {
                    if !oauth { Button("测试连接", systemImage: "network", action: test) }
                    Spacer()
                    if oauth {
                        Button(account == nil ? "登录并授权" : "重新授权", systemImage: "link", action: authorize)
                            .disabled(redirect == nil)
                            .buttonStyle(.borderedProminent)
                    }
                    if !oauth || account != nil {
                        Button(account == nil ? "添加账户" : "保存", action: save)
                            .buttonStyle(.borderedProminent)
                            .disabled(!oauth && (!validEmail(email) || (account == nil && password.isEmpty)))
                    }
                }
                .disabled(busy || store.engine == nil)
            }
            .padding(16)
        }
        .frame(width: 670, height: 630)
        .task {
            load(account)
            profiles = await providerProfiles()
        }
    }

    private func load(_ account: FfiAccount?) {
        self.account = account
        oauth = account?.transport == "gmail_api"
        profileID = account?.profileId ?? "qq"
        email = account?.email ?? ""
        name = account?.displayName ?? ""
        sender = account?.senderName ?? ""
        let usedColors = Set(store.accounts.map(\.colorHex))
        colorHex = account?.colorHex ?? AppStore.accountPalette.first(where: { !usedColors.contains($0) }) ?? AppStore.accountPalette[0]
        signature = account?.signatureHtml ?? ""
        proxyID = account?.proxyId
        if let endpoint = account?.imap { imap = endpoint }
        if let endpoint = account?.smtp { smtp = endpoint }
        clientID = account?.clientId ?? ((try? store.engine?.getGeneralSettings().googleClientId) ?? "")
    }

    private var colorPicker: some View {
        let names = ["蓝色", "红色", "琥珀色", "绿色", "紫色", "粉色", "青色", "靛色"]
        return LabeledContent("账户颜色") {
            HStack(spacing: 8) {
                if !AppStore.accountPalette.contains(colorHex), let color = Color(hex: colorHex) {
                    Circle().fill(color).frame(width: 16, height: 16)
                        .accessibilityLabel("当前颜色 \(colorHex)")
                }
                ForEach(AppStore.accountPalette.indices, id: \.self) { index in
                    colorSwatch(AppStore.accountPalette[index], name: names[index])
                }
            }
        }
    }

    private func colorSwatch(_ hex: String, name: String) -> some View {
        let selected = colorHex == hex
        return Button {
            colorHex = hex
        } label: {
            Circle().fill(Color(hex: hex) ?? .secondary).frame(width: 16, height: 16)
                .padding(3)
                .background { Circle().strokeBorder(selected ? Color.primary : Color.clear, lineWidth: 1) }
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .help(name)
        .accessibilityLabel(name)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var redirect: String? { try? googleRedirectUri(clientId: clientID.trimmingCharacters(in: .whitespacesAndNewlines)) }

    private var directForm: some View {
        Group {
            if account == nil {
                Section("服务商") {
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible()), count: 3), spacing: 8) {
                        ForEach(profiles, id: \.id) { profile in providerCard(profile.name, id: profile.id) }
                        providerCard("其他 IMAP", id: "custom")
                    }
                }
            }
            Section("授权码") {
                if let hint = profiles.first(where: { $0.id == profileID })?.credentialHint {
                    Text(hint).font(.caption).foregroundStyle(.secondary)
                }
                HStack {
                    if reveal { TextField("授权码", text: $password) } else { SecureField("授权码", text: $password) }
                    Button(reveal ? "隐藏" : "显示") { reveal.toggle() }.buttonStyle(.borderless)
                }
            }
            if profileID == "custom" {
                Section("IMAP 与 SMTP") {
                    endpointEditor("IMAP", endpoint: $imap)
                    endpointEditor("SMTP", endpoint: $smtp)
                }
            }
        }
    }

    private var oauthForm: some View {
        Section {
            Label("Google 账号", systemImage: "envelope.badge.shield.half.filled").font(.headline)
            HStack {
                Label(redirect == nil ? "未配置 Google Cloud 应用" : "已配置 Google Cloud 应用", systemImage: redirect == nil ? "exclamationmark.circle" : "checkmark.circle")
                    .foregroundStyle(redirect == nil ? .orange : .green)
                Spacer()
                Button(redirect == nil ? "去配置" : "修改配置") { googleConfig.toggle() }.disabled(account != nil)
            }
            if googleConfig || redirect == nil {
                TextField("iOS OAuth Client ID", text: $clientID).disabled(account != nil)
                LabeledContent("回调地址") { Text(redirect ?? "输入 Client ID 后自动生成").textSelection(.enabled) }
                Text("1. 在 Google Cloud 新建项目并启用 Gmail API。\n2. 配置 OAuth 同意屏幕。外部应用切换到 In production，自有 Workspace 可选 Internal。\n3. 创建 iOS 类型 OAuth 客户端，Bundle ID 填 dev.wangjx.SimpleMail，然后复制 Client ID。")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Text("其他邮箱请使用「直连」。").font(.caption).foregroundStyle(.secondary)
        }
    }

    private func providerCard(_ title: String, id: String) -> some View {
        Button { profileID = id; report = nil } label: {
            HStack {
                Image(systemName: profileID == id ? "checkmark.circle.fill" : "envelope")
                Text(title)
                Spacer(minLength: 0)
            }
            .padding(8).frame(maxWidth: .infinity)
            .background(profileID == id ? Color.accentColor.opacity(0.15) : Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
    }

    private func endpointEditor(_ label: String, endpoint: Binding<Endpoint>) -> some View {
        HStack {
            TextField("\(label) 主机", text: endpoint.host)
            TextField("端口", value: endpoint.port, format: .number.grouping(.never)).frame(width: 55)
            Picker("加密", selection: endpoint.starttls) {
                Text("SSL/TLS").tag(false)
                Text("STARTTLS").tag(true)
            }
            .fixedSize()
        }
    }

    private func connection(_ name: String, _ ms: UInt64?, _ error: String?) -> String {
        ms.map { "\(name) ✓ \($0) ms" } ?? "\(name) · \(error ?? "连接失败")"
    }

    private func run(_ action: @escaping @MainActor (SimpleMailEngine) async throws -> Void) {
        guard !busy, let engine = store.engine else { return }
        busy = true
        feedback = ""
        Task {
            defer { busy = false }
            do { try await action(engine) } catch { feedback = message(for: error) }
        }
    }

    private func test() {
        report = nil
        run { engine in
            let secret: String
            if password.isEmpty, let account {
                secret = try KeychainStore.get("account:\(account.id):password") ?? ""
            } else { secret = password }
            report = try await engine.testDirectConnection(
                settings: DirectSettings(profileId: profileID, email: email, senderName: sender, password: secret,
                    imap: profileID == "custom" ? imap : nil, smtp: profileID == "custom" ? smtp : nil),
                proxy: engine.resolveProxy(id: proxyID))
        }
    }

    private func save() {
        run { engine in
            if let account {
                _ = try await engine.updateAccount(input: UpdateAccountInput(id: account.id, displayName: name, senderName: sender,
                    proxyId: proxyID, signatureHtml: signature, imap: profileID == "custom" ? imap : nil,
                    smtp: profileID == "custom" ? smtp : nil, colorHex: colorHex), newSecret: password.isEmpty ? nil : password)
            } else {
                let address = email.trimmingCharacters(in: .whitespacesAndNewlines)
                if let existing = store.accounts.first(where: { $0.email.caseInsensitiveCompare(address) == .orderedSame }) {
                    load(existing)
                    password = ""
                    feedback = "该邮箱已存在，已打开该账户供编辑"
                    return
                }
                _ = try await engine.addDirectAccount(input: DirectAccountInput(profileId: profileID, email: email, displayName: name, senderName: sender,
                    proxyId: proxyID, imap: profileID == "custom" ? imap : nil, smtp: profileID == "custom" ? smtp : nil,
                    colorHex: colorHex), password: password)
            }
            store.refresh()
            dismiss()
        }
    }

    private func authorize() {
        guard let redirect, let window = NSApp.keyWindow else { return }
        run { engine in
            let client = clientID.trimmingCharacters(in: .whitespacesAndNewlines)
            let route = try engine.resolveProxy(id: proxyID)
            var general = try engine.getGeneralSettings()
            general.googleClientId = client
            try await engine.saveGeneralSettings(settings: general)
            let result = try await OAuthSession(window: window).authorize(clientID: client, redirectURI: redirect)
            let tokens = try await engine.exchangeGoogleCode(proxy: route, clientId: client, code: result.code, verifier: result.verifier)
            guard let refresh = tokens.refreshToken else { throw AppError("Google 未返回刷新令牌，请重新授权。") }
            let gmail = try engine.gmail(proxy: route, accessToken: tokens.accessToken)
            let address = try await gmail.email()
            if let account {
                guard address.caseInsensitiveCompare(account.email) == .orderedSame else { throw AppError("授权的 Google 邮箱与当前账户不同") }
                _ = try await engine.updateAccount(input: UpdateAccountInput(id: account.id, displayName: name, senderName: sender, proxyId: proxyID,
                    signatureHtml: signature, imap: nil, smtp: nil, colorHex: colorHex), newSecret: nil)
                try await engine.reauthorizeGmail(accountId: account.id, refreshToken: refresh, accessToken: tokens.accessToken)
            } else {
                if let existing = store.accounts.first(where: { $0.email.caseInsensitiveCompare(address) == .orderedSame }) {
                    load(existing)
                    feedback = "该邮箱已存在，已打开该账户供编辑"
                    return
                }
                _ = try await engine.addGmailAccount(input: GmailAccountInput(email: address, displayName: name, senderName: sender,
                    clientId: client, proxyId: proxyID, colorHex: colorHex), refreshToken: refresh, accessToken: tokens.accessToken)
            }
            store.refresh()
            dismiss()
        }
    }
}
