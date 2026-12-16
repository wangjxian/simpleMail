import AppKit
import SimpleMailCore

// Run in a logged-in Mac session with MailTheme, SenderIcon, NotchNotification and SimpleMailCore.
@main @MainActor
enum NotchNotificationProbe {
    static func main() async throws {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let model = NotchNotification.shared
        let first = FfiSystemNotification(accountId: "fixture", messageId: 1, isOutboxFailure: false,
                                          title: "林知夏", body: "周五的设计评审，下午三点见", group: "工作邮箱")
        var second = first
        second.messageId = 2
        second.title = "Alex Chen"
        second.body = "Design review notes"
        var selected = 0
        precondition(!NSScreen.screens.isEmpty)
        for screen in NSScreen.screens {
            model.show(first, on: screen) { selected = 1 }
            try await Task.sleep(for: .milliseconds(350))
            let panel = app.windows.first { $0 is NSPanel && $0.isVisible }!
            precondition(!panel.isKeyWindow && panel.screen == screen)
            precondition(abs(panel.frame.midX - screen.frame.midX) <= 1)
            if screen.safeAreaInsets.top > 0 {
                precondition(panel.frame.maxY == screen.frame.maxY)
            } else {
                precondition(panel.frame.maxY <= screen.visibleFrame.maxY)
            }
            model.show(second) { selected = 2 }
            precondition(model.count == 2 && model.latest == second)
            for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
                let event = NSEvent.mouseEvent(with: type, location: NSPoint(x: 135, y: 32), modifierFlags: [],
                    timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: panel.windowNumber,
                    context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
                panel.sendEvent(event)
                try await Task.sleep(for: .milliseconds(75))
            }
            precondition(!panel.isVisible && selected == 2)
            selected = 0
        }

        model.preview()
        model.dismiss()
        model.show(first) { selected = 1 }
        try await Task.sleep(for: .milliseconds(350))
        precondition(model.latest == first && model.count == 1)
        model.hover(true)
        try await Task.sleep(for: .seconds(5.1))
        precondition(model.expanded)
        model.hover(false)
        try await Task.sleep(for: .seconds(5.2))
        precondition(model.latest == nil && selected == 0)

        model.preview()
        NotificationCenter.default.post(name: NSApplication.didChangeScreenParametersNotification, object: app)
        precondition(model.latest == nil)
        print("PASS: screen placement, focus, burst, latest click, cancellation, hover, timeout and cleanup")
    }
}
