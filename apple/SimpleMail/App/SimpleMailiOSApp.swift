import BackgroundTasks
import Foundation
import Observation
import OSLog
import SimpleMailCore
import SwiftUI
import UIKit
import UserNotifications

@main
struct SimpleMailiOSApp: App {
    @UIApplicationDelegateAdaptor(PushDelegate.self) private var pushDelegate
    private static let refreshID = "dev.wangjx.SimpleMail.ios.refresh"
    @Environment(\.scenePhase) private var scenePhase
    @AppStorage(AppearanceMode.storageKey) private var appearance: AppearanceMode = .system
    @State private var mailbox = PhoneMailbox()

    init() { UNUserNotificationCenter.current().delegate = NotificationBridge.shared }

    var body: some Scene {
        WindowGroup {
            PhoneMailboxView(mailbox: mailbox)
                .onOpenURL { mailbox.incoming.receive($0) }
                .tint(MailTheme.Colors.accent)
                .preferredColorScheme(appearance.colorScheme)
                .onChange(of: scenePhase, initial: true) { _, phase in
                    if phase == .active { Task { await mailbox.resume() } }
                    if phase == .background {
                        mailbox.suspend()
                        scheduleRefresh()
                    }
                }
        }
        .backgroundTask(.appRefresh(Self.refreshID)) {
            await mailbox.refreshInBackground()
            await scheduleRefresh()
        }
    }

    @MainActor
    private func scheduleRefresh() {
        guard UIApplication.shared.backgroundRefreshStatus == .available,
              mailbox.accounts.contains(where: { !$0.syncPaused }) else { return }
        let request = BGAppRefreshTaskRequest(identifier: Self.refreshID)
        request.earliestBeginDate = .now.addingTimeInterval(15 * 60)
        do { try BGTaskScheduler.shared.submit(request) }
        catch { Logger(subsystem: "dev.wangjx.SimpleMail.ios", category: "Background").debug("Background refresh unavailable: \(error.localizedDescription)") }
    }
}

struct PhoneNotificationRoute: Equatable {
    let id = UUID()
    let accountID: String
    let messageID: Int64
    let outbox: Bool
    var push: PushEnvelope?
}

struct PhoneArchivePrompt {
    let accountID: String
    let messageIDs: [Int64]
}

private struct PhoneMailboxInfo: Sendable {
    let accounts: [FfiAccount]
    let favorites: [FfiFolder]
    let counts: FfiUnifiedCounts
    let general: FfiGeneralSettings
    let folders: [String: [FfiFolder]]

    static func read(_ engine: SimpleMailEngine) async throws -> Self {
        let accounts = try engine.listAccounts()
        let folders = try Dictionary(uniqueKeysWithValues: accounts.map { account in
            (account.id, try engine.listFolders(accountId: account.id))
        })
        return try Self(accounts: accounts, favorites: engine.listFavoriteFolders(),
                        counts: engine.unifiedCounts(), general: engine.getGeneralSettings(), folders: folders)
    }
}

private struct PhoneMailboxPage: Sendable {
    let drafts: [FfiDraft]
    let outbox: [FfiOutboxItem]
    let messages: [FfiMessageSummary]
    let sections: [MessageDateSection]?
    let nextCursor: MessagePageCursor?
    let hasMore: Bool

    static func read(_ engine: SimpleMailEngine, mailbox: Mailbox, scope: MessageListScope?,
                     filter: FfiMessageListFilter, cursor: MessagePageCursor?, limit: UInt32,
                     previous: [FfiMessageSummary]) async throws -> Self {
        try Task.checkCancellation()
        let role = filter.senderAddr == nil ? mailbox.role : nil
        let drafts = role == "drafts" ? try engine.listDrafts(accountId: mailbox.accountID) : []
        let outbox = role == "outbox" ? try engine.listOutbox(accountId: mailbox.accountID) : []
        let page = try scope.map { try engine.listMessagesPage(scope: $0, filter: filter, cursor: cursor, limit: limit) }
        try Task.checkCancellation()
        var items = page?.items ?? []
        if cursor != nil {
            let existing = Set(previous.map(\.id))
            items = previous + items.filter { !existing.contains($0.id) }
        }
        return Self(drafts: drafts, outbox: outbox, messages: items,
                    sections: items == previous ? nil : MailDateFormatter.sections(items),
                    nextCursor: page?.nextCursor, hasMore: page?.hasMore ?? false)
    }
}

