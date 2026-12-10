import QuickLook
import SimpleMailCore
import SwiftUI

struct PhoneMailboxView: View {
    @Bindable var mailbox: PhoneMailbox
    @State private var path: [FfiMessageSummary] = []
    @State private var sheet: Sheet?
    @State private var showsSearch = false
    @FocusState private var searchFocused: Bool

    private enum Sheet: Identifiable {
        case account, accountSettings, restoreAccounts, compose, reply(FfiComposeInput), draft(FfiDraft), move([Int64], [FfiFolder])

        var id: String {
            switch self {
            case .account: "account"
            case .accountSettings: "account-settings"
            case .restoreAccounts: "restore-accounts"
            case .compose: "compose"
            case .reply: "reply"
            case .draft(let draft): "draft-\(draft.id)"
            case .move(let ids, _): "move-\(ids.first ?? 0)"
            }
        }
    }

    var body: some View {
        @Bindable var search = mailbox.search
        NavigationStack(path: $path) {
            Group {
                if mailbox.engine == nil {
                    if let error = mailbox.readError {
                        ContentUnavailableView {
                            Label("无法打开邮箱", systemImage: "exclamationmark.circle")
                        } description: {
                            Text(error)
                        } actions: {
                            Button("重试") { Task { await mailbox.start() } }
                        }
                    } else {
                        ProgressView("正在打开邮箱…")
                    }
                } else if mailbox.accounts.isEmpty {
                    ContentUnavailableView {
                        Label("添加第一个邮箱", systemImage: "envelope")
                    } description: {
                        Text("连接 IMAP/SMTP 邮箱或使用 Google 登录。")
                    } actions: {
                        Button("添加邮箱") { sheet = .account }
                            .buttonStyle(.borderedProminent)
                        Button("从 iCloud Drive 或文件恢复账号") { sheet = .restoreAccounts }
                    }
                } else {
                    VStack(spacing: 0) {
                        if showsSearch {
                            HStack(spacing: 8) {
                                TextField("搜索邮件", text: $search.query)
                                    .textFieldStyle(.roundedBorder)
                                    .textInputAutocapitalization(.never)
                                    .autocorrectionDisabled()
                                    .submitLabel(.search)
                                    .focused($searchFocused)
                                    .onSubmit { searchFocused = false }
                                    .onAppear { searchFocused = true }
                                Button("取消", action: closeSearch)
                            }
                            .padding(.horizontal)
                            .padding(.vertical, 8)
                        }
                        if search.active { searchList }
                        else { messageList }
                    }
                }
            }
            .navigationTitle(mailbox.accounts.isEmpty ? "SimpleMail" : mailbox.folder.title)
            .navigationDestination(for: FfiMessageSummary.self) { message in
                if let engine = mailbox.engine {
                    PhoneConversationView(mailbox: mailbox, engine: engine, anchor: message,
                                          isCurrent: { path.last?.id == message.id }, move: showMove) {
                        sheet = .reply($0)
                    }
                }
            }
            .toolbar {
                if mailbox.engine != nil, !mailbox.accounts.isEmpty {
                    ToolbarItem(placement: .topBarLeading) { mailboxMenu }
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        if !showsSearch {
                            Button("搜索邮件", systemImage: "magnifyingglass") { showsSearch = true }
                        }
                        Button {
                            Task { await mailbox.sync() }
                        } label: {
                            if mailbox.syncing { ProgressView().accessibilityLabel("正在同步") }
                            else { Label("同步邮件", systemImage: "arrow.clockwise") }
                        }
                        .disabled(mailbox.syncing)
                        Button("写邮件", systemImage: "square.and.pencil") { sheet = .compose }
                    }
                }
            }
            .onChange(of: path.count) { _, count in
                if count > 0 { searchFocused = false }
            }
            .sheet(item: $sheet, onDismiss: mailbox.reload) { sheet in
                if let engine = mailbox.engine {
                    switch sheet {
                    case .account:
                        PhoneAddAccountView(engine: engine, added: mailbox.added)
                    case .accountSettings:
                        PhoneAccountSettingsView(mailbox: mailbox, engine: engine)
                    case .restoreAccounts:
                        AccountBackupView(engine: engine, canExport: false, restored: mailbox.reload)
                    case .compose:
                        PhoneComposeView(engine: engine, accounts: mailbox.accounts,
                                         preferredAccountID: mailbox.accountID, queued: queued)
                    case .reply(let input):
                        PhoneComposeView(engine: engine, accounts: mailbox.accounts,
                                         preferredAccountID: input.accountId, reply: input, queued: queued)
                    case .draft(let draft):
                        PhoneComposeView(engine: engine, accounts: mailbox.accounts,
                                         preferredAccountID: draft.input.accountId, draft: draft, queued: queued)
                    case .move(let ids, let folders):
                        PhoneMoveSheet(folders: folders, messageCount: ids.count) { folderID in
                            try mailbox.move(ids, to: folderID)
                        }
                    }
                }
            }
            .alert("为此账号设置归档", isPresented: Binding(get: { mailbox.archivePrompt != nil }, set: {
                if !$0 { mailbox.archivePrompt = nil }
            }), presenting: mailbox.archivePrompt) { prompt in
                Button("创建 Archive 文件夹") { Task { await mailbox.resolveArchive(prompt, create: true) } }
                Button("此账号禁用归档", role: .destructive) { Task { await mailbox.resolveArchive(prompt, create: false) } }
                Button("取消", role: .cancel) {}
            } message: { prompt in
                if prompt.messageIDs.count > 1 {
                    Text("此账号没有归档文件夹。创建文件夹后会归档已选会话的 \(prompt.messageIDs.count) 封邮件，也可以关闭此账号的归档操作。")
                } else {
                    Text("此账号没有归档文件夹。可以创建文件夹并归档这封邮件，也可以关闭此账号的归档操作。")
                }
            }
        }
    }

    private func queued(_ item: FfiOutboxItem) {
        closeSearch()
        mailbox.queued(item)
        path.removeAll()
    }

    private func closeSearch() {
        showsSearch = false
        searchFocused = false
        mailbox.search.query = ""
        mailbox.search.unreadOnly = false
        mailbox.search.hasAttachments = false
    }

    private func showMove(_ ids: [Int64], _ folders: [FfiFolder]) {
        sheet = .move(ids, folders)
    }

    private var mailboxMenu: some View {
        Menu {
            Picker("邮件文件夹", selection: $mailbox.folder) {
                ForEach(PhoneFolder.allCases) { folder in Text(folder.title).tag(folder) }
            }
            Picker("邮箱", selection: $mailbox.accountID) {
                Text("所有邮箱").tag(nil as String?)
                ForEach(mailbox.accounts, id: \.id) { account in
                    Text(account.email).tag(Optional(account.id))
                }
            }
            Button("邮箱设置", systemImage: "gearshape") { sheet = .accountSettings }
            Button("添加邮箱", systemImage: "plus") { sheet = .account }
        } label: {
            Label("邮箱和文件夹", systemImage: "tray")
        }
    }

    private var messageList: some View {
        List {
            if mailbox.folder == .inbox {
                Picker("收件箱分类", selection: $mailbox.inboxFocus) {
                    Text("重点").tag(FfiFocusFilter.focused)
                    Text("其他").tag(FfiFocusFilter.other)
                }
                .pickerStyle(.segmented)
            }
            if let notice = mailbox.notice {
                HStack {
                    Text(notice)
                    Spacer()
                    Button("关闭提示", systemImage: "xmark") { mailbox.notice = nil }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                }
            }
            if let error = mailbox.readError {
                Section("邮箱遇到问题") { Text(error).font(.callout) }
            }
            if mailbox.visibleAccounts.contains(where: { mailbox.syncIssue(for: $0.id) != nil }) {
                Section("同步状态") {
                    ForEach(mailbox.visibleAccounts, id: \.id) { account in
                        if let issue = mailbox.syncIssue(for: account.id) {
                            VStack(alignment: .leading, spacing: 4) {
                                if mailbox.accountID == nil { Text(account.email).font(.subheadline) }
                                Text(issue).font(.callout)
                            }
                        }
                    }
                }
            } else if mailbox.accountID == nil, let error = mailbox.allSyncError {
                Section("同步状态") { Text(error).font(.callout) }
            }
            Section(mailbox.accounts.first { $0.id == mailbox.accountID }?.email ?? "所有邮箱") {
                if mailbox.folder == .outbox {
                    if mailbox.outbox.isEmpty { Text("发件箱为空").foregroundStyle(.secondary) }
                    ForEach(mailbox.outbox, id: \.id) { item in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(item.subject.isEmpty ? "（无主题）" : item.subject).font(.headline)
                            Text(item.lastError ?? (item.state == "sending" ? "正在发送" : "等待发送"))
                                .font(.subheadline).foregroundStyle(.secondary)
                        }
                    }
                } else if mailbox.folder == .drafts {
                    if mailbox.drafts.isEmpty { Text("暂无草稿").foregroundStyle(.secondary) }
                    ForEach(mailbox.drafts, id: \.id) { draft in
                        Button { sheet = .draft(draft) } label: {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(draft.input.subject.isEmpty ? "（无主题）" : draft.input.subject)
                                    .font(.headline)
                                if let recipient = draft.input.to.first {
                                    Text(recipient.email).font(.subheadline).foregroundStyle(.secondary)
                                }
                            }
                            .foregroundStyle(.primary)
                        }
                    }
                } else {
                    if mailbox.messages.isEmpty {
                        Text(mailbox.syncing ? "正在同步邮件…" : "暂无邮件").foregroundStyle(.secondary)
                    }
                    ForEach(mailbox.messages, id: \.id) { message in
                        messageRow(message, isInboxRow: mailbox.folder == .inbox)
                    }
                    if mailbox.hasMore { Button("加载更多", action: mailbox.loadMore) }
                }
            }
        }
        .refreshable { await mailbox.sync() }
    }

    private var searchList: some View {
        @Bindable var search = mailbox.search
        return List {
            Section {
                Picker("搜索范围", selection: $mailbox.accountID) {
                    Text("所有邮箱").tag(nil as String?)
                    ForEach(mailbox.accounts, id: \.id) { account in
                        Text(account.email).tag(Optional(account.id))
                    }
                }
                HStack(spacing: 10) {
                    Toggle("仅未读", isOn: $search.unreadOnly)
                    Toggle("含附件", isOn: $search.hasAttachments)
                }
                .toggleStyle(.button)
            }
            if let notice = mailbox.notice {
                Text(notice).font(.footnote).foregroundStyle(.secondary)
            }
            ForEach(search.results, id: \.id) { message in
                messageRow(message, isInboxRow: false, isSearchResult: true)
            }
            if search.localLoading {
                ProgressView("搜索本地邮件…")
            } else if let error = search.localError {
                Text(error).font(.footnote)
                Button("重试本地搜索") { search.loadLocal(older: search.hasMoreLocal) }
            } else if search.results.isEmpty, !search.remoteLoading {
                Text("没有符合条件的邮件").foregroundStyle(.secondary)
            }
            if search.hasMoreLocal, !search.localLoading, search.localError == nil {
                Button("加载更多本地结果") { search.loadLocal() }.disabled(search.remoteLoading)
            }

            ForEach(search.warnings, id: \.accountId) { warning in
                let name = mailbox.accounts.first { $0.id == warning.accountId }?.email
                VStack(alignment: .leading, spacing: 4) {
                    if let name { Text(name).font(.subheadline) }
                    Label(searchWarning(warning), systemImage: "exclamationmark.triangle").font(.footnote)
                }
            }
            if let error = search.remoteError { Text(error).font(.footnote) }
            if search.remoteLoading {
                ProgressView("正在服务器中搜索…")
            } else if search.remoteFinished {
                Text("没有更多服务器结果").foregroundStyle(.secondary)
            } else {
                Button(search.hasMoreRemote ? "继续搜索下一批更早邮件" : "在服务器中继续搜索",
                       systemImage: "cloud.magnifyingglass", action: search.loadRemote)
                    .disabled(search.localLoading)
            }
        }
        .scrollDismissesKeyboard(.interactively)
    }

    private func searchWarning(_ warning: FfiRemoteSearchWarning) -> String {
        switch warning.kind {
        case .unsupportedCharset: "服务器不支持该搜索字符集，可以尝试英文关键词。"
        case .authRequired: "邮箱授权已失效，请重新授权。"
        case .networkOrTimeout, .other: warning.message
        }
    }

    private func messageRow(_ message: FfiMessageSummary, isInboxRow: Bool, isSearchResult: Bool = false) -> some View {
        let actions = PhoneMailActions(mailbox: mailbox, message: message, isInboxRow: isInboxRow, move: showMove)
        let showsActions = isInboxRow || isSearchResult
        return NavigationLink(value: message) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline) {
                    Text(message.fromName.isEmpty ? message.fromAddr : message.fromName).font(.subheadline)
                    Spacer()
                    Text(Date(timeIntervalSince1970: TimeInterval(message.receivedAt)), style: .date)
                        .font(.caption).foregroundStyle(.secondary)
                }
                HStack(spacing: 6) {
                    Text(message.displaySubject).fontWeight(actions.hasUnread ? .semibold : .regular)
                    if message.threadCount > 1 {
                        Text("\(message.threadCount) 封").font(.caption).foregroundStyle(.secondary)
                    }
                }
                if isSearchResult, !message.snippet.isEmpty {
                    Text(message.snippet).font(.caption).foregroundStyle(.secondary)
                }
            }
            .lineLimit(2)
            .accessibilityElement(children: .combine)
            .accessibilityValue(actions.hasUnread ? "未读" : "已读")
        }
        .contextMenu { if showsActions { actions } }
        .swipeActions(edge: .leading) {
            if showsActions { actions.readButton.tint(.blue) }
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: actions.canArchive) {
            if showsActions {
                actions.archiveButton.tint(.indigo)
                actions.trashButton
            }
        }
    }
}

