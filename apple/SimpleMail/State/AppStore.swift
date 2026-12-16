import AppKit
import Observation
import SimpleMailCore
import SwiftUI

enum ReadingTranslation {
    case idle, translating, translated(FfiTranslationOutcome), sameLanguage, failed(String)
    case languagePackMissing(source: String, target: String)
}

@MainActor @Observable
final class TranslationMemoryCache {
    private var entries: [Int64: ReadingTranslation] = [:]
    @ObservationIgnored private var recency: [Int64] = []

    var count: Int { entries.count }

    subscript(id: Int64) -> ReadingTranslation? {
        get {
            guard let entry = entries[id] else { return nil }
            touch(id)
            return entry
        }
        set {
            entries[id] = newValue
            if newValue != nil { touch(id) }
            else { recency.removeAll { $0 == id } }
            // If every entry is in flight, trim as soon as a translation finishes.
            while entries.count > 20, let oldest = recency.firstIndex(where: { id in
                if case .translating = entries[id] { return false }
                return true
            }) {
                entries[recency.remove(at: oldest)] = nil
            }
        }
    }

    func removeAll() {
        entries.removeAll()
        recency.removeAll()
    }

    private func touch(_ id: Int64) {
        recency.removeAll { $0 == id }
        recency.append(id)
    }
}

struct EmptyFolderPrompt {
    let targets: [(folder: FfiFolder, plan: EmptyFolderPlan)]
    let scope: String
    let skipped: [String]
    var count: UInt64 { targets.reduce(0) { $0 + $1.plan.count() } }
    var action: String {
        if count == 0 { return "更新本地列表" }
        return skipped.isEmpty ? "清空文件夹" : "仅清空已核对的账户"
    }
    var confirmation: String {
        let summary = count == 0
            ? "\(scope)在服务器上已为空。将移除本地列表中已失效的邮件记录。"
            : "将永久删除\(scope)中的 \(count) 封邮件。此操作无法撤销。"
        guard !skipped.isEmpty else { return summary }
        return summary + "\n\n以下账户无法核对，本次不会清空：\n" + skipped.joined(separator: "\n")
    }
}

private struct PendingRefreshFlags {
    var accounts = false
    var folders: Set<String> = []
    var favorites = false
    var drafts = false
    var outbox = false
    var messages: Mailbox?
}

struct Toast: Identifiable {
    var id = UUID()
    let text: String
}

struct ComposeWindowTarget: Codable, Hashable {
    let token: UUID
    let draftID: Int64
}

final class EventBridge: MailEventListener {
    let handle: @MainActor @Sendable (FfiMailEvent) -> Void

    init(handle: @escaping @MainActor @Sendable (FfiMailEvent) -> Void) {
        self.handle = handle
    }

    func onEvent(event: FfiMailEvent) {
        Task { @MainActor in handle(event) }
    }
}

@MainActor @Observable
final class AppStore {
    static let accountPalette = AccountColor.palette

    let incoming = IncomingCompose()
    let widget = WidgetCounts()
    let agentAccess = AgentAccess()
    var engine: SimpleMailEngine?
    var startupError: String?
    private(set) var accounts: [FfiAccount] = [] {
        didSet {
            accountColors = Dictionary(uniqueKeysWithValues: accounts.compactMap { account in
                Color(hex: account.colorHex).map { (account.id, $0) }
            })
            accountNames = Dictionary(uniqueKeysWithValues: accounts.map {
                ($0.id, $0.displayName.isEmpty ? $0.email : $0.displayName)
            })
        }
    }
    private(set) var accountColors: [String: Color] = [:]
    private(set) var accountNames: [String: String] = [:]
    private(set) var blockRemoteImages = true
    var proxies: [ProxyInput] = []
    var folders: [String: [FfiFolder]] = [:]
    var favorites: [FfiFolder] = []
    var counts = FfiUnifiedCounts(inbox: 0, drafts: 0, outbox: 0, archive: 0, sent: 0, trash: 0, junk: 0, snoozed: 0) {
        didSet { widget.refresh(engine, account: mailbox.accountID) }
    }
    var statuses: [String: FfiSyncStatus] = [:]
    var accountErrors: [String: String] = [:]
    private(set) var pendingSync: [String: FfiPendingSync] = [:]
    var syncingAccounts: [FfiAccount] {
        accounts.filter { !$0.syncPaused && statuses[$0.id] == .syncing }
    }
    var syncHelp: String {
        var lines = syncingAccounts.map { "正在同步：\(accountNames[$0.id] ?? $0.email)" }
        if lines.isEmpty { lines.append("立即同步所有账户 (⌘R)") }
        for account in accounts {
            guard let pending = pendingSync[account.id] else { continue }
            let status = pending.reason.map { "，\($0)" } ?? ""
            lines.append("\(accountNames[account.id] ?? account.email)：\(pending.count) 项待同步\(status)")
        }
        return lines.joined(separator: "\n")
    }

    private func refreshPendingSync(_ engine: SimpleMailEngine) throws {
        let updated = Dictionary(uniqueKeysWithValues: try engine.pendingSync().map { ($0.accountId, $0) })
        if pendingSync != updated { pendingSync = updated }
    }

    func retryPending(_ account: FfiAccount) {
        guard let engine, !account.syncPaused else { return }
        run {
            try engine.retryPending(accountId: account.id)
            showToast("已请求重试「\(accountNames[account.id] ?? account.email)」的待同步操作")
        }
    }

