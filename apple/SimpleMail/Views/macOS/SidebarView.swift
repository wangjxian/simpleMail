import AppKit
import CoreTransferable
import SimpleMailCore
import SwiftUI
import UniformTypeIdentifiers

extension Mailbox {
    static let unifiedFolders: [(key: String, title: String, icon: String)] = [
        ("inbox", "收件箱", "tray"),
        ("drafts", "草稿", "doc.text"),
        ("outbox", "发件箱", "tray.and.arrow.up"),
        ("archive", "存档", "archivebox"),
        ("sent", "已发送邮件", "paperplane"),
        ("snoozed", "已推迟", "clock"),
        ("trash", "已删除邮件", "trash"),
        ("junk", "垃圾邮件", "xmark.bin"),
    ]

    static func iconName(forRole role: String?, selected: Bool = false) -> String {
        switch role {
        case "inbox": selected ? "tray.fill" : "tray"
        case "drafts": selected ? "doc.text.fill" : "doc.text"
        case "outbox": selected ? "tray.and.arrow.up.fill" : "tray.and.arrow.up"
        case "archive": selected ? "archivebox.fill" : "archivebox"
        case "sent": selected ? "paperplane.fill" : "paperplane"
        case "trash": selected ? "trash.fill" : "trash"
        case "junk": selected ? "xmark.bin.fill" : "xmark.bin"
        case "starred": selected ? "star.fill" : "star"
        case "important": selected ? "bookmark.fill" : "bookmark"
        case "snoozed": selected ? "clock.fill" : "clock"
        default: selected ? "folder.fill" : "folder"
        }
    }