@MainActor @Observable
final class PhoneMailbox {
    let incoming = IncomingCompose()
    let widget = WidgetCounts()
    let translation = AppleTranslationBridge()
    private(set) var engine: SimpleMailEngine?
    let accountSync = AccountSync()
    private var monitor: NetworkMonitor?
    private var opening = false
    @ObservationIgnored private var suspended = false
    private var refreshTask: Task<Void, Never>?
    private var manualSyncing = false
    private var syncFeedback: [String: PhoneSyncFeedback] = [:]
    private(set) var allSyncError: String?
    private(set) var accounts: [FfiAccount] = []
    private(set) var messages: [FfiMessageSummary] = []
    private(set) var messageRevision = 0
    @ObservationIgnored private var listTask: Task<Void, Never>?
    @ObservationIgnored private var pendingReload = false
    @ObservationIgnored private var scrollingMessages = false
    @ObservationIgnored private var deferredMailUpdate = false
    private(set) var loadingPage = false
    private(set) var dateSections: [MessageDateSection] = []
    private(set) var drafts: [FfiDraft] = []
    private(set) var outbox: [FfiOutboxItem] = []
    private(set) var hasMore = false
    let search = PhoneMailSearch()
    private var messageLimit: UInt32 = 50
    private var nextCursor: MessagePageCursor?
    private(set) var folders: [String: [FfiFolder]] = [:]
    private(set) var favorites: [FfiFolder] = []
    private(set) var counts = FfiUnifiedCounts(inbox: 0, drafts: 0, outbox: 0, archive: 0, sent: 0, trash: 0, junk: 0, snoozed: 0)
    private(set) var general: FfiGeneralSettings?
    var scope: Mailbox = .unified("inbox") {
        didSet {
            guard scope != oldValue else { return }
            if oldValue.accountID != scope.accountID {
                widget.clear()
                widget.refresh(engine, account: scope.accountID)
            }
            sender = nil
            filter = .all
            inboxFocus = .focused
            changeScope()
        }
    }
    var accountID: String? { scope.accountID }
    var isInbox: Bool { scope.role == "inbox" && sender == nil }
    var groupsThreads: Bool { sender != nil || !["drafts", "outbox", "snoozed"].contains(scope.role ?? "") }
    private(set) var sender: FfiAddress?
    var inboxFocus: FfiFocusFilter = .focused { didSet { if inboxFocus != oldValue { changeScope() } } }
    var filter: MessageFilter = .all { didSet { if filter != oldValue { changeScope() } } }
    var readError: String?
    var notice: String?
    var archivePrompt: PhoneArchivePrompt?
    var presentingMessagePanel = false
    var notificationRoute: PhoneNotificationRoute?
    @ObservationIgnored private var resolvingPush: Task<Void, Never>?
    private(set) var resolvingArchive = false

    private let logger = Logger(subsystem: "dev.wangjx.SimpleMail.ios", category: "Core")

    var visibleAccounts: [FfiAccount] {
        guard let accountID else { return accounts }
        return accounts.filter { $0.id == accountID }
    }

    var syncing: Bool {
        manualSyncing || visibleAccounts.contains { syncFeedback[$0.id]?.status == .syncing }
    }

    func syncIssue(for accountID: String) -> String? { syncFeedback[accountID]?.issue }

    func suspend() {
        suspended = true
        engine?.releaseMemory()
    }

    /// iOS freezes the core's poll and retry timers while the app is suspended, and connections
    /// opened before often died meanwhile, so sync right away instead of waiting out the timers.
    func resume() async {
        incoming.refresh()
        let wake = suspended && engine != nil
        suspended = false
        await start()
        RemotePush.shared.resume()
        if wake, let engine {
            accountSync.request()
            Task.detached(priority: .utility) { try? engine.onNetworkOnline() }
        }
    }

