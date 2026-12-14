import SimpleMailCore
import SwiftUI
import UIKit

struct PhoneAccountSettingsView: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine
    @AppStorage(AppearanceMode.storageKey) private var appearance: AppearanceMode = .system
    @Environment(\.dismiss) private var dismiss
    @State private var adding = false
    @State private var backup = false

    var body: some View {
        NavigationStack {
            List {
                Section {
                    NavigationLink { PhoneGeneralSettings(mailbox: mailbox, engine: engine) } label: {
                        settingsLabel("常规与代理", icon: "slider.horizontal.3", tint: MailTheme.Colors.accent)
                    }
                    NavigationLink { PhoneTranslationSettings(engine: engine, bridge: mailbox.translation) } label: {
                        settingsLabel("翻译", icon: "translate", tint: MailTheme.Colors.success)
                    }
                    NavigationLink { PhoneNotificationSettings(engine: engine, accounts: mailbox.accounts) } label: {
                        settingsLabel("通知", icon: "bell.fill", tint: MailTheme.Colors.warning)
                    }
                }
                Section("邮箱账户") {
                    ForEach(mailbox.accounts, id: \.id) { account in
                        NavigationLink {
                            PhoneAccountEditor(account: account, mailbox: mailbox, engine: engine)
                        } label: {
                            HStack(spacing: MailTheme.Spacing.md) {
                                ProviderBadge(id: account.transport == "gmail_api" ? "google-oauth" : account.profileId, size: 36)
                                VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                                    HStack(spacing: MailTheme.Spacing.xs) {
                                        Circle().fill(Color(hex: account.colorHex) ?? .secondary)
                                            .frame(width: 7, height: 7).accessibilityHidden(true)
                                        Text(account.displayName.isEmpty ? account.email : account.displayName)
                                            .font(.body.weight(.medium))
                                    }
                                    if !account.displayName.isEmpty {
                                        Text(account.email).font(.subheadline).foregroundStyle(.secondary)
                                    }
                                    if account.syncPaused {
                                        Label("已暂停同步", systemImage: "pause.circle")
                                            .font(.caption).foregroundStyle(.secondary)
                                    } else if let issue = mailbox.syncIssue(for: account.id) {
                                        Label(issue, systemImage: "exclamationmark.triangle")
                                            .font(.caption).foregroundStyle(MailTheme.Colors.warning)
                                    }
                                }
                            }
                        }
                    }
                    Button("添加邮箱", systemImage: "plus.circle") { adding = true }
                }
                Section {
                    Button { backup = true } label: {
                        settingsLabel("账号备份", icon: "lock.doc.fill", tint: MailTheme.Colors.accent)
                    }
                }
            }
            .navigationTitle("设置")
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("关闭") { dismiss() } } }
            .sheet(isPresented: $backup) {
                AccountBackupView(engine: engine, canExport: !mailbox.accounts.isEmpty, restored: mailbox.reload)
            }
            .sheet(isPresented: $adding) {
                PhoneAddAccountView(engine: engine, added: mailbox.added)
            }
        }
        .preferredColorScheme(appearance.colorScheme)
    }

    private func settingsLabel(_ title: String, icon: String, tint: Color) -> some View {
        HStack(spacing: MailTheme.Spacing.md) {
            Image(systemName: icon)
                .font(.body.weight(.medium))
                .foregroundStyle(tint)
                .frame(width: 34, height: 34)
                .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: MailTheme.Radius.md))
                .accessibilityHidden(true)
            Text(title).foregroundStyle(.primary)
        }
    }
}

extension View {
    func phoneFieldLabel(_ title: String) -> some View {
        VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
            Text(title).font(.caption).foregroundStyle(.secondary).accessibilityHidden(true)
            self.accessibilityLabel(title)
        }
    }
}

