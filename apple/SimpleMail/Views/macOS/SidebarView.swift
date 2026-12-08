import CoreTransferable
import SimpleMailCore
import SwiftUI
import UniformTypeIdentifiers

struct MessageDrag: Codable, Transferable {
    let account: String
    let ids: [Int64]

    static var transferRepresentation: some TransferRepresentation {
        CodableRepresentation(contentType: UTType(exportedAs: "dev.wangjx.SimpleMail.message-selection"))
    }
}

struct SidebarView: View {
    @Environment(AppStore.self) private var store
    @State private var newFolderAccount: String?
    @State private var folderName = ""
    @State private var folderToEmpty: FfiFolder?

    static let roles: [(key: String, title: String, icon: String)] = [
        ("inbox", "收件箱", "tray"), ("drafts", "草稿", "doc"), ("outbox", "发件箱", "tray.and.arrow.up"),
        ("archive", "存档", "archivebox"), ("sent", "已发送邮件", "paperplane"),
        ("trash", "已删除邮件", "trash"), ("junk", "垃圾邮件", "xmark.bin")
    ]

    var body: some View {
        VStack(spacing: 0) {
            List(selection: Binding(get: { store.mailbox }, set: { if store.closeInline() { store.mailbox = $0 } })) {
                DisclosureGroup(isExpanded: expansion("favorites")) {
                    ForEach(store.favorites, id: \.id) { folder in
                        item(folder)
                            .draggable(FavoriteDrag(id: folder.id))
                            .dropDestination(for: FavoriteDrag.self, action: { drops, _ in reorder(drops, before: folder) }, isTargeted: { _ in })
                    }
                    if store.favorites.isEmpty { Text("尚无收藏文件夹").font(.caption).foregroundStyle(.secondary) }
                } label: { Text("收藏夹").font(.headline) }
                DisclosureGroup(isExpanded: expansion("unified")) {
                    ForEach(Self.roles, id: \.key) { entry in
                        row(entry.title, icon: entry.icon, count: count(entry.key)).tag(Mailbox.unified(entry.key))
                    }
                } label: { Text("所有账户").font(.headline) }

                ForEach(store.accounts, id: \.id) { account in
                    DisclosureGroup(isExpanded: expansion(account.id)) {
                        ForEach(store.folders[account.id] ?? [], id: \.id, content: item)
                    } label: {
                        HStack {
                            Circle().fill(store.accountColors[account.id] ?? .secondary).frame(width: 7, height: 7)
                                .accessibilityHidden(true)
                            Text(account.displayName.isEmpty ? account.email : account.displayName).lineLimit(1)
                            Spacer(minLength: 3)
                            if store.accountErrors[account.id] != nil || store.statuses[account.id] == .backingOff {
                                Button {
                                    store.addAccount(editing: account)
                                } label: { Circle().fill(.orange).frame(width: 7, height: 7) }
                                .buttonStyle(.plain)
                                .help(store.accountErrors[account.id] ?? "连接失败，正在重试")
                                .accessibilityLabel("检查账户连接")
                            } else if account.syncPaused {
                                Image(systemName: "pause.circle").foregroundStyle(.secondary).help("同步已暂停")
                            }
                        }
                        .contextMenu { accountMenu(account) }
                    }
                }
            }
            .listStyle(.sidebar)
            Divider()
            SettingsLink {
                Label("设置", systemImage: "gearshape").frame(maxWidth: .infinity, alignment: .leading)
            }
            .buttonStyle(.plain).padding(12)
        }
        .alert("新建文件夹", isPresented: Binding(get: { newFolderAccount != nil }, set: { if !$0 { newFolderAccount = nil } })) {
            TextField("名称", text: $folderName)
            Button("创建") {
                guard let id = newFolderAccount else { return }
                let name = folderName
                store.perform { _ = try await store.engine?.createFolder(accountId: id, name: name) }
            }
            Button("取消", role: .cancel) {}
        }
        .confirmationDialog("永久清空文件夹？", isPresented: Binding(get: { folderToEmpty != nil }, set: { if !$0 { folderToEmpty = nil } }), titleVisibility: .visible) {
            Button("清空文件夹", role: .destructive) {
                guard let folder = folderToEmpty else { return }
                store.perform { try await store.engine?.emptyFolder(folderId: folder.id) }
            }
        }
    }