    func start() async {
        if engine != nil {
            reload()
            return
        }

        guard !opening else { return }
        widget.clear()
        opening = true
        defer { opening = false }
        readError = nil

        do {
            let support = try FileManager.default
                .url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
                .appending(path: "SimpleMail", directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: support, withIntermediateDirectories: true,
                                                   attributes: [.posixPermissions: 0o700])
            let callbacks = PhoneCoreCallbacks { [weak self] in self?.receive($0) }
            let core = try await SimpleMailEngine.open(
                dbPath: support.appending(path: "mail.db").path,
                cacheDir: support.appending(path: "cache", directoryHint: .isDirectory).path,
                proxyResolver: SystemProxyBridge(), secretStore: KeychainSecretStore(),
                appleTranslator: translation, notificationBridge: NotificationBridge.shared,
                eventListener: callbacks
            )
            await ComposeCopies.prune(support: ComposeCopies.support, engine: core)
            let info = try await PhoneMailboxInfo.read(core)
            engine = core
            apply(info)
            RemotePush.shared.connect(core)
            accountSync.connect(engine: core, support: support)
            monitor = NetworkMonitor(engine: core, sync: accountSync)
            search.connect(core)
            reloadMessages()
            NotificationBridge.shared.routeClicks { [weak self] account, message, outbox in
                self?.resolvingPush?.cancel()
                self?.notificationRoute = .init(accountID: account, messageID: message, outbox: outbox)
            }
            NotificationBridge.shared.routePushes { [weak self] in self?.openPush($0) }
            logger.notice("Rust listAccounts succeeded (count=\(self.accounts.count, privacy: .public))")
        } catch {
            readError = phoneError(error)
        }
    }

    private func openPush(_ push: PushEnvelope) {
        resolvingPush?.cancel()
        notificationRoute = nil
        guard let config = RemotePush.shared.active(push), let engine else { return }
        resolvingPush = Task {
            var message = await Task.detached { config.resolve(push, engine: engine) }.value
            if message == nil, !Task.isCancelled, RemotePush.shared.active(push) == config {
                try? await engine.syncAccount(accountId: config.localID)
                message = await Task.detached { config.resolve(push, engine: engine) }.value
            }
            guard !Task.isCancelled, RemotePush.shared.active(push) == config else { return }
            guard let message else { notice = "邮件尚未同步或已移出收件箱。"; return }
            notificationRoute = .init(accountID: config.localID, messageID: message, outbox: false, push: push)
        }
    }

    private func changeScope() {
        if listTask != nil {
            listTask?.cancel()
            listTask = nil
            pendingReload = true
        }
        messageLimit = 50
        nextCursor = nil
        messages = []
        dateSections = []
        drafts = []
        outbox = []
        hasMore = false
        reloadMessages()
    }

    func filterBySender(_ address: FfiAddress?) {
        guard sender != address else { return }
        sender = address
        filter = .all
        changeScope()
    }

    func loadMore() {
        guard let nextCursor, listTask == nil else { return }
        reloadMessages(older: nextCursor)
    }

    private var messageScope: MessageListScope? {
        if sender != nil { return .unified(role: "all") }
        switch scope {
        case .unified(let role) where role != "drafts" && role != "outbox": return .unified(role: role)
        case .folder(let id, _, _): return .folder(folderId: id)
        default: return nil
        }
    }

    private func apply(_ info: PhoneMailboxInfo) {
        if accounts != info.accounts {
            accounts = info.accounts
            RemotePush.shared.accountsChanged()
        }
        if favorites != info.favorites { favorites = info.favorites }
        if counts != info.counts { counts = info.counts }
        if general != info.general { general = info.general }
        if folders != info.folders { folders = info.folders }
        widget.refresh(engine, account: scope.accountID)
        RemotePush.shared.refreshBadge()
    }

    func reload() {
        pendingReload = true
        if listTask == nil { reloadMessages() }
    }

