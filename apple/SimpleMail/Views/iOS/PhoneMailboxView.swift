import SimpleMailCore
import SwiftUI

struct PhoneMailboxView: View {
    @Bindable var mailbox: PhoneMailbox
    @State private var path: [Destination] = []
    @State private var sheet: Sheet?
    @State private var showsSearch = false
    @State private var selecting = false
    @State private var selection: Set<Int64> = []
    @State private var emptyFolder: FfiFolder?
    @FocusState private var searchFocused: Bool
    @Environment(\.dynamicTypeSize) private var dynamicType

    private enum Destination: Hashable {
        case mailbox(Mailbox), message(FfiMessageSummary, push: PushEnvelope? = nil)
    }

    private enum Sheet: Identifiable {
        case account, accountSettings, restoreAccounts, compose, quickCompose(UUID), reply(FfiComposeInput), draft(FfiDraft)
        case move([Int64], [FfiFolder]), snooze([Int64])

        var id: String {
            switch self {
            case .account: "account"
            case .accountSettings: "account-settings"
            case .restoreAccounts: "restore-accounts"
            case .compose: "compose"
            case .quickCompose: "quick-compose"
            case .reply: "reply"
            case .draft(let draft): "draft-\(draft.id)"
            case .move: "move"
            case .snooze: "snooze"
            }
        }
    }