private extension View {
    func settingsActions(_ title: String, busy: Bool, feedback: Binding<SettingsMessage?>,
                         canSave: Bool = true, save: @escaping () -> Void) -> some View {
        self
            .scrollDismissesKeyboard(.interactively)
            .disabled(busy)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(action: save) {
                        Text("保存").foregroundStyle(MailTheme.Colors.surfaceCanvas)
                    }
                    .accessibilityLabel(title)
                    .buttonStyle(.borderedProminent)
                    .disabled(busy || !canSave)
                }
            }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if busy || feedback.wrappedValue != nil {
                    HStack(spacing: MailTheme.Spacing.sm) {
                        ViewThatFits(in: .vertical) {
                            SettingsFeedback(feedback: feedback.wrappedValue, busy: busy)
                                .fixedSize(horizontal: false, vertical: true)
                            ScrollView { SettingsFeedback(feedback: feedback.wrappedValue, busy: busy) }
                        }
                        .frame(maxHeight: 116)
                        .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 0)
                        if !busy {
                            Button { feedback.wrappedValue = nil } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .foregroundStyle(.secondary)
                                    .frame(width: 44, height: 44)
                                    .contentShape(Rectangle())
                            }
                            .accessibilityLabel("关闭提示")
                        }
                    }
                    .frame(minHeight: 48)
                    .padding(.horizontal, MailTheme.Spacing.lg)
                    .background(.regularMaterial)
                    .task(id: feedback.wrappedValue?.text) {
                        guard feedback.wrappedValue?.tone == .success else { return }
                        try? await Task.sleep(for: .seconds(3))
                        if !Task.isCancelled { feedback.wrappedValue = nil }
                    }
                }
            }
    }
}

struct PhoneAccountColorPicker: View {
    @Binding var selection: String?
    var offersAutomatic = true

    var body: some View {
        Picker("账户颜色", selection: $selection) {
            if offersAutomatic { Text("自动").tag(nil as String?) }
            ForEach(AccountColor.palette, id: \.self) { hex in
                Label { Text(AccountColor.names[hex] ?? hex) } icon: {
                    Image(systemName: "circle.fill").foregroundStyle(Color(hex: hex) ?? .secondary)
                }
                .tag(Optional(hex))
            }
        }
        .pickerStyle(.navigationLink)
    }
}

struct PhoneConnectionResult: View {
    let report: ConnectionTestReport

    var body: some View {
        status("IMAP", time: report.imapMs, error: report.imapError)
        status("SMTP", time: report.smtpMs, error: report.smtpError)
    }

    private func status(_ protocolName: String, time: UInt64?, error: String?) -> some View {
        SettingsFeedback(feedback: SettingsMessage(
            error.map { "\(protocolName) · \($0)" } ?? "\(protocolName) 连接成功 · \(time ?? 0) ms",
            error == nil ? .success : .error))
    }
}