    func setScrollingMessages(_ scrolling: Bool) {
        scrollingMessages = scrolling
        if !scrolling && deferredMailUpdate {
            deferredMailUpdate = false
            reload()
        }
    }

    private func reloadMessages(older: MessagePageCursor? = nil) {
        guard let engine else { return }
        loadingPage = true
        listTask = Task {
            guard !Task.isCancelled else { return }
            defer {
                if !Task.isCancelled {
                    listTask = nil
                    loadingPage = false
                    if pendingReload { reloadMessages() }
                }
            }
            do {
                if pendingReload {
                    pendingReload = false
                    let info = try await PhoneMailboxInfo.read(engine)
                    try Task.checkCancellation()
                    apply(info)
                }
                let filter = FfiMessageListFilter(focus: isInbox ? inboxFocus : .all, unreadOnly: filter == .unread,
                    starredOnly: filter == .starred, hasAttachments: filter == .withAttachments,
                    senderAddr: sender?.email, groupedThreads: groupsThreads)
                let page = try await PhoneMailboxPage.read(engine, mailbox: scope, scope: messageScope,
                    filter: filter, cursor: older, limit: older == nil ? messageLimit : 50, previous: messages)
                try Task.checkCancellation()
                if drafts != page.drafts { drafts = page.drafts }
                if outbox != page.outbox { outbox = page.outbox }
                if let sections = page.sections {
                    messages = page.messages
                    dateSections = sections
                    messageRevision &+= 1
                }
                if older != nil { messageLimit = UInt32(clamping: messages.count) }
                nextCursor = page.nextCursor
                hasMore = page.hasMore
                readError = nil
            } catch {
                if !Task.isCancelled { readError = phoneError(error) }
            }
        }
    }

    func perform(_ action: () throws -> Void) {
        do { try action() } catch { notice = phoneError(error) }
    }

    func perform(_ action: @MainActor () async throws -> Void) async {
        do { try await action(); reload() } catch { notice = phoneError(error) }
    }

    func count(for role: String) -> Int64 {
        switch role {
        case "inbox": counts.inbox
        case "drafts": counts.drafts
        case "outbox": counts.outbox
        case "archive": counts.archive
        case "sent": counts.sent
        case "snoozed": counts.snoozed
        case "trash": counts.trash
        case "junk": counts.junk
        default: 0
        }
    }

    func title(for scope: Mailbox) -> String {
        switch scope {
        case .unified(let role):
            MailFolderPresentation.unifiedFolders.first { $0.key == role }?.title ?? "邮箱"
        case .accountOutbox:
            "发件箱"
        case .folder(let id, let account, _):
            folders[account]?.first { $0.id == id }.map { MailFolderPresentation.folderTitle($0, accounts: accounts) } ?? "文件夹"
        }
    }

    var selectedFolder: FfiFolder? {
        guard case let .folder(id, account, _) = scope else { return nil }
        return folders[account]?.first { $0.id == id }
    }

    func toggleFavorite(_ folder: FfiFolder) {
        perform {
            try engine?.setFolderFavorite(folderId: folder.id, isFavorite: !folder.favorite, order: nil)
            reload()
        }
    }

    func syncAll() async { await sync(scope: .unified("all")) }

    func refreshInBackground() async {
        guard UIApplication.shared.isProtectedDataAvailable else { return }
        await start()
        guard !Task.isCancelled, let engine else { return }
        do { try await engine.syncAll() }
        catch {
            if !Task.isCancelled { logger.debug("Background refresh did not complete: \(phoneError(error))") }
        }
        widget.refresh(engine, account: scope.accountID)
        engine.releaseMemory()
    }

    func sync(scope requestedScope: Mailbox? = nil) async {
        let scope = requestedScope ?? scope
        let target = scope.accountID
        guard !manualSyncing, let engine,
              !accounts.contains(where: { (target == nil || target == $0.id) && syncFeedback[$0.id]?.status == .syncing }) else { return }
        manualSyncing = true
        if let target { syncFeedback[target, default: .init()].error = nil }
        else { allSyncError = nil }
        defer { manualSyncing = false; reload() }
        do {
            if case let .folder(id, account, _) = scope { try await engine.syncFolder(accountId: account, folderId: id) }
            else if let target { try await engine.syncAccount(accountId: target) }
            else { try await engine.syncAll() }
            logger.notice("Rust mailbox sync completed")
        } catch {
            if let target { syncFeedback[target, default: .init()].error = phoneError(error) }
            else { allSyncError = phoneError(error) }
        }
    }

