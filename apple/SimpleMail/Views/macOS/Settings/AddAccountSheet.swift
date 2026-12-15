import AppKit
import SimpleMailCore
import SwiftUI

struct AddAccountSheet: View {
    @State private var account: FfiAccount?

    let suggested: SyncedAccount?

    init(account: FfiAccount?, suggested: SyncedAccount? = nil) {
        _account = State(initialValue: account)
        self.suggested = suggested
    }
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
    @State private var feedback: SettingsMessage?
    @State private var report: ConnectionTestReport?
    @State private var operation: Task<Void, Never>?

    private var busy: Bool { operation != nil }
    private var address: String { email.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(spacing: 0) {
            // Sheet Header
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(account == nil ? "添加邮箱" : "编辑邮箱")
                        .font(.system(size: 18, weight: .bold))
                    if let account {
                        Text(account.email)
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
                HoverIconButton(label: "关闭", systemImage: "xmark", size: 28, iconSize: 13) {
                    dismiss()
                }
                .disabled(busy)
            }
            .padding(.horizontal, 22)
            .padding(.top, 18)
            .padding(.bottom, 14)

            Divider()
                .overlay(MailTheme.Colors.hairline)

            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if account == nil {
                        modeSelector
                    }

                    if oauth {
                        oauthSection
                    } else {
                        directSection
                    }

                    accountProfileSection
                }
                .disabled(busy)
                .padding(.horizontal, 22)
                .padding(.vertical, 18)
            }

            Divider()
                .overlay(MailTheme.Colors.hairline)