private struct PhoneAccountEditor: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine
    @Environment(\.dismiss) private var dismiss
    @State private var account: FfiAccount
    @State private var edit: UpdateAccountInput
    @State private var imapPort: String
    @State private var smtpPort: String
    @State private var proxies: [ProxyInput] = []
    @State private var feedback: SettingsMessage?
    @State private var report: ConnectionTestReport?
    @State private var busy = false
    @State private var remove = false
    @State private var reauthorize = false

    init(account: FfiAccount, mailbox: PhoneMailbox, engine: SimpleMailEngine) {
        self.mailbox = mailbox
        self.engine = engine
        _account = State(initialValue: account)
        _edit = State(initialValue: UpdateAccountInput(id: account.id, displayName: account.displayName,
            senderName: account.senderName, proxyId: account.proxyId, signatureHtml: account.signatureHtml,
            imap: account.imap, smtp: account.smtp, colorHex: account.colorHex))
        _imapPort = State(initialValue: account.imap.map { String($0.port) } ?? "")
        _smtpPort = State(initialValue: account.smtp.map { String($0.port) } ?? "")
    }

    var body: some View {
        Form {
            Section("账户信息") {
                HStack(spacing: MailTheme.Spacing.md) {
                    ProviderBadge(id: account.transport == "gmail_api" ? "google-oauth" : account.profileId, size: 36)
                    Text(account.email).font(.headline).textSelection(.enabled)
                }
                TextField("请输入显示名称", text: $edit.displayName).phoneFieldLabel("显示名称")
                TextField("请输入发件人名称", text: $edit.senderName).phoneFieldLabel("发件人名称")
                PhoneAccountColorPicker(selection: $edit.colorHex, offersAutomatic: false)
                ProxyPicker(proxies: proxies, selection: $edit.proxyId)
                    .pickerStyle(.navigationLink)
                TextField("输入邮件签名", text: $edit.signatureHtml, axis: .vertical).lineLimit(2...6)
                    .phoneFieldLabel("签名")
            }
            if account.profileId == "custom" {
                if let endpoint = Binding($edit.imap) { endpointFields("IMAP", endpoint: endpoint, port: $imapPort) }
                if let endpoint = Binding($edit.smtp) { endpointFields("SMTP", endpoint: endpoint, port: $smtpPort) }
            }
            Section {
                if account.transport == "imap_smtp" {
                    Button("测试连接", systemImage: "network") {
                        run {
                            let input = try validated()
                            guard let secret = try KeychainStore.get("account:\(account.id):password") else {
                                throw AppError("请先重新授权此账户。")
                            }
                            report = try await engine.testDirectConnection(
                                settings: DirectSettings(profileId: account.profileId, email: account.email,
                                    senderName: input.senderName, password: secret, imap: input.imap, smtp: input.smtp),
                                proxy: engine.resolveProxy(id: input.proxyId))
                        }
                    }
                }
                if let report { PhoneConnectionResult(report: report) }
            }
            Section("同步与归档") {
                Picker("存档", selection: Binding(get: { account.archiveMode == "disabled" ? "disabled" : "auto" }, set: { mode in
                    run {
                        try await engine.setAccountArchiveMode(accountId: account.id, mode: mode)
                        account.archiveMode = mode
                    }
                })) {
                    Text("自动").tag("auto")
                    Text("禁用").tag("disabled")
                }
                Button("立即同步", systemImage: "arrow.clockwise") {
                    run { try await engine.syncAccount(accountId: account.id) }
                }
                .disabled(account.syncPaused)
                Button(account.syncPaused ? "恢复同步" : "暂停同步", systemImage: account.syncPaused ? "play.circle" : "pause.circle") {
                    run {
                        try await engine.setAccountSyncPaused(accountId: account.id, paused: !account.syncPaused)
                        account.syncPaused.toggle()
                    }
                }
                if let issue = mailbox.syncIssue(for: account.id) {
                    SettingsFeedback(feedback: SettingsMessage(issue, .warning))
                }
                Button("重新授权", systemImage: "lock.rotation") { reauthorize = true }
            }
            Button("移除账户", systemImage: "trash", role: .destructive) { remove = true }
        }
        .navigationTitle("编辑账户")
        .navigationBarTitleDisplayMode(.inline)
        .settingsActions("保存账户", busy: busy, feedback: $feedback) {
            run {
                account = try await engine.updateAccount(input: validated(), newSecret: nil)
                feedback = SettingsMessage("已保存", .success)
            }
        }
        .task {
            do { proxies = try engine.listProxies() }
            catch { feedback = SettingsMessage(phoneError(error), .error) }
        }
        .sheet(isPresented: $reauthorize) {
            PhoneAddAccountView(engine: engine, existingAccount: account) { _ in mailbox.reload() }
        }
        .confirmationDialog("移除本机邮箱账户？", isPresented: $remove, titleVisibility: .visible) {
            Button("移除账户", role: .destructive) {
                run { try await engine.removeAccount(accountId: account.id); dismiss() }
            }
        } message: {
            Text("此邮箱的本机缓存、草稿及等待发送的邮件会被删除。")
        }
    }

    private func endpointFields(_ label: String, endpoint: Binding<Endpoint>, port: Binding<String>) -> some View {
        Section(label) {
            TextField("服务器地址", text: endpoint.host)
                .textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
                .phoneFieldLabel("服务器地址")
            TextField("端口号", text: port).keyboardType(.numberPad).phoneFieldLabel("端口")
            Picker("加密", selection: endpoint.starttls) {
                Text("TLS").tag(false)
                Text("STARTTLS").tag(true)
            }
        }
    }

    private func validated() throws -> UpdateAccountInput {
        var input = edit
        if account.profileId == "custom" {
            let incoming = input.imap?.host.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let outgoing = input.smtp?.host.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            guard !incoming.isEmpty, !outgoing.isEmpty, let imap = UInt16(imapPort), imap > 0,
                  let smtp = UInt16(smtpPort), smtp > 0 else { throw AppError("请填写有效的 IMAP 和 SMTP 服务器地址与端口。") }
            input.imap?.host = incoming
            input.imap?.port = imap
            input.smtp?.host = outgoing
            input.smtp?.port = smtp
        } else {
            input.imap = nil
            input.smtp = nil
        }
        return input
    }

    private func run(_ action: @escaping () async throws -> Void) {
        guard !busy else { return }
        feedback = nil
        report = nil
        busy = true
        Task {
            defer { busy = false; mailbox.reload() }
            do { try await action() }
            catch { feedback = SettingsMessage(phoneError(error), .error) }
        }
    }
}