    func added(_ account: FfiAccount) {
        search.query = ""
        reload()
        logger.notice("Rust account connected (transport=\(account.transport, privacy: .public))")
    }

    func opened(_ detail: FfiMessageDetail) -> Bool {
        logger.notice("Rust message detail loaded")
        if detail.summary.isRead { return true }
        do {
            guard let engine else { return false }
            try engine.markMessagesRead(messageIds: [detail.summary.id], isRead: true)
            search.markRead([detail.summary.id], isRead: true)
            return true
        } catch {
            notice = phoneError(error)
            return false
        }
    }

    func listActionIDs(for rows: [FfiMessageSummary]) throws -> [Int64] {
        let ids = rows.map(\.id)
        guard !search.active, groupsThreads, rows.contains(where: { $0.threadCount > 1 }),
              let engine, let messageScope else { return ids }
        return try engine.threadMemberIds(messageIds: ids, scope: messageScope)
    }

    func enqueueMailOperation(_ operation: (SimpleMailEngine) throws -> Void) throws {
        guard let engine else { throw AppError("请先打开邮箱。") }
        try operation(engine)
        mailOperationQueued()
    }

    func markRead(_ ids: [Int64], isRead: Bool) throws {
        try enqueueMailOperation { try $0.markMessagesRead(messageIds: ids, isRead: isRead) }
        search.markRead(ids, isRead: isRead)
    }

    func move(_ ids: [Int64], to folderID: Int64) throws {
        try enqueueMailOperation { try $0.moveMessages(messageIds: ids, toFolderId: folderID) }
        search.remove(ids)
    }

    func trash(_ ids: [Int64]) throws {
        try enqueueMailOperation { try $0.trashMessages(messageIds: ids) }
        search.remove(ids)
    }

    func moveDestinations(accountID: String, withinCurrentFolder: Bool = true) -> [FfiFolder] {
        (folders[accountID] ?? []).filter { folder in
            if withinCurrentFolder, case .folder(folder.id, _, _) = scope { return false }
            return true
        }
    }

    func setStarred(_ ids: [Int64], isStarred: Bool) throws {
        try enqueueMailOperation { try $0.setMessagesStarred(messageIds: ids, isStarred: isStarred) }
        search.setStarred(ids, isStarred: isStarred)
    }

    func snooze(_ ids: [Int64], until date: Date) throws {
        guard date > .now else { throw AppError("请选择将来的时间。") }
        try enqueueMailOperation {
            try $0.snoozeMessages(messageIds: ids, wakeAt: Int64(date.timeIntervalSince1970.rounded(.up)))
        }
        search.remove(ids)
    }

    func unsnooze(_ ids: [Int64]) throws {
        try enqueueMailOperation { try $0.unsnoozeMessages(messageIds: ids) }
        search.clearSnooze(ids)
    }

    func supportsArchive(accountID: String) -> Bool {
        accounts.contains { $0.id == accountID && $0.archiveMode != "disabled" }
    }

    func archive(messageIDs: [Int64]) {
        do {
            try enqueueMailOperation { try $0.archiveMessages(messageIds: messageIDs) }
            search.remove(messageIDs)
        } catch MailError.ArchiveFolderMissing(let accountID) {
            archivePrompt = PhoneArchivePrompt(accountID: accountID, messageIDs: messageIDs)
        } catch {
            notice = phoneError(error)
        }
    }