            footerBar
        }
        .background(MailTheme.Colors.surfaceCanvas)
        .frame(width: 680, height: 640)
        .interactiveDismissDisabled(busy)
        .onDisappear { cancelOperation() }
        .task {
            load(account)
            if let suggested {
                oauth = suggested.oauth
                email = suggested.email
                profileID = suggested.profile
                name = suggested.name
                sender = suggested.sender
                colorHex = suggested.color
                if let incoming = suggested.imap { imap = incoming.endpoint }
                if let outgoing = suggested.smtp { smtp = outgoing.endpoint }
            }
            profiles = await providerProfiles()
        }
    }

    // MARK: Mode Selector Cards

    private var modeSelector: some View {
        HStack(spacing: 12) {
            modeCard(
                selected: !oauth,
                icon: "key.horizontal.fill",
                title: "直连",
                subtitle: "填写授权码，适用于 QQ、网易、iCloud、Gmail、企业邮等"
            ) {
                guard oauth else { return }
                oauth = false
                resetConnectionFeedback()
            }

            modeCard(
                selected: oauth,
                icon: "link",
                title: "OAuth2 授权",
                subtitle: "跳转到服务商登录，无需填写密码，适用于 Gmail / Google Workspace"
            ) {
                guard !oauth else { return }
                oauth = true
                resetConnectionFeedback()
            }
        }
    }

    private func modeCard(selected: Bool, icon: String, title: String, subtitle: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(alignment: .top, spacing: 12) {
                ZStack {
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .fill(selected ? MailTheme.Colors.accent.opacity(0.16) : MailTheme.Colors.surfaceMuted)
                        .frame(width: 34, height: 34)
                    Image(systemName: icon)
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(selected ? MailTheme.Colors.accent : .secondary)
                        .accessibilityHidden(true)
                }

                VStack(alignment: .leading, spacing: 3) {
                    Text(title)
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.primary)
                    Text(subtitle)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineSpacing(1.5)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer(minLength: 0)
            }
            .padding(13)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                selected ? MailTheme.Colors.accentSoft : MailTheme.Colors.surfaceElevated,
                in: RoundedRectangle(cornerRadius: 11, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .strokeBorder(selected ? MailTheme.Colors.accent : MailTheme.Colors.border, lineWidth: selected ? 1.5 : 0.75)
            )
            .contentShape(RoundedRectangle(cornerRadius: 11, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    // MARK: OAuth2 Section

    private var oauthSection: some View {
        VStack(alignment: .leading, spacing: 12) {
            sectionTitle("选择账号类型")

            HStack(spacing: 14) {
                ProviderBadge(id: "google-oauth", size: 42)
                VStack(alignment: .leading, spacing: 3) {
                    Text("Google 账号")
                        .font(.system(size: 14.5, weight: .semibold))
                    Text("Gmail 和 Google Workspace 邮箱，不用开两步验证和应用专用密码")
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 8)
                Button(action: authorize) {
                    Label(account == nil ? "登录并授权" : "重新授权", systemImage: "link")
                        .font(.system(size: 12.5, weight: .semibold))
                        .padding(.horizontal, 4)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .disabled(busy || store.engine == nil)
            }
            .padding(16)
            .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .strokeBorder(MailTheme.Colors.border, lineWidth: 0.75)
            )

            VStack(alignment: .leading, spacing: 6) {
                Text("1. 点击「登录并授权」，在浏览器中打开 Google 授权页")
                Text("2. 登录要接入的邮箱账号，允许 SimpleMail 读取与发送邮件")
                Text("3. 授权完成后自动返回并开始同步，无需填写密码")
                Text("Google OAuth Client ID 在「设置 → 常规与代理」中配置。")
            }
            .font(.system(size: 12))
            .foregroundStyle(.secondary)
            .padding(13)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(MailTheme.Colors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
    }

    // MARK: Direct Section

    private var directSection: some View {
        VStack(alignment: .leading, spacing: 14) {
            if account == nil {
                VStack(alignment: .leading, spacing: 10) {
                    sectionTitle("邮箱服务商")
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 8), count: 4), spacing: 8) {
                        ForEach(profiles, id: \.id) { profile in
                            providerCard(profile.name, id: profile.id)
                        }
                        providerCard("其他 IMAP", id: "custom")
                    }
                }
            }

            if let account, account.requiresPresetVerification {
                Text(SyncedAccount(account).connectionDescription(profiles))
                Text(presetVerificationNotice).foregroundStyle(.orange)
            }
            if let hint = profiles.first(where: { $0.id == profileID })?.credentialHint {
                HStack(spacing: 8) {
                    Image(systemName: "info.circle.fill")
                        .font(.system(size: 13))
                        .foregroundStyle(MailTheme.Colors.accent)
                        .accessibilityHidden(true)
                    Text(hint)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(MailTheme.Colors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75)
                )
            }

            // Email & Password 2-column grid
            HStack(spacing: 12) {
                labeledField("邮箱地址") {
                    TextField("name@example.com", text: $email)
                        .textFieldStyle(.plain)
                        .disabled(account != nil)
                        .opacity(account != nil ? 0.65 : 1)
                }

                labeledField(account == nil ? "授权码" : "新授权码（留空则保持不变）") {
                    HStack(spacing: 6) {
                        if reveal {
                            TextField(account == nil ? "输入客户端授权码" : "留空则保持不变", text: $password)
                                .textFieldStyle(.plain)
                        } else {
                            SecureField(account == nil ? "输入客户端授权码" : "留空则保持不变", text: $password)
                                .textFieldStyle(.plain)
                        }
                        Button {
                            reveal.toggle()
                        } label: {
                            Image(systemName: reveal ? "eye.slash" : "eye")
                                .font(.system(size: 12.5))
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .help(reveal ? "隐藏授权码" : "显示授权码")
                        .accessibilityLabel(reveal ? "隐藏授权码" : "显示授权码")
                    }
                }
            }

            if profileID == "custom" {
                VStack(alignment: .leading, spacing: 10) {
                    sectionTitle("服务器配置（IMAP 与 SMTP）")
                    VStack(spacing: 10) {
                        endpointEditor("IMAP", endpoint: $imap)
                        Divider().overlay(MailTheme.Colors.hairline)
                        endpointEditor("SMTP", endpoint: $smtp)
                    }
                    .padding(12)
                    .background(MailTheme.Colors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75)
                    )
                }
            }
        }
    }

    private func providerCard(_ title: String, id: String) -> some View {
        let selected = profileID == id
        return Button {
            guard profileID != id else { return }
            profileID = id
            resetConnectionFeedback()
        } label: {
            HStack(spacing: 7) {
                ProviderBadge(id: id, size: 22)
                Text(title)
                    .font(.system(size: 12, weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? MailTheme.Colors.accent : .primary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 9)
            .padding(.vertical, 8)
            .frame(maxWidth: .infinity)
            .background(
                selected ? MailTheme.Colors.accentSoft : MailTheme.Colors.surfaceElevated,
                in: RoundedRectangle(cornerRadius: 8.5, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8.5, style: .continuous)
                    .strokeBorder(selected ? MailTheme.Colors.accent : MailTheme.Colors.border, lineWidth: selected ? 1.5 : 0.75)
            )
            .contentShape(RoundedRectangle(cornerRadius: 8.5, style: .continuous))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func endpointEditor(_ label: String, endpoint: Binding<Endpoint>) -> some View {
        HStack(spacing: 8) {
            Text(label)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.secondary)
                .frame(width: 42, alignment: .leading)
            TextField("\(label) 服务器主机", text: endpoint.host)
                .textFieldStyle(.roundedBorder)
            TextField("端口", value: endpoint.port, format: .number.grouping(.never))
                .textFieldStyle(.roundedBorder)
                .frame(width: 64)
            Picker("加密", selection: endpoint.starttls) {
                Text("SSL/TLS").tag(false)
                Text("STARTTLS").tag(true)
            }
            .labelsHidden()
            .fixedSize()
        }
    }

    // MARK: Account Profile Section

    private var accountProfileSection: some View {
        VStack(alignment: .leading, spacing: 14) {
            sectionTitle("账户资料")

            HStack(spacing: 12) {
                labeledField("显示名称") {
                    TextField("例如：工作 QQ", text: $name)
                        .textFieldStyle(.plain)
                }
                labeledField("发件人名称") {
                    TextField("例如：张三", text: $sender)
                        .textFieldStyle(.plain)
                }
            }

            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 6) {
                    Text("账户颜色")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.secondary)
                    HStack(spacing: 7) {
                        if !AppStore.accountPalette.contains(colorHex), let color = Color(hex: colorHex) {
                            Circle().fill(color).frame(width: 20, height: 20)
                                .accessibilityLabel("当前颜色 \(colorHex)")
                        }
                        ForEach(AppStore.accountPalette, id: \.self) { hex in
                            colorSwatch(hex, name: AccountColor.names[hex] ?? hex)
                        }
                    }
                    .frame(height: 32)
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                VStack(alignment: .leading, spacing: 6) {
                    Text("网络代理")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.secondary)
                    ProxyPicker(proxies: store.proxies, selection: $proxyID)
                        .labelsHidden()
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }

            if account != nil {
                VStack(alignment: .leading, spacing: 6) {
                    Text("默认签名")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.secondary)
                    TextField("发信时自动插入的签名文案", text: $signature, axis: .vertical)
                        .textFieldStyle(.plain)
                        .lineLimit(2...4)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                        .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .strokeBorder(MailTheme.Colors.border, lineWidth: 0.75)
                        )
                }
            }
        }
    }

    // MARK: Footer Bar

    private var footerBar: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let report, report.imapError != nil || report.smtpError != nil {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        connectionDiagnostic("IMAP", ms: report.imapMs, error: report.imapError)
                        connectionDiagnostic("SMTP", ms: report.smtpMs, error: report.smtpError)
                    }
                }
                .defaultScrollAnchor(.top)
                .frame(maxHeight: 132)
            } else if let report {
                HStack(spacing: 10) {
                    connectionBadge("IMAP", ms: report.imapMs, error: report.imapError)
                    connectionBadge("SMTP", ms: report.smtpMs, error: report.smtpError)
                }
            }

            SettingsFeedback(feedback: feedback, busy: busy)

            HStack(spacing: 10) {
                if !oauth {
                    Button(action: test) {
                        Label("测试连接", systemImage: "network")
                    }
                    .buttonStyle(.bordered)
                    .disabled(store.engine == nil || !validEmail(address) || (account == nil && password.isEmpty))
                }

                Spacer()

                Button("取消") { dismiss() }
                    .buttonStyle(.bordered)
                    .disabled(busy)

                if !oauth || account != nil {
                    Button(account == nil ? "添加账户" : "保存修改", action: save)
                        .buttonStyle(.borderedProminent)
                        .disabled(store.engine == nil || (!oauth && (!validEmail(address) || (account == nil && password.isEmpty))))
                }
            }
            .disabled(busy)
        }
        .padding(.horizontal, 22)
        .padding(.vertical, 14)
        .background(MailTheme.Colors.surfaceSubtle)
    }

    private func connectionDiagnostic(_ label: String, ms: UInt64?, error: String?) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(label).fontWeight(.semibold)
            Text(error ?? ms.map { "\($0) ms" } ?? "连接失败")
                .foregroundStyle(ms != nil && error == nil ? MailTheme.Colors.success : MailTheme.Colors.danger)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
        .font(.system(size: 12))
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func connectionBadge(_ label: String, ms: UInt64?, error: String?) -> some View {
        let ok = ms != nil
        return HStack(spacing: 5) {
            Image(systemName: ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                .font(.system(size: 11.5))
                .foregroundStyle(ok ? MailTheme.Colors.success : MailTheme.Colors.danger)
                .accessibilityHidden(true)
            Text(ms.map { "\(label) \($0) ms" } ?? "\(label) · \(error ?? "连接失败")")
                .font(.system(size: 11.5, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(ok ? MailTheme.Colors.success : MailTheme.Colors.danger)
                .lineLimit(1)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 4)
        .background(ok ? MailTheme.Colors.successSoft : MailTheme.Colors.dangerSoft, in: Capsule())
    }

    // MARK: Helpers

    private func sectionTitle(_ title: String) -> some View {
        Text(title)
            .font(.system(size: 12.5, weight: .semibold))
            .foregroundStyle(.primary.opacity(0.86))
    }

    private func labeledField<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(.secondary)
            content()
                .font(.system(size: 13))
                .padding(.horizontal, 10)
                .padding(.vertical, 7.5)
                .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(MailTheme.Colors.border, lineWidth: 0.75)
                )
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func colorSwatch(_ hex: String, name: String) -> some View {
        let selected = colorHex == hex
        return Button {
            colorHex = hex
        } label: {
            ZStack {
                Circle()
                    .fill(Color(hex: hex) ?? .secondary)
                    .frame(width: 20, height: 20)
                if selected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 9.5, weight: .bold))
                        .foregroundStyle(.white)
                        .accessibilityHidden(true)
                }
            }
            .padding(2.5)
            .overlay(
                Circle()
                    .strokeBorder(selected ? (Color(hex: hex) ?? .primary) : .clear, lineWidth: 1.5)
            )
            .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .help(name)
        .accessibilityLabel(name)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    // MARK: Logic (Preserved)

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
    }

    private func run(_ action: @escaping @MainActor (SimpleMailEngine) async throws -> Void) {
        guard !busy, let engine = store.engine else { return }
        feedback = nil
        operation = Task {
            defer { if !Task.isCancelled { operation = nil } }
            guard !Task.isCancelled else { return }
            do { try await action(engine) } catch {
                guard !Task.isCancelled else { return }
                feedback = SettingsMessage(message(for: error), .error)
            }
        }
    }

    private func cancelOperation() {
        operation?.cancel()
        operation = nil
    }

    private func resetConnectionFeedback() {
        cancelOperation()
        report = nil
        feedback = nil
    }

    private func validateServers() throws {
        if !oauth && profileID == "custom" {
            guard validMailServer(host: imap.host, port: imap.port), validMailServer(host: smtp.host, port: smtp.port)
            else { throw AppError("请填写有效的 IMAP 和 SMTP 服务器地址与端口。") }
        }
    }

    private func test() {
        guard !busy, validEmail(address) else { return }
        report = nil
        run { engine in
            try validateServers()
            let secret: String
            if password.isEmpty, let account {
                secret = try await account.testPassword(engine)
            } else { secret = password }
            let result = try await engine.testDirectConnection(
                settings: DirectSettings(profileId: profileID, email: address, senderName: sender, password: secret,
                    imap: profileID == "custom" ? imap : nil, smtp: profileID == "custom" ? smtp : nil),
                proxy: engine.resolveProxy(id: proxyID))
            try Task.checkCancellation()
            report = result
        }
    }

    private func save() {
        guard oauth || validEmail(address) else { return }
        report = nil
        run { engine in
            try validateServers()
            if let account {
                let input = UpdateAccountInput(id: account.id, displayName: name, senderName: sender,
                    proxyId: proxyID, signatureHtml: signature, imap: profileID == "custom" ? imap : nil,
                    smtp: profileID == "custom" ? smtp : nil, colorHex: colorHex)
                _ = try await withAccountVerification(expected: account) { session in
                    try await engine.updateAccount(input: input, newSecret: password.isEmpty ? nil : password, session: session)
                }
            } else {
                if let existing = store.accounts.first(where: { $0.email.caseInsensitiveCompare(address) == .orderedSame }) {
                    load(existing)
                    password = ""
                    feedback = SettingsMessage("该邮箱已存在，已打开该账户供编辑", .warning)
                    return
                }
                _ = try await engine.addDirectAccount(input: DirectAccountInput(profileId: profileID, email: address, displayName: name, senderName: sender,
                    proxyId: proxyID, imap: profileID == "custom" ? imap : nil, smtp: profileID == "custom" ? smtp : nil,
                    colorHex: colorHex), password: password)
            }
            store.refresh()
            if !Task.isCancelled { dismiss() }
        }
    }

    private func authorize() {
        guard !busy else { return }
        guard let window = NSApp.keyWindow ?? NSApp.mainWindow else {
            feedback = SettingsMessage("无法打开 Google 授权。请先打开 SimpleMail 窗口。", .error)
            return
        }
        report = nil
        run { engine in
            let client = try engine.getGeneralSettings().googleClientId
                .trimmingCharacters(in: .whitespacesAndNewlines)
            guard let redirect = try? googleRedirectUri(clientId: client) else {
                throw AppError("缺少有效的 Google OAuth Client ID，请在「设置 → 常规与代理」填写并保存。")
            }
            let route = try engine.resolveProxy(id: proxyID)
            let session = OAuthSession(window: window)
            let result = try await session.authorize(clientID: client, redirectURI: redirect)
            try Task.checkCancellation()
            let tokens = try await engine.exchangeGoogleCode(proxy: route, clientId: client, code: result.code, verifier: result.verifier)
            try Task.checkCancellation()
            guard let refresh = tokens.refreshToken else { throw AppError("Google 未返回刷新令牌，请重新授权。") }
            let gmail = try engine.gmail(proxy: route, accessToken: tokens.accessToken)
            let address = try await gmail.email()
            if let suggested, suggested.email.caseInsensitiveCompare(address) != .orderedSame {
                throw AppError("请选择同步配置中的 Google 邮箱。")
            }
            try Task.checkCancellation()
            if let account {
                guard address.caseInsensitiveCompare(account.email) == .orderedSame else { throw AppError("授权的 Google 邮箱与当前账户不同") }
                _ = try await engine.updateAccount(input: UpdateAccountInput(id: account.id, displayName: name, senderName: sender, proxyId: proxyID,
                    signatureHtml: signature, imap: nil, smtp: nil, colorHex: colorHex), newSecret: nil)
                try await engine.reauthorizeGmail(accountId: account.id, clientId: client, refreshToken: refresh, accessToken: tokens.accessToken)
            } else {
                if let existing = store.accounts.first(where: { $0.email.caseInsensitiveCompare(address) == .orderedSame }) {
                    load(existing)
                    password = ""
                    feedback = SettingsMessage("该邮箱已存在，已打开该账户供编辑", .warning)
                    return
                }
                _ = try await engine.addGmailAccount(input: GmailAccountInput(email: address, displayName: name, senderName: sender,
                    clientId: client, proxyId: proxyID, colorHex: colorHex), refreshToken: refresh, accessToken: tokens.accessToken)
            }
            store.refresh()
            if !Task.isCancelled { dismiss() }
        }
    }
}