private struct PhoneGeneralSettings: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine
    @AppStorage(AppearanceMode.storageKey) private var appearance: AppearanceMode = .system
    @AppStorage(SenderIconStore.enabledKey) private var brandIcons = true
    @Environment(\.dynamicTypeSize) private var dynamicType
    @State private var settings: FfiGeneralSettings?
    @State private var contacts: [FfiContact] = []
    @State private var proxies: [ProxyInput] = []
    @State private var removing: ProxyInput?
    @State private var feedback: SettingsMessage?
    @State private var busy = false

    var body: some View {
        Form {
            Section {
                if dynamicType.isAccessibilitySize {
                    appearancePicker.pickerStyle(.inline).labelsHidden()
                } else {
                    appearancePicker.pickerStyle(.segmented)
                        .listRowInsets(EdgeInsets(top: 8, leading: 12, bottom: 8, trailing: 12))
                }
                Toggle("显示发件人品牌图标", isOn: $brandIcons)
            } header: {
                Text("外观")
            } footer: {
                Text("开启后会把企业发件人的域名发送到 \(SenderIconStore.serviceHost) 获取图标，并在本机缓存。邮箱地址和个人邮箱域名（如 Gmail、QQ 邮箱）不会发送。")
            }
            if let settings = Binding($settings) {
                Section("邮件") {
                    Stepper(value: settings.recallDelaySecs, in: 5...30) {
                        VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                            Text("发送撤回延迟")
                            Text("\(settings.wrappedValue.recallDelaySecs) 秒")
                                .font(.subheadline.monospacedDigit()).foregroundStyle(.secondary)
                        }
                    }
                    LabeledContent("附件缓存上限") {
                        HStack(spacing: MailTheme.Spacing.xs) {
                            TextField("附件缓存上限（MB）", value: settings.cacheLimitMb, format: .number.grouping(.never))
                                .keyboardType(.numberPad)
                                .multilineTextAlignment(.trailing)
                                .frame(minWidth: 60, maxWidth: 112, minHeight: 44)
                                .foregroundStyle(MailTheme.Colors.accent)
                            Text("MB").foregroundStyle(.secondary)
                        }
                    }
                }
                Section {
                    Toggle("默认显示远程图片", isOn: Binding(
                        get: { !settings.wrappedValue.blockRemoteImages },
                        set: { settings.wrappedValue.blockRemoteImages = !$0 }
                    ))
                } header: {
                    Text("阅读隐私")
                } footer: {
                    Text("开启后也会加载远程追踪像素。关闭后可在邮件中按需显示图片。")
                }
                Section("Google 登录") {
                    TextField("输入客户端 ID", text: settings.googleClientId)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                        .phoneFieldLabel("Google OAuth Client ID")
                }
            }
            Section("网络代理（按账户独立选择）") {
                ForEach(proxies, id: \.id) { proxy in
                    NavigationLink { PhoneProxyEditor(engine: engine, initial: proxy, saved: refresh) } label: {
                        VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                            Text(proxy.name)
                            Text(proxy.kind == "system" ? "跟随系统代理" : "\(proxy.kind.uppercased()) · \(proxy.host):\(String(proxy.port))")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    .swipeActions(allowsFullSwipe: false) {
                        Button("移除代理", systemImage: "trash", role: .destructive) { removing = proxy }
                    }
                    .contextMenu { Button("移除代理", systemImage: "trash", role: .destructive) { removing = proxy } }
                }
                NavigationLink {
                    PhoneProxyEditor(engine: engine, initial: ProxyInput(id: nil, name: "", kind: "http",
                                      host: "127.0.0.1", port: 7890, username: ""), saved: refresh)
                } label: { Label("新增代理", systemImage: "plus") }
            }
            Section("发件人权限") {
                if contacts.isEmpty {
                    Text("暂无已信任或已屏蔽的发件人").foregroundStyle(.secondary)
                }
                ForEach(contacts, id: \.email) { contact in
                    VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                        Text(contact.email).textSelection(.enabled)
                        if contact.trustRemoteImages {
                            Button("取消信任图片", systemImage: "shield.slash") {
                                run { try engine.setSenderTrustRemoteImages(email: contact.email, trusted: false) }
                            }.frame(minHeight: 44)
                        }
                        if contact.isBlocked {
                            Button("解除屏蔽", systemImage: "hand.raised.slash") {
                                run { try engine.setSenderBlocked(email: contact.email, blocked: false) }
                            }.frame(minHeight: 44)
                        }
                    }
                    .buttonStyle(.borderless)
                }
            }
        }
        .navigationTitle("常规与代理")
        .navigationBarTitleDisplayMode(.inline)
        .settingsActions("保存常规设置", busy: busy, feedback: $feedback, canSave: settings != nil) {
            guard let settings else { return }
            run { try await engine.saveGeneralSettings(settings: settings); mailbox.reload() }
        }
        .task { refresh() }
        .confirmationDialog("移除此代理？",
            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
            titleVisibility: .visible, presenting: removing) { proxy in
            Button("移除代理", role: .destructive) {
                if let id = proxy.id { run { try await engine.deleteProxy(id: id); mailbox.reload() } }
            }
        } message: { _ in Text("使用该代理的账户将改为直连。") }
    }

    private var appearancePicker: some View {
        Picker("外观", selection: $appearance) {
            ForEach(AppearanceMode.allCases) { mode in Text(mode.title).tag(mode) }
        }
    }

    private func refresh() {
        do {
            if settings == nil { settings = try engine.getGeneralSettings() }
            proxies = try engine.listProxies()
            contacts = try engine.listContacts().filter { $0.trustRemoteImages || $0.isBlocked }
        } catch { feedback = SettingsMessage(phoneError(error), .error) }
    }

    private func run(_ action: @escaping () async throws -> Void) {
        busy = true
        feedback = nil
        Task {
            defer { busy = false }
            do { try await action(); feedback = SettingsMessage("已保存", .success); refresh() }
            catch { feedback = SettingsMessage(phoneError(error), .error) }
        }
    }
}