private extension FfiMessageSummary {
    var displaySubject: String { subject.isEmpty ? "（无主题）" : subject }
    var listHasUnread: Bool { threadCount > 1 ? threadUnread : !isRead }
}

private struct PhoneMailActions: View {
    let mailbox: PhoneMailbox
    let message: FfiMessageSummary
    let isInboxRow: Bool
    let move: ([Int64], [FfiFolder]) -> Void
    var changedRead: ((Bool) -> Void)?
    var hasUnread: Bool { isInboxRow ? message.listHasUnread : !message.isRead }
    var canArchive: Bool { mailbox.supportsArchive(accountID: message.accountId) && !mailbox.resolvingArchive }

    var body: some View {
        if isInboxRow, message.threadCount > 1 {
            Section("当前收件箱中的会话") { actions }
        } else {
            actions
        }
    }

    @ViewBuilder
    private var actions: some View {
        readButton
        Button("移动到", systemImage: "folder") {
            perform { ids in
                let folders = try mailbox.moveDestinations(for: message, excludesInbox: isInboxRow)
                guard !folders.isEmpty else { throw AppError("此账号没有可移动到的文件夹。") }
                move(ids, folders)
            }
        }
        archiveButton
        trashButton
    }

    var readButton: some View {
        Button(hasUnread ? "标为已读" : "标为未读", systemImage: hasUnread ? "envelope.open" : "envelope.badge") {
            perform { ids in
                try mailbox.markRead(ids, isRead: hasUnread)
                changedRead?(hasUnread)
            }
        }
    }