    var mailbox: Mailbox = .unified("inbox") {
        didSet {
            if mailbox == oldValue {
                if senderFilter != nil { clearSenderFilter() }
                return
            }
            if oldValue.accountID != mailbox.accountID {
                widget.clear()
                widget.refresh(engine, account: mailbox.accountID)
            }
            snoozePickerMessageIDs = []
            endSearch()
            resetListFilters(focus: mailbox.role == "inbox" ? .focused : .all)
            reloadMailbox()
        }
    }
    var focusFilter: FfiFocusFilter = .focused {
        didSet {
            if oldValue != focusFilter && !resettingListFilters { reloadMailbox() }
        }
    }
    var listFilter: MessageFilter = .all {
        didSet {
            if oldValue != listFilter && !resettingListFilters { reloadMailbox() }
        }
    }
    private(set) var senderFilter: (email: String, name: String)?
    var isViewingTrash: Bool {
        mailbox.role == "trash" && senderFilter == nil && !showingSearchResults
    }
    var groupedThreads: Bool { !showingSearchResults && groupsMailboxThreads }
    var showsAccountBadges: Bool {
        mailbox.showsAccountBadges || senderFilter != nil || (showingSearchResults && !searchCurrentAccountOnly)
    }
    private(set) var messages: [FfiMessageSummary] = []
    var loadingMessages: Bool { listTask != nil }
    private(set) var dateSections: [MessageDateSection] = []
    private(set) var olderMessagesAvailable = false
    var searchQuery = "" {
        didSet {
            guard oldValue != searchQuery else { return }
            if searchActive { restartSearch() }
            else if !searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { beginSearch() }
        }
    }
    private(set) var searchActive = false
    private(set) var showingSearchResults = false
    var searchUnreadOnly = false {
        didSet { if oldValue != searchUnreadOnly && searchActive { restartSearch() } }
    }
    var searchHasAttachments = false {
        didSet { if oldValue != searchHasAttachments && searchActive { restartSearch() } }
    }
    var searchCurrentAccountOnly = false {
        didSet { if oldValue != searchCurrentAccountOnly && searchActive { restartSearch() } }
    }
    private(set) var searchResults: [FfiMessageSummary] = []
    private(set) var searchCursor: MessagePageCursor?
    private(set) var searchHasMoreLocal = false
    private(set) var searchLocalLoading = false
    private(set) var remoteSearching = false
    private(set) var remoteSearchHasMore = false
    private(set) var remoteSearchFinished = false
    private(set) var remoteSearchWarnings: [FfiRemoteSearchWarning] = []
    private(set) var searchFocusTrigger = UUID()
    var visibleMessages: [FfiMessageSummary] { showingSearchResults ? searchResults : messages }
    var selectedMessages: [FfiMessageSummary] { visibleMessages.filter { selection.contains($0.id) } }
    var snoozePickerMessageIDs: [Int64] = []
    var pendingArchivePrompt: ArchivePrompt?
    var pendingEmptyFolderPrompt: EmptyFolderPrompt?
    private(set) var isEmptyingFolders = false
    private(set) var checkingFolders = false
    var canEmptyFolders: Bool {
        engine != nil && !isEmptyingFolders && !checkingFolders && !searchActive && senderFilter == nil && listFilter == .all
    }
    private(set) var selection: Set<Int64> = []
    private(set) var selectedAccountID: String?
    private(set) var detail: FfiMessageDetail?
    private(set) var detailIsRead = false
    private(set) var detailIsStarred = false
    private(set) var detailLoading = false
    private(set) var detailError: String?
    private(set) var threadMessages: [FfiMessageSummary] = []
    private(set) var activeThreadMessageID: Int64?
    var currentDetail: FfiMessageDetail? {
        guard selection.count == 1, !detailLoading, let detail,
              detail.summary.id == activeThreadMessageID else { return nil }
        return detail
    }
    let translations = TranslationMemoryCache()
    var drafts: [FfiDraft] = []
    var outbox: [FfiOutboxItem] = []
    var allOutbox: [FfiOutboxItem] = []
    var toast: Toast?
    var inlineCompose: ComposeDraftState?
    var composeWindows: [UUID: ComposeDraftState] = [:]
    var accountSheet = false
    var settingsTab = SettingsTab.accounts
    var editingAccount: FfiAccount?
    private(set) var isMainWindowVisible = true
    private(set) weak var mainWindow: NSWindow?
    @ObservationIgnored private let workspaceWindows = NSHashTable<NSWindow>.weakObjects()
    var openMain: (@MainActor () -> Void)? {
        didSet { routeNotificationClicksIfReady() }
    }
    var openCompose: (@MainActor (ComposeWindowTarget) -> Void)?
    private var expanded = UserDefaults.standard.dictionary(forKey: "mailboxExpansion") as? [String: Bool] ?? [:]
    private var toastQueue: [Toast] = []
    private var nextPageCursor: MessagePageCursor?
    @ObservationIgnored private var reconcileSelection: Set<Int64> = []
    private var lastMailbox: Mailbox?
    private var lastSelectedMessage: (id: Int64, account: String)?
    private var lastInlineDraftID: Int64?
    private var translationGeneration = 0
    private var pendingRefresh = PendingRefreshFlags()
    private var refreshTask: Task<Void, Never>?
    private var listTask: Task<Void, Never>?
    @ObservationIgnored private var pendingListRefresh = false
    @ObservationIgnored private var pendingOlderPage = false
    @ObservationIgnored private var listTaskLoadsOlder = false
    @ObservationIgnored private var scrollingMessages = false
    private var detailTask: Task<Void, Never>?
    @ObservationIgnored private var flagTask: Task<Void, Never>?
    @ObservationIgnored private var flagWrites = 0
    @ObservationIgnored private var searchTask: Task<Void, Never>?
    @ObservationIgnored private var remoteSearchTask: Task<Void, Never>?
    @ObservationIgnored private var removedSearchIDs: Set<Int64> = []
    @ObservationIgnored private var resettingListFilters = false
    private var toastTask: Task<Void, Never>?
    let accountSync = AccountSync()
    private var monitor: NetworkMonitor?
    private var opening = false

    var needsOnboarding: Bool { engine != nil && accounts.isEmpty }

