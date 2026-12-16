import SimpleMailCore
import SwiftUI

struct PhoneFolderList: View {
    let mailbox: PhoneMailbox
    let open: (Mailbox) -> Void
    @AppStorage("phone.unifiedFoldersExpanded") private var unifiedExpanded = true
    @AppStorage("phone.mailboxesExpanded") private var mailboxesExpanded = true
    @State private var expanded: Set<String> = []
    @State private var newFolderAccount: FfiAccount?
    @State private var newFolderName = ""
    @State private var folderToEmpty: FfiFolder?
    @State private var reordering = false

    var body: some View {
        List {
            if let notice = mailbox.notice {
                Section {
                    Button(notice, systemImage: "xmark.circle") { mailbox.notice = nil }
                        .accessibilityHint("关闭提示")
                }
            }
            if !mailbox.favorites.isEmpty {
                Section {
                    ForEach(mailbox.favorites, id: \.id) { folder in
                        folderRow(folder)
                    }
                    .onMove(perform: reorder)
                } header: {
                    HStack {
                        Text("收藏夹")
                        Spacer()
                        if mailbox.favorites.count > 1 {
                            Button(reordering ? "完成" : "排序") { reordering.toggle() }
                                .frame(minHeight: 44)
                        }
                    }
                }
            }
            folderSection("所有账户", expanded: $unifiedExpanded) {
                ForEach(MailFolderPresentation.unifiedFolders, id: \.key) { entry in
                    row(entry.title, icon: entry.icon, count: mailbox.count(for: entry.key),
                        countLabel: countLabel(for: entry.key), target: .unified(entry.key))
                }
            }
            folderSection("邮箱", expanded: $mailboxesExpanded, count: mailbox.accounts.count) {
                ForEach(mailbox.accounts, id: \.id) { account in
                    let isExpanded = Binding(
                        get: { expanded.contains(account.id) },
                        set: { if $0 { expanded.insert(account.id) } else { expanded.remove(account.id) } }
                    )
                    DisclosureGroup(isExpanded: isExpanded) {
                        ForEach(mailbox.folders[account.id] ?? [], id: \.id) { folder in folderRow(folder) }
                        row("发件箱", icon: "tray.and.arrow.up", count: 0, target: .accountOutbox(account.id))
                        Button("新建文件夹", systemImage: "folder.badge.plus") { createFolder(account) }
                            .frame(minHeight: 44)
                    } label: {
                        VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                            Label(account.displayName.isEmpty ? account.email : account.displayName, systemImage: "envelope")
                                .font(.body.weight(.semibold))
                                .tint(Color(hex: account.colorHex) ?? MailTheme.Colors.accent)
                            if account.syncPaused {
                                Text("已暂停同步").font(.caption).foregroundStyle(.secondary)
                            } else if let issue = mailbox.syncIssue(for: account.id) {
                                Text(issue).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        .frame(minHeight: 44)
                        .contextMenu {
                            Button("新建文件夹", systemImage: "folder.badge.plus") { createFolder(account) }
                            Button("立即同步该账户", systemImage: "arrow.clockwise") {
                                Task { await mailbox.perform { try await mailbox.engine?.syncAccount(accountId: account.id) } }
                            }
                            Button(account.syncPaused ? "恢复同步" : "暂停同步", systemImage: account.syncPaused ? "play.circle" : "pause.circle") {
                                Task { await mailbox.perform {
                                    try await mailbox.engine?.setAccountSyncPaused(accountId: account.id, paused: !account.syncPaused)
                                } }
                            }
                        }
                    }
                }
            }
        }
        .environment(\.editMode, .constant(reordering ? .active : .inactive))
        .refreshable { await mailbox.syncAll() }
        .alert("新建文件夹", isPresented: Binding(get: { newFolderAccount != nil }, set: { if !$0 { newFolderAccount = nil } }),
               presenting: newFolderAccount) { account in
            TextField("文件夹名称", text: $newFolderName)
            Button("创建") {
                let name = newFolderName
                Task { await mailbox.perform { _ = try await mailbox.engine?.createFolder(accountId: account.id, name: name) } }
            }
            Button("取消", role: .cancel) {}
        }
        .confirmationDialog("永久清空文件夹？",
            isPresented: Binding(get: { folderToEmpty != nil }, set: { if !$0 { folderToEmpty = nil } }),
            titleVisibility: .visible, presenting: folderToEmpty) { folder in
            Button("清空文件夹", role: .destructive) {
                Task { await mailbox.perform { try await mailbox.engine?.emptyFolder(folderId: folder.id) } }
            }
        } message: { folder in
            Text(MailFolderPresentation.folderTitle(folder, accounts: mailbox.accounts))
        }
    }

    private func folderSection<Content: View>(_ title: String, expanded: Binding<Bool>, count: Int? = nil,
                                              @ViewBuilder content: () -> Content) -> some View {
        Section {
            if expanded.wrappedValue { content() }
        } header: {
            Button {
                withAnimation { expanded.wrappedValue.toggle() }
            } label: {
                HStack {
                    Text(title)
                    if let count { Text(count, format: .number).foregroundStyle(.secondary) }
                    Spacer()
                    Image(systemName: expanded.wrappedValue ? "chevron.down" : "chevron.forward")
                        .font(.caption.weight(.semibold))
                        .accessibilityHidden(true)
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(expanded.wrappedValue ? "已展开" : "已收起")
        }
    }

    private func countLabel(for role: String) -> String {
        switch role {
        case "snoozed": "已推迟邮件"
        case "drafts": "草稿"
        case "outbox": "发件箱邮件"
        default: "未读邮件"
        }
    }

    private func createFolder(_ account: FfiAccount) {
        newFolderName = ""
        newFolderAccount = account
    }

    private func row(_ title: String, icon: String, count: Int64, countLabel: String = "未读邮件", target: Mailbox) -> some View {
        Button { open(target) } label: {
            HStack {
                Label(title, systemImage: icon)
                Spacer()
                if count > 0 {
                    Text(count, format: .number)
                        .font(.subheadline.monospacedDigit())
                        .padding(.horizontal, MailTheme.Spacing.sm)
                        .padding(.vertical, MailTheme.Spacing.xs)
                        .background(MailTheme.Colors.accentSoft, in: .capsule)
                        .accessibilityLabel("\(count) 封\(countLabel)")
                }
                Image(systemName: "chevron.forward")
                    .font(.caption.weight(.semibold)).foregroundStyle(.tertiary)
                    .accessibilityHidden(true)
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .listRowInsets(EdgeInsets(top: 4, leading: 16, bottom: 4, trailing: 16))
        .accessibilityLabel(title)
        .accessibilityValue(count > 0 ? "\(count) 封\(countLabel)" : "")
    }

    private func folderRow(_ folder: FfiFolder) -> some View {
        row(MailFolderPresentation.folderTitle(folder, accounts: mailbox.accounts),
            icon: MailFolderPresentation.iconName(forRole: folder.role), count: folder.unread,
            target: .folder(folder.id, folder.accountId, folder.role))
        .contextMenu {
            Button(folder.favorite ? "从收藏夹移除" : "固定到收藏夹", systemImage: folder.favorite ? "star.slash" : "star") {
                mailbox.toggleFavorite(folder)
            }
            Button("全部标为已读", systemImage: "envelope.open") {
                mailbox.perform { try mailbox.engine?.markFolderAllRead(folderId: folder.id); mailbox.reload() }
            }
            Button("立即同步", systemImage: "arrow.clockwise") {
                Task { await mailbox.perform { try await mailbox.engine?.syncFolder(accountId: folder.accountId, folderId: folder.id) } }
            }
            if folder.role == "trash" || folder.role == "junk" {
                Button("清空此文件夹", systemImage: "trash", role: .destructive) { folderToEmpty = folder }
            }
            if let index = mailbox.favorites.firstIndex(where: { $0.id == folder.id }) {
                if index > 0 {
                    Button("在收藏夹向上移动", systemImage: "arrow.up") { reorder(IndexSet(integer: index), index - 1) }
                }
                if index + 1 < mailbox.favorites.count {
                    Button("在收藏夹向下移动", systemImage: "arrow.down") { reorder(IndexSet(integer: index), index + 2) }
                }
            }
        }
    }

    private func reorder(_ source: IndexSet, _ destination: Int) {
        var favorites = mailbox.favorites
        favorites.move(fromOffsets: source, toOffset: destination)
        mailbox.perform {
            for (index, folder) in favorites.enumerated() where folder.favoriteOrder != Int64(index) {
                try mailbox.engine?.setFolderFavorite(folderId: folder.id, isFavorite: true, order: Int64(index))
            }
            mailbox.reload()
        }
    }
}

struct PhoneSnoozeSheet: View {
    let snooze: (Date) throws -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var minimum = Date.now.addingTimeInterval(60)
    @State private var wakeDate = Date.now.addingTimeInterval(3600)
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                ForEach(MailDateFormatter.snoozePresets(after: .now, calendar: .current), id: \.title) { preset in
                    Button { schedule(preset.date) } label: {
                        LabeledContent(preset.title, value: MailDateFormatter.wakeTimestamp(for: Int64(preset.date.timeIntervalSince1970)))
                    }
                }
                Section("自定义时间") {
                    DatePicker("唤醒时间", selection: $wakeDate, in: minimum...)
                    Button("确认推迟") {
                        let threshold = Date.now.addingTimeInterval(60)
                        if wakeDate < threshold { minimum = threshold; wakeDate = threshold }
                        else { schedule(wakeDate) }
                    }
                }
                if let error { Text(error).foregroundStyle(MailTheme.Colors.danger) }
            }
            .navigationTitle("推迟邮件")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() } } }
        }
    }

    private func schedule(_ date: Date) {
        do { try snooze(date); dismiss() }
        catch { self.error = phoneError(error) }
    }
}