    @ViewBuilder
    var archiveButton: some View {
        if mailbox.supportsArchive(accountID: message.accountId) {
            Button("归档", systemImage: "archivebox") {
                perform { mailbox.archive(messageIDs: $0) }
            }
            .disabled(!canArchive)
        }
    }

    var trashButton: some View {
        Button("移到废纸篓", systemImage: "trash", role: .destructive) {
            perform { try mailbox.trash($0) }
        }
    }

    private func perform(_ operation: ([Int64]) throws -> Void) {
        do { try operation(isInboxRow ? mailbox.inboxActionIDs(for: message) : [message.id]) }
        catch { mailbox.notice = phoneError(error) }
    }
}

private struct PhoneMoveSheet: View {
    let folders: [FfiFolder]
    let messageCount: Int
    let move: (Int64) throws -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var error: String?

    var body: some View {
        NavigationStack {
            List {
                if messageCount > 1 { Text("移动会话中的 \(messageCount) 封邮件").foregroundStyle(.secondary) }
                if let error { Text(error).font(.callout) }
                ForEach(folders, id: \.id) { folder in
                    Button(folder.name, systemImage: "folder") {
                        do {
                            try move(folder.id)
                            dismiss()
                        } catch { self.error = phoneError(error) }
                    }
                }
            }
            .navigationTitle("移动到")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() } }
            }
        }
    }
}