private struct PhoneProxyEditor: View {
    let engine: SimpleMailEngine
    let saved: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var input: ProxyInput
    @State private var port: String
    @State private var password = ""
    @State private var hasPassword = false
    @State private var busy = false
    @State private var feedback: SettingsMessage?

    init(engine: SimpleMailEngine, initial: ProxyInput, saved: @escaping () -> Void) {
        self.engine = engine
        self.saved = saved
        _input = State(initialValue: initial)
        _port = State(initialValue: String(initial.port))
    }

    var body: some View {
        Form {
            TextField("请输入代理名称", text: $input.name).phoneFieldLabel("代理名称")
            Picker("协议类型", selection: $input.kind) {
                Text("HTTP CONNECT").tag("http")
                Text("SOCKS5").tag("socks5")
                Text("系统代理").tag("system")
            }
            if input.kind != "system" {
                TextField("主机地址", text: $input.host)
                    .textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.URL)
                    .phoneFieldLabel("主机地址")
                TextField("端口号", text: $port).keyboardType(.numberPad).phoneFieldLabel("端口")
                TextField("用户名（可选）", text: $input.username).textInputAutocapitalization(.never).autocorrectionDisabled()
                    .phoneFieldLabel("用户名")
                SecureField("密码（可选）", text: $password, prompt: hasPassword ? Text("留空则保持不变") : nil)
                    .phoneFieldLabel("密码")
            }
            Button("测试连接", systemImage: "network") { submit(test: true) }
        }
        .navigationTitle(input.id == nil ? "新增代理" : "编辑代理")
        .navigationBarTitleDisplayMode(.inline)
        .settingsActions("保存代理", busy: busy, feedback: $feedback) { submit(test: false) }
        .task { if let id = input.id { hasPassword = (try? KeychainStore.contains("proxy:\(id):password")) == true } }
    }

    private func submit(test: Bool) {
        var proxy = input
        proxy.name = proxy.name.trimmingCharacters(in: .whitespacesAndNewlines)
        proxy.host = proxy.host.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !proxy.name.isEmpty else { feedback = SettingsMessage("请填写代理名称。", .error); return }
        if input.kind != "system" {
            guard !proxy.host.isEmpty, let parsed = UInt16(port), parsed > 0 else {
                feedback = SettingsMessage("请填写有效的代理主机地址和端口。", .error)
                return
            }
            proxy.port = parsed
        }
        let secret = password.isEmpty ? nil : password
        busy = true
        Task {
            defer { busy = false }
            do {
                if test {
                    let time = try await engine.testProxy(input: proxy, password: secret)
                    feedback = SettingsMessage("代理连接成功 · \(time) ms", .success)
                } else {
                    _ = try await engine.upsertProxy(input: proxy, password: secret)
                    saved()
                    dismiss()
                }
            } catch { feedback = SettingsMessage(phoneError(error), .error) }
        }
    }
}