    func resolveArchive(_ prompt: PhoneArchivePrompt, create: Bool) async {
        guard !resolvingArchive, let engine else { return }
        resolvingArchive = true
        defer { resolvingArchive = false }
        do {
            let accountMessages = try prompt.messageIDs.filter { try engine.messageSummary(messageId: $0)?.accountId == prompt.accountID }
            let remaining = prompt.messageIDs.filter { !accountMessages.contains($0) }
            defer { if !remaining.isEmpty { archive(messageIDs: remaining) } }
            if create {
                try await engine.createArchiveAndArchive(accountId: prompt.accountID, messageIds: accountMessages)
                search.remove(accountMessages)
                mailOperationQueued()
            } else {
                try await engine.disableArchive(accountId: prompt.accountID)
                notice = "已为此账号禁用归档"
                reload()
            }
        } catch {
            notice = phoneError(error)
        }
    }

    private func mailOperationQueued() {
        notice = "邮件操作已加入同步队列"
        reload()
    }

    func queued(_ item: FfiOutboxItem) {
        search.query = ""
        scope = .accountOutbox(item.accountId)
        reload()
        logger.notice("Rust outbox accepted a message")
    }

    private func receive(_ event: FfiMailEvent) {
        switch event {
        case .foldersUpdated, .messagesUpdated, .newMessages:
            // Do not move rows under a finger or interrupt momentum when sync delivers a batch.
            if scrollingMessages {
                deferredMailUpdate = true
                return
            }
        case .accountsUpdated:
            widget.clear()
            RemotePush.shared.accountsChanged()
            accountSync.accountsChanged()
        case .outboxUpdated, .draftsUpdated:
            break
        case .outboxSent:
            notice = "邮件已发送"
            logger.notice("Rust outbox confirmed a send")
        case .outboxFailed:
            notice = "邮件发送失败，请查看发件箱"
            logger.notice("Rust outbox reported a failure")
        case let .accountAuthError(id, message):
            syncFeedback[id, default: .init()].error = message
            return
        case let .syncStatusChanged(id, status):
            syncFeedback[id, default: .init()].update(status)
            if status == .idle && syncFeedback.values.allSatisfy({ $0.issue == nil }) {
                allSyncError = nil
            }
            return
        case let .toast(_, message):
            notice = message
            return
        }
        guard refreshTask == nil else { return }
        refreshTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(80))
            self?.refreshTask = nil
            self?.reload()
        }
    }
}

@MainActor @Observable
final class PhoneMailSearch {
    var query = "" { didSet { if query != oldValue { restart() } } }
    var accountID: String? { didSet { if accountID != oldValue { restart() } } }
    var unreadOnly = false { didSet { if unreadOnly != oldValue { restart() } } }
    var hasAttachments = false { didSet { if hasAttachments != oldValue { restart() } } }
    var active: Bool { !trimmedQuery.isEmpty }

    private(set) var results: [FfiMessageSummary] = []
    private(set) var localLoading = false
    private(set) var hasMoreLocal = false
    private(set) var localError: String?
    private(set) var remoteLoading = false
    private(set) var hasMoreRemote = false
    private(set) var remoteFinished = false
    private(set) var remoteError: String?
    private(set) var warnings: [FfiRemoteSearchWarning] = []