private struct PhoneConversationView: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine
    let anchor: FfiMessageSummary
    let isCurrent: () -> Bool
    let move: ([Int64], [FfiFolder]) -> Void
    let composeReply: (FfiComposeInput) -> Void

    @State private var members: [FfiMessageSummary] = []
    @State private var selected: FfiMessageSummary?
    @State private var historyError: String?

    var body: some View {
        let message = selected ?? anchor
        PhoneMessageView(mailbox: mailbox, engine: engine, message: message,
                         isCurrent: { isCurrent() && (selected ?? anchor).id == message.id },
                         move: move, composeReply: composeReply)
            .id(message.id)
            .safeAreaInset(edge: .top, spacing: 0) {
                if members.count > 1 {
                    Menu {
                        ForEach(members, id: \.id) { member in
                            Button {
                                selected = member
                            } label: {
                                Text(member.displaySubject)
                                let sender = member.fromName.isEmpty ? member.fromAddr : member.fromName
                                let date = Date(timeIntervalSince1970: TimeInterval(member.receivedAt))
                                Text("\(sender) · \(date.formatted(date: .abbreviated, time: .shortened))")
                                if member.id == message.id { Image(systemName: "checkmark") }
                            }
                        }
                    } label: {
                        Label("会话共 \(members.count) 封邮件", systemImage: "bubble.left.and.bubble.right")
                            .font(.subheadline)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(.horizontal)
                    .padding(.vertical, 8)
                    .background(.background)
                } else if let historyError {
                    Text(historyError).font(.footnote).foregroundStyle(.secondary).padding(.horizontal)
                }
            }
            .task(id: anchor.id) {
                guard anchor.threadCount > 1 else { return }
                do { members = try engine.listThreadMessages(messageId: anchor.id) }
                catch { historyError = "无法读取会话。\(phoneError(error))" }
            }
    }
}

