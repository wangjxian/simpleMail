import AppKit
import SimpleMailCore
import SwiftUI
import UserNotifications

struct SendComposeKey: FocusedValueKey {
    typealias Value = @MainActor () -> Void
}

extension FocusedValues {
    var sendCompose: SendComposeKey.Value? {
        get { self[SendComposeKey.self] }
        set { self[SendComposeKey.self] = newValue }
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    var closeEngine: (@MainActor () async -> String?)?

    func applicationWillFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = NotificationBridge.shared
        AppearanceMode.stored.apply()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let closeEngine else { return .terminateNow }
        Task {
            let error = await closeEngine()
            sender.reply(toApplicationShouldTerminate: error == nil)
            if let error {
                sender.activate()
                let alert = NSAlert()
                alert.alertStyle = .warning
                alert.messageText = "暂时无法退出 SimpleMail"
                alert.informativeText = error
                alert.runModal()
            }
        }
        return .terminateLater
    }
}

@main
struct SimpleMailApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var store = AppStore()
    @FocusedValue(\.sendCompose) private var sendCompose
    @AppStorage(AppearanceMode.storageKey) private var appearance: AppearanceMode = .system

    var body: some Scene {
        WindowGroup(id: "main") {
            MainWorkspaceView()
                .environment(store)
                .tint(MailTheme.Colors.accent)
                .frame(minWidth: 980, minHeight: 580)
                .background(WindowActions(store: store))
                .onOpenURL { store.incoming.receive($0) }
                .handlesExternalEvents(preferring: ["*"], allowing: ["*"])
                .onAppear {
                    delegate.closeEngine = { await store.shutdown() }
                    store.incoming.refresh()
                }
                .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
                    store.incoming.refresh()
                    store.accountSync.request()
                }
        }
        .handlesExternalEvents(matching: ["*"])
        .defaultSize(width: 1320, height: 840)
        .windowToolbarStyle(.unified(showsTitle: false))
        .commands {
            CommandGroup(replacing: .newItem) {
                Button("新建邮件") { store.openMain?(); store.newMail() }
                    .keyboardShortcut("n", modifiers: .command)
                Button("发送邮件") { sendCompose?() }
                    .keyboardShortcut(.return, modifiers: .command)
                    .disabled(sendCompose == nil)
            }
            CommandGroup(after: .toolbar) {
                Picker("外观", selection: Binding(get: { appearance }, set: { appearance = $0; $0.apply() })) {
                    ForEach(AppearanceMode.allCases) { mode in
                        Text(mode.title).tag(mode)
                    }
                }
            }
            CommandMenu("邮件") {
                Button("搜索邮件") { store.openMain?(); store.focusSearch() }
                    .keyboardShortcut("f", modifiers: .command)
                    .disabled(store.engine == nil)
                Button("立即同步") { store.perform { try await store.engine?.syncAll() } }
                    .keyboardShortcut("r", modifiers: .command)
                    .disabled(store.engine == nil || !store.syncingAccounts.isEmpty)
            }
        }

        WindowGroup("撰写邮件", id: "compose", for: ComposeWindowTarget.self) { $target in
            if let target {
                ComposeWindow(target: target)
                    .environment(store)
                    .tint(MailTheme.Colors.accent)
                    .onAppear { delegate.closeEngine = store.shutdown }
            }
        }
        .defaultSize(width: 780, height: 660)
        .windowToolbarStyle(.unified(showsTitle: false))

        Settings {
            SettingsView()
                .environment(store)
                .tint(MailTheme.Colors.accent)
        }

        MenuBarExtra {
            MailMenu().environment(store)
        } label: {
            Label(store.counts.inbox == 0 ? "SimpleMail" : store.counts.inbox.formatted(), systemImage: "envelope")
        }
    }
}

struct WindowActions: NSViewRepresentable {
    var store: AppStore
    @Environment(\.openWindow) private var openWindow

    func makeNSView(context: Context) -> MainWindowReference {
        let view = MainWindowReference()
        view.store = store
        let open = openWindow
        store.openMain = { [weak store] in
            if let window = store?.mainWindow, window.isVisible || window.isMiniaturized {
                if window.isMiniaturized { window.deminiaturize(nil) }
                window.makeKeyAndOrderFront(nil)
            } else {
                store?.restoreFromTrayBackgroundMode()
                open(id: "main")
            }
            NSApp.activate()
        }
        store.openCompose = { open(id: "compose", value: $0); NSApp.activate() }
        return view
    }

    func updateNSView(_ view: MainWindowReference, context: Context) {}

    final class MainWindowReference: NSView {
        weak var store: AppStore?
        private weak var observedWindow: NSWindow?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard observedWindow !== window else { return }
            let center = NotificationCenter.default
            if let observedWindow {
                center.removeObserver(self, name: NSWindow.willCloseNotification, object: observedWindow)
                store?.detachWorkspaceWindow(observedWindow)
            }
            observedWindow = window
            if let window {
                store?.attachWorkspaceWindow(window)
                center.addObserver(self, selector: #selector(windowWillClose), name: NSWindow.willCloseNotification, object: window)
            }
        }