    @ObservationIgnored private var engine: SimpleMailEngine?
    @ObservationIgnored private var localTask: Task<Void, Never>?
    @ObservationIgnored private var remoteTask: Task<Void, Never>?
    private var cursor: MessagePageCursor?
    private var generation = UUID()
    private var candidates: [Int64: FfiMessageSummary] = [:]
    private var removedIDs: Set<Int64> = []
    private var readChanges: [Int64: Bool] = [:]
    private var trimmedQuery: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }

    func connect(_ engine: SimpleMailEngine) {
        self.engine = engine
        restart()
    }

    func restart() {
        generation = UUID()
        localTask?.cancel()
        remoteTask?.cancel()
        localTask = nil
        remoteTask = nil
        cursor = nil
        results = []
        candidates = [:]
        removedIDs = []
        readChanges = [:]
        localLoading = false
        hasMoreLocal = false
        localError = nil
        remoteLoading = false
        hasMoreRemote = false
        remoteFinished = false
        remoteError = nil
        warnings = []
        loadLocal(older: false)
    }

    func loadLocal(older: Bool = true) {
        let query = trimmedQuery
        guard let engine, !query.isEmpty, !localLoading, !remoteLoading, !older || cursor != nil else { return }
        let (accountID, unreadOnly, hasAttachments) = (self.accountID, self.unreadOnly, self.hasAttachments)
        let token = generation
        let pageCursor = older ? cursor : nil
        localLoading = true
        localError = nil
        localTask = Task { [weak self] in
            defer {
                if let self, generation == token { localLoading = false; localTask = nil }
            }
            do {
                if !older { try await Task.sleep(for: .milliseconds(120)) }
                try Task.checkCancellation()
                let worker = Task.detached(priority: .userInitiated) {
                    try Task.checkCancellation()
                    return try engine.searchLocal(query: query, accountId: accountID, unreadOnly: unreadOnly,
                                                  hasAttachments: hasAttachments, limit: 150, cursor: pageCursor)
                }
                let page = try await withTaskCancellationHandler { try await worker.value } onCancel: { worker.cancel() }
                guard let self, generation == token, !Task.isCancelled else { return }
                merge(page.items)
                cursor = page.nextCursor
                hasMoreLocal = page.hasMore
            } catch {
                guard let self, generation == token, !Task.isCancelled else { return }
                localError = "本地搜索失败。\(phoneError(error))"
            }
        }
    }

    func loadRemote() {
        let query = trimmedQuery
        guard let engine, !query.isEmpty, !localLoading, !remoteLoading, !remoteFinished else { return }
        let accountID = accountID
        let token = generation
        remoteLoading = true
        remoteError = nil
        warnings = []
        remoteTask = Task { [weak self] in
            defer {
                if let self, generation == token { remoteLoading = false; remoteTask = nil }
            }
            do {
                let page = try await engine.searchRemote(query: query, accountId: accountID)
                guard let self, generation == token, !Task.isCancelled else { return }
                merge(page.matches)
                warnings = page.warnings
                hasMoreRemote = page.hasMore
                remoteFinished = !page.hasMore && page.warnings.isEmpty
            } catch {
                guard let self, generation == token, !Task.isCancelled else { return }
                remoteError = "服务器搜索失败。\(phoneError(error))"
            }
        }
    }

    func markRead(_ ids: [Int64], isRead: Bool) {
        guard active else { return }
        for id in ids { readChanges[id] = isRead }
        merge([])
    }

    func setStarred(_ ids: [Int64], isStarred: Bool) {
        guard active else { return }
        for id in ids { candidates[id]?.isStarred = isStarred }
        merge([])
    }

    func clearSnooze(_ ids: [Int64]) {
        guard active else { return }
        for id in ids { candidates[id]?.snoozeWakeAt = nil }
        merge([])
    }

    func remove(_ ids: [Int64]) {
        guard active else { return }
        removedIDs.formUnion(ids)
        results.removeAll { removedIDs.contains($0.id) }
    }

    private func merge(_ incoming: [FfiMessageSummary]) {
        for message in incoming where !removedIDs.contains(message.id) { candidates[message.id] = message }
        results = candidates.values.compactMap { candidate -> FfiMessageSummary? in
            var message = candidate
            if let isRead = readChanges[message.id] { message.isRead = isRead }
            guard !removedIDs.contains(message.id), (accountID == nil || message.accountId == accountID),
                  (!unreadOnly || !message.isRead), (!hasAttachments || message.hasAttachments) else { return nil }
            return message
        }.sorted { ($0.receivedAt, $0.id) > ($1.receivedAt, $1.id) }
    }
}

private final class PhoneCoreCallbacks: MailEventListener {
    let handle: @MainActor @Sendable (FfiMailEvent) -> Void

    init(handle: @escaping @MainActor @Sendable (FfiMailEvent) -> Void) { self.handle = handle }

    func onEvent(event: FfiMailEvent) { Task { @MainActor in handle(event) } }

}

func phoneError(_ error: any Error) -> String {
    if case let MailError.Failed(message) = error { return message }
    if case MailError.ArchiveDisabled = error { return "此账号已禁用归档。" }
    return error.localizedDescription
}