    func start() async {
        guard engine == nil, !opening else { return }
        widget.clear()
        opening = true
        defer { opening = false }
        do {
            let support = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
                .appendingPathComponent("dev.wangjx.SimpleMail", isDirectory: true)
            try FileManager.default.createDirectory(at: support, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            let engine = try await SimpleMailEngine.open(
                dbPath: support.appendingPathComponent("mail.db").path,
                cacheDir: support.appendingPathComponent("cache", isDirectory: true).path,
                proxyResolver: SystemProxyBridge(), secretStore: KeychainSecretStore(),
                appleTranslator: AppleTranslationBridge(),
                notificationBridge: NotificationBridge.shared,
                eventListener: EventBridge { [weak self] event in self?.receive(event) }
            )
            await ComposeDraftState.pruneAttachmentCopies(support: support, engine: engine)
            self.engine = engine
            RemotePush.shared.connect(engine)
            accountSync.connect(engine: engine, support: support)
            monitor = NetworkMonitor(engine: engine, sync: accountSync)
            startupError = nil
            refreshGeneralSettings()
            refresh()
            routeNotificationClicksIfReady()
        } catch { startupError = message(for: error) }
    }

    @discardableResult
    func shutdown() async -> String? {
        let editing = ([inlineCompose].compactMap { $0 } + composeWindows.values).filter(\.active)
        guard !editing.contains(where: \.busy) else { return "邮件正在处理中，请稍后再退出。" }
        for draft in editing where !draft.persistLocally() {
            if draft === inlineCompose && !isMainWindowVisible { openMain?() }
            return "草稿未能保存。\(draft.status)"
        }
        agentAccess.stop()
        cancelListRefresh()
        monitor = nil
        await flagTask?.value
        await engine?.shutdown()
        return nil
    }

    func refresh() {
        guard let engine else { return }
        run {
            try refreshAccounts(engine)
            try refreshPendingSync(engine)
            proxies = try engine.listProxies()
            counts = try engine.unifiedCounts()
            allOutbox = try engine.listOutbox(accountId: nil)
            guard isMainWindowVisible else { return }
            folders = try Dictionary(uniqueKeysWithValues: accounts.map { ($0.id, try engine.listFolders(accountId: $0.id)) })
            favorites = try engine.listFavoriteFolders()
            if !fallbackFromMissingFolder() { refreshList() }
        }
    }

    private func refreshAccounts(_ engine: SimpleMailEngine) throws {
        let updatedAccounts = try engine.listAccounts()
        let active = Set(updatedAccounts.filter { !$0.syncPaused }.map(\.id))
        statuses = statuses.filter { active.contains($0.key) }
        accountErrors = accountErrors.filter { active.contains($0.key) }
        if accounts != updatedAccounts {
            if accounts.map(\.id) != updatedAccounts.map(\.id) { widget.clear() }
            accounts = updatedAccounts
            RemotePush.shared.accountsChanged()
        }
    }

    func refreshGeneralSettings() {
        if let settings = try? engine?.getGeneralSettings() { blockRemoteImages = settings.blockRemoteImages }
    }

    func attachWorkspaceWindow(_ window: NSWindow) {
        workspaceWindows.add(window)
        mainWindow = window
    }

    func detachWorkspaceWindow(_ window: NSWindow) {
        workspaceWindows.remove(window)
        if mainWindow === window { mainWindow = workspaceWindows.anyObject }
    }

    func workspaceWindowClosed(_ window: NSWindow) {
        detachWorkspaceWindow(window)
        if mainWindow == nil { enterTrayBackgroundMode() }
    }

    func enterTrayBackgroundMode() {
        guard isMainWindowVisible else { return }
        isMainWindowVisible = false
        cancelListRefresh()
        pendingRefresh = PendingRefreshFlags(outbox: pendingRefresh.outbox)
        if let draft = inlineCompose, !draft.busy {
            if draft.close() {
                lastInlineDraftID = draft.draftID
                inlineCompose = nil
            } else if !draft.status.isEmpty {
                showToast(draft.status)
            }
        }
        lastMailbox = mailbox
        lastSelectedMessage = if selection.count == 1, let id = selection.first, let account = selectedAccountID {
            (id, account)
        } else {
            nil
        }
        if searchActive { lastSelectedMessage = nil }
        endSearch()
        snoozePickerMessageIDs = []
        clearMailbox()
        clearTranslations()
        engine?.releaseMemory()
    }

    func restoreFromTrayBackgroundMode() {
        guard !isMainWindowVisible else { return }
        if let lastMailbox { mailbox = lastMailbox }
        isMainWindowVisible = true
        refresh()
        if let target = lastSelectedMessage, mailbox == lastMailbox {
            selection = [target.id]
            loadDetail(account: target.account, id: target.id)
        }
        if let id = lastInlineDraftID {
            run {
                if inlineCompose == nil { try openDraft(id: id) }
                lastInlineDraftID = nil
            }
        }
    }

    private func fallbackFromMissingFolder() -> Bool {
        let missing = switch mailbox {
        case let .folder(id, account, _): folders[account]?.contains(where: { $0.id == id }) != true
        case let .accountOutbox(account): !accounts.contains(where: { $0.id == account })
        case .unified: false
        }
        guard missing else { return false }
        mailbox = .unified("inbox")
        return true
    }

    private func resetListFilters(focus: FfiFocusFilter) {
        resettingListFilters = true
        senderFilter = nil
        focusFilter = focus
        listFilter = .all
        resettingListFilters = false
    }

    private func clearMailbox() {
        cancelListRefresh()
        scrollingMessages = false
        clearDetail()
        selection = []
        messages = []
        dateSections = []
        nextPageCursor = nil
        olderMessagesAvailable = false
        drafts = []
        outbox = []
    }

    private func reloadMailbox() {
        clearMailbox()
        refreshList()
    }

    func refreshList(older: Bool = false) {
        guard isMainWindowVisible, let engine, !older || nextPageCursor != nil else { return }
        run {
            switch senderFilter == nil ? mailbox.role : nil {
            case "drafts":
                if !older { drafts = try engine.listDrafts(accountId: mailbox.accountID) }
                if mailbox.accountID == nil { return }
            case "outbox":
                refreshOutbox()
                return
            default: break
            }
            refreshMessages(engine, older: older)
        }
    }

    private var mailboxListScope: MessageListScope? {
        if senderFilter != nil { return .unified(role: "all") }
        switch mailbox {
        case let .unified(role) where role != "drafts" && role != "outbox": return .unified(role: role)
        case let .folder(id, _, role) where role != "outbox": return .folder(folderId: id)
        default: return nil
        }
    }

    func setScrollingMessages(_ scrolling: Bool) {
        scrollingMessages = scrolling
        if !scrolling, pendingListRefresh, let engine { refreshMessages(engine) }
    }

    func loadOlderIfNeeded(appearing id: Int64) {
        guard isMainWindowVisible, !showingSearchResults, olderMessagesAvailable,
              messages.suffix(10).contains(where: { $0.id == id }) else { return }
        refreshList(older: true)
    }

    private func cancelListRefresh() {
        listTask?.cancel()
        listTask = nil
        pendingListRefresh = false
        pendingOlderPage = false
        reconcileSelection = []
    }

    private func refreshMessages(_ engine: SimpleMailEngine, older: Bool = false) {
        guard let scope = mailboxListScope else { return }
        guard listTask == nil else {
            // Rows near the end keep asking while their page loads; only a refresh defers a page.
            if !older { pendingListRefresh = true } else if !listTaskLoadsOlder { pendingOlderPage = true }
            return
        }
        let filter = FfiMessageListFilter(focus: focusFilter, unreadOnly: listFilter == .unread,
                                          starredOnly: listFilter == .starred, hasAttachments: listFilter == .withAttachments,
                                          senderAddr: senderFilter?.email, groupedThreads: groupsMailboxThreads)
        let previous = MessagePage(items: messages, nextCursor: nextPageCursor, hasMore: olderMessagesAvailable)
        if !older { pendingListRefresh = false }
        listTaskLoadsOlder = older
        listTask = Task {
            do {
                let (page, sections) = try await Self.readMessages(engine, scope: scope, filter: filter,
                                                                  previous: previous, older: older)
                try Task.checkCancellation()
                if let sections {
                    messages = page.items
                    dateSections = sections
                }
                nextPageCursor = page.nextCursor
                olderMessagesAvailable = page.hasMore
                // Moved messages leave the selection only once a complete refresh shows they are gone.
                if !older && !pendingListRefresh && !reconcileSelection.isEmpty {
                    if !showingSearchResults {
                        choose(selection.subtracting(reconcileSelection.subtracting(messages.map(\.id))))
                    }
                    reconcileSelection = []
                }
                if sections != nil, !detailLoading, threadMessages.isEmpty {
                    try refreshThread(engine)
                }
            } catch {
                guard !Task.isCancelled else { return }
                showToast(message(for: error))
            }
            listTask = nil
            if pendingListRefresh && !scrollingMessages {
                refreshMessages(engine)
            } else if pendingOlderPage {
                pendingOlderPage = false
                refreshList(older: true)
            }
        }
    }

    // Folder events carry no changed IDs, so a refresh rereads the whole loaded range off the main actor.
    @concurrent
    private static func readMessages(_ engine: SimpleMailEngine, scope: MessageListScope, filter: FfiMessageListFilter,
                                     previous: MessagePage, older: Bool) async throws -> (MessagePage, [MessageDateSection]?) {
        try Task.checkCancellation()
        let pageSize = 150
        let limit = older ? pageSize : max(previous.items.count, pageSize)
        var page = try engine.listMessagesPage(scope: scope, filter: filter, cursor: older ? previous.nextCursor : nil,
                                               limit: UInt32(limit))
        try Task.checkCancellation()
        if older {
            var ids = Set(previous.items.map(\.id))
            page.items = previous.items + page.items.filter { ids.insert($0.id).inserted }
        }
        return (page, page.items == previous.items ? nil : MailDateFormatter.sections(page.items))
    }

    private var groupsMailboxThreads: Bool {
        senderFilter != nil || !["drafts", "outbox", "snoozed"].contains(mailbox.role ?? "")
    }

    func listActionIDs(_ rows: [FfiMessageSummary]) throws -> [Int64] {
        let ids = rows.map(\.id)
        guard groupedThreads, rows.contains(where: { $0.threadCount > 1 }), let scope = mailboxListScope,
              let engine else { return ids }
        return try engine.threadMemberIds(messageIds: ids, scope: scope)
    }

    func withListActionIDs(_ rows: [FfiMessageSummary], _ action: ([Int64]) -> Void) {
        run {
            let ids = try listActionIDs(rows)
            if !ids.isEmpty { action(ids) }
        }
    }

    func filterBySender(email: String, name: String) {
        guard !email.isEmpty else { return }
        endSearch()
        resetListFilters(focus: .all)
        senderFilter = (email, name)
        reloadMailbox()
    }

    func clearSenderFilter() {
        resetListFilters(focus: mailbox.role == "inbox" ? .focused : .all)
        reloadMailbox()
    }

    func beginSearch() {
        guard !searchActive else { return }
        searchActive = true
        restartSearch()
    }

    func focusSearch() {
        beginSearch()
        searchFocusTrigger = UUID()
    }

    func endSearch() {
        guard searchActive else { return }
        searchActive = false
        searchQuery = ""
        searchUnreadOnly = false
        searchHasAttachments = false
        searchCurrentAccountOnly = false
        restartSearch()
    }

    private func restartSearch() {
        searchTask?.cancel()
        searchTask = nil
        remoteSearchTask?.cancel()
        remoteSearchTask = nil
        removedSearchIDs = []
        searchCursor = nil
        searchHasMoreLocal = false
        searchLocalLoading = false
        remoteSearching = false
        remoteSearchHasMore = false
        remoteSearchFinished = false
        remoteSearchWarnings = []
        if searchActive, !searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            showingSearchResults = true
            searchResults = []
            choose([])
            loadLocalSearch(older: false)
        } else if showingSearchResults {
            showingSearchResults = false
            searchResults = []
            choose(selection.intersection(messages.map(\.id)))
        }
    }