struct PhoneOutboxRow: View {
    let item: FfiOutboxItem
    let mailbox: PhoneMailbox
    let edit: (FfiDraft) -> Void
    @State private var busy = false
    @State private var confirmingDelete = false

    var body: some View {
        VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
            Text(item.subject.isEmpty ? "（无主题）" : item.subject).font(.headline)
            TimelineView(.periodic(from: .now, by: 1)) { timeline in
                let remaining = Int64(max(0, ceil(TimeInterval(item.sendAfter) - timeline.date.timeIntervalSince1970)))
                switch item.state {
                case "sending": Label("正在发送", systemImage: "paperplane")
                case "failed":
                    Label(item.lastError ?? "发送失败", systemImage: "exclamationmark.circle")
                        .foregroundStyle(MailTheme.Colors.danger)
                default:
                    Label(remaining > 0 ? "\(remaining) 秒后发送" : "等待发送", systemImage: "clock")
                        .monospacedDigit()
                }
            }
            .font(.subheadline)
            .foregroundStyle(.secondary)
            if item.state != "sending" {
                Menu("发送操作", systemImage: "ellipsis.circle") {
                    if item.state == "failed" {
                        Button("重试发送", systemImage: "arrow.clockwise") {
                            mailbox.perform { try mailbox.engine?.retryOutbox(outboxId: item.id); mailbox.reload() }
                        }
                        if let draftID = item.draftId {
                            Button("恢复草稿", systemImage: "doc.text") { restoreDraft(draftID) }
                        }
                        Button("删除", systemImage: "trash", role: .destructive) { confirmingDelete = true }
                    } else {
                        Button("撤回并编辑", systemImage: "arrow.uturn.backward") { recall() }
                        Button("立即发送", systemImage: "paperplane") {
                            mailbox.perform { try mailbox.engine?.sendOutboxNow(outboxId: item.id); mailbox.reload() }
                        }
                    }
                }
                .frame(minHeight: 44)
                .disabled(busy)
            }
        }
        .confirmationDialog("删除这封待发送邮件？", isPresented: $confirmingDelete, titleVisibility: .visible) {
            Button("删除", role: .destructive) {
                Task { await mailbox.perform { try await mailbox.engine?.deleteOutbox(outboxId: item.id) } }
            }
        }
    }

    private func recall() {
        guard let engine = mailbox.engine else { return }
        busy = true
        Task {
            defer { busy = false }
            await mailbox.perform {
                guard let id = try await engine.recallOutbox(outboxId: item.id),
                      let draft = try engine.getDraft(draftId: id) else { throw AppError("发件箱邮件已经开始发送。") }
                edit(draft)
            }
        }
    }

    private func restoreDraft(_ draftID: Int64) {
        guard let engine = mailbox.engine else { return }
        busy = true
        Task {
            defer { busy = false }
            await mailbox.perform {
                guard let draft = try engine.getDraft(draftId: draftID), draft.input.accountId == item.accountId else {
                    throw AppError("无法恢复关联的草稿。")
                }
                try await engine.deleteOutbox(outboxId: item.id)
                edit(draft)
            }
        }
    }
}