    static func folderTitle(_ folder: FfiFolder, accounts: [FfiAccount]) -> String {
        if let standard = unifiedFolders.first(where: { $0.key == folder.role }) {
            return standard.title
        }
        switch folder.role {
        case "starred": return "已加星标"
        case "important": return "重要邮件"
        default: break
        }
        guard accounts.contains(where: { $0.id == folder.accountId && $0.transport == "gmail_api" }) else {
            return folder.name
        }
        switch folder.name {
        case "CATEGORY_PERSONAL": return "主要"
        case "CATEGORY_SOCIAL": return "社交"
        case "CATEGORY_PROMOTIONS": return "推广"
        case "CATEGORY_UPDATES": return "动态"
        case "CATEGORY_FORUMS": return "论坛"
        case "CHAT": return "聊天记录"
        case "UNREAD": return "未读邮件"
        default: return folder.name
        }
    }
}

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
    @State private var dropTargetedFolderID: Int64?
    @State private var settingsHovered = false
    @AppStorage(AppearanceMode.storageKey) private var appearance: AppearanceMode = .system
    @Environment(\.appearsActive) private var appearsActive
    @FocusState private var sidebarFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            List(selection: Binding(get: { store.mailbox }, set: { if store.closeInline() { store.mailbox = $0 } })) {
                Section(isExpanded: expansion("favorites")) {
                    if store.favorites.isEmpty {
                        Text("右键文件夹可固定到收藏夹")
                            .font(.system(size: 11.5))
                            .foregroundStyle(.tertiary)
                            .padding(.vertical, 3)
                    } else {
                        ForEach(store.favorites, id: \.id) { folder in
                            item(folder)
                                .draggable(FavoriteDrag(id: folder.id))
                                .dropDestination(for: FavoriteDrag.self, action: { drops, _ in
                                    reorder(drops, before: folder)
                                }, isTargeted: { _ in })
                        }
                    }
                } header: {
                    Text("收藏夹")
                }

                Section(isExpanded: expansion("unified")) {
                    ForEach(Mailbox.unifiedFolders, id: \.key) { entry in
                        let target = Mailbox.unified(entry.key)
                        let selected = store.mailbox == target
                        row(
                            entry.title,
                            icon: Mailbox.iconName(forRole: entry.key, selected: selected),
                            count: count(entry.key),
                            target: target,
                            countLabel: entry.key == "snoozed" ? "共" : entry.key == "drafts" ? "草稿" : entry.key == "outbox" ? "发件箱邮件" : "未读邮件"
                        )
                        .contextMenu {
                            if entry.key == "trash" {
                                emptyFolderButton("清空已删除邮件", target: target)
                            }
                        }
                    }
                } header: {
                    Text("所有账户")
                }

                if !store.accounts.isEmpty {
                    Section(isExpanded: expansion("accounts")) {
                        ForEach(store.accounts, id: \.id) { account in
                            accountFolders(account)
                        }
                    } header: {
                        Text("邮箱")
                    }
                }
            }
            .listStyle(.sidebar)
            .scrollIndicators(.automatic)
            .focused($sidebarFocused)

            Divider()
                .overlay(MailTheme.Colors.hairline)

            sidebarFooter
        }
        .alert("新建文件夹", isPresented: Binding(get: { newFolderAccount != nil }, set: { if !$0 { newFolderAccount = nil } })) {
            TextField("文件夹名称", text: $folderName)
            Button("创建") {
                guard let id = newFolderAccount else { return }
                let name = folderName
                store.perform { _ = try await store.engine?.createFolder(accountId: id, name: name) }
            }
            Button("取消", role: .cancel) {}
        }
    }

    private var sidebarFooter: some View {
        HStack(spacing: 6) {
            SettingsLink {
                HStack(spacing: 7) {
                    Image(systemName: "gearshape")
                        .font(.system(size: 13.5, weight: .medium))
                        .foregroundStyle(.secondary)
                        .accessibilityHidden(true)
                    Text("设置")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(.primary.opacity(0.86))
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .background(
                    settingsHovered ? MailTheme.Colors.hoverFill : .clear,
                    in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous)
                )
                .contentShape(RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous))
            }
            .buttonStyle(.plain)
            .onHover { settingsHovered = $0 }
            .help("打开设置 (⌘,)")

            Menu {
                Picker("外观", selection: Binding(get: { appearance }, set: { appearance = $0; $0.apply() })) {
                    ForEach(AppearanceMode.allCases) { mode in
                        Label(mode.title, systemImage: mode.symbol).tag(mode)
                    }
                }
                .pickerStyle(.inline)
            } label: {
                Image(systemName: appearance.symbol)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(Color.primary.opacity(0.78))
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle())
            }
            .mailMenuStyle()
            .help("外观：\(appearance.title)")
            .accessibilityLabel("外观：\(appearance.title)")

            HoverIconButton(
                label: "添加邮箱账户",
                systemImage: "plus",
                size: 26,
                iconSize: 13
            ) {
                store.addAccount()
            }
            .disabled(store.engine == nil)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
    }

    private func accountFolders(_ account: FfiAccount) -> some View {
        let folders = store.folders[account.id] ?? []
        let common = Mailbox.unifiedFolders.compactMap { entry in
            entry.key == "snoozed" ? nil : folders.first { $0.role == entry.key }
        }
        let commonIDs = Set(common.map(\.id))
        let other = folders.filter { !commonIDs.contains($0.id) }
        return DisclosureGroup(isExpanded: expansion(account.id)) {
            ForEach(Mailbox.unifiedFolders, id: \.key) { entry in
                if entry.key == "outbox" {
                    let target = Mailbox.accountOutbox(account.id)
                    let selected = store.mailbox == target
                    let waiting = store.allOutbox.count { $0.accountId == account.id }
                    row(entry.title, icon: Mailbox.iconName(forRole: entry.key, selected: selected),
                        count: Int64(waiting), target: target, countLabel: "待发")
                } else if let folder = common.first(where: { $0.role == entry.key }) {
                    item(folder)
                }
            }
            if let folder = other.first(where: { store.mailbox == .folder($0.id, $0.accountId, $0.role) }) {
                item(folder)
            }
        } label: {
            accountHeader(account, folders: common)
                .contextMenu {
                    if !other.isEmpty {
                        Menu("其他文件夹") {
                            ForEach(other, id: \.id) { folder in
                                Button(Mailbox.folderTitle(folder, accounts: store.accounts)) {
                                    guard store.closeInline() else { return }
                                    store.setExpanded(account.id, true)
                                    store.mailbox = .folder(folder.id, folder.accountId, folder.role)
                                }
                            }
                        }
                        Divider()
                    }
                    accountMenu(account)
                }
        }
    }

    private func accountHeader(_ account: FfiAccount, folders: [FfiFolder]) -> some View {
        let color = store.accountColors[account.id] ?? MailTheme.Colors.accent
        let totalUnread = folders.filter { $0.role != "junk" && $0.role != "trash" }.reduce(0) { $0 + $1.unread }
        let status = store.statuses[account.id]
        let isSyncing = !account.syncPaused && status == .syncing
        let hasError = store.accountErrors[account.id] != nil || status == .backingOff || status == .authRequired

        return HStack(spacing: 8) {
            Button {
                toggleExpansion(expansion(account.id))
            } label: {
                HStack(spacing: 8) {
                    Circle()
                        .fill(color)
                        .overlay(Circle().strokeBorder(.white.opacity(0.22), lineWidth: 0.5))
                        .frame(width: 9, height: 9)
                        .frame(width: 18, alignment: .center)
                        .accessibilityHidden(true)

                    accountTitle(account)
                        .font(.system(size: 13, weight: .medium))
                        .lineLimit(1)
                        .truncationMode(.tail)

                    Spacer(minLength: 4)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(account.email)

            if isSyncing {
                ProgressView()
                    .controlSize(.mini)
                    .scaleEffect(0.75)
                    .help("正在同步…")
            } else if hasError {
                Button {
                    store.addAccount(editing: account)
                } label: {
                    Image(systemName: "exclamationmark.circle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(MailTheme.Colors.warning)
                }
                .buttonStyle(.plain)
                .help(store.accountErrors[account.id] ?? "连接失败，正在重试")
                .accessibilityLabel("检查账户连接")
            } else if account.syncPaused {
                Image(systemName: "pause.circle.fill")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
                    .help("同步已暂停")
            }

            if let pending = store.pendingSync[account.id], !account.syncPaused {
                let hint = "\(pending.count) 项待同步" + (pending.reason.map { "，\($0)" } ?? "")
                Image(systemName: pending.reason == nil ? "clock" : "exclamationmark.triangle")
                    .foregroundStyle(pending.reason == nil ? Color.secondary : MailTheme.Colors.warning)
                    .help(hint)
                    .accessibilityLabel(hint)
            }

            if totalUnread > 0 && !isExpanded(account.id) {
                unreadBadge(totalUnread, selected: false)
            }
        }
        .padding(.vertical, 2.5)
        .padding(.horizontal, 2)
    }

    /// Display name when set; otherwise the address with a dimmed domain, so tail
    /// truncation eats the domain first and the distinguishing local part stays visible.
    private func accountTitle(_ account: FfiAccount) -> Text {
        let name = account.displayName.trimmingCharacters(in: .whitespacesAndNewlines)
        if !name.isEmpty { return Text(verbatim: name).foregroundStyle(.primary) }
        guard let at = account.email.lastIndex(of: "@"), at != account.email.startIndex else {
            return Text(verbatim: account.email).foregroundStyle(.primary)
        }
        let local = Text(verbatim: String(account.email[..<at])).foregroundStyle(.primary)
        let domain = Text(verbatim: String(account.email[at...])).foregroundStyle(.tertiary)
        return Text("\(local)\(domain)")
    }

    private func expansion(_ key: String) -> Binding<Bool> {
        Binding(get: { store.isExpanded(key) }, set: { store.setExpanded(key, $0) })
    }

    private func toggleExpansion(_ expanded: Binding<Bool>) {
        let event = NSApp.currentEvent
        switch event?.type {
        case .rightMouseDown, .rightMouseUp:
            return
        case .leftMouseDown, .leftMouseUp:
            if event?.modifierFlags.contains(.control) == true { return }
        default:
            break
        }
        expanded.wrappedValue.toggle()
    }

    private func isExpanded(_ key: String) -> Bool {
        store.isExpanded(key)
    }

    private func count(_ key: String) -> Int64 {
        switch key {
        case "inbox": store.counts.inbox
        case "drafts": store.counts.drafts
        case "outbox": store.counts.outbox
        case "archive": store.counts.archive
        case "sent": store.counts.sent
        case "snoozed": store.counts.snoozed
        case "trash": store.counts.trash
        case "junk": store.counts.junk
        default: 0
        }
    }

    private func row(_ name: String, icon: String, count: Int64, target: Mailbox, dropTargeted: Bool = false, countLabel: String = "未读邮件") -> some View {
        let selected = store.mailbox == target
        let label = SidebarRowLabel(
            name: name,
            icon: icon,
            count: count,
            selected: selected,
            emphasized: selected && sidebarFocused && appearsActive,
            dropTargeted: dropTargeted
        )
        .contentShape(Rectangle())
        let title = count > 0 ? "\(name)，\(countLabel) \(count) 封" : name
        return Group {
            if selected && store.senderFilter != nil {
                Button {
                    if store.closeInline() { store.clearSenderFilter() }
                } label: {
                    label
                }
                .buttonStyle(.plain)
                .accessibilityLabel(title)
            } else {
                label
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel(title)
            }
        }
        .tag(target)
    }

    @ViewBuilder
    private func unreadBadge(_ count: Int64, selected: Bool) -> some View {
        if count > 0 {
            SidebarUnreadCount(count: count, selected: selected)
        }
    }

    private func item(_ folder: FfiFolder) -> some View {
        let target = Mailbox.folder(folder.id, folder.accountId, folder.role)
        let selected = store.mailbox == target
        return row(
            Mailbox.folderTitle(folder, accounts: store.accounts),
            icon: Mailbox.iconName(forRole: folder.role, selected: selected),
            count: folder.unread,
            target: target,
            dropTargeted: dropTargetedFolderID == folder.id
        )
        .contextMenu {
            Button(folder.favorite ? "从收藏夹移除" : "固定到收藏夹", systemImage: folder.favorite ? "star.slash" : "star") {
                store.run { try store.engine?.setFolderFavorite(folderId: folder.id, isFavorite: !folder.favorite, order: nil) }
            }
            Button("全部标为已读", systemImage: "envelope.open") {
                store.markFolderAllRead(folder.id)
            }
            Button("立即同步", systemImage: "arrow.clockwise") {
                store.perform { try await store.engine?.syncFolder(accountId: folder.accountId, folderId: folder.id) }
            }
            if folder.role == "trash" || folder.role == "junk" {
                Divider()
                emptyFolderButton("清空此文件夹", target: target)
            }
        }
        .dropDestination(for: MessageDrag.self, action: { drops, _ in
            dropTargetedFolderID = nil
            guard !drops.isEmpty, drops.allSatisfy({ $0.account == folder.accountId }) else { return false }
            return store.move(ids: drops.flatMap(\.ids), to: folder.id)
        }, isTargeted: { targeted in
            dropTargetedFolderID = targeted ? folder.id : (dropTargetedFolderID == folder.id ? nil : dropTargetedFolderID)
        })
    }

    private func emptyFolderButton(_ title: String, target: Mailbox) -> some View {
        Button(title, systemImage: "trash", role: .destructive) { store.requestEmptyFolder(target) }
            .disabled(!store.canEmptyFolders)
    }

    @ViewBuilder
    private func accountMenu(_ account: FfiAccount) -> some View {
        Button("立即同步该账户", systemImage: "arrow.clockwise") {
            store.perform { try await store.engine?.syncAccount(accountId: account.id) }
        }
        .disabled(account.syncPaused || store.statuses[account.id] == .syncing)
        if store.pendingSync[account.id]?.reason != nil && !account.syncPaused {
            Button("重试待同步操作", systemImage: "arrow.clockwise") { store.retryPending(account) }
        }
        Button("新建文件夹", systemImage: "folder.badge.plus") {
            folderName = ""
            newFolderAccount = account.id
        }
        Button("编辑账户", systemImage: "pencil") { store.addAccount(editing: account) }
        Divider()
        Button(account.syncPaused ? "恢复同步" : "暂停同步", systemImage: account.syncPaused ? "play.circle" : "pause.circle") {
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

// MARK: - Sidebar Row

/// Selected rows read as accent text on the gray (unfocused) selection, but must fall back
/// to the system's legible foreground once the selection turns accent-filled (sidebar focused),
/// otherwise the label becomes accent-on-accent and disappears.
private struct SidebarRowLabel: View {
    let name: String
    let icon: String
    let count: Int64
    let selected: Bool
    /// Selection drawn accent-filled (sidebar focused in the key window).
    let emphasized: Bool
    let dropTargeted: Bool
    @Environment(\.backgroundProminence) private var prominence

    private var accentLabel: Bool { selected && !emphasized && prominence != .increased }

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: icon)
                .font(.system(size: 13.5, weight: selected ? .semibold : .regular))
                .foregroundStyle(accentLabel ? AnyShapeStyle(MailTheme.Colors.accent) : AnyShapeStyle(selected ? .primary : .secondary))
                .frame(width: 18, alignment: .center)
                .accessibilityHidden(true)

            Text(name)
                .font(.system(size: 13, weight: selected ? .semibold : .regular))
                .foregroundStyle(accentLabel ? AnyShapeStyle(MailTheme.Colors.accent) : AnyShapeStyle(.primary))
                .lineLimit(1)
                .truncationMode(.tail)

            Spacer(minLength: 6)

            if count > 0 {
                SidebarUnreadCount(count: count, selected: selected, emphasized: emphasized)
            }
        }
        .padding(.vertical, 2.5)
        .padding(.horizontal, 2)
        .overlay(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .strokeBorder(dropTargeted ? MailTheme.Colors.accent : .clear, lineWidth: 1.5)
        )
    }
}

private struct SidebarUnreadCount: View {
    let count: Int64
    let selected: Bool
    var emphasized = false
    var label = "未读邮件"
    @Environment(\.backgroundProminence) private var prominence

    var body: some View {
        Text(count.formatted())
            .font(.system(size: 11.5, weight: selected ? .semibold : .medium))
            .monospacedDigit()
            .foregroundStyle(
                selected && !emphasized && prominence != .increased ? AnyShapeStyle(MailTheme.Colors.accent) : AnyShapeStyle(.secondary)
            )
            .fixedSize()
            .accessibilityLabel("\(label) \(count) 封")
    }
}
