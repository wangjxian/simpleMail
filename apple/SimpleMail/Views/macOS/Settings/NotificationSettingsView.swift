import SimpleMailCore
import SwiftUI

struct NotificationSettingsView: View {
    @Environment(AppStore.self) private var store
    @State private var settings: FfiNotificationSettings?
    @State private var deviceKey = ""
    @State private var encryptionKey = ""
    @State private var hasDeviceKey = false
    @State private var hasEncryptionKey = false
    @State private var feedback: SettingsMessage?
    @State private var busy = false

    var body: some View {
        Group {
            if let settings = Binding($settings) {
                VStack(spacing: 0) {
                    Form {
                        Section {
                            Toggle("启用 macOS 系统通知", isOn: settings.systemEnabled)
                            if !store.accounts.isEmpty {
                                ForEach(store.accounts, id: \.id) { account in
                                    Toggle(isOn: accountEnabled(account.id)) {
                                        HStack(spacing: 8) {
                                            Circle()
                                                .fill(store.accountColors[account.id] ?? MailTheme.Colors.accent)
                                                .frame(width: 7, height: 7)
                                                .accessibilityHidden(true)
                                            Text(account.displayName.isEmpty ? account.email : "\(account.displayName) (\(account.email))")
                                                .lineLimit(1)
                                        }
                                    }
                                }
                            }
                            Toggle("免打扰时段", isOn: settings.dndEnabled)
                            if settings.wrappedValue.dndEnabled {
                                HStack(spacing: 16) {
                                    DatePicker("开始时间", selection: minute(settings.dndStartMinute), displayedComponents: .hourAndMinute)
                                    DatePicker("结束时间", selection: minute(settings.dndEndMinute), displayedComponents: .hourAndMinute)
                                }
                            }
                        } header: {
                            Text("系统通知")
                        }

                        Section {
                            Toggle("启用 Bark 推送到 iPhone", isOn: settings.barkEnabled)
                            TextField("服务器地址", text: settings.barkServerUrl, prompt: Text("https://bark.example.org"))
                            SecureField("设备密钥（Device Key）", text: $deviceKey, prompt: hasDeviceKey ? Text("留空则保持不变") : nil)
                            Picker("推送模式", selection: settings.barkAlgorithm) {
                                Text("标准推送（HTTPS）").tag("none")
                                Text("AES-256-CBC").tag("aes256_cbc")
                                Text("AES-128-CBC").tag("aes128_cbc")
                                Text("AES-256-GCM").tag("aes256_gcm")
                                Text("AES-128-GCM").tag("aes128_gcm")
                            }
                            if settings.wrappedValue.barkAlgorithm == "none" {
                                Text("HTTPS 保护传输，Bark 服务可读取通知内容。")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            } else {
                                SecureField("加密密钥", text: $encryptionKey, prompt: hasEncryptionKey ? Text("留空则保持不变") : nil)
                            }
                            Toggle("推送中包含正文摘要", isOn: settings.barkIncludeSnippet)
                            ProxyPicker(proxies: store.proxies, selection: settings.barkProxyId)
                        } header: {
                            Text("自建 Bark 推送")
                        }
                    }
                    .formStyle(.grouped)
                    .disabled(busy)

                    Divider()
                        .overlay(MailTheme.Colors.hairline)

                    HStack(spacing: 10) {
                        Button("发送测试推送") { save(test: true) }
                            .buttonStyle(.bordered)
                        SettingsFeedback(feedback: feedback, busy: busy)
                        Spacer()
                        Button("保存设置") { save() }
                            .buttonStyle(.borderedProminent)
                    }
                    .disabled(busy)
                    .padding(.horizontal, 20)
                    .padding(.vertical, 12)
                    .background(MailTheme.Colors.surfaceSubtle)
                }
            } else {
                MailEmptyState(icon: "bell", title: "邮件资料库尚未打开")
            }
        }
        .onChange(of: deviceKey) { if !deviceKey.isEmpty { feedback = nil } }
        .onChange(of: encryptionKey) { if !encryptionKey.isEmpty { feedback = nil } }
        .onChange(of: settings) { feedback = nil }
        .task {
            guard settings == nil else { return }
            settings = try? store.engine?.getNotificationSettings()
            hasDeviceKey = (try? KeychainStore.contains("notification:bark:device_key")) == true
            hasEncryptionKey = (try? KeychainStore.contains("notification:bark:encryption_key")) == true
        }
    }

    private func accountEnabled(_ id: String) -> Binding<Bool> {
        Binding(get: { settings?.enabledAccounts?.contains(id) ?? true }, set: { checked in
            let all = Set(store.accounts.map(\.id))
            var selected = Set(settings?.enabledAccounts ?? Array(all))
            if checked { selected.insert(id) } else { selected.remove(id) }
            settings?.enabledAccounts = selected == all ? nil : Array(selected)
        })
    }

    private func minute(_ minutes: Binding<UInt16>) -> Binding<Date> {
        Binding(get: {
            let value = Int(minutes.wrappedValue)
            return Calendar.current.date(bySettingHour: value / 60, minute: value % 60, second: 0, of: .now) ?? .now
        }, set: { date in
            let components = Calendar.current.dateComponents([.hour, .minute], from: date)
            minutes.wrappedValue = UInt16((components.hour ?? 0) * 60 + (components.minute ?? 0))
        })
    }

    private func save(test: Bool = false) {
        guard !busy, let engine = store.engine, let settings else { return }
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
            } catch { feedback = SettingsMessage(message(for: error), .error) }
        }
    }
}
