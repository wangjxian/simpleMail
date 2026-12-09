import SimpleMailCore
import SwiftUI

enum SettingsTab { case accounts, translation, notifications, general }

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
        }
        .frame(width: 740, height: 580)
    }
}

struct ProxyPicker: View {
    let proxies: [ProxyInput]
    @Binding var selection: String?

    var body: some View {
        Picker("网络代理", selection: $selection) {
            Text("直连（不使用代理）").tag(nil as String?)
            ForEach(proxies, id: \.id) { proxy in
                Text(proxy.name).tag(proxy.id)
            }
        }
    }
}

enum FeedbackTone {
    case neutral, success, warning, error

    var color: Color {
        switch self {
        case .neutral: .secondary
        case .success: MailTheme.Colors.success
        case .warning: MailTheme.Colors.warning
        case .error: MailTheme.Colors.danger
        }
    }

    var icon: String? {
        switch self {
        case .neutral: nil
        case .success: "checkmark.circle.fill"
        case .warning: "exclamationmark.triangle.fill"
        case .error: "exclamationmark.circle.fill"
        }
    }
}

struct SettingsMessage {
    let text: String
    let tone: FeedbackTone

    init(_ text: String, _ tone: FeedbackTone) {
        self.text = text
        self.tone = tone
    }
}

struct SettingsFeedback: View {
    let feedback: SettingsMessage?
    var busy = false

    var body: some View {
        if busy || feedback != nil {
            HStack(spacing: 6) {
                if busy {
                    ProgressView()
                        .controlSize(.small)
                } else if let feedback, let icon = feedback.tone.icon {
                    Image(systemName: icon)
                        .font(.system(size: 12.5))
                        .foregroundStyle(feedback.tone.color)
                        .accessibilityHidden(true)
                }
                if let feedback {
                    Text(feedback.text)
                        .font(.system(size: 12.5))
                        .foregroundStyle(feedback.tone.color)
                        .textSelection(.enabled)
                }
            }
        }
    }
}
