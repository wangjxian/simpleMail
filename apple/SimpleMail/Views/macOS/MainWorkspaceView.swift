import SimpleMailCore
import SwiftUI

struct MainWorkspaceView: View {
    @Environment(AppStore.self) private var store
    @Environment(\.openWindow) private var openWindow
    @State private var restoringAccounts = false

    var body: some View {
        @Bindable var store = store
        NavigationSplitView {
            SidebarView()
                .navigationSplitViewColumnWidth(min: 200, ideal: 226, max: 264)
        } content: {
            MessageListView()
                .navigationSplitViewColumnWidth(min: 280, ideal: 334, max: 400)
        } detail: {
            Group {
                if let draft = store.inlineCompose {
                    ComposeView(draft: draft, popOut: { popOut(draft) }, finish: { store.inlineCompose = nil })
                        .id(draft.token)
                } else {
                    MessageDetailView()
                }
            }
            .frame(minWidth: 480)
            .background(MailTheme.Colors.surfaceCanvas)
        }
        .toolbar {
            ToolbarItemGroup(placement: .navigation) {
                Button {
                    store.newMail()
                } label: {
                    Label("新邮件", systemImage: "square.and.pencil")
                }
                .help("新建邮件 (⌘N)")
                .disabled(store.engine == nil)

                SyncToolbarButton()
            }
        }
        .overlay {
            if store.needsOnboarding {
                OnboardingOverlay(onAddAccount: { store.addAccount() }, onRestore: { restoringAccounts = true })
            } else if let error = store.startupError {
                MailEmptyState(
                    icon: "exclamationmark.triangle",
                    title: "无法打开邮件资料库",
                    subtitle: error
                ) {
                    Button("重新尝试") { Task { await store.start() } }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.large)
                }
                .background(.regularMaterial)
            } else if store.engine == nil {
                VStack(spacing: 12) {
                    ProgressView()
                        .controlSize(.regular)
                    Text("正在打开邮件资料库…")
                        .font(.system(size: 13))
                        .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(MailTheme.Colors.surfaceCanvas)
            }
        }
        .safeAreaInset(edge: .top) {
            IncomingBar(incoming: store.incoming, accounts: store.accounts, engine: store.engine,
                        canCompose: store.inlineCompose == nil,
                        openDraft: { store.openDraft($0, preservingInline: true) }, compose: { ticket in
                            guard store.inlineCompose == nil else { return }
                            store.newMail()
                            if store.inlineCompose != nil { store.incoming.composePresented(ticket) }
                        })
        }
        .overlay(alignment: .top) {
            ToastOverlay()
        }
        .overlay(alignment: .bottom) {
            RecallBanner()
                .padding(.bottom, 16)
        }
        .sheet(isPresented: $store.accountSheet) { AddAccountSheet(account: store.editingAccount) }
        .sheet(isPresented: $restoringAccounts) {
            if let engine = store.engine {
                AccountBackupView(engine: engine, canExport: false) { store.refresh() }
            }
        }
        .sheet(isPresented: Binding(get: { !store.snoozePickerMessageIDs.isEmpty },
                                    set: { if !$0 { store.snoozePickerMessageIDs = [] } })) {
            SnoozePickerView(messageIDs: store.snoozePickerMessageIDs)
        }
        .alert("为此账户设置存档", isPresented: Binding(get: { store.pendingArchivePrompt != nil }, set: {
            if !$0 { store.pendingArchivePrompt = nil }
        }), presenting: store.pendingArchivePrompt) { prompt in
            Button("为该账户创建 Archive 文件夹") { store.confirmCreateArchiveFolder(prompt) }
            Button("此账户禁用存档", role: .destructive) { store.confirmDisableArchive(prompt) }
            Button("取消", role: .cancel) {}
        } message: { prompt in
            Text("「\(prompt.accountLabel)」没有存档文件夹。请选择如何处理此账户的存档操作。")
        }
        .alert(store.pendingEmptyFolderPrompt?.count == 0 ? "更新本地文件夹？" : "永久清空文件夹？", isPresented: Binding(get: { store.pendingEmptyFolderPrompt != nil }, set: {
            if !$0 { store.pendingEmptyFolderPrompt = nil }
        }), presenting: store.pendingEmptyFolderPrompt) { prompt in
            Button(prompt.action, role: .destructive) { store.emptyFolders(prompt) }
            Button("取消", role: .cancel) {}
        } message: { prompt in
            Text(prompt.confirmation)
        }
        .onAppear { Task { @MainActor in store.restoreFromTrayBackgroundMode() } }
        .onReceive(NotificationCenter.default.publisher(for: .NSCalendarDayChanged).receive(on: DispatchQueue.main)) { _ in
            store.rebuildDateSections()
        }
        .task { await store.start() }
    }