private struct PhoneTranslationSettings: View {
    let engine: SimpleMailEngine
    let bridge: AppleTranslationBridge
    @State private var settings: FfiTranslationSettings?
    @State private var proxies: [ProxyInput] = []
    @State private var deepLKey = ""
    @State private var llmKey = ""
    @State private var hasDeepLKey = false
    @State private var hasLLMKey = false
    @State private var sample = "This is a sample email for testing translation."
    @State private var feedback: SettingsMessage?
    @State private var task: Task<Void, Never>?
    @State private var clear = false
    private let languages = ["zh-Hans", "zh-Hant", "en", "ja", "ko", "fr", "de", "es", "pt", "it", "ru"]

    var body: some View {
        Form {
            if let settings = Binding($settings) {
                Section("偏好设置") {
                    Picker("目标语言", selection: settings.targetLang) {
                        ForEach(languages, id: \.self) { Text(languageName($0)).tag($0) }
                    }
                    .pickerStyle(.navigationLink)
                    Toggle("同时翻译邮件主题", isOn: settings.translateSubject)
                }
                Section("翻译引擎") {
                    Picker("引擎", selection: settings.engine) {
                        Label("Apple 端侧离线", systemImage: "apple.logo").tag("apple")
                        Label("DeepL API", systemImage: "text.bubble").tag("deepl")
                        Label("LLM / Ollama", systemImage: "cpu").tag("llm")
                    }
                    .pickerStyle(.navigationLink)
                    if settings.wrappedValue.engine == "deepl" {
                        SecureField("DeepL API Key", text: $deepLKey, prompt: hasDeepLKey ? Text("留空则保持不变") : nil)
                            .phoneFieldLabel("DeepL API Key")
                        TextField("默认使用官方端点", text: settings.deeplBaseUrl)
                            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                            .phoneFieldLabel("API 地址")
                    }
                    if settings.wrappedValue.engine == "llm" {
                        TextField("API 地址", text: settings.llmBaseUrl)
                            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                            .phoneFieldLabel("API 地址")
                        TextField("模型名称", text: settings.llmModel)
                            .textInputAutocapitalization(.never).autocorrectionDisabled()
                            .phoneFieldLabel("模型名称")
                        SecureField("API Key（按服务要求填写）", text: $llmKey, prompt: hasLLMKey ? Text("留空则保持不变") : nil)
                            .phoneFieldLabel("API Key")
                        DisclosureGroup("自定义提示词") {
                            TextField("输入翻译语气或术语偏好…", text: settings.customPrompt, axis: .vertical).lineLimit(2...5)
                        }
                    }
                    if settings.wrappedValue.engine != "apple" {
                        ProxyPicker(proxies: proxies, selection: settings.proxyId)
                            .pickerStyle(.navigationLink)
                    }
                }
                Section("验证与缓存") {
                    TextField("测试文本", text: $sample, axis: .vertical).lineLimit(2...5)
                    Button("测试翻译", systemImage: "translate") { save(test: true) }.disabled(sample.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    Button("清空译文缓存", systemImage: "trash", role: .destructive) { clear = true }
                }
            }
        }
        .navigationTitle("翻译")
        .phoneTranslation(bridge)
        .navigationBarTitleDisplayMode(.inline)
        .settingsActions("保存翻译设置", busy: task != nil, feedback: $feedback, canSave: settings != nil) { save() }
        .task {
            guard settings == nil else { return }
            do {
                settings = try engine.getTranslationSettings()
                proxies = try engine.listProxies()
                hasDeepLKey = try KeychainStore.contains("translation:deepl:api_key")
                hasLLMKey = try KeychainStore.contains("translation:llm:api_key")
            } catch { feedback = SettingsMessage(phoneError(error), .error) }
        }
        .onDisappear { task?.cancel(); task = nil }
        .confirmationDialog("清空保存的邮件译文？", isPresented: $clear, titleVisibility: .visible) {
            Button("清空译文缓存", role: .destructive) {
                do {
                    try engine.clearTranslationCache()
                    feedback = SettingsMessage("译文缓存已清空", .success)
                } catch { feedback = SettingsMessage(phoneError(error), .error) }
            }
        }
    }

    private func save(test: Bool = false) {
        guard let settings, task == nil else { return }
        do {
            if !deepLKey.isEmpty {
                try KeychainStore.set(deepLKey, for: "translation:deepl:api_key")
                deepLKey = ""
                hasDeepLKey = true
            }
            if !llmKey.isEmpty {
                try KeychainStore.set(llmKey, for: "translation:llm:api_key")
                llmKey = ""
                hasLLMKey = true
            }
            try engine.saveTranslationSettings(settings: settings)
            if test {
                feedback = nil
                task = Task {
                    defer { if !Task.isCancelled { task = nil } }
                    do {
                        let result = try await engine.testTranslation(sampleText: sample)
                        if !Task.isCancelled { feedback = SettingsMessage(result, .neutral) }
                    } catch {
                        if !Task.isCancelled { feedback = SettingsMessage(phoneError(error), .error) }
                    }
                }
            } else { feedback = SettingsMessage("已保存", .success) }
        } catch { feedback = SettingsMessage(phoneError(error), .error) }
    }
}

private struct PhoneNotificationSettings: View {
    let engine: SimpleMailEngine
    let accounts: [FfiAccount]
    @State private var settings: FfiNotificationSettings?
    @State private var proxies: [ProxyInput] = []
    @State private var deviceKey = ""
    @State private var encryptionKey = ""
    @State private var hasDeviceKey = false
    @State private var hasEncryptionKey = false
    @State private var feedback: SettingsMessage?
    @State private var busy = false