    var body: some View {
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
                    PhoneFolderList(mailbox: mailbox, open: openMailbox)
                }
            }
            .navigationTitle(mailbox.accounts.isEmpty ? "SimpleMail" : "邮箱")
            .navigationDestination(for: Destination.self) { destination in
                switch destination {
                case .mailbox(let scope):
                    mailboxPage(scope)
                case .message(let message, let push):
                    if let engine = mailbox.engine {
                        PhoneConversationView(mailbox: mailbox, engine: engine, anchor: message,
                            isCurrent: {
                                guard path.last == destination else { return false }
                                guard let push else { return true }
                                return RemotePush.shared.verifies(push, account: message.accountId, message: message.id)
                            },
                            move: showMove, snooze: showSnooze, filterSender: openSender) { sheet = .reply($0) }
                    }
                }
            }
            .toolbar {
                if mailbox.engine != nil {
                    ToolbarItem(placement: .topBarLeading) {
                        Button("设置", systemImage: "gearshape") { sheet = .accountSettings }
                            .keyboardShortcut(",", modifiers: .command)
                    }
                    ToolbarItemGroup(placement: .topBarTrailing) {
                        if !mailbox.accounts.isEmpty {
                            Button("搜索邮件", systemImage: "magnifyingglass") { openMailbox(.unified("inbox")); showsSearch = true }
                                .keyboardShortcut("f", modifiers: .command)
                            composeButton
                        }
                        Button("添加邮箱", systemImage: "plus") { sheet = .account }
                    }
                }
            }
            .onChange(of: mailbox.notificationRoute, initial: true) { _, route in
                if let route { routeNotification(route) }
            }
            .onChange(of: mailbox.accounts.map(\.id)) { _, ids in
                if let account = mailbox.accountID, !ids.contains(account) {
                    mailbox.scope = .unified("inbox")
                    path.removeAll()
                }
            }
            .onChange(of: path.count) { _, count in
                if count == 0 { closeSearch(); clearSelection() }
                if count > 1 { searchFocused = false }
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
        .sheet(item: $sheet, onDismiss: sheetDismissed) { sheet in
            if let engine = mailbox.engine {
                switch sheet {
                case .account:
                    PhoneAddAccountView(engine: engine, added: mailbox.added)
                case .accountSettings:
                    PhoneAccountSettingsView(mailbox: mailbox, engine: engine)
                case .restoreAccounts:
                    AccountBackupView(engine: engine, canExport: false, restored: mailbox.reload)
                case .compose, .quickCompose:
                    PhoneComposeView(engine: engine, accounts: mailbox.accounts,
                                     preferredAccountID: path.isEmpty ? nil : mailbox.accountID, queued: queued)
                        .onAppear {
                            if case .quickCompose(let ticket) = sheet { mailbox.incoming.composePresented(ticket) }
                        }
                case .reply(let input):
                    PhoneComposeView(engine: engine, accounts: mailbox.accounts,
                                     preferredAccountID: input.accountId, reply: input, queued: queued)
                case .draft(let draft):
                    PhoneComposeView(engine: engine, accounts: mailbox.accounts,
                                     preferredAccountID: draft.input.accountId, draft: draft, queued: queued)
                case .move(let ids, let folders):
                    PhoneMoveSheet(folders: folders, messageCount: ids.count) { folderID in
                        try mailbox.move(ids, to: folderID)
                        clearSelection()
                    }
                case .snooze(let ids):
                    PhoneSnoozeSheet { date in
                        try mailbox.snooze(ids, until: date)
                        clearSelection()
                    }
                }
            }
        }
        .safeAreaInset(edge: .top) {
            if canPresentIncoming {
                IncomingBar(incoming: mailbox.incoming, accounts: mailbox.accounts, engine: mailbox.engine,
                            canCompose: true, openDraft: { if canPresentIncoming { sheet = .draft($0) } },
                            compose: { ticket in if canPresentIncoming { sheet = .quickCompose(ticket) } })
            }
        }
    }

    private var canPresentIncoming: Bool {
        sheet == nil && !mailbox.presentingMessagePanel && mailbox.archivePrompt == nil
    }

    private var composeButton: some View {
        Button("写邮件", systemImage: "square.and.pencil") { sheet = .compose }
            .keyboardShortcut("n", modifiers: .command)
    }

    private func mailboxPage(_ scope: Mailbox) -> some View {
        @Bindable var search = mailbox.search
        return VStack(spacing: 0) {
            if showsSearch {
                HStack(spacing: MailTheme.Spacing.sm) {
                    HStack(spacing: MailTheme.Spacing.sm) {
                        Image(systemName: "magnifyingglass").foregroundStyle(.secondary).accessibilityHidden(true)
                        TextField("搜索邮件", text: $search.query)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .submitLabel(.search)
                            .focused($searchFocused)
                            .onSubmit { searchFocused = false }
                            .onAppear { searchFocused = true }
                        if !search.query.isEmpty {
                            Button("清除搜索", systemImage: "xmark.circle.fill") {
                                search.query = ""
                                searchFocused = true
                            }
                            .labelStyle(.iconOnly)
                            .foregroundStyle(.secondary)
                            .frame(minWidth: 44, minHeight: 44)
                        }
                    }
                    .padding(.leading, MailTheme.Spacing.md)
                    .frame(minHeight: 44)
                    .background(MailTheme.Colors.surfaceMuted, in: RoundedRectangle(cornerRadius: MailTheme.Radius.md))
                    Button("取消", action: closeSearch)
                        .frame(minHeight: 44)
                }
                .padding(.horizontal)
            }
            if search.active {
                searchList
            } else {
                if mailbox.sender != nil || !["drafts", "outbox"].contains(scope.role ?? "") {
                    filterBar
                    Divider().overlay(MailTheme.Colors.hairline)
                }
                messageList
            }
        }
        .navigationTitle(mailbox.sender?.name.isEmpty == false ? (mailbox.sender?.name ?? "") : (mailbox.sender?.email ?? mailbox.title(for: scope)))
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if !showsSearch {
                    Button("搜索邮件", systemImage: "magnifyingglass") {
                        clearSelection()
                        search.accountID = mailbox.accountID
                        showsSearch = true
                    }
                    .keyboardShortcut("f", modifiers: .command)
                }
                composeButton
                Menu("邮箱操作", systemImage: "ellipsis.circle") {
                    Button("立即同步", systemImage: "arrow.clockwise") { Task { await mailbox.sync() } }
                        .keyboardShortcut("r", modifiers: .command)
                        .disabled(mailbox.syncing)
                    if let folder = mailbox.selectedFolder {
                        Button(folder.favorite ? "从收藏夹移除" : "固定到收藏夹", systemImage: folder.favorite ? "star.slash" : "star") {
                            mailbox.toggleFavorite(folder)
                        }
                        Button("全部标为已读", systemImage: "envelope.open") {
                            mailbox.perform { try mailbox.enqueueMailOperation { try $0.markFolderAllRead(folderId: folder.id) } }
                        }
                        if folder.role == "trash" || folder.role == "junk" {
                            Button("清空此文件夹", systemImage: "trash", role: .destructive) { emptyFolder = folder }
                        }
                    }
                    if !selectionRows.isEmpty || selecting {
                        Button(selecting ? "结束选择" : "选择邮件", systemImage: "checkmark.circle") {
                            if selecting { clearSelection() } else { selecting = true }
                        }
                    }
                    Button("设置", systemImage: "gearshape") { sheet = .accountSettings }
                }
            }
            if selecting {
                ToolbarItemGroup(placement: .bottomBar) {
                    Button("取消", action: clearSelection)
                    Spacer()
                    if selectedRows.isEmpty {
                        Button("全选当前列表") { selection = Set(selectionRows.map(\.id)) }
                            .disabled(selectionRows.isEmpty)
                    } else {
                        Menu("已选择 \(selectedRows.count) 项") { batchActions }
                    }
                }
            }
        }
        .confirmationDialog("永久清空文件夹？",
            isPresented: Binding(get: { emptyFolder != nil }, set: { if !$0 { emptyFolder = nil } }),
            titleVisibility: .visible, presenting: emptyFolder) { folder in
            Button("清空文件夹", role: .destructive) {
                Task { await mailbox.perform { try await mailbox.engine?.emptyFolder(folderId: folder.id) } }
            }
        } message: { folder in
            Text(MailFolderPresentation.folderTitle(folder, accounts: mailbox.accounts))
        }
        .onChange(of: search.query) { _, _ in clearSelection() }
        .onChange(of: search.accountID) { _, _ in clearSelection() }
        .onChange(of: search.unreadOnly) { _, _ in clearSelection() }
        .onChange(of: search.hasAttachments) { _, _ in clearSelection() }
    }

    private func openMailbox(_ scope: Mailbox) {
        closeSearch()
        clearSelection()
        mailbox.filterBySender(nil)
        mailbox.scope = scope
        mailbox.search.accountID = scope.accountID
        path = [.mailbox(scope)]
    }

    private func sheetDismissed() {
        mailbox.reload()
        if let route = mailbox.notificationRoute { routeNotification(route) }
    }

    private func routeNotification(_ route: PhoneNotificationRoute) {
        guard sheet == nil, let engine = mailbox.engine else { return }
        mailbox.notificationRoute = nil
        guard mailbox.accounts.contains(where: { $0.id == route.accountID }) else { return }
        if let push = route.push, !RemotePush.shared.verifies(push, account: route.accountID, message: route.messageID) { return }
        if route.outbox {
            openMailbox(.accountOutbox(route.accountID))
        } else {
            mailbox.perform {
                guard let message = try engine.messageSummary(messageId: route.messageID), message.accountId == route.accountID else {
                    throw AppError("邮件已不可用。")
                }
                let inbox = mailbox.folders[route.accountID]?.first { $0.role == "inbox" }
                openMailbox(inbox.map { .folder($0.id, $0.accountId, $0.role) } ?? .unified("inbox"))
                path.append(.message(message, push: route.push))
            }
        }
    }

    private func openSender(_ sender: FfiAddress) {
        openMailbox(.unified("inbox"))
        mailbox.filterBySender(sender)
    }

    private func queued(_ item: FfiOutboxItem) {
        openMailbox(.accountOutbox(item.accountId))
        mailbox.queued(item)
    }

    private func closeSearch() {
        showsSearch = false
        searchFocused = false
        mailbox.search.query = ""
        mailbox.search.unreadOnly = false
        mailbox.search.hasAttachments = false
    }

    private func clearSelection() {
        selecting = false
        selection = []
    }

    private func showMove(_ ids: [Int64], _ folders: [FfiFolder]) {
        if folders.isEmpty { mailbox.notice = "此账号没有可移动到的文件夹。" }
        else { sheet = .move(ids, folders) }
    }

    private func showSnooze(_ ids: [Int64]) { sheet = .snooze(ids) }

    private var selectionRows: [FfiMessageSummary] { mailbox.search.active ? mailbox.search.results : mailbox.messages }
    private var selectedRows: [FfiMessageSummary] { selectionRows.filter { selection.contains($0.id) } }

    @ViewBuilder
    private var batchActions: some View {
        Button("全选当前列表", systemImage: "checkmark.circle") { selection = Set(selectionRows.map(\.id)) }
        Button("标为已读", systemImage: "envelope.open") { batch { try mailbox.markRead($0, isRead: true) } }
        Button("标为未读", systemImage: "envelope.badge") { batch { try mailbox.markRead($0, isRead: false) } }
        Button("添加星标", systemImage: "star") { batch { try mailbox.setStarred($0, isStarred: true) } }
        Button("取消星标", systemImage: "star.slash") { batch { try mailbox.setStarred($0, isStarred: false) } }
        if let account = selectedRows.first?.accountId, selectedRows.allSatisfy({ $0.accountId == account }) {
            Button("移动到", systemImage: "folder") {
                mailbox.perform { showMove(try mailbox.listActionIDs(for: selectedRows), mailbox.moveDestinations(accountID: account)) }
            }
        }
        if !selectedRows.isEmpty, selectedRows.allSatisfy({ mailbox.supportsArchive(accountID: $0.accountId) }) {
            Button("归档", systemImage: "archivebox") { batch { mailbox.archive(messageIDs: $0) } }
                .disabled(mailbox.resolvingArchive)
        }
        if selectedRows.allSatisfy({ $0.snoozeWakeAt != nil }) {
            Button("提前唤醒", systemImage: "alarm") { batch { try mailbox.unsnooze($0) } }
        } else {
            Button("推迟…", systemImage: "clock") {
                mailbox.perform { showSnooze(try mailbox.listActionIDs(for: selectedRows)) }
            }
        }
        Button("移到废纸篓", systemImage: "trash", role: .destructive) { batch { try mailbox.trash($0) } }
    }

    private func batch(_ action: ([Int64]) throws -> Void) {
        mailbox.perform {
            let ids = try mailbox.listActionIDs(for: selectedRows)
            guard !ids.isEmpty else { return }
            try action(ids)
            clearSelection()
        }
    }

    private var filterTitle: String {
        switch mailbox.filter {
        case .unread: "未读"
        case .starred: "星标"
        case .withAttachments: "有附件"
        default: "全部邮件"
        }
    }

    private var filterBar: some View {
        HStack(spacing: MailTheme.Spacing.md) {
            if mailbox.isInbox {
                Picker("收件箱分类", selection: $mailbox.inboxFocus) {
                    Text("重点").tag(FfiFocusFilter.focused)
                    Text("其他").tag(FfiFocusFilter.other)
                }
                .pickerStyle(.segmented)
            } else if mailbox.sender != nil {
                Button("清除发件人筛选", systemImage: "xmark.circle") {
                    clearSelection()
                    mailbox.filterBySender(nil)
                }
            }
            if !mailbox.isInbox { Spacer(minLength: 0) }
            Menu {
                Picker("筛选邮件", selection: $mailbox.filter) {
                    Text("全部邮件").tag(MessageFilter.all)
                    Label("未读", systemImage: "envelope.badge").tag(MessageFilter.unread)
                    Label("星标", systemImage: "star").tag(MessageFilter.starred)
                    Label("有附件", systemImage: "paperclip").tag(MessageFilter.withAttachments)
                }
            } label: {
                HStack(spacing: MailTheme.Spacing.xs) {
                    Image(systemName: mailbox.filter == .all
                        ? "line.3.horizontal.decrease.circle" : "line.3.horizontal.decrease.circle.fill")
                    if !dynamicType.isAccessibilitySize {
                        Text(filterTitle).font(.subheadline.weight(.medium))
                    }
                }
                .frame(minWidth: 44, minHeight: 44)
                .contentShape(Rectangle())
            }
            .fixedSize(horizontal: true, vertical: false)
            .accessibilityLabel("筛选邮件")
            .accessibilityValue(filterTitle)
        }
        .padding(.horizontal, MailTheme.Spacing.lg)
        .onChange(of: mailbox.filter) { _, _ in clearSelection() }
        .onChange(of: mailbox.inboxFocus) { _, _ in clearSelection() }
    }

    private var messageList: some View {
        let accountName = mailbox.accounts.first { $0.id == mailbox.accountID }?.email
        let isOutbox = mailbox.sender == nil && mailbox.scope.role == "outbox"
        let isDrafts = mailbox.sender == nil && mailbox.scope.role == "drafts"
        return List {
            if let notice = mailbox.notice {
                HStack {
                    Text(notice)
                    Spacer()
                    Button("关闭提示", systemImage: "xmark") { mailbox.notice = nil }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.borderless)
                        .frame(minWidth: 44, minHeight: 44)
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
            if mailbox.messages.isEmpty && mailbox.drafts.isEmpty && mailbox.outbox.isEmpty && mailbox.loadingPage {
                ProgressView("正在加载…")
                    .frame(maxWidth: .infinity, minHeight: 88)
                    .listRowSeparator(.hidden)
            } else if isOutbox || isDrafts {
                Section(accountName ?? "所有邮箱") {
                    if isOutbox {
                        if mailbox.outbox.isEmpty { Text("发件箱为空").foregroundStyle(.secondary) }
                        ForEach(mailbox.outbox, id: \.id) { item in
                            PhoneOutboxRow(item: item, mailbox: mailbox) { sheet = .draft($0) }
                        }
                    } else {
                        if mailbox.drafts.isEmpty { Text("暂无草稿").foregroundStyle(.secondary) }
                        ForEach(mailbox.drafts, id: \.id) { draft in
                            Button { sheet = .draft(draft) } label: {
                                VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                                    Text(draft.input.subject.isEmpty ? "（无主题）" : draft.input.subject)
                                        .font(.headline)
                                    if let recipient = draft.input.to.first {
                                        Text(recipient.email).font(.subheadline).foregroundStyle(.secondary)
                                    }
                                }
                                .frame(minHeight: 44)
                                .foregroundStyle(.primary)
                            }
                        }
                    }
                }
            } else if mailbox.messages.isEmpty && mailbox.readError == nil {
                if mailbox.syncing {
                    ProgressView("正在同步邮件…").frame(maxWidth: .infinity, minHeight: 88)
                } else {
                    ContentUnavailableView {
                        Label(mailbox.filter == .all ? "暂无邮件" : "没有符合条件的邮件",
                              systemImage: MailFolderPresentation.iconName(forRole: mailbox.scope.role))
                    } actions: {
                        if mailbox.filter != .all {
                            Button("清除筛选") { mailbox.filter = .all }
                        }
                    }
                    .listRowSeparator(.hidden)
                }
            }
            ForEach(mailbox.dateSections, id: \.key) { section in
                Section(MailDateFormatter.sectionTitles[section.key]) {
                    messageRows(section.messages, grouped: mailbox.groupsThreads)
                }
            }
            if mailbox.hasMore { LoadOlderButton(mailbox: mailbox) }
        }
        .listStyle(.plain)
        .listSectionSpacing(.compact)
        .contentMargins(.top, 0, for: .scrollContent)
        .onScrollPhaseChange { _, phase in mailbox.setScrollingMessages(phase.isScrolling) }
        .onDisappear { mailbox.setScrollingMessages(false) }
        .refreshable { await mailbox.sync() }
    }

    private var searchList: some View {
        @Bindable var search = mailbox.search
        return List {
            Section {
                Picker("搜索范围", selection: $search.accountID) {
                    Text("所有邮箱").tag(nil as String?)
                    ForEach(mailbox.accounts, id: \.id) { account in
                        Text(account.email).tag(Optional(account.id))
                    }
                }
                Toggle("仅未读", isOn: $search.unreadOnly)
                Toggle("含附件", isOn: $search.hasAttachments)
            }
            if let notice = mailbox.notice {
                Text(notice).font(.footnote).foregroundStyle(.secondary)
            }
            messageRows(search.results, grouped: false, isSearchResult: true)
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
        .listStyle(.plain)
        .scrollDismissesKeyboard(.interactively)
    }

    private func searchWarning(_ warning: FfiRemoteSearchWarning) -> String {
        switch warning.kind {
        case .unsupportedCharset: "服务器不支持该搜索字符集，可以尝试英文关键词。"
        case .authRequired: "邮箱授权已失效，请重新授权。"
        case .networkOrTimeout, .other: warning.message
        }
    }

    @ViewBuilder
    private func messageRows(_ rows: [FfiMessageSummary], grouped: Bool, isSearchResult: Bool = false) -> some View {
        // Keep one row per ID so List can resolve identities without constructing every offscreen cell.
        if selecting {
            ForEach(rows, id: \.id) { message in
                Button {
                    if !selection.insert(message.id).inserted { selection.remove(message.id) }
                } label: {
                    HStack {
                        Image(systemName: selection.contains(message.id) ? "checkmark.circle.fill" : "circle")
                            .foregroundStyle(MailTheme.Colors.accent).accessibilityHidden(true)
                        rowLabel(message, grouped: grouped, isSearchResult: isSearchResult)
                    }
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(selection.contains(message.id) ? [.isSelected] : [])
            }
            .listRowInsets(EdgeInsets(top: 8, leading: 16, bottom: 8, trailing: 16))
        } else {
            ForEach(rows, id: \.id) { message in
                let actions = PhoneMailActions(mailbox: mailbox, message: message, grouped: grouped, move: showMove, snooze: showSnooze)
                NavigationLink(value: Destination.message(message)) {
                    rowLabel(message, grouped: grouped, isSearchResult: isSearchResult)
                }
                .contextMenu { actions }
                .swipeActions(edge: .leading) { actions.readButton.tint(MailTheme.Colors.accent) }
                .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                    actions.trashButton
                    actions.archiveButton.tint(MailTheme.Colors.accent)
                }
            }
            .listRowInsets(EdgeInsets(top: 8, leading: 16, bottom: 8, trailing: 16))
        }
    }

    private func rowLabel(_ message: FfiMessageSummary, grouped: Bool, isSearchResult: Bool) -> some View {
        let account = mailbox.accountID == nil || isSearchResult
            ? mailbox.accounts.first { $0.id == message.accountId } : nil
        return PhoneMessageRow(message: message, grouped: grouped, account: account)
            .equatable()
    }
}

