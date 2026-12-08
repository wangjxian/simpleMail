import SimpleMailCore
import SwiftUI

struct GeneralProxySettingsView: View {
    @Environment(AppStore.self) private var store
    @State private var settings: FfiGeneralSettings?
    @State private var contacts: [FfiContact] = []
    @State private var proxy: ProxyInput?
    @State private var proxyPassword = ""
    @State private var editing = false
    @State private var removing: ProxyInput?
    @State private var feedback = ""
    @State private var proxyFeedback = ""
    @State private var busy = false

    var body: some View {
        Group {
            if settings != nil {
                Form {
                    Section("常规") {
                        Slider(value: Binding(get: { Double(settings?.recallDelaySecs ?? 10) }, set: { settings?.recallDelaySecs = UInt32($0) }), in: 5...30, step: 1) {
                            Text("撤回延迟 · \(settings?.recallDelaySecs ?? 10) 秒")
                        }
                        TextField("附件缓存上限（MB）", value: binding(\.cacheLimitMb), format: .number.grouping(.never))
                        Toggle("拦截远程图片与追踪", isOn: binding(\.blockRemoteImages))
                        TextField("Google OAuth Client ID", text: binding(\.googleClientId))
                        Button("保存设置") { save() }.buttonStyle(.borderedProminent)
                        SettingsFeedback(text: feedback)
                    }
                    Section("网络代理") {
                        ForEach(store.proxies, id: \.id) { item in
                            HStack {
                                Text(item.name)
                                Spacer()
                                Text(item.kind == "system" ? "系统代理" : "\(item.kind) · \(item.host):\(item.port)").foregroundStyle(.secondary)
                                Button("编辑") { edit(item) }
                                Button("移除", role: .destructive) { removing = item }
                            }
                        }
                        Button("新增代理", systemImage: "plus") {
                            edit(ProxyInput(id: nil, name: "", kind: "http", host: "127.0.0.1", port: 7890, username: ""))
                        }
                    }
                    Section("发件人权限") {
                        if contacts.isEmpty { Text("暂无信任或屏蔽的发件人").foregroundStyle(.secondary) }
                        ForEach(contacts, id: \.email) { contact in
                            HStack {
                                Text(contact.email)
                                Spacer()
                                if contact.trustRemoteImages {
                                    Button("取消信任") { update { try store.engine?.setSenderTrustRemoteImages(email: contact.email, trusted: false) } }
                                }
                                if contact.isBlocked {
                                    Button("解除屏蔽") { update { try store.engine?.setSenderBlocked(email: contact.email, blocked: false) } }
                                }
                            }
                        }
                    }
                }
                .formStyle(.grouped)
            } else {
                ContentUnavailableView("邮件资料库尚未打开", systemImage: "tray")
            }
        }
        .task { settings = try? store.engine?.getGeneralSettings(); refreshContacts() }
        .sheet(isPresented: $editing) { proxyEditor }
        .confirmationDialog("移除此代理？", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } })) {
            Button("移除代理", role: .destructive) {
                guard let id = removing?.id else { return }
                store.perform { try await store.engine?.deleteProxy(id: id); store.refresh() }
            }
        } message: { Text("使用该代理的账户将改为直连。") }
    }

    private func binding<Value>(_ key: WritableKeyPath<FfiGeneralSettings, Value>) -> Binding<Value> {
        Binding(get: { settings![keyPath: key] }, set: { settings?[keyPath: key] = $0 })
    }

    private func proxyBinding<Value>(_ key: WritableKeyPath<ProxyInput, Value>) -> Binding<Value> {
        Binding(get: { proxy![keyPath: key] }, set: { proxy?[keyPath: key] = $0 })
    }

    private func refreshContacts() {
        contacts = ((try? store.engine?.listContacts()) ?? []).filter { $0.trustRemoteImages || $0.isBlocked }
    }

    private func update(_ action: () throws -> Void) {
        store.run(action)
        refreshContacts()
    }

    private func save() {
        guard let settings else { return }
        Task {
            do {
                try await store.engine?.saveGeneralSettings(settings: settings)
                store.refreshGeneralSettings()
                feedback = "已保存"
            } catch { feedback = message(for: error) }
        }
    }

    private func edit(_ item: ProxyInput) {
        proxy = item
        proxyPassword = ""
        proxyFeedback = ""
        editing = true
    }

    private var proxyEditor: some View {
        Form {
            if proxy != nil {
                TextField("名称", text: proxyBinding(\.name))
                Picker("类型", selection: proxyBinding(\.kind)) {
                    Text("HTTP CONNECT").tag("http")
                    Text("SOCKS5").tag("socks5")
                    Text("系统代理").tag("system")
                }
                if proxy?.kind != "system" {
                    TextField("主机", text: proxyBinding(\.host))
                    TextField("端口", value: proxyBinding(\.port), format: .number.grouping(.never))
                    TextField("用户名", text: proxyBinding(\.username))
                    SecureField("密码", text: $proxyPassword)
                }
                SettingsFeedback(text: proxyFeedback, busy: busy)
                HStack {
                    Button("取消") { editing = false }
                    Button("测试") { submitProxy(test: true) }
                    Spacer()
                    Button("保存") { submitProxy(test: false) }.buttonStyle(.borderedProminent)
                        .disabled(proxy?.name.trimmingCharacters(in: .whitespaces).isEmpty != false)
                }
                .disabled(busy)
            }
        }
        .formStyle(.grouped).frame(width: 430, height: 390)
    }

    private func submitProxy(test: Bool) {
        guard let engine = store.engine, let proxy else { return }
        busy = true
        let password = proxyPassword.isEmpty ? nil : proxyPassword
        Task {
            defer { busy = false }
            do {
                if test {
                    let time = try await engine.testProxy(input: proxy, password: password)
                    proxyFeedback = "代理连接成功 · \(time) ms"
                } else {
                    _ = try await engine.upsertProxy(input: proxy, password: password)
                    store.refresh()
                    editing = false
                }
            } catch { proxyFeedback = message(for: error) }
        }
    }
}