    var body: some View {
        Form {
            if let settings = Binding($settings) {
                Section("系统通知") {
                    Toggle("启用 iPhone 系统通知", isOn: settings.systemEnabled)
                    ForEach(accounts, id: \.id) { account in
                        Toggle(account.displayName.isEmpty ? account.email : account.displayName, isOn: enabled(account.id))
                    }
                    Toggle("免打扰时段", isOn: settings.dndEnabled)
                    if settings.wrappedValue.dndEnabled {
                        DatePicker("开始时间", selection: minute(settings.dndStartMinute), displayedComponents: .hourAndMinute)
                        DatePicker("结束时间", selection: minute(settings.dndEndMinute), displayedComponents: .hourAndMinute)
                    }
                }
                Section("自建 Bark 推送") {
                    Toggle("启用 Bark 推送到 iPhone", isOn: settings.barkEnabled)
                    TextField("服务器地址", text: settings.barkServerUrl, prompt: Text("https://bark.example.org"))
                        .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                        .phoneFieldLabel("服务器地址")
                    SecureField("设备密钥（Device Key）", text: $deviceKey, prompt: hasDeviceKey ? Text("留空则保持不变") : nil)
                        .phoneFieldLabel("设备密钥")
                    Picker("推送模式", selection: settings.barkAlgorithm) {
                        Text("标准推送（HTTPS）").tag("none")
                        Text("AES-256-CBC").tag("aes256_cbc")
                        Text("AES-128-CBC").tag("aes128_cbc")
                        Text("AES-256-GCM").tag("aes256_gcm")
                        Text("AES-128-GCM").tag("aes128_gcm")
                    }
                    .pickerStyle(.navigationLink)
                    if settings.wrappedValue.barkAlgorithm == "none" {
                        Text("HTTPS 保护传输，Bark 服务可读取通知内容。").font(.footnote).foregroundStyle(.secondary)
                    } else {
                        SecureField("加密密钥", text: $encryptionKey, prompt: hasEncryptionKey ? Text("留空则保持不变") : nil)
                            .phoneFieldLabel("加密密钥")
                    }
                    Toggle("推送中包含正文摘要", isOn: settings.barkIncludeSnippet)
                    ProxyPicker(proxies: proxies, selection: settings.barkProxyId)
                        .pickerStyle(.navigationLink)
                    Button("发送测试推送", systemImage: "paperplane") { save(test: true) }
                }
            } else if feedback == nil { ProgressView("正在加载…") }
        }
        .navigationTitle("通知")
        .navigationBarTitleDisplayMode(.inline)
        .settingsActions("保存通知设置", busy: busy, feedback: $feedback, canSave: settings != nil) { save() }
        .task {
            guard settings == nil else { return }
            do {
                settings = try engine.getNotificationSettings()
                proxies = try engine.listProxies()
                hasDeviceKey = try KeychainStore.contains("notification:bark:device_key")
                hasEncryptionKey = try KeychainStore.contains("notification:bark:encryption_key")
            } catch { feedback = SettingsMessage(phoneError(error), .error) }
        }
    }

