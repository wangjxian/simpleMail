import SimpleMailCore
import SwiftUI

struct GeneralProxySettingsView: View {
    @Environment(AppStore.self) private var store
    @AppStorage(AppearanceMode.storageKey) private var appearance: AppearanceMode = .system
    @AppStorage(SenderIconStore.enabledKey) private var brandIcons = true
    @State private var settings: FfiGeneralSettings?
    @State private var contacts: [FfiContact] = []
    @State private var proxy: ProxyInput?
    @State private var proxyPassword = ""
    @State private var proxyHasPassword = false
    @State private var editing = false
    @State private var removing: ProxyInput?
    @State private var feedback: SettingsMessage?
    @State private var savingGeneralSettings = false
    @State private var proxyFeedback: SettingsMessage?
    @State private var busy = false

    var body: some View {
        Group {
            if let settings = Binding($settings) {
                Form {
                    Section {
                        Picker("外观", selection: $appearance) {
                            ForEach(AppearanceMode.allCases) { mode in
                                Text(mode.title).tag(mode)
                            }
                        }
                        .onChange(of: appearance) { _, mode in mode.apply() }
                        Toggle("显示发件人品牌图标", isOn: $brandIcons)
                        Text("开启后会把企业发件人的域名发送到 \(SenderIconStore.serviceHost) 获取图标，并在本机缓存。邮箱地址和个人邮箱域名（如 Gmail、QQ 邮箱）不会发送。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        LabeledContent {
                            HStack(spacing: 10) {
                                Slider(
                                    value: Binding(
                                        get: { Double(settings.wrappedValue.recallDelaySecs) },
                                        set: { settings.wrappedValue.recallDelaySecs = UInt32($0) }
                                    ),
                                    in: 5...30,
                                    step: 1
                                )
                                Text("\(settings.wrappedValue.recallDelaySecs) 秒")
                                    .font(.system(size: 12, weight: .semibold))
                                    .monospacedDigit()
                                    .foregroundStyle(MailTheme.Colors.accent)
                                    .frame(width: 44, alignment: .trailing)
                            }
                        } label: {
                            Text("发送撤回延迟")
                        }
                        TextField("附件缓存上限（MB）", value: settings.cacheLimitMb, format: .number.grouping(.never))
                        Toggle("默认显示远程图片", isOn: Binding(
                            get: { !store.blockRemoteImages },
                            set: saveRemoteImagePreference
                        ))
                        .disabled(savingGeneralSettings)
                        .help("开启后也会加载远程追踪像素。关闭后可在邮件中按需显示图片。")
                        TextField("Google OAuth Client ID", text: settings.googleClientId)
                        Text("用于 Gmail 登录和重新授权。填写 Google Cloud 的 iOS 类型 Client ID。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        HStack {
                            SettingsFeedback(feedback: feedback, busy: savingGeneralSettings)
                            Spacer()
                            Button("保存常规设置") { save() }
                                .buttonStyle(.borderedProminent)
                                .disabled(savingGeneralSettings)
                        }
                    } header: {
                        Text("常规与隐私")
                    }

                    Section {
                        if store.proxies.isEmpty {
                            Text("暂无代理配置，所有账户默认直连")
                                .font(.system(size: 12.5))
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(store.proxies, id: \.id) { item in
                                HStack(spacing: 10) {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(item.name)
                                            .font(.system(size: 13, weight: .semibold))
                                        Text(item.kind == "system" ? "跟随系统代理" : "\(item.kind.uppercased()) · \(item.host):\(item.port)")
                                            .font(.system(size: 11.5, design: .monospaced))
                                            .foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    HoverIconButton(label: "编辑代理", systemImage: "pencil", size: 26, iconSize: 12.5) {
                                        edit(item)
                                    }
                                    HoverIconButton(label: "移除代理", systemImage: "trash", hoverTint: MailTheme.Colors.danger, size: 26, iconSize: 12.5) {
                                        removing = item
                                    }
                                }
                                .padding(.vertical, 2)
                            }
                        }
                        Button {
                            edit(ProxyInput(id: nil, name: "", kind: "http", host: "127.0.0.1", port: 7890, username: ""))
                        } label: {
                            Label("新增代理", systemImage: "plus")
                        }
                        .buttonStyle(.bordered)
                    } header: {
                        Text("网络代理（按账户独立选择）")
                    }

                    Section {
                        if contacts.isEmpty {
                            Text("暂无已信任或已屏蔽的发件人")
                                .font(.system(size: 12.5))
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(contacts, id: \.email) { contact in
                                HStack(spacing: 10) {
                                    Text(contact.email)
                                        .font(.system(size: 12.5, weight: .medium))
                                        .lineLimit(1)
                                    Spacer()
                                    if contact.trustRemoteImages {
                                        Text("已信任图片")
                                            .font(.system(size: 10.5, weight: .medium))
                                            .foregroundStyle(MailTheme.Colors.success)
                                            .padding(.horizontal, 7)
                                            .padding(.vertical, 2)
                                            .background(MailTheme.Colors.successSoft, in: Capsule())
                                        Button("取消信任") {
                                            update { try store.engine?.setSenderTrustRemoteImages(email: contact.email, trusted: false) }
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                    }
                                    if contact.isBlocked {
                                        Text("已屏蔽")
                                            .font(.system(size: 10.5, weight: .medium))
                                            .foregroundStyle(MailTheme.Colors.danger)
                                            .padding(.horizontal, 7)
                                            .padding(.vertical, 2)
                                            .background(MailTheme.Colors.dangerSoft, in: Capsule())
                                        Button("解除屏蔽") {
                                            update { try store.engine?.setSenderBlocked(email: contact.email, blocked: false) }
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                    }
                                }
                            }
                        }
                    } header: {
                        Text("发件人权限")
                    }
                }
                .formStyle(.grouped)
            } else {
                MailEmptyState(icon: "slider.horizontal.3", title: "邮件资料库尚未打开")
            }
        }
        .task { settings = try? store.engine?.getGeneralSettings(); refreshContacts() }
        .sheet(isPresented: $editing) { proxyEditor }
        .confirmationDialog(
            "移除此代理？",
            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
            titleVisibility: .visible
        ) {
            Button("移除代理", role: .destructive) {
                guard let id = removing?.id else { return }
                store.perform { try await store.engine?.deleteProxy(id: id); store.refresh() }
            }
        } message: {
            Text("使用该代理的账户将改为直连。")
        }
    }

    private func refreshContacts() {
        contacts = ((try? store.engine?.listContacts()) ?? []).filter { $0.trustRemoteImages || $0.isBlocked }
    }

    private func update(_ action: () throws -> Void) {
        store.run(action)
        refreshContacts()
    }

    private func save() {
        guard var settings else { return }
        settings.blockRemoteImages = store.blockRemoteImages
        persist(settings, success: "已保存")
    }

    private func saveRemoteImagePreference(_ showImages: Bool) {
        guard let engine = store.engine else { return }
        feedback = nil
        do {
            var saved = try engine.getGeneralSettings()
            saved.blockRemoteImages = !showImages
            persist(saved)
        } catch { feedback = SettingsMessage(message(for: error), .error) }
    }

    private func persist(_ settings: FfiGeneralSettings, success: String? = nil) {
        guard !savingGeneralSettings, let engine = store.engine else { return }
        savingGeneralSettings = true
        feedback = nil
        Task {
            defer {
                store.refreshGeneralSettings()
                savingGeneralSettings = false
            }
            do {
                try await engine.saveGeneralSettings(settings: settings)
                feedback = success.map { SettingsMessage($0, .success) }
            } catch { feedback = SettingsMessage(message(for: error), .error) }
        }
    }

    private func edit(_ item: ProxyInput) {
        proxy = item
        proxyPassword = ""
        proxyHasPassword = item.id.map { (try? KeychainStore.contains("proxy:\($0):password")) == true } ?? false
        proxyFeedback = nil
        editing = true
    }

    private var proxyEditor: some View {
        VStack(spacing: 0) {
            HStack {
                Text(proxy?.id == nil ? "新增代理" : "编辑代理")
                    .font(.system(size: 16, weight: .bold))
                Spacer()
                HoverIconButton(label: "关闭", systemImage: "xmark", size: 26, iconSize: 12.5) {
                    editing = false
                }
            }
            .padding(.horizontal, 20)
            .padding(.top, 16)
            .padding(.bottom, 12)

            Divider()
                .overlay(MailTheme.Colors.hairline)

            Form {
                if let proxy = Binding($proxy) {
                    TextField("代理名称", text: proxy.name, prompt: Text("例如：本地 Clash"))
                    Picker("协议类型", selection: proxy.kind) {
                        Text("HTTP CONNECT").tag("http")
                        Text("SOCKS5").tag("socks5")
                        Text("系统代理").tag("system")
                    }
                    if proxy.wrappedValue.kind != "system" {
                        TextField("主机地址", text: proxy.host)
                        TextField("端口", value: proxy.port, format: .number.grouping(.never))
                        TextField("用户名（可选）", text: proxy.username)
                        SecureField("密码（可选）", text: $proxyPassword, prompt: proxyHasPassword ? Text("留空则保持不变") : nil)
                    }
                }
            }
            .formStyle(.grouped)

            Divider()
                .overlay(MailTheme.Colors.hairline)

            VStack(alignment: .leading, spacing: 8) {
                SettingsFeedback(feedback: proxyFeedback, busy: busy)
                HStack(spacing: 8) {
                    Button("测试连接") { submitProxy(test: true) }
                        .buttonStyle(.bordered)
                    Spacer()
                    Button("取消") { editing = false }
                        .buttonStyle(.bordered)
                    Button("保存") { submitProxy(test: false) }
                        .buttonStyle(.borderedProminent)
                        .disabled(proxy?.name.trimmingCharacters(in: .whitespaces).isEmpty != false)
                }
                .disabled(busy)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
            .background(MailTheme.Colors.surfaceSubtle)
        }
        .background(MailTheme.Colors.surfaceCanvas)
        .frame(width: 450, height: 420)
    }

    private func submitProxy(test: Bool) {
        guard !busy, let engine = store.engine, let proxy else { return }
        busy = true
        proxyFeedback = nil
        let password = proxyPassword.isEmpty ? nil : proxyPassword
        Task {
            defer { busy = false }
            do {
                if test {
                    let time = try await engine.testProxy(input: proxy, password: password)
                    proxyFeedback = SettingsMessage("代理连接成功 · \(time) ms", .success)
                } else {
                    _ = try await engine.upsertProxy(input: proxy, password: password)
                    store.refresh()
                    editing = false
                }
            } catch { proxyFeedback = SettingsMessage(message(for: error), .error) }
        }
    }
}