private struct LoadOlderButton: View {
    let mailbox: PhoneMailbox

    var body: some View {
        Button(action: mailbox.loadMore) {
            HStack {
                if mailbox.loadingPage { ProgressView() }
                Text("加载更早邮件")
            }
            .frame(maxWidth: .infinity, minHeight: 44)
        }
        .disabled(mailbox.loadingPage)
    }
}

private struct PhoneMessageRow: View, Equatable {
    let message: FfiMessageSummary
    let grouped: Bool
    let account: FfiAccount?
    @Environment(\.dynamicTypeSize) private var dynamicType

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.message == rhs.message && lhs.grouped == rhs.grouped && lhs.account == rhs.account
    }

    var body: some View {
        let thread = grouped && message.threadCount > 1
        let unread = thread ? message.threadUnread : !message.isRead
        let starred = thread ? message.threadStarred : message.isStarred
        let hasAttachments = thread ? message.threadHasAttachments : message.hasAttachments
        let sender = message.fromName.isEmpty ? message.fromAddr : message.fromName
        let date = message.snoozeWakeAt.map { MailDateFormatter.wakeTimestamp(for: $0) }
            ?? MailDateFormatter.listTimestamp(for: message.receivedAt)
        let large = dynamicType.isAccessibilitySize
        HStack(alignment: .top, spacing: MailTheme.Spacing.md) {
            if !large {
                SenderAvatar(name: sender, email: message.fromAddr)
                    .overlay(alignment: .topTrailing) {
                        if unread {
                            Circle().fill(MailTheme.Colors.accent)
                                .frame(width: 9, height: 9)
                                .background(Circle().fill(Color(uiColor: .systemBackground)).padding(-2))
                        }
                    }
                    .accessibilityHidden(true)
            }
            VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                let layout = large ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout(alignment: .firstTextBaseline))
                layout {
                    Text(sender)
                        .font(.headline.weight(unread ? .semibold : .regular))
                        .lineLimit(large ? 2 : 1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    HStack(spacing: MailTheme.Spacing.xs) {
                        if large && unread {
                            Circle().fill(MailTheme.Colors.accent).frame(width: 9, height: 9).accessibilityHidden(true)
                        }
                        if starred {
                            Image(systemName: "star.fill").foregroundStyle(MailTheme.Colors.star).accessibilityLabel("已加星标")
                        }
                        if hasAttachments { Image(systemName: "paperclip").accessibilityLabel("含附件") }
                        if message.snoozeWakeAt != nil { Image(systemName: "clock").accessibilityLabel("已推迟") }
                        Text(date)
                    }
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: !large, vertical: true)
                }
                Text(message.displaySubject)
                    .font(.subheadline.weight(unread ? .semibold : .regular))
                    .lineLimit(large ? 3 : 2)
                if !message.snippet.isEmpty {
                    Text(message.snippet).font(.subheadline).foregroundStyle(.secondary).lineLimit(large ? 2 : 1)
                }
                if account != nil || thread {
                    HStack(spacing: MailTheme.Spacing.xs) {
                        if let account {
                            Circle().fill(Color(hex: account.colorHex) ?? .secondary)
                                .frame(width: 6, height: 6).accessibilityHidden(true)
                            Text(account.displayName.isEmpty ? account.email : account.displayName).lineLimit(1)
                        }
                        if thread {
                            Spacer(minLength: 0)
                            Image(systemName: "bubble.left.and.bubble.right").accessibilityHidden(true)
                            Text("\(message.threadCount) 封").fixedSize()
                        }
                    }
                    .font(.caption).foregroundStyle(.secondary)
                }
            }
        }
        .frame(minHeight: 44)
        .accessibilityElement(children: .combine)
        .accessibilityValue(unread ? "未读" : "已读")
    }
}

