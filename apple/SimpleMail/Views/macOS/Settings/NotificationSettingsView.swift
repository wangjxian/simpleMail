import Intents
import SimpleMailCore
import SwiftUI

struct NotificationSettingsView: View {
    @Environment(AppStore.self) private var store
    @State private var settings: FfiNotificationSettings?
    @State private var pushDraft = PushSettings.Draft()
    @State private var feedback: SettingsMessage?
    @State private var busy = false
    @State private var notch = UserDefaults.standard.bool(forKey: NotchNotification.preference)

    var body: some View {
        Group {
            if let settings = Binding($settings) {
                VStack(spacing: 0) {
                    Form {
                        if let engine = store.engine {
                            PushSettings(engine: engine, accounts: store.accounts, draft: $pushDraft)
                        }
                        Section {
                            Toggle("启用 Mac 通知", isOn: settings.systemEnabled)
                            Picker("新邮件提醒", selection: $notch) {
                                Text("系统通知").tag(false)
                                Text("灵动岛").tag(true)
                            }
                            .pickerStyle(.segmented)
                            if notch {
                                HStack {
                                    Text("顶部显示 5 秒，悬停暂停。通知中心静默保留记录。")
                                        .font(.caption).foregroundStyle(.secondary)
                                    Spacer()
                                    Button("预览") { NotchNotification.shared.preview() }
                                }
                            }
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
                            Text("Mac 通知")
                        }
                    }
                    .formStyle(.grouped)
                    .disabled(busy)

                    Divider()
                        .overlay(MailTheme.Colors.hairline)

                    HStack(spacing: 10) {
                        SettingsFeedback(feedback: feedback, busy: busy)
                        Spacer()
                        Button("保存 Mac 通知设置") { save() }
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
        .onChange(of: pushDraft) { feedback = nil }
        .onChange(of: RemotePush.shared.status) { feedback = nil }
        .onChange(of: notch) { feedback = nil }
        .onChange(of: settings) { feedback = nil }
        .task {
            guard settings == nil else { return }
            settings = try? store.engine?.getNotificationSettings()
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

    private func save() {
        guard !busy, let engine = store.engine, let settings else { return }
        busy = true
        feedback = nil
        Task {
            defer { busy = false }
            do {
                try engine.saveNotificationSettings(settings: settings)
                UserDefaults.standard.set(notch, forKey: NotchNotification.preference)
                if !notch || !settings.systemEnabled { NotchNotification.shared.reset() }
                if settings.systemEnabled, try await !NotificationBridge.authorize() {
                    feedback = SettingsMessage("Mac 通知设置已保存。请在系统设置中允许 SimpleMail 通知。", .warning)
                } else if settings.systemEnabled && notch, await INFocusStatusCenter.default.requestAuthorization() != .authorized {
                    feedback = SettingsMessage("已保存。未获专注状态权限，灵动岛仅遵循应用内免打扰时段。", .warning)
                } else { feedback = SettingsMessage("Mac 通知设置已保存", .success) }
            } catch { feedback = SettingsMessage(message(for: error), .error) }
        }
    }
}