    func loadLocalSearch(older: Bool = true) {
        let query = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard searchActive, !query.isEmpty, !searchLocalLoading, let engine,
              !older || searchCursor != nil else { return }
        let account = searchCurrentAccountOnly ? mailbox.accountID : nil
        let unread = searchUnreadOnly
        let attachments = searchHasAttachments
        let cursor = older ? searchCursor : nil
        searchLocalLoading = true
        searchTask = Task {
            do {
                if !older { try await Task.sleep(for: .milliseconds(120)) }
                try Task.checkCancellation()
                let worker = Task.detached(priority: .userInitiated) {
                    try Task.checkCancellation()
                    return try engine.searchLocal(query: query, accountId: account, unreadOnly: unread,
                                                  hasAttachments: attachments, limit: 150, cursor: cursor)
                }
                let page = try await withTaskCancellationHandler { try await worker.value } onCancel: { worker.cancel() }
                guard !Task.isCancelled else { return }
                mergeSearchResults(page.items, replacing: !older)
                showingSearchResults = true
                if !older { choose(selection.intersection(searchResults.map(\.id))) }
                searchCursor = page.nextCursor
                searchHasMoreLocal = page.hasMore
            } catch {
                guard !Task.isCancelled else { return }
                showToast(message(for: error))
            }
            searchLocalLoading = false
            searchTask = nil
        }
    }

    func loadRemoteSearch() {
        let query = searchQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        guard showingSearchResults, !query.isEmpty, !searchLocalLoading, !remoteSearching, let engine else { return }
        let account = searchCurrentAccountOnly ? mailbox.accountID : nil
        let unread = searchUnreadOnly
        let attachments = searchHasAttachments
        remoteSearching = true
        remoteSearchTask = Task {
            do {
                let page = try await engine.searchRemote(query: query, accountId: account)
                guard !Task.isCancelled else { return }
                mergeSearchResults(page.matches.filter { (!unread || !$0.isRead) && (!attachments || $0.hasAttachments) })
                remoteSearchWarnings = page.warnings
                remoteSearchHasMore = page.hasMore
                remoteSearchFinished = !page.hasMore && page.warnings.isEmpty
            } catch {
                guard !Task.isCancelled else { return }
                showToast("服务器搜索失败。\(message(for: error))")
            }
            remoteSearching = false
            remoteSearchTask = nil
        }
    }