private struct PhoneMessageView: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine
    let message: FfiMessageSummary
    let isCurrent: () -> Bool
    let move: ([Int64], [FfiFolder]) -> Void
    let composeReply: (FfiComposeInput) -> Void
    @State private var detail: FfiMessageDetail?
    @State private var error: String?
    @State private var reloadCount = 0
    @State private var replyTask: Task<Void, Never>?
    @State private var replyError: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 6) {
                Text(message.displaySubject).font(.title3.bold())
                Text(message.fromName.isEmpty ? message.fromAddr : message.fromName)
                    .font(.subheadline).foregroundStyle(.secondary)
                if detail?.hasRemoteImages == true {
                    Label("远程图片已屏蔽", systemImage: "shield").font(.footnote).foregroundStyle(.secondary)
                }
                if let replyError { Text(replyError).font(.footnote).foregroundStyle(.secondary) }
                if let notice = mailbox.notice {
                    HStack {
                        Text(notice).font(.footnote).foregroundStyle(.secondary)
                        Spacer()
                        Button("关闭提示", systemImage: "xmark") { mailbox.notice = nil }
                            .labelStyle(.iconOnly)
                    }
                }
            }
            .padding()
            if let detail, !detail.attachments.isEmpty {
                PhoneMessageAttachments(engine: engine, accountID: message.accountId,
                                        attachments: detail.attachments, isCurrent: isCurrent)
                    .id(message.id)
            }
            Divider()
            if let detail {
                MailWebView(engine: engine, detail: detail, showRemoteImages: false, blocks: nil,
                            reloadToken: 0, remoteImageLoadFailed: { _ in })
            } else if let error {
                ContentUnavailableView {
                    Label("无法打开邮件", systemImage: "exclamationmark.circle")
                } description: {
                    Text(error)
                } actions: {
                    Button("重试") { reloadCount += 1 }
                }
            } else {
                ProgressView("正在读取邮件…").frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .navigationTitle("邮件")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button("回复", systemImage: "arrowshape.turn.up.left", action: reply)
                    .disabled(detail == nil || replyTask != nil)
                if let detail {
                    Menu("这封邮件", systemImage: "ellipsis.circle") {
                        PhoneMailActions(mailbox: mailbox, message: detail.summary, isInboxRow: false, move: move) {
                            self.detail?.summary.isRead = $0
                        }
                    }
                }
            }
        }
        .task(id: reloadCount) {
            error = nil
            do {
                var loaded = try await engine.loadMessageDetail(accountId: message.accountId, messageId: message.id)
                try Task.checkCancellation()
                guard isCurrent() else { return }
                loaded.summary.isRead = mailbox.opened(loaded)
                detail = loaded
            } catch {
                if !Task.isCancelled { self.error = phoneError(error) }
            }
        }
        .onDisappear { replyTask?.cancel() }
    }

    private func reply() {
        guard let detail, replyTask == nil else { return }
        replyError = nil
        replyTask = Task {
            defer { replyTask = nil }
            do {
                let context = try await engine.replyContext(accountId: message.accountId, messageId: message.id)
                try Task.checkCancellation()
                guard isCurrent() else { return }
                let quoted = detail.plainText.split(separator: "\n", omittingEmptySubsequences: false)
                    .map { "> \($0)" }.joined(separator: "\n")
                let body = detail.plainText.isEmpty ? "" : phoneBodyHTML("\n\n\(message.fromAddr)\n\(quoted)")
                composeReply(FfiComposeInput(accountId: message.accountId, to: context.to, cc: [], bcc: [],
                    subject: prefixedMailSubject(message.subject, prefix: "Re:"), bodyHtml: body,
                    importance: "normal", inReplyTo: context.inReplyTo, referencesHdr: context.referencesHdr, attachments: []))
            } catch {
                if !Task.isCancelled { replyError = "无法准备回复。\(phoneError(error))" }
            }
        }
    }
}

