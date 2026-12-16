#if os(macOS)
import AppKit
import Intents
import SimpleMailCore
import SwiftUI

@MainActor @Observable
final class NotchNotification: NSObject {
    static let shared = NotchNotification()
    nonisolated static let preference = "mail.notchNotifications"
    private(set) var latest: FfiSystemNotification?
    private(set) var count = 0
    private(set) var expanded = false
    private(set) var hovered = false
    private var panel: NSPanel?
    private var action: (() -> Void)?
    private var timer: Task<Void, Never>?
    private var remaining: Duration = .seconds(5)
    private var deadline = ContinuousClock.now

    override init() {
        super.init()
        let workspace = NSWorkspace.shared.notificationCenter
        for name in [NSWorkspace.screensDidSleepNotification, NSWorkspace.sessionDidResignActiveNotification] {
            workspace.addObserver(self, selector: #selector(reset), name: name, object: nil)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(reset),
            name: NSApplication.didChangeScreenParametersNotification, object: nil)
        DistributedNotificationCenter.default().addObserver(self, selector: #selector(reset),
            name: .init("com.apple.screenIsLocked"), object: nil)
    }

    static var canPresent: Bool {
        guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
              session[kCGSessionOnConsoleKey as String] as? Bool == true,
              session["CGSSessionScreenIsLocked"] as? Bool != true else { return false }
        return INFocusStatusCenter.default.focusStatus.isFocused != true
    }

    static var activeScreen: NSScreen? {
        NSScreen.screens.first { $0.frame.contains(NSEvent.mouseLocation) } ?? NSScreen.main
    }

    static func frame(on screen: NSScreen) -> NSRect {
        let top = screen.safeAreaInsets.top
        let width = min(420, screen.frame.width - 24)
        let height = 68 + top
        let edge = top > 0 ? screen.frame.maxY : screen.visibleFrame.maxY - 6
        return NSRect(x: screen.frame.midX - width / 2, y: edge - height, width: width, height: height)
    }

    func preview() {
        guard latest == nil else { return }
        show(FfiSystemNotification(accountId: "", messageId: 0, isOutboxFailure: false,
                                   title: "SimpleMail", body: "这是一封新邮件通知预览", group: "工作邮箱"), open: nil)
    }

    @discardableResult
    func show(_ mail: FfiSystemNotification, on target: NSScreen? = activeScreen, open: (() -> Void)?) -> Bool {
        guard let screen = panel?.screen ?? target else { return false }
        timer?.cancel()
        count = action == nil ? 1 : count + 1
        latest = mail
        action = open
        if panel == nil {
            let rect = Self.frame(on: screen)
            let window = NSPanel(contentRect: rect, styleMask: [.borderless, .nonactivatingPanel],
                                 backing: .buffered, defer: false, screen: screen)
            window.isFloatingPanel = true
            window.level = .statusBar
            window.collectionBehavior = [.canJoinAllSpaces, .canJoinAllApplications, .ignoresCycle, .transient]
            window.hidesOnDeactivate = false
            window.isReleasedWhenClosed = false
            window.isOpaque = false
            window.backgroundColor = .clear
            window.hasShadow = false
            window.animationBehavior = .none
            window.acceptsMouseMovedEvents = true
            let view = NSHostingView(rootView: NotchCard(model: self, inset: screen.safeAreaInsets.top))
            view.sizingOptions = []
            window.contentView = view
            window.setFrame(rect, display: true)
            panel = window
            window.orderFrontRegardless()
        }
        expanded = true
        remaining = .seconds(5)
        if !hovered { resume() }
        return true
    }

    func hover(_ inside: Bool) {
        guard expanded, inside != hovered else { return }
        hovered = inside
        if inside {
            timer?.cancel()
            remaining = max(.zero, ContinuousClock.now.duration(to: deadline))
        } else { resume() }
    }

    private func resume() {
        deadline = .now + remaining
        timer = Task { [weak self, deadline] in
            try? await Task.sleep(until: deadline, clock: .continuous)
            if !Task.isCancelled { self?.dismiss() }
        }
    }

    func activate() {
        guard expanded else { return }
        let open = action
        reset()
        open?()
    }

    func dismiss() {
        timer?.cancel()
        expanded = false
        hovered = false
        action = nil
        timer = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(200))
            if !Task.isCancelled { self?.reset() }
        }
    }

    @objc func reset() {
        timer?.cancel()
        timer = nil
        panel?.orderOut(nil)
        panel?.contentView = nil
        panel = nil
        action = nil
        latest = nil
        count = 0
        hovered = false
        expanded = false
    }
}

private struct NotchCard: View {
    let model: NotchNotification
    let inset: CGFloat
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    @State private var appeared = false

    var body: some View {
        let visible = appeared && model.expanded
        let radius: CGFloat = inset > 0 ? 0 : 19
        if let mail = model.latest {
            HStack(spacing: 0) {
                Button(action: model.activate) {
                    HStack(spacing: 11) {
                        SenderAvatar(name: mail.title, email: "", size: 38)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(verbatim: mail.title).font(.system(size: 14, weight: .semibold))
                            Text(verbatim: mail.body.isEmpty ? "（无主题）" : mail.body)
                                .font(.system(size: 13)).foregroundStyle(.white.opacity(0.74))
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        Text(verbatim: model.count > 1 ? "\(model.count) 封新邮件" : mail.group)
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(Color.mint)
                            .padding(.horizontal, 9).padding(.vertical, 5)
                            .background(.mint.opacity(0.15), in: Capsule())
                            .frame(maxWidth: 120, alignment: .trailing)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .lineLimit(1)
                    .padding(.leading, 16)
                    .frame(height: 68)
                    .contentShape(Rectangle())
                }
                Button(action: model.dismiss) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 16))
                        .frame(width: 36, height: 44)
                        .contentShape(Rectangle())
                }
                .accessibilityLabel("关闭通知")
                .opacity(model.hovered ? 0.8 : 0)
            }
            .buttonStyle(.plain)
            .foregroundStyle(.white)
            .padding(.top, inset)
            .background(.black, in: UnevenRoundedRectangle(topLeadingRadius: radius, bottomLeadingRadius: 21,
                                                           bottomTrailingRadius: 21, topTrailingRadius: radius))
            .onHover(perform: model.hover)
            .scaleEffect(x: visible || reduceMotion ? 1 : 0.46,
                         y: visible || reduceMotion ? 1 : 0.3, anchor: .top)
            .opacity(visible ? 1 : 0)
            .animation(.easeInOut(duration: 0.19), value: visible)
            .onAppear { appeared = true }
        }
    }
}
#endif
