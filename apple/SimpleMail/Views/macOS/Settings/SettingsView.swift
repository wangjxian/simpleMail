import SimpleMailCore
import SwiftUI

enum SettingsTab { case accounts, translation, notifications, general }

struct SettingsView: View {
    @Environment(AppStore.self) private var store

    var body: some View {
        @Bindable var store = store
        TabView(selection: $store.settingsTab) {
            AccountsSettingsView().tabItem { Label("邮箱管理", systemImage: "tray.full") }.tag(SettingsTab.accounts)
            TranslationSettingsView().tabItem { Label("翻译设置", systemImage: "globe") }.tag(SettingsTab.translation)
            NotificationSettingsView().tabItem { Label("通知", systemImage: "bell") }.tag(SettingsTab.notifications)
            GeneralProxySettingsView().tabItem { Label("常规与代理", systemImage: "slider.horizontal.3") }.tag(SettingsTab.general)
        }
        .frame(width: 700, height: 540)
    }
}

struct ProxyPicker: View {
    let proxies: [ProxyInput]
    @Binding var selection: String?

    var body: some View {
        Picker("代理", selection: $selection) {
            Text("直连").tag(nil as String?)
            ForEach(proxies, id: \.id) { proxy in Text(proxy.name).tag(proxy.id) }
        }
    }
}

struct SettingsFeedback: View {
    var text: String
    var busy: Bool = false

    var body: some View {
        HStack {
            if busy { ProgressView().controlSize(.small) }
            if !text.isEmpty { Text(text).font(.callout).foregroundStyle(.secondary).textSelection(.enabled) }
        }
    }
}