        @objc private func windowWillClose(_ notification: Notification) {
            guard let window = notification.object as? NSWindow, window === observedWindow else { return }
            NotificationCenter.default.removeObserver(self, name: NSWindow.willCloseNotification, object: window)
            observedWindow = nil
            store?.workspaceWindowClosed(window)
        }

        deinit { NotificationCenter.default.removeObserver(self) }
    }
}

private struct MailMenu: View {
    @Environment(AppStore.self) private var store
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Button("打开 SimpleMail", action: showMain)
        Button("新建邮件") { showMain(); store.newMail() }
        Button("立即同步") { store.perform { try await store.engine?.syncAll() } }.disabled(store.engine == nil || !store.syncingAccounts.isEmpty)
        SettingsLink { Text("设置…") }
        let now = Int64(Date.now.timeIntervalSince1970)
        ForEach(store.allOutbox.filter { $0.state == "waiting" && $0.sendAfter > now }, id: \.id) { item in
            let subject = item.subject.isEmpty ? "无主题" : item.subject
            Button("撤回编辑：\(subject)") { showMain(); store.recall(item) }
        }
        Divider()
        Button("退出 SimpleMail") { NSApp.terminate(nil) }
    }

    private func showMain() {
        if let show = store.openMain { show() }
        else { openWindow(id: "main"); NSApp.activate() }
    }
}

private struct ComposeWindow: View {
    let target: ComposeWindowTarget
    @Environment(AppStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var openError: String?

    var body: some View {
        Group {
            if let draft = store.composeWindows[target.token] {
                ComposeView(draft: draft, finish: { dismiss() })
                    .frame(minWidth: 570, minHeight: 440)
                    .background(ComposeWindowCloseGuard(draft: draft))
                    .onDisappear {
                        if draft.close(), store.composeWindows[target.token] === draft {
                            store.composeWindows[target.token] = nil
                        }
                    }
            } else if let openError {
                MailEmptyState(icon: "exclamationmark.triangle", title: "无法打开草稿", subtitle: openError) {
                    Button("重新打开") { Task { await restore() } }
                }
                .frame(minWidth: 420, minHeight: 240)
            } else {
                ProgressView("正在打开草稿…")
            }
        }
        .task(id: store.engine != nil) { await restore() }
    }

    private func restore() async {
        openError = nil
        await store.start()
        do { try store.restoreComposeWindow(target) }
        catch { openError = message(for: error) }
    }
}

private struct ComposeWindowCloseGuard: NSViewRepresentable {
    let draft: ComposeDraftState

    func makeNSView(context: Context) -> WindowReference {
        WindowReference(draft: draft)
    }

    func updateNSView(_ view: WindowReference, context: Context) {
        view.installDelegate()
    }

    static func dismantleNSView(_ view: WindowReference, coordinator: ()) {
        view.restoreDelegate()
    }

    final class WindowReference: NSView {
        private weak var observedWindow: NSWindow?
        private let closeDelegate: CloseDelegate

        init(draft: ComposeDraftState) {
            closeDelegate = CloseDelegate(draft: draft)
            super.init(frame: .zero)
        }

        required init?(coder: NSCoder) { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            installDelegate()
        }

        func installDelegate() {
            if observedWindow !== window { restoreDelegate() }
            guard let window, window.delegate !== closeDelegate else { return }
            closeDelegate.previousDelegate = window.delegate
            observedWindow = window
            window.delegate = closeDelegate
        }

        func restoreDelegate() {
            if let observedWindow, observedWindow.delegate === closeDelegate {
                observedWindow.delegate = closeDelegate.previousDelegate
            }
            observedWindow = nil
            closeDelegate.previousDelegate = nil
        }
    }

    private final class CloseDelegate: NSObject, NSWindowDelegate {
        // AppKit installs and dispatches window delegates on the main thread.
        nonisolated(unsafe) weak var previousDelegate: (any NSWindowDelegate)?
        private let draft: ComposeDraftState

        init(draft: ComposeDraftState) {
            self.draft = draft
        }

        func windowShouldClose(_ sender: NSWindow) -> Bool {
            if draft.active && (draft.busy || !draft.persistLocally()) {
                NSSound.beep()
                return false
            }
            return previousDelegate?.windowShouldClose?(sender) ?? true
        }

        override func responds(to selector: Selector!) -> Bool {
            super.responds(to: selector) || previousDelegate?.responds(to: selector) == true
        }

        override func forwardingTarget(for selector: Selector!) -> Any? {
            previousDelegate?.responds(to: selector) == true
                ? previousDelegate : super.forwardingTarget(for: selector)
        }
    }
}
