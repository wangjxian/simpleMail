import AppKit
import Observation
import SimpleMailCore
import SwiftUI

enum Mailbox: Hashable {
    case unified(String)
    case folder(Int64, String, String?)
    case accountOutbox(String)

    var accountID: String? {
        switch self {
        case let .folder(_, account, _), let .accountOutbox(account): account
        case .unified: nil
        }
    }

    var showsAccountBadges: Bool { accountID == nil }

    var role: String? {
        switch self {
        case let .unified(role), let .folder(_, _, role?): role
        case .accountOutbox: "outbox"
        case .folder: nil
        }
    }
}

enum ReadingTranslation {
    case idle, translating, translated(FfiTranslationOutcome), sameLanguage, failed(String)
    case languagePackMissing(source: String, target: String)
}

func languageName(_ code: String) -> String {
    Locale(identifier: "zh-Hans").localizedString(forIdentifier: code) ?? code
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

struct MessageDateSection {
    let key: Int
    let messages: [FfiMessageSummary]
}

private struct PendingRefreshFlags {
    var folders: Set<String> = []
    var favorites = false
    var drafts = false
    var outbox = false
    var messages: Mailbox?
}

extension Color {
    init?(hex: String) {
        let bytes = hex.utf8
        guard bytes.count == 7, bytes.first == 35,
              bytes.dropFirst().allSatisfy({ (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0) }),
              let rgb = UInt32(hex.dropFirst(), radix: 16) else { return nil }
        self.init(red: Double(rgb >> 16) / 255, green: Double((rgb >> 8) & 255) / 255, blue: Double(rgb & 255) / 255)
    }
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
    static let accountPalette = ["#2563EB", "#DC2626", "#D97706", "#059669", "#7C3AED", "#DB2777", "#0891B2", "#4F46E5"]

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
    var counts = FfiUnifiedCounts(inbox: 0, drafts: 0, outbox: 0, archive: 0, sent: 0, trash: 0, junk: 0, snoozed: 0)
    var statuses: [String: FfiSyncStatus] = [:]
    var accountErrors: [String: String] = [:]
    var mailbox: Mailbox = .unified("inbox") {
        didSet {
            guard mailbox != oldValue else { return }
            reloadMailbox()
        }
    }
    var filter: MessageFilter = .all {
        didSet {
            guard filter != oldValue else { return }
            reloadMailbox()
        }
    }
    private(set) var messages: [FfiMessageSummary] = [] {
        didSet { rebuildDateSections() }
    }
    private(set) var dateSections: [MessageDateSection] = []
    private(set) var olderMessagesAvailable = false
    private(set) var selection: Set<Int64> = []
    private(set) var selectedAccountID: String?
    private(set) var detail: FfiMessageDetail?
    private(set) var detailIsRead = false
    private(set) var detailIsStarred = false
    private(set) var detailLoading = false
    private(set) var detailError: String?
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
    private var lastMailbox: Mailbox?
    private var lastSelectedMessage: (id: Int64, account: String)?
    private var lastInlineDraftID: Int64?
    private var translationGeneration = 0
    private var pendingRefresh = PendingRefreshFlags()
    private var refreshTask: Task<Void, Never>?
    private var detailTask: Task<Void, Never>?
    private var toastTask: Task<Void, Never>?
    private var monitor: NetworkMonitor?
    private var opening = false

    var needsOnboarding: Bool { engine != nil && accounts.isEmpty }

    func start() async {
        guard engine == nil, !opening else { return }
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
            self.engine = engine
            monitor = NetworkMonitor(engine: engine)
            startupError = nil
            refreshGeneralSettings()
            refresh()
            routeNotificationClicksIfReady()
        } catch { startupError = message(for: error) }
    }

    func shutdown() async {
        inlineCompose?.persistLocally()
        for draft in composeWindows.values { draft.persistLocally() }
        monitor = nil
        await engine?.shutdown()
    }

    func refresh() {
        guard let engine else { return }
        run {
            let updatedAccounts = try engine.listAccounts()
            if accounts != updatedAccounts { accounts = updatedAccounts }
            proxies = try engine.listProxies()
            counts = try engine.unifiedCounts()
            allOutbox = try engine.listOutbox(accountId: nil)
            guard isMainWindowVisible else { return }
            folders = try Dictionary(uniqueKeysWithValues: accounts.map { ($0.id, try engine.listFolders(accountId: $0.id)) })
            favorites = try engine.listFavoriteFolders()
            if !fallbackFromMissingFolder() { refreshList() }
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
        clearDetail()
        selection = []
        if !messages.isEmpty { messages = [] }
        nextPageCursor = nil
        olderMessagesAvailable = true
        drafts = []
        outbox = []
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
                if inlineCompose == nil, let draft = try engine?.getDraft(draftId: id) { openDraft(draft) }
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

    private func reloadMailbox() {
        clearDetail()
        selection = []
        if !messages.isEmpty { messages = [] }
        nextPageCursor = nil
        olderMessagesAvailable = false
        drafts = []
        outbox = []
        refreshList()
    }

    func refreshList(older: Bool = false) {
        guard isMainWindowVisible, let engine, !older || nextPageCursor != nil else { return }
        run {
            switch mailbox.role {
            case "drafts":
                if !older { drafts = try engine.listDrafts(accountId: mailbox.accountID) }
                if mailbox.accountID == nil { return }
            case "outbox":
                refreshOutbox()
                return
            default: break
            }
            try refreshMessages(engine, older: older)
        }
    }

    private func refreshMessages(_ engine: SimpleMailEngine, older: Bool = false) throws {
        let scope: MessageListScope
        switch mailbox {
        case let .unified(role) where role != "drafts" && role != "outbox": scope = .unified(role: role)
        case let .folder(id, _, role) where role != "outbox": scope = .folder(folderId: id)
        default: return
        }
        let pageSize = 150
        let windowLimit = UInt32(min(max(messages.count, pageSize), pageSize * 3))
        let pageFilter = FfiMessageListFilter(focus: .all, unreadOnly: filter == .unread, starredOnly: filter == .starred,
                                              hasAttachments: filter == .withAttachments, senderAddr: nil, groupedThreads: false)
        let page = try engine.listMessagesPage(scope: scope, filter: pageFilter, cursor: older ? nextPageCursor : nil,
                                              limit: older ? UInt32(pageSize) : windowLimit)
        if older {
            var ids = Set(messages.map(\.id))
            let additions = page.items.filter { ids.insert($0.id).inserted }
            if !additions.isEmpty { messages += additions }
        } else {
            var refreshed = page.items
            if messages.count > Int(windowLimit), page.hasMore, let boundary = refreshed.last {
                var ids = Set(refreshed.map(\.id))
                let tail = messages.filter {
                    ($0.receivedAt, $0.id) < (boundary.receivedAt, boundary.id) && ids.insert($0.id).inserted
                }
                if !tail.isEmpty {
                    refreshed += tail
                    if messages != refreshed { messages = refreshed }
                    return
                }
            }
            if messages != refreshed { messages = refreshed }
        }
        nextPageCursor = page.nextCursor
        olderMessagesAvailable = page.hasMore
    }

    private func refreshOutbox() {
        outbox = mailbox.accountID.map { id in allOutbox.filter { $0.accountId == id } } ?? allOutbox
    }

    func rebuildDateSections() {
        guard !messages.isEmpty else { dateSections = []; return }
        let calendar = Calendar.current
        let now = Date.now
        let today = calendar.startOfDay(for: now)
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: today) ?? today
        let yesterday = calendar.date(byAdding: .day, value: -1, to: today) ?? today
        let week = calendar.dateInterval(of: .weekOfYear, for: now)
        let month = calendar.dateInterval(of: .month, for: now)
        let groups = Dictionary(grouping: messages) { summary -> Int in
            let date = Date(timeIntervalSince1970: Double(summary.receivedAt))
            if date >= today && date < tomorrow { return 0 }
            if date >= yesterday && date < today { return 1 }
            if let week, date >= week.start && date < week.end { return 2 }
            if let month, date >= month.start && date < month.end { return 3 }
            return 4
        }
        dateSections = groups.keys.sorted().map { MessageDateSection(key: $0, messages: groups[$0] ?? []) }
    }

    func receive(_ event: FfiMailEvent) {
        switch event {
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
        run { counts = try engine.unifiedCounts() }
        if pending.outbox { run { allOutbox = try engine.listOutbox(accountId: nil) } }
        guard isMainWindowVisible else { return }
        for id in pending.folders where accounts.contains(where: { $0.id == id }) {
            run {
                folders[id] = try engine.listFolders(accountId: id)
                if mailbox.accountID == id { _ = fallbackFromMissingFolder() }
            }
        }
        if pending.favorites { run { favorites = try engine.listFavoriteFolders() } }
        if pending.drafts && mailbox.role == "drafts" { run { drafts = try engine.listDrafts(accountId: mailbox.accountID) } }
        if pending.outbox && mailbox.role == "outbox" { refreshOutbox() }
        if pending.messages == mailbox { run { try refreshMessages(engine) } }
        if let detail, pending.folders.contains(detail.summary.accountId) {
            run { try updateDetailFlags(engine, id: detail.summary.id) }
        }
    }

    func isExpanded(_ key: String) -> Bool { expanded[key] ?? (key != "favorites") }

    func setExpanded(_ key: String, _ value: Bool) {
        expanded[key] = value
        UserDefaults.standard.set(expanded, forKey: "mailboxExpansion")
    }

    func stepSelection(_ step: Int) {
        let current = messages.firstIndex { selection.contains($0.id) } ?? (step > 0 ? -1 : messages.count)
        let next = current + step
        if messages.indices.contains(next) { choose([messages[next].id]) }
    }

    func choose(_ ids: Set<Int64>) {
        guard isMainWindowVisible, ids != selection else { return }
        selection = ids
        guard ids.count == 1, let id = ids.first, let message = messages.first(where: { $0.id == id }) else {
            clearDetail()
            return
        }
        loadDetail(account: message.accountId, id: id)
    }

    private func clearDetail() {
        detailTask?.cancel()
        detailTask = nil
        selectedAccountID = nil
        detail = nil
        detailError = nil
        detailLoading = false
    }

    func loadDetail(account: String, id: Int64) {
        guard isMainWindowVisible, let engine else { return }
        detailTask?.cancel()
        selectedAccountID = account
        detailLoading = true
        detailError = nil
        detailTask = Task {
            do {
                let loaded = try await engine.loadMessageDetail(accountId: account, messageId: id)
                guard !Task.isCancelled, selection == [id] else { return }
                detail = loaded
                detailIsRead = loaded.summary.isRead
                detailIsStarred = loaded.summary.isStarred
                run { try updateDetailFlags(engine, id: id) }
                if !detailIsRead { markRead([id], isRead: true) }
            } catch {
                guard !Task.isCancelled else { return }
                detail = nil
                detailError = message(for: error)
            }
            detailLoading = false
            detailTask = nil
        }
    }

    private func updateDetailFlags(_ engine: SimpleMailEngine, id: Int64) throws {
        guard let summary = try engine.messageSummary(messageId: id) else { return }
        if detailIsRead != summary.isRead { detailIsRead = summary.isRead }
        if detailIsStarred != summary.isStarred { detailIsStarred = summary.isStarred }
    }

    func markRead(_ ids: [Int64], isRead: Bool) {
        guard let engine else { return }
        run {
            try engine.markMessagesRead(messageIds: ids, isRead: isRead)
            if let id = detail?.summary.id, ids.contains(id) { detailIsRead = isRead }
        }
    }

    func setStarred(_ ids: [Int64], isStarred: Bool) {
        guard let engine else { return }
        run {
            try engine.setMessagesStarred(messageIds: ids, isStarred: isStarred)
            if let id = detail?.summary.id, ids.contains(id) { detailIsStarred = isStarred }
        }
    }

    func showNotification(account: String, message: Int64, outbox: Bool) {
        openMain?()
        guard closeInline() else { return }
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
        accounts.first(where: { $0.id == account })?.transport == "gmail_api"
            || folders[account]?.contains(where: { $0.role == "archive" }) == true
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

    func openDraft(_ draft: FfiDraft) {
        if let existing = composeWindows.first(where: { $0.value.draftID == draft.id }) {
            openCompose?(ComposeWindowTarget(token: existing.key, draftID: draft.id))
            return
        }
        if inlineCompose?.draftID == draft.id { return }
        guard closeInline() else { return }
        inlineCompose = ComposeDraftState(store: self, draft: draft)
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
            guard let engine = self.engine, let id = try await engine.recallOutbox(outboxId: item.id),
                  let draft = try engine.getDraft(draftId: id) else { return }
            self.openDraft(draft)
            self.refresh()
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
