import SimpleMailCore
import SwiftUI

struct NotificationSettingsView: View {
    @Environment(AppStore.self) private var store
    @State private var settings: FfiNotificationSettings?
    @State private var deviceKey = ""
    @State private var encryptionKey = ""
    @State private var feedback = ""
    @State private var busy = false

    var body: some View {
        Group {
            if settings != nil {
                Form {
                    Section("系统通知") {
                        Toggle("启用系统通知", isOn: binding(\.systemEnabled))
                        ForEach(store.accounts, id: \.id) { account in
                            Toggle(account.email, isOn: accountEnabled(account.id))
                        }
                        Toggle("免打扰", isOn: binding(\.dndEnabled))
                        if settings?.dndEnabled == true {
                            DatePicker("开始", selection: minute(\.dndStartMinute), displayedComponents: .hourAndMinute)
                            DatePicker("结束", selection: minute(\.dndEndMinute), displayedComponents: .hourAndMinute)
                        }
                    }
                    Section("自建 Bark") {
                        Toggle("启用 Bark", isOn: binding(\.barkEnabled))
                        TextField("服务器地址", text: binding(\.barkServerUrl), prompt: Text("https://bark.example.org"))
                        SecureField("设备密钥", text: $deviceKey)
                        SecureField("加密密钥", text: $encryptionKey)
                        Picker("加密算法", selection: binding(\.barkAlgorithm)) {
                            Text("AES-256-CBC").tag("aes256_cbc")
                            Text("AES-128-CBC").tag("aes128_cbc")
                            Text("AES-256-GCM").tag("aes256_gcm")
                            Text("AES-128-GCM").tag("aes128_gcm")
                        }
                        Toggle("包含正文摘要", isOn: binding(\.barkIncludeSnippet))
                        ProxyPicker(proxies: store.proxies, selection: binding(\.barkProxyId))
                    }
                    HStack {
                        Button("发送测试推送") { save(test: true) }
                        Spacer()
                        Button("保存设置") { save() }.buttonStyle(.borderedProminent)
                    }
                    .disabled(busy)
                    SettingsFeedback(text: feedback, busy: busy)
                }
                .formStyle(.grouped)
            } else {
                ContentUnavailableView("邮件资料库尚未打开", systemImage: "tray")
            }
        }
        .task { settings = try? store.engine?.getNotificationSettings() }
    }

    private func binding<Value>(_ key: WritableKeyPath<FfiNotificationSettings, Value>) -> Binding<Value> {
        Binding(get: { settings![keyPath: key] }, set: { settings?[keyPath: key] = $0 })
    }

    private func accountEnabled(_ id: String) -> Binding<Bool> {
        Binding(get: { settings?.enabledAccounts?.contains(id) ?? true }, set: { checked in
            let all = Set(store.accounts.map(\.id))
            var selected = Set(settings?.enabledAccounts ?? Array(all))
            if checked { selected.insert(id) } else { selected.remove(id) }
            settings?.enabledAccounts = selected == all ? nil : Array(selected)
        })
    }

    private func minute(_ key: WritableKeyPath<FfiNotificationSettings, UInt16>) -> Binding<Date> {
        Binding(get: {
            let value = Int(settings![keyPath: key])
            return Calendar.current.date(bySettingHour: value / 60, minute: value % 60, second: 0, of: .now) ?? .now
        }, set: { date in
            let components = Calendar.current.dateComponents([.hour, .minute], from: date)
            settings?[keyPath: key] = UInt16((components.hour ?? 0) * 60 + (components.minute ?? 0))
        })
    }

    private func save(test: Bool = false) {
        guard let engine = store.engine, let settings else { return }
        busy = true
        Task {
            defer { busy = false }
            do {
                if !deviceKey.isEmpty { try KeychainStore.set(deviceKey, for: "notification:bark:device_key"); deviceKey = "" }
                if !encryptionKey.isEmpty { try KeychainStore.set(encryptionKey, for: "notification:bark:encryption_key"); encryptionKey = "" }
                try engine.saveNotificationSettings(settings: settings)
                if test {
                    try await engine.sendTestBarkPush()
                    feedback = "测试推送已发送"
                } else if settings.systemEnabled, try await !NotificationBridge.authorize() {
                    feedback = "设置已保存。请在系统设置中允许 SimpleMail 通知。"
                } else { feedback = "已保存" }
            } catch { feedback = message(for: error) }
        }
    }
}