    private func mergeSearchResults(_ incoming: [FfiMessageSummary], replacing: Bool = false) {
        var results = replacing ? [:] : Dictionary(uniqueKeysWithValues: searchResults.map { ($0.id, $0) })
        for summary in incoming where !removedSearchIDs.contains(summary.id) { results[summary.id] = summary }
        let ordered = results.values.sorted { ($0.receivedAt, $0.id) > ($1.receivedAt, $1.id) }
        if searchResults != ordered { searchResults = ordered }
    }

    private func didMoveMessages(_ ids: [Int64]) {
        guard showingSearchResults else {
            reconcileSelection.formUnion(selection.intersection(ids))
            return
        }
        let removed = Set(ids)
        removedSearchIDs.formUnion(removed)
        searchResults.removeAll { removed.contains($0.id) }
        choose(selection.subtracting(removed))
    }

    private func refreshOutbox() {
        outbox = mailbox.accountID.map { id in allOutbox.filter { $0.accountId == id } } ?? allOutbox
    }

    func rebuildDateSections() {
        dateSections = MailDateFormatter.sections(messages)
    }

    func receive(_ event: FfiMailEvent) {
        switch event {
        case .accountsUpdated:
            widget.clear()
            accountSync.accountsChanged()
            pendingRefresh.accounts = true
        case let .syncStatusChanged(id, status):
            statuses[id] = status
            if status == .idle { accountErrors[id] = nil }
            return
        case let .accountAuthError(id, message):
            accountErrors[id] = message
            return
        case let .toast(_, message):
            showToast(message)
            return
        case let .outboxFailed(_, _, message):
            showToast(message)
            pendingRefresh.outbox = true
        case .outboxUpdated, .outboxSent:
            pendingRefresh.outbox = true
        case .draftsUpdated:
            pendingRefresh.drafts = true
        case let .foldersUpdated(account):
            guard accounts.contains(where: { $0.id == account }) else { return }
            if isMainWindowVisible {
                queueMessageRefresh(account: account, folderIDs: [])
                pendingRefresh.favorites = true
            }
        case let .messagesUpdated(account, folderIDs):
            queueMessageRefresh(account: account, folderIDs: folderIDs)
        case let .newMessages(account, _):
            queueMessageRefresh(account: account, folderIDs: [])
        }
        if refreshTask == nil {
            refreshTask = Task {
                try? await Task.sleep(for: .milliseconds(80))
                refreshTask = nil
                applyPendingRefresh()
            }
        }
    }

    private func queueMessageRefresh(account: String, folderIDs: [Int64]) {
        guard isMainWindowVisible else { return }
        pendingRefresh.folders.insert(account)
        if favorites.contains(where: { $0.accountId == account }) { pendingRefresh.favorites = true }
        if senderFilter != nil || mailbox == .unified("snoozed") {
            pendingRefresh.messages = mailbox
            return
        }
        switch mailbox {
        case let .unified(role):
            if !folderIDs.isEmpty, let accountFolders = folders[account], !accountFolders.isEmpty,
               !accountFolders.contains(where: { $0.role == role && folderIDs.contains($0.id) }) { return }
            pendingRefresh.messages = mailbox
        case let .folder(id, owner, _) where owner == account && (folderIDs.isEmpty || folderIDs.contains(id)):
            pendingRefresh.messages = mailbox
        default: break
        }
    }

    private func applyPendingRefresh() {
        let pending = pendingRefresh
        pendingRefresh = PendingRefreshFlags()
        guard let engine else { return }
        if pending.accounts { run { try refreshAccounts(engine) } }
        run { try refreshPendingSync(engine) }
        run { counts = try engine.unifiedCounts() }
        if pending.outbox { run { allOutbox = try engine.listOutbox(accountId: nil) } }
        guard isMainWindowVisible else { return }
        for id in pending.folders where accounts.contains(where: { $0.id == id }) {
            run {
                let updated = try engine.listFolders(accountId: id)
                if folders[id] != updated { folders[id] = updated }
                if mailbox.accountID == id { _ = fallbackFromMissingFolder() }
            }
        }
        if pending.favorites { run { favorites = try engine.listFavoriteFolders() } }
        if pending.drafts && mailbox.role == "drafts" { run { drafts = try engine.listDrafts(accountId: mailbox.accountID) } }
        if pending.outbox && mailbox.role == "outbox" { refreshOutbox() }
        if pending.messages == mailbox || (pending.drafts && mailbox.role == "drafts" && mailbox.accountID != nil) {
            if scrollingMessages { pendingListRefresh = true }
            else { refreshMessages(engine) }
        }
        if let detail, pending.folders.contains(detail.summary.accountId) {
            run {
                try updateDetailFlags(engine, id: detail.summary.id)
                if !threadMessages.isEmpty { try refreshThread(engine) }
            }
        }
    }

    func isExpanded(_ key: String) -> Bool { expanded[key] ?? (key != "favorites") }

    func setExpanded(_ key: String, _ value: Bool) {
        expanded[key] = value
        UserDefaults.standard.set(expanded, forKey: "mailboxExpansion")
    }

    func stepSelection(_ step: Int) {
        let messages = visibleMessages
        let current = messages.firstIndex { selection.contains($0.id) } ?? (step > 0 ? -1 : messages.count)
        let next = current + step
        if messages.indices.contains(next) { choose([messages[next].id]) }
    }

    func choose(_ ids: Set<Int64>) {
        guard isMainWindowVisible, ids != selection else { return }
        selection = ids
        guard ids.count == 1, let id = ids.first, let message = visibleMessages.first(where: { $0.id == id }) else {
            clearDetail()
            return
        }
        loadDetail(account: message.accountId, id: id, preferUnread: true)
    }

    private func clearDetail() {
        detailTask?.cancel()
        detailTask = nil
        selectedAccountID = nil
        detail = nil
        threadMessages = []
        activeThreadMessageID = nil
        detailError = nil
        detailLoading = false
    }