    private func enabled(_ id: String) -> Binding<Bool> {
        Binding(get: { settings?.enabledAccounts?.contains(id) ?? true }, set: { checked in
            let all = Set(accounts.map(\.id))
            var selected = Set(settings?.enabledAccounts ?? Array(all))
            if checked { selected.insert(id) } else { selected.remove(id) }
            settings?.enabledAccounts = all.isSubset(of: selected) ? nil : selected.sorted()
        })
    }

    private func minute(_ value: Binding<UInt16>) -> Binding<Date> {
        Binding(get: {
            let minutes = Int(value.wrappedValue)
            return Calendar.current.date(bySettingHour: minutes / 60, minute: minutes % 60, second: 0, of: .now) ?? .now
        }, set: { date in
            let time = Calendar.current.dateComponents([.hour, .minute], from: date)
            value.wrappedValue = UInt16((time.hour ?? 0) * 60 + (time.minute ?? 0))
        })
    }

    private func save(test: Bool = false) {
        guard let settings, !busy else { return }
        busy = true
        feedback = nil
        Task {
            defer { busy = false }
            do {
                if !deviceKey.isEmpty {
                    try KeychainStore.set(deviceKey, for: "notification:bark:device_key")
                    deviceKey = ""
                    hasDeviceKey = true
                }
                if settings.barkAlgorithm != "none", !encryptionKey.isEmpty {
                    try KeychainStore.set(encryptionKey, for: "notification:bark:encryption_key")
                    encryptionKey = ""
                    hasEncryptionKey = true
                }
                try engine.saveNotificationSettings(settings: settings)
                if test {
                    try await engine.sendTestBarkPush()
                    feedback = SettingsMessage("测试推送已发送", .success)
                } else if settings.systemEnabled, try await !NotificationBridge.authorize() {
                    feedback = SettingsMessage("设置已保存。请在系统设置中允许 SimpleMail 通知。", .warning)
                } else { feedback = SettingsMessage("已保存", .success) }
            } catch { feedback = SettingsMessage(phoneError(error), .error) }
        }
    }
}
