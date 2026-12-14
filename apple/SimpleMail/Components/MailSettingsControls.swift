import SimpleMailCore
import SwiftUI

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

    private static var feedbackFont: Font {
        #if os(macOS)
        .system(size: 12.5)
        #else
        .footnote
        #endif
    }

    var body: some View {
        if busy || feedback != nil {
            HStack(spacing: 6) {
                if busy {
                    ProgressView()
                        .controlSize(.small)
                } else if let feedback, let icon = feedback.tone.icon {
                    Image(systemName: icon)
                        .font(Self.feedbackFont)
                        .foregroundStyle(feedback.tone.color)
                        .accessibilityHidden(true)
                }
                if let feedback {
                    Text(feedback.text)
                        .font(Self.feedbackFont)
                        .foregroundStyle(feedback.tone.color)
                        .textSelection(.enabled)
                }
            }
        }
    }
}

enum AccountColor {
    static let palette = ["#2563EB", "#DC2626", "#D97706", "#059669", "#7C3AED", "#DB2777", "#0891B2", "#4F46E5"]
    static let names = [
        "#2563EB": "蓝色", "#DC2626": "红色", "#D97706": "琥珀色", "#059669": "绿色",
        "#7C3AED": "紫色", "#DB2777": "粉色", "#0891B2": "青色", "#4F46E5": "靛色",
    ]
}
