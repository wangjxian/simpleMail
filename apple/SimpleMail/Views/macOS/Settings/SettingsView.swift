import SimpleMailCore
import SwiftUI

enum SettingsTab { case accounts, translation, notifications, general, agent }

struct SettingsView: View {
    @Environment(AppStore.self) private var store

    var body: some View {
        @Bindable var store = store
        TabView(selection: $store.settingsTab) {
            AccountsSettingsView()
                .tabItem { Label("邮箱管理", systemImage: "tray.full") }
                .tag(SettingsTab.accounts)
            TranslationSettingsView()
                .tabItem { Label("翻译设置", systemImage: "globe") }
                .tag(SettingsTab.translation)
            NotificationSettingsView()
                .tabItem { Label("通知", systemImage: "bell") }
                .tag(SettingsTab.notifications)
            GeneralProxySettingsView()
                .tabItem { Label("常规与代理", systemImage: "slider.horizontal.3") }
                .tag(SettingsTab.general)
            AgentSettingsView()
                .tabItem { Label("Agent 接入", systemImage: "terminal") }
                .tag(SettingsTab.agent)
        }
        .frame(width: 740, height: 580)
    }
}