    private func popOut(_ draft: ComposeDraftState) {
        guard draft.persistLocally(force: true), let id = draft.draftID else { return }
        store.composeWindows[draft.token] = draft
        openWindow(id: "compose", value: ComposeWindowTarget(token: draft.token, draftID: id))
        store.inlineCompose = nil
    }
}

private struct SyncToolbarButton: View {
    @Environment(AppStore.self) private var store

    var body: some View {
        let isSyncing = !store.syncingAccounts.isEmpty
        Button {
            store.perform { try await store.engine?.syncAll() }
        } label: {
            if isSyncing {
                ProgressView()
                    .controlSize(.small)
                    .frame(width: 16, height: 16)
            } else {
                Label("立即同步", systemImage: "arrow.clockwise")
            }
        }
        .help(store.syncHelp)
        .accessibilityLabel(store.syncHelp)
        .disabled(store.engine == nil || isSyncing)
    }
}

private struct ToastOverlay: View {
    @Environment(AppStore.self) private var store
    @Environment(\.accessibilityReduceMotion) private var reducedMotion

    var body: some View {
        ZStack {
            if let toast = store.toast {
                ToastPill(text: toast.text)
                    .padding(.top, 14)
                    .transition(reducedMotion ? .opacity : .move(edge: .top).combined(with: .opacity))
            }
        }
        .animation(MailTheme.animation(reducedMotion, duration: 0.2), value: store.toast?.id)
    }
}

// MARK: - Onboarding Overlay

private struct OnboardingOverlay: View {
    let onAddAccount: () -> Void
    let onRestore: () -> Void

