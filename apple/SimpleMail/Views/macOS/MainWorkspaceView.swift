import SimpleMailCore
import SwiftUI

struct MainWorkspaceView: View {
    @Environment(AppStore.self) private var store
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        @Bindable var store = store
        NavigationSplitView {
            SidebarView()
                .navigationSplitViewColumnWidth(min: 190, ideal: 215, max: 240)
        } content: {
            MessageListView()
                .navigationSplitViewColumnWidth(min: 260, ideal: 310, max: 340)
        } detail: {
            Group {
                if let draft = store.inlineCompose {
                    ComposeView(draft: draft, popOut: { popOut(draft) }, finish: { store.inlineCompose = nil })
                        .id(draft.token)
                } else {
                    MessageDetailView()
                }
            }
            .frame(minWidth: 460)
        }
        .overlay {
            if store.needsOnboarding {
                ContentUnavailableView {
                    Label("欢迎使用 SimpleMail", systemImage: "envelope")
                } actions: {
                    Button("添加第一个邮箱") { store.addAccount() }.buttonStyle(.borderedProminent)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(.regularMaterial)
            } else if let error = store.startupError {
                ContentUnavailableView {
                    Label("无法打开邮件资料库", systemImage: "exclamationmark.triangle")
                } description: { Text(error) } actions: {
                    Button("重试") { Task { await store.start() } }
                }
                .background(.regularMaterial)
            } else if store.engine == nil {
                ProgressView("正在打开邮件资料库…")
            }
        }
        .overlay(alignment: .top) {
            if let toast = store.toast {
                Label(toast.text, systemImage: "info.circle").padding(10)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
                    .shadow(radius: 5, y: 2).padding()
                    .accessibilityAddTraits(.updatesFrequently)
            }
        }
        .overlay(alignment: .bottom) {
            RecallBanner().padding(.bottom, 14)
        }
        .sheet(isPresented: $store.accountSheet) { AddAccountSheet(account: store.editingAccount) }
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

private struct RecallBanner: View {
    @Environment(AppStore.self) private var store

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            let items = store.allOutbox.filter { $0.state == "waiting" && $0.sendAfter > Int64(context.date.timeIntervalSince1970) }
            if !items.isEmpty {
                VStack(spacing: 6) {
                    ForEach(items, id: \.id) { item in
                        HStack(spacing: 12) {
                            Label("正在发送邮件 · \(item.sendAfter - Int64(context.date.timeIntervalSince1970))s", systemImage: "paperplane")
                                .monospacedDigit()
                            Button("撤回编辑") { store.recall(item) }
                            Button("立即发出") { store.run { try store.engine?.sendOutboxNow(outboxId: item.id) } }
                        }
                        .padding(.horizontal, 13).padding(.vertical, 7)
                        .background(.regularMaterial, in: Capsule())
                        .shadow(radius: 5, y: 2)
                    }
                }
            }
        }
    }
}