private struct PhoneMessageAttachments: View {
    let engine: SimpleMailEngine
    let accountID: String
    let attachments: [FfiAttachment]
    let isCurrent: () -> Bool

    private struct Preview: Identifiable {
        let url: URL
        var id: URL { url }
    }

    @State private var download: (id: Int64, task: Task<Void, Never>)?
    @State private var preview: Preview?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("附件").font(.footnote.weight(.semibold)).padding(.horizontal)
            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    ForEach(attachments, id: \.id) { attachment in
                        Button { open(attachment) } label: {
                            HStack(spacing: 8) {
                                if download?.id == attachment.id {
                                    ProgressView().accessibilityLabel("正在下载附件")
                                } else {
                                    Image(systemName: "doc").accessibilityHidden(true)
                                }
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(attachment.filename).font(.subheadline).lineLimit(2)
                                    Text(ByteCountFormatter.string(fromByteCount: attachment.size, countStyle: .file))
                                        .font(.caption).foregroundStyle(.secondary)
                                }
                                .frame(maxWidth: 200, alignment: .leading)
                            }
                            .padding(8)
                            .background(.quaternary, in: RoundedRectangle(cornerRadius: 8))
                        }
                        .buttonStyle(.plain)
                        .disabled(download != nil)
                    }
                }
                .padding(.horizontal)
            }
            .scrollIndicators(.hidden)
            .fixedSize(horizontal: false, vertical: true)
            if let error {
                Text(error).font(.footnote).foregroundStyle(.secondary).padding(.horizontal)
            }
        }
        .padding(.bottom, 8)
        .sheet(item: $preview) { item in
            VStack(spacing: 0) {
                HStack {
                    Text(item.url.lastPathComponent).font(.headline).lineLimit(1)
                    Spacer()
                    Button("完成") { preview = nil }
                }
                .padding()
                Divider()
                PhoneQuickLook(url: item.url)
            }
        }
        .onDisappear {
            download?.task.cancel()
            download = nil
            preview = nil
            error = nil
        }
    }

    private func open(_ attachment: FfiAttachment) {
        guard isCurrent(), download == nil else { return }
        error = nil
        download = (attachment.id, Task {
            defer { if !Task.isCancelled { download = nil } }
            do {
                let path = try await engine.downloadAttachment(accountId: accountID, attachmentId: attachment.id)
                try Task.checkCancellation()
                guard isCurrent() else { return }
                let url = URL(fileURLWithPath: path)
                guard QLPreviewController.canPreview(url as NSURL) else {
                    error = "无法预览此附件格式。"
                    return
                }
                preview = Preview(url: url)
            } catch {
                if !Task.isCancelled, isCurrent() { self.error = "无法预览附件。\(phoneError(error))" }
            }
        })
    }
}

private struct PhoneQuickLook: UIViewControllerRepresentable {
    let url: URL

    func makeCoordinator() -> Coordinator { Coordinator(url: url) }

    func makeUIViewController(context: Context) -> QLPreviewController {
        let controller = QLPreviewController()
        controller.dataSource = context.coordinator
        controller.delegate = context.coordinator
        return controller
    }

    func updateUIViewController(_ controller: QLPreviewController, context: Context) {}

    final class Coordinator: NSObject, QLPreviewControllerDataSource, QLPreviewControllerDelegate {
        let url: URL

        init(url: URL) { self.url = url }

        func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }

        func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> any QLPreviewItem {
            url as NSURL
        }

        nonisolated func previewController(_ controller: QLPreviewController, shouldOpen url: URL,
                                           for item: any QLPreviewItem) -> Bool { false }

        nonisolated func previewController(_ controller: QLPreviewController, editingModeFor item: any QLPreviewItem)
            -> QLPreviewItemEditingMode { .disabled }
    }
}