    private func expansion(_ key: String) -> Binding<Bool> {
        Binding(get: { store.isExpanded(key) }, set: { store.setExpanded(key, $0) })
    }

    private func count(_ key: String) -> Int64 {
        switch key {
        case "inbox": store.counts.inbox
        case "drafts": store.counts.drafts
        case "outbox": store.counts.outbox
        case "archive": store.counts.archive
        case "sent": store.counts.sent
        case "trash": store.counts.trash
        case "junk": store.counts.junk
        default: 0
        }
    }

    private func row(_ name: String, icon: String, count: Int64) -> some View {
        HStack {
            Label(name, systemImage: icon).lineLimit(1)
            Spacer(minLength: 5)
            if count > 0 { Text(count.formatted()).monospacedDigit().foregroundStyle(.blue).font(.caption) }
        }
    }

    private func item(_ folder: FfiFolder) -> some View {
        row(folder.name, icon: Self.roles.first(where: { $0.key == folder.role })?.icon ?? "folder", count: folder.unread)
            .tag(Mailbox.folder(folder.id, folder.accountId, folder.role))
            .contextMenu {
                Button(folder.favorite ? "从收藏夹移除" : "固定到收藏夹") {
                    store.run { try store.engine?.setFolderFavorite(folderId: folder.id, isFavorite: !folder.favorite, order: nil) }
                }
                Button("全部标为已读") { store.run { try store.engine?.markFolderAllRead(folderId: folder.id) } }
                Button("立即同步") { store.perform { try await store.engine?.syncFolder(accountId: folder.accountId, folderId: folder.id) } }
                if folder.role == "trash" || folder.role == "junk" {
                    Button("清空此文件夹", role: .destructive) { folderToEmpty = folder }
                }
            }
            .dropDestination(for: MessageDrag.self, action: { drops, _ in
                guard !drops.isEmpty, drops.allSatisfy({ $0.account == folder.accountId }) else { return false }
                store.run { try store.engine?.moveMessages(messageIds: drops.flatMap(\.ids), toFolderId: folder.id) }
                return true
            }, isTargeted: { _ in })
    }

    @ViewBuilder
    private func accountMenu(_ account: FfiAccount) -> some View {
        Button("立即同步该账户") { store.perform { try await store.engine?.syncAccount(accountId: account.id) } }
        Button("新建文件夹") { folderName = ""; newFolderAccount = account.id }
        Button("编辑账户") { store.addAccount(editing: account) }
        Button(account.syncPaused ? "恢复同步" : "暂停同步") {
            store.perform {
                try await store.engine?.setAccountSyncPaused(accountId: account.id, paused: !account.syncPaused)
                store.refresh()
            }
        }
    }

    private func reorder(_ drops: [FavoriteDrag], before folder: FfiFolder) -> Bool {
        guard let id = drops.first?.id, id != folder.id, let moving = store.favorites.first(where: { $0.id == id }) else { return false }
        var favorites = store.favorites.filter { $0.id != id }
        guard let target = favorites.firstIndex(where: { $0.id == folder.id }) else { return false }
        favorites.insert(moving, at: target)
        store.run {
            for (index, item) in favorites.enumerated() {
                try store.engine?.setFolderFavorite(folderId: item.id, isFavorite: true, order: Int64(index))
            }
        }
        return true
    }
}

private struct FavoriteDrag: Codable, Transferable {
    let id: Int64
    static var transferRepresentation: some TransferRepresentation {
        CodableRepresentation(contentType: UTType(exportedAs: "dev.wangjx.SimpleMail.favorite-folder"))
    }
}