    func expandThreadMessage(_ summary: FfiMessageSummary) {
        guard threadMessages.contains(where: { $0.id == summary.id }), activeThreadMessageID != summary.id else { return }
        loadDetail(account: summary.accountId, id: summary.id, expanding: true)
    }

    private func threadCount(_ id: Int64) -> UInt32 {
        messages.first(where: { $0.id == id })?.threadCount ?? 0
    }

    private func refreshThread(_ engine: SimpleMailEngine) throws {
        guard let detail, let anchor = selection.first, groupedThreads,
              !threadMessages.isEmpty || threadCount(anchor) > 1 else { return }
        let updated = try engine.listThreadMessages(messageId: anchor)
        if updated.contains(where: { $0.id == detail.summary.id }), threadMessages != updated {
            threadMessages = updated
        }
    }

    func loadDetail(account: String, id: Int64, expanding: Bool = false, preferUnread: Bool = false) {
        guard isMainWindowVisible, let engine else { return }
        detailTask?.cancel()
        let originalSelection = selection
        selectedAccountID = account
        activeThreadMessageID = id
        detailLoading = true
        detailError = nil
        detailTask = Task {
            do {
                guard !Task.isCancelled else { return }
                let listedCount = threadCount(id)
                // A directly opened notification may not be in the paged list.
                let conversation = !expanding && groupedThreads && listedCount != 1
                    ? (try? engine.listThreadMessages(messageId: id)) ?? [] : []
                let activeID = preferUnread ? conversation.first(where: { !$0.isRead })?.id ?? id : id
                activeThreadMessageID = activeID
                let loaded = try await engine.loadMessageDetail(accountId: account, messageId: activeID)
                guard !Task.isCancelled, selection == originalSelection else { return }
                if !expanding { threadMessages = conversation }
                detail = loaded
                detailIsRead = loaded.summary.isRead
                detailIsStarred = loaded.summary.isStarred
                run {
                    try updateDetailFlags(engine, id: activeID)
                    if !expanding && listedCount == 1 { try refreshThread(engine) }
                }
                if !detailIsRead { markRead([activeID], isRead: true) }
            } catch {
                guard !Task.isCancelled, selection == originalSelection else { return }
                if expanding {
                    activeThreadMessageID = detail?.summary.id
                    showToast(message(for: error))
                } else {
                    detail = nil
                    threadMessages = []
                    detailError = message(for: error)
                }
            }
            detailLoading = false
            detailTask = nil
        }
    }

    private func updateDetailFlags(_ engine: SimpleMailEngine, id: Int64) throws {
        guard let summary = try engine.messageSummary(messageId: id) else { return }
        if detailIsRead != summary.isRead { detailIsRead = summary.isRead }
        if detailIsStarred != summary.isStarred { detailIsStarred = summary.isStarred }
        if detail?.summary.snoozeWakeAt != summary.snoozeWakeAt || detail?.summary.isFocused != summary.isFocused {
            detail?.summary.snoozeWakeAt = summary.snoozeWakeAt
            detail?.summary.isFocused = summary.isFocused
        }
    }

    func markRead(_ ids: [Int64], isRead: Bool) {
        updateFlags(ids, read: true, value: isRead)
    }

    func setStarred(_ ids: [Int64], isStarred: Bool) {
        updateFlags(ids, read: false, value: isStarred)
    }

    private func updateFlags(_ ids: [Int64], read: Bool, value: Bool) {
        guard let engine, !ids.isEmpty else { return }
        let write: @Sendable () throws -> Void = {
            if read { try engine.markMessagesRead(messageIds: ids, isRead: value) }
            else { try engine.setMessagesStarred(messageIds: ids, isStarred: value) }
        }
        func apply() {
            let changed = Set(ids)
            if let id = detail?.summary.id, changed.contains(id) {
                if read { detailIsRead = value } else { detailIsStarred = value }
            }
            if read && value && searchUnreadOnly {
                removedSearchIDs.formUnion(changed)
                searchResults.removeAll { changed.contains($0.id) }
                // Keep the message that was just opened readable after automatic marking.
                if selection.count > 1 { choose(selection.subtracting(changed)) }
            } else {
                if read && searchUnreadOnly && !changed.isDisjoint(with: removedSearchIDs) {
                    restartSearch()
                    return
                }
                for index in searchResults.indices where changed.contains(searchResults[index].id) {
                    if read { searchResults[index].isRead = value }
                    else { searchResults[index].isStarred = value }
                }
            }
        }
        if ids.count == 1 && flagTask == nil {
            run {
                try write()
                apply()
            }
            return
        }
        enqueueFlagWrite(write, apply: apply)
    }

    func markFolderAllRead(_ folderID: Int64) {
        guard let engine else { return }
        enqueueFlagWrite({ try engine.markFolderAllRead(folderId: folderID) }) {
            if self.showingSearchResults { self.restartSearch() }
        }
    }

    private func enqueueFlagWrite(_ write: @escaping @Sendable () throws -> Void,
                                  apply: @escaping @MainActor () -> Void) {
        // Serialize rapid toggles so the most recent intent wins even across batches.
        let previous = flagTask
        flagWrites += 1
        flagTask = Task {
            defer {
                flagWrites -= 1
                if flagWrites == 0 { flagTask = nil }
            }
            await previous?.value
            do {
                try await Task.detached(priority: .userInitiated, operation: write).value
                apply()
            } catch { showToast(message(for: error)) }
        }
    }

    func showNotification(account: String, message: Int64, outbox: Bool) {
        openMain?()
        guard closeInline() else { return }
        endSearch()
        if senderFilter != nil { clearSenderFilter() }
        if outbox {
            mailbox = .unified("outbox")
            return
        }
        mailbox = .unified("inbox")
        selection = [message]
        loadDetail(account: account, id: message)
    }

    private func routeNotificationClicksIfReady() {
        guard engine != nil, openMain != nil else { return }
        NotificationBridge.shared.routeClicks { [weak self] account, message, outbox in
            self?.showNotification(account: account, message: message, outbox: outbox)
        }
    }

    func clearTranslations() {
        translationGeneration += 1
        translations.removeAll()
    }