    var body: some View {
        ZStack {
            Rectangle()
                .fill(.regularMaterial)
                .ignoresSafeArea()

            VStack(spacing: 24) {
                VStack(spacing: 14) {
                    ZStack {
                        RoundedRectangle(cornerRadius: 16, style: .continuous)
                            .fill(
                                LinearGradient(
                                    colors: [
                                        Color(red: 0.24, green: 0.52, blue: 0.98),
                                        Color(red: 0.14, green: 0.36, blue: 0.90),
                                    ],
                                    startPoint: .topLeading,
                                    endPoint: .bottomTrailing
                                )
                            )
                            .frame(width: 60, height: 60)
                            .shadow(color: MailTheme.Colors.accent.opacity(0.28), radius: 14, y: 6)
                        Image(systemName: "envelope.open.fill")
                            .font(.system(size: 26, weight: .medium))
                            .foregroundStyle(.white)
                            .accessibilityHidden(true)
                    }

                    VStack(spacing: 6) {
                        Text("欢迎使用 SimpleMail")
                            .font(.system(size: 23, weight: .bold))
                        Text("轻量、安静、隐私优先的原生 macOS 邮件客户端")
                            .font(.system(size: 13.5))
                            .foregroundStyle(.secondary)
                    }
                }

                VStack(alignment: .leading, spacing: 10) {
                    featureRow(
                        icon: "globe",
                        color: MailTheme.Colors.accent,
                        title: "按需端侧翻译",
                        detail: "阅读外语邮件时一键原地切换译文与原文，支持 Apple 离线引擎与 BYOK"
                    )
                    Divider().overlay(MailTheme.Colors.hairline)
                    featureRow(
                        icon: "shield.lefthalf.filled",
                        color: MailTheme.Colors.success,
                        title: "默认拦截追踪像素",
                        detail: "在 WebKit 沙箱层阻断远程追踪图片，按发件人独立信任"
                    )
                    Divider().overlay(MailTheme.Colors.hairline)
                    featureRow(
                        icon: "arrow.triangle.branch",
                        color: Color(red: 0.49, green: 0.23, blue: 0.90),
                        title: "多账户与独立代理分流",
                        detail: "支持 Gmail OAuth2 与主流 IMAP/SMTP 直连，各账户独立配置网络代理"
                    )
                }
                .padding(16)
                .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: MailTheme.Radius.lg, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: MailTheme.Radius.lg, style: .continuous)
                        .strokeBorder(MailTheme.Colors.hairline, lineWidth: 1)
                )

                Button(action: onAddAccount) {
                    Label("添加第一个邮箱", systemImage: "plus.circle.fill")
                        .font(.system(size: 14, weight: .semibold))
                        .padding(.horizontal, 18)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                Button("从 iCloud Drive 或文件恢复账号", action: onRestore)
            }
            .frame(maxWidth: 480)
            .padding(32)
            .background(MailTheme.Colors.surfaceCanvas, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 20, style: .continuous)
                    .strokeBorder(MailTheme.Colors.border, lineWidth: 0.75)
            )
            .shadow(color: .black.opacity(0.10), radius: 28, y: 12)
        }
    }

    private func featureRow(icon: String, color: Color, title: String, detail: String) -> some View {
        HStack(alignment: .top, spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(color.opacity(0.12))
                    .frame(width: 32, height: 32)
                Image(systemName: icon)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(color)
                    .accessibilityHidden(true)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.system(size: 13, weight: .semibold))
                Text(detail)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

// MARK: - Floating Toast Pill

private struct ToastPill: View {
    let text: String

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "info.circle.fill")
                .font(.system(size: 13.5))
                .foregroundStyle(MailTheme.Colors.accent)
                .accessibilityHidden(true)
            Text(text)
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(.primary)
                .lineLimit(2)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 9)
        .background(.regularMaterial, in: Capsule())
        .overlay(
            Capsule()
                .strokeBorder(MailTheme.Colors.border, lineWidth: 0.75)
        )
        .shadow(color: .black.opacity(0.12), radius: 14, y: 6)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.updatesFrequently)
    }
}

// MARK: - Recall Countdown HUD

private struct RecallBanner: View {
    @Environment(AppStore.self) private var store

    var body: some View {
        if store.allOutbox.contains(where: { $0.state == "waiting" }) {
            TimelineView(.periodic(from: .now, by: 1)) { context in
                let now = Int64(context.date.timeIntervalSince1970)
                let items = store.allOutbox.filter { $0.state == "waiting" && $0.sendAfter > now }
                if !items.isEmpty {
                    VStack(spacing: 8) {
                        ForEach(items, id: \.id) { item in
                            let remaining = max(1, item.sendAfter - now)
                            HStack(spacing: 12) {
                                HStack(spacing: 8) {
                                    Image(systemName: "paperplane.fill")
                                        .font(.system(size: 12, weight: .semibold))
                                        .foregroundStyle(MailTheme.Colors.accent)
                                        .accessibilityHidden(true)
                                    Text("正在发送邮件")
                                        .font(.system(size: 12.5, weight: .medium))
                                    Text("\(remaining)s")
                                        .font(.system(size: 12, weight: .semibold))
                                        .monospacedDigit()
                                        .foregroundStyle(MailTheme.Colors.accent)
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(MailTheme.Colors.accentSoft, in: Capsule())
                                }
                                Divider().frame(height: 16)
                                Button("撤回编辑") { store.recall(item) }
                                    .buttonStyle(.plain)
                                    .font(.system(size: 12.5, weight: .medium))
                                    .foregroundStyle(.primary)
                                Button("立即发出") { store.run { try store.engine?.sendOutboxNow(outboxId: item.id) } }
                                    .buttonStyle(.borderedProminent)
                                    .controlSize(.small)
                            }
                            .padding(.leading, 14)
                            .padding(.trailing, 10)
                            .padding(.vertical, 8)
                            .background(.regularMaterial, in: Capsule())
                            .overlay(
                                Capsule()
                                    .strokeBorder(MailTheme.Colors.border, lineWidth: 0.75)
                            )
                            .shadow(color: .black.opacity(0.14), radius: 16, y: 6)
                        }
                    }
                }
            }
        }
    }
}