extension FfiMessageSummary {
    var displaySubject: String { subject.isEmpty ? "（无主题）" : subject }
}

struct PhoneMailActions: View {
    let mailbox: PhoneMailbox
    let message: FfiMessageSummary
    let grouped: Bool
    let move: ([Int64], [FfiFolder]) -> Void
    let snooze: ([Int64]) -> Void
    var changed: ((FfiMessageSummary) -> Void)?
    var hasUnread: Bool { grouped && message.threadCount > 1 ? message.threadUnread : !message.isRead }
    var starred: Bool { grouped && message.threadCount > 1 ? message.threadStarred : message.isStarred }

    var body: some View {
        Section(grouped && message.threadCount > 1 ? "当前文件夹中的会话" : "这封邮件") {
            readButton
            starButton
            Button("移动到", systemImage: "folder") {
                perform { ids in
                    move(ids, mailbox.moveDestinations(accountID: message.accountId, withinCurrentFolder: grouped))
                }
            }
            if message.snoozeWakeAt != nil {
                Button("提前唤醒", systemImage: "alarm") { perform { try mailbox.unsnooze($0) } }
            } else {
                Button("推迟…", systemImage: "clock") { perform(snooze) }
            }
            if grouped && mailbox.isInbox {
                Button(message.isFocused ? "移至其他" : "移至重点", systemImage: "tray") {
                    mailbox.perform {
                        try mailbox.engine?.setSenderFocusOverride(email: message.fromAddr, focused: !message.isFocused)
                        mailbox.reload()
                    }
                }
            }
            archiveButton
            trashButton
        }
    }

    var readButton: some View {
        Button(hasUnread ? "标为已读" : "标为未读", systemImage: hasUnread ? "envelope.open" : "envelope.badge") {
            perform { try mailbox.markRead($0, isRead: hasUnread) }
        }
    }

    var starButton: some View {
        Button(starred ? "取消星标" : "添加星标", systemImage: starred ? "star.fill" : "star") {
            perform { try mailbox.setStarred($0, isStarred: !starred) }
        }
    }

    @ViewBuilder
    var archiveButton: some View {
        if mailbox.supportsArchive(accountID: message.accountId) {
            Button("归档", systemImage: "archivebox") { perform { mailbox.archive(messageIDs: $0) } }
                .disabled(mailbox.resolvingArchive)
        }
    }

    var trashButton: some View {
        Button("移到废纸篓", systemImage: "trash", role: .destructive) { perform { try mailbox.trash($0) } }
    }

    private func perform(_ operation: ([Int64]) throws -> Void) {
        mailbox.perform {
            let ids = try grouped ? mailbox.listActionIDs(for: [message]) : [message.id]
            guard !ids.isEmpty else { return }
            try operation(ids)
            if let changed, let summary = try mailbox.engine?.messageSummary(messageId: message.id) { changed(summary) }
        }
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