    func translate(_ detail: FfiMessageDetail) {
        guard isMainWindowVisible, let engine else { return }
        let id = detail.summary.id
        switch translations[id] ?? .idle {
        case .translated:
            translations[id] = .idle
        case .translating, .sameLanguage:
            break
        case .idle, .failed, .languagePackMissing:
            translations[id] = .translating
            let generation = translationGeneration
            Task {
                do {
                    let result = try await engine.translateMessage(accountId: detail.summary.accountId, messageId: id)
                    guard generation == translationGeneration else { return }
                    switch result {
                    case .alreadyTargetLanguage: translations[id] = .sameLanguage
                    case .translated: translations[id] = .translated(result)
                    }
                } catch MailError.LanguagePackMissing(let source, let target) {
                    if generation == translationGeneration { translations[id] = .languagePackMissing(source: source, target: target) }
                } catch {
                    if generation == translationGeneration { translations[id] = .failed(message(for: error)) }
                }
            }
        }
    }

    func showToast(_ text: String) {
        toastQueue.append(Toast(text: text))
        guard toastTask == nil else { return }
        toastTask = Task {
            while !toastQueue.isEmpty {
                toast = toastQueue.removeFirst()
                try? await Task.sleep(for: .seconds(4))
                toast = nil
            }
            toastTask = nil
        }
    }

    func run(_ operation: () throws -> Void) {
        do { try operation() } catch { showToast(message(for: error)) }
    }

    func perform(_ operation: @escaping @MainActor () async throws -> Void) {
        Task {
            do { try await operation() } catch { showToast(message(for: error)) }
        }
    }

    func addAccount(editing: FfiAccount? = nil) {
        editingAccount = editing
        accountSheet = true
    }

    func supportsArchive(_ account: String) -> Bool {
        accounts.contains { $0.id == account && $0.archiveMode != "disabled" }
    }

    func setArchiveMode(_ mode: String, accountID: String) {
        guard let engine else { return }
        perform {
            try await engine.setAccountArchiveMode(accountId: accountID, mode: mode)
            try self.refreshAccounts(engine)
        }
    }

    func archive(ids: [Int64]) {
        guard !ids.isEmpty, let engine else { return }
        do {
            try engine.archiveMessages(messageIds: ids)
            didMoveMessages(ids)
        } catch MailError.ArchiveFolderMissing(let accountID) {
            pendingArchivePrompt = (accountID, accountNames[accountID] ?? accountID, ids)
        } catch {
            showToast(message(for: error))
        }
    }

    func trash(ids: [Int64]) {
        guard !isViewingTrash, !ids.isEmpty, let engine else { return }
        run {
            try engine.trashMessages(messageIds: ids)
            didMoveMessages(ids)
        }
    }

    func requestEmptyFolder(_ target: Mailbox) {
        guard canEmptyFolders, let engine else { return }
        let candidates: [FfiFolder]
        let scope: String
        switch target {
        case .unified("trash"):
            let trashFolders = accounts.flatMap { account in
                folders[account.id, default: []].filter { $0.role == "trash" }
            }
            guard !trashFolders.isEmpty else {
                showToast("尚未找到已删除邮件文件夹")
                return
            }
            candidates = trashFolders
            scope = "所有账户的「已删除邮件」"
        case let .folder(id, accountID, _):
            guard let folder = folders[accountID]?.first(where: { $0.id == id }),
                  folder.role == "trash" || folder.role == "junk" else { return }
            let name = MailFolderPresentation.folderTitle(folder, accounts: accounts)
            let accountName = accountNames[accountID] ?? accountID
            candidates = [folder]
            scope = "「\(accountName)」的「\(name)」"
        default:
            return
        }
        let original = mailbox
        checkingFolders = true
        Task {
            defer { checkingFolders = false }
            var targets: [(folder: FfiFolder, plan: EmptyFolderPlan)] = []
            var skipped: [String] = []
            await withTaskGroup(of: (FfiFolder, Result<EmptyFolderPlan, Error>).self) { group in
                for folder in candidates {
                    group.addTask {
                        do { return (folder, .success(try await engine.previewEmptyFolder(target: folder))) }
                        catch { return (folder, .failure(error)) }
                    }
                }
                for await (folder, result) in group {
                    switch result {
                    case .success(let plan):
                        if plan.count() > 0 || folder.total > 0 { targets.append((folder, plan)) }
                    case .failure(let error):
                        let name = accountNames[folder.accountId] ?? folder.name
                        skipped.append("「\(name)」\(message(for: error))")
                    }
                }
            }
            guard isMainWindowVisible, mailbox == original, !searchActive, senderFilter == nil, listFilter == .all else { return }
            guard !targets.isEmpty else {
                showToast(skipped.isEmpty ? "服务器上的文件夹已为空" : "无法核对邮件数量，未执行清空。\(skipped.joined(separator: "\n"))")
                return
            }
            targets.sort { $0.folder.id < $1.folder.id }
            let confirmedScope: String
            if skipped.isEmpty {
                confirmedScope = scope
            } else {
                let names = targets.map { accountNames[$0.folder.accountId] ?? $0.folder.name }
                confirmedScope = "「\(names.joined(separator: "」、「"))」的「已删除邮件」"
            }
            pendingEmptyFolderPrompt = EmptyFolderPrompt(targets: targets, scope: confirmedScope, skipped: skipped.sorted())
        }
    }

    func emptyFolders(_ prompt: EmptyFolderPrompt) {
        guard canEmptyFolders, let engine else { return }
        isEmptyingFolders = true
        perform {
            await self.flagTask?.value
            var failures: [String] = []
            for (folder, plan) in prompt.targets {
                do {
                    try await engine.emptyConfirmedFolder(plan: plan)
                } catch {
                    let account = self.accountNames[folder.accountId] ?? folder.accountId
                    failures.append("「\(account)」清空失败（\(message(for: error))）")
                }
            }
            self.isEmptyingFolders = false
            if !self.showingSearchResults, self.senderFilter == nil,
               self.mailbox.role == "trash" || self.mailbox.role == "junk" {
                self.reconcileSelection = self.selection
            }
            self.refresh()
            self.showToast(failures.isEmpty ? "已清空\(prompt.scope)" : failures.joined(separator: "\n"))
        }
    }

    @discardableResult
    func move(ids: [Int64], to folderID: Int64) -> Bool {
        guard !ids.isEmpty, let engine else { return false }
        do {
            try engine.moveMessages(messageIds: ids, toFolderId: folderID)
            didMoveMessages(ids)
            return true
        } catch {
            showToast(message(for: error))
            return false
        }
    }

    func restoreToInbox(_ messages: [FfiMessageSummary]) {
        guard isViewingTrash, !isEmptyingFolders else { return }
        var moved: Set<Int64> = []
        for (accountID, rows) in Dictionary(grouping: messages, by: \.accountId) {
            guard let inbox = folders[accountID]?.first(where: { $0.role == "inbox" }) else {
                let name = accountNames[accountID] ?? accountID
                showToast("找不到「\(name)」的收件箱")
                continue
            }
            withListActionIDs(rows) { ids in
                if move(ids: ids, to: inbox.id) { moved.formUnion(ids) }
            }
        }
        guard !moved.isEmpty else { return }
        refreshList()
        choose(selection.subtracting(moved))
    }

    func confirmCreateArchiveFolder(_ prompt: ArchivePrompt) {
        resolveArchivePrompt(prompt, create: true)
    }

    func confirmDisableArchive(_ prompt: ArchivePrompt) {
        resolveArchivePrompt(prompt, create: false)
    }

    private func resolveArchivePrompt(_ prompt: ArchivePrompt, create: Bool) {
        guard let engine else { return }
        perform {
            var accountMessages: [Int64] = []
            var remaining: [Int64] = []
            for id in prompt.messageIDs {
                guard let summary = try engine.messageSummary(messageId: id) else { continue }
                if summary.accountId == prompt.accountID { accountMessages.append(id) }
                else { remaining.append(id) }
            }
            defer {
                self.refresh()
                self.archive(ids: remaining)
            }
            if create {
                try await engine.createArchiveAndArchive(accountId: prompt.accountID, messageIds: accountMessages)
                self.didMoveMessages(accountMessages)
            } else {
                try await engine.disableArchive(accountId: prompt.accountID)
                self.showToast("已为该账户禁用存档")
            }
        }
    }

    func snooze(messageIDs: [Int64], wakeAt: Int64) {
        guard !isEmptyingFolders else { showToast("正在清空文件夹，请稍后重试"); return }
        guard let engine, !messageIDs.isEmpty else { return }
        run {
            try engine.snoozeMessages(messageIds: messageIDs, wakeAt: wakeAt)
            didMoveMessages(messageIDs)
            try refreshAfterSnooze(engine, ids: messageIDs)
        }
    }

    func unsnooze(messageIDs: [Int64]) {
        guard !isEmptyingFolders else { showToast("正在清空文件夹，请稍后重试"); return }
        guard let engine, !messageIDs.isEmpty else { return }
        run {
            try engine.unsnoozeMessages(messageIds: messageIDs)
            try refreshAfterSnooze(engine, ids: messageIDs)
        }
    }

    private func refreshAfterSnooze(_ engine: SimpleMailEngine, ids: [Int64]) throws {
        counts = try engine.unifiedCounts()
        if !showingSearchResults && mailbox.role == "snoozed" {
            reconcileSelection.formUnion(selection.intersection(ids))
        }
        refreshList()
        if let id = detail?.summary.id, ids.contains(id) { try updateDetailFlags(engine, id: id) }
        for index in searchResults.indices where ids.contains(searchResults[index].id) {
            searchResults[index].snoozeWakeAt = try engine.messageSummary(messageId: searchResults[index].id)?.snoozeWakeAt
        }
    }

    func setSenderFocusOverride(email: String, focused: Bool) {
        guard let engine else { return }
        run {
            try engine.setSenderFocusOverride(email: email, focused: focused)
            if detail?.summary.fromAddr.caseInsensitiveCompare(email) == .orderedSame {
                detail?.senderFocusOverride = focused
                detail?.summary.isFocused = focused
            }
            for index in searchResults.indices where searchResults[index].fromAddr.caseInsensitiveCompare(email) == .orderedSame {
                searchResults[index].isFocused = focused
            }
        }
    }

    func setSenderBlocked(email: String, blocked: Bool) {
        guard let engine else { return }
        run {
            try engine.setSenderBlocked(email: email, blocked: blocked)
            if detail?.summary.fromAddr.caseInsensitiveCompare(email) == .orderedSame {
                detail?.senderBlocked = blocked
            }
        }
    }

    func newMail() {
        guard let account = accounts.first(where: { $0.id == mailbox.accountID }) ?? accounts.first else {
            addAccount()
            return
        }
        guard closeInline() else { return }
        inlineCompose = ComposeDraftState(store: self, account: account)
    }

    func respond(to detail: FfiMessageDetail, mode: ReplyMode) {
        guard let account = accounts.first(where: { $0.id == detail.summary.accountId }) else { return }
        guard closeInline() else { return }
        inlineCompose = ComposeDraftState(store: self, account: account, replyingTo: detail, mode: mode)
    }

    func openDraft(_ draft: FfiDraft, preservingInline: Bool = false) {
        run { try openDraft(id: draft.id, preservingInline: preservingInline) }
    }

    private func openDraft(id: Int64, preservingInline: Bool = false) throws {
        if let existing = composeWindows.first(where: { $0.value.draftID == id }) {
            openCompose?(ComposeWindowTarget(token: existing.key, draftID: id))
            return
        }
        if inlineCompose?.draftID == id { return }
        let editing = try ComposeDraftState(store: self, draftID: id)
        if preservingInline, inlineCompose != nil {
            guard let openCompose else { showToast("已保存到草稿箱"); return }
            composeWindows[editing.token] = editing
            openCompose(ComposeWindowTarget(token: editing.token, draftID: id))
        } else if closeInline() {
            inlineCompose = editing
        }
    }

    func restoreComposeWindow(_ target: ComposeWindowTarget) throws {
        guard composeWindows[target.token] == nil else { return }
        composeWindows[target.token] = try ComposeDraftState(store: self, draftID: target.draftID)
    }

    @discardableResult
    func closeInline() -> Bool {
        guard let draft = inlineCompose else { return true }
        guard draft.close() else {
            if !draft.status.isEmpty { showToast(draft.status) }
            return false
        }
        inlineCompose = nil
        return true
    }

    func recall(_ item: FfiOutboxItem) {
        perform {
            guard let engine = self.engine, let id = try await engine.recallOutbox(outboxId: item.id) else { return }
            defer { self.refresh() }
            try self.openDraft(id: id, preservingInline: true)
        }
    }
}

func message(for error: any Error) -> String {
    if let error = error as? MailError {
        switch error {
        case let .Failed(message): return message
        case let .LanguagePackMissing(source, target): return "需要下载语言包（\(languageName(source)) → \(languageName(target))）"
        case .ArchiveFolderMissing: return "请先创建存档文件夹，或为此账户禁用存档"
        case .ArchiveDisabled: return "此账户已禁用存档"
        }
    }
    return error.localizedDescription
}
