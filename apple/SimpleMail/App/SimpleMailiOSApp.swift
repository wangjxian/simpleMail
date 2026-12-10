import Foundation
import Observation
import OSLog
import SimpleMailCore
import SwiftUI

@main
struct SimpleMailiOSApp: App {
    @Environment(\.scenePhase) private var scenePhase
    @State private var mailbox = PhoneMailbox()

    var body: some Scene {
        WindowGroup {
            PhoneMailboxView(mailbox: mailbox)
                .onChange(of: scenePhase, initial: true) { _, phase in
                    if phase == .active { Task { await mailbox.start() } }
                    if phase == .background { mailbox.engine?.releaseMemory() }
                }
        }
    }
}

enum PhoneFolder: String, CaseIterable, Identifiable {
    case inbox, sent, drafts, outbox

    var id: Self { self }
    var title: String {
        switch self {
        case .inbox: "收件箱"
        case .sent: "已发送"
        case .drafts: "草稿箱"
        case .outbox: "发件箱"
        }
    }
}

struct PhoneArchivePrompt {
    let accountID: String
    let messageIDs: [Int64]
}

@MainActor @Observable
final class PhoneMailbox {
    private(set) var engine: SimpleMailEngine?
    private var opening = false
    private var refreshTask: Task<Void, Never>?
    private var manualSyncing = false
    private var syncFeedback: [String: PhoneSyncFeedback] = [:]
    private(set) var allSyncError: String?
    private(set) var accounts: [FfiAccount] = []
    private(set) var messages: [FfiMessageSummary] = []
    private(set) var drafts: [FfiDraft] = []
    private(set) var outbox: [FfiOutboxItem] = []
    private(set) var hasMore = false
    let search = PhoneMailSearch()
    private var messageLimit: UInt32 = 50
    var folder: PhoneFolder = .inbox { didSet { changeScope() } }
    var accountID: String? {
        didSet {
            search.accountID = accountID
            changeScope()
        }
    }
    var inboxFocus: FfiFocusFilter = .focused { didSet { changeScope() } }
    var readError: String?
    var notice: String?
    var archivePrompt: PhoneArchivePrompt?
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

    func start() async {
        if engine != nil {
            reload()
            return
        }

        guard !opening else { return }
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
                appleTranslator: callbacks, notificationBridge: NotificationBridge.shared,
                eventListener: callbacks
            )
            accounts = try core.listAccounts()
            engine = core
            search.connect(core)
            reload()
            logger.notice("Rust listAccounts succeeded (count=\(self.accounts.count, privacy: .public))")
        } catch {
            readError = phoneError(error)
        }
    }

    private func changeScope() {
        messageLimit = 50
        messages = []
        drafts = []
        outbox = []
        hasMore = false
        reload()
    }

    func loadMore() {
        messageLimit += 50
        reload()
    }

    private func messageScope(_ engine: SimpleMailEngine) throws -> MessageListScope? {
        guard let accountID else { return .unified(role: folder.rawValue) }
        return try engine.listFolders(accountId: accountID)
            .first { $0.role == folder.rawValue }.map { .folder(folderId: $0.id) }
    }

    func reload() {
        guard let engine else { return }
        do {
            accounts = try engine.listAccounts()
            if folder == .outbox {
                outbox = try engine.listOutbox(accountId: accountID)
            } else if folder == .drafts {
                drafts = try engine.listDrafts(accountId: accountID)
            } else if let scope = try messageScope(engine) {
                if folder == .inbox {
                    let filter = FfiMessageListFilter(focus: inboxFocus, unreadOnly: false, starredOnly: false,
                                                      hasAttachments: false, senderAddr: nil, groupedThreads: true)
                    let page = try engine.listMessagesPage(scope: scope, filter: filter, cursor: nil, limit: messageLimit)
                    messages = page.items
                    hasMore = page.hasMore
                } else {
                    let rows = try engine.listMessages(scope: scope, filter: .all, limit: messageLimit + 1, offset: 0)
                    messages = Array(rows.prefix(Int(messageLimit)))
                    hasMore = rows.count > Int(messageLimit)
                }
            } else {
                messages = []
                hasMore = false
            }
            readError = nil
        } catch { readError = phoneError(error) }
    }

    func sync() async {
        guard !syncing, let engine else { return }
        let target = accountID
        manualSyncing = true
        if let target { syncFeedback[target, default: .init()].error = nil }
        else { allSyncError = nil }
        defer { manualSyncing = false; reload() }
        do {
            if let target { try await engine.syncAccount(accountId: target) }
            else { try await engine.syncAll() }
            logger.notice("Rust mailbox sync completed")
        } catch {
            if let target { syncFeedback[target, default: .init()].error = phoneError(error) }
            else { allSyncError = phoneError(error) }
        }
    }

    func added(_ account: FfiAccount) {
        search.query = ""
        folder = .inbox
        accountID = account.id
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

    func inboxActionIDs(for message: FfiMessageSummary) throws -> [Int64] {
        guard folder == .inbox, accountID == nil || accountID == message.accountId,
              let engine, let scope = try messageScope(engine) else {
            throw AppError("此会话已离开当前收件箱。")
        }
        let ids = try engine.threadMemberIds(messageIds: [message.id], scope: scope)
        guard !ids.isEmpty else { throw AppError("此会话已离开当前收件箱。") }
        return ids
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

    func moveDestinations(for message: FfiMessageSummary, excludesInbox: Bool) throws -> [FfiFolder] {
        guard let engine else { throw AppError("请先打开邮箱。") }
        return try engine.listFolders(accountId: message.accountId)
            .filter { $0.accountId == message.accountId && (!excludesInbox || $0.role != "inbox") }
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
            if create {
                try await engine.createArchiveAndArchive(accountId: prompt.accountID, messageIds: prompt.messageIDs)
                search.remove(prompt.messageIDs)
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
        accountID = item.accountId
        folder = .outbox
        logger.notice("Rust outbox accepted a message")
    }

    private func receive(_ event: FfiMailEvent) {
        switch event {
        case .accountsUpdated, .foldersUpdated, .messagesUpdated, .newMessages, .outboxUpdated, .draftsUpdated:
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
        default:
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
    var query = "" { didSet { restart() } }
    var accountID: String? { didSet { if accountID != oldValue { restart() } } }
    var unreadOnly = false { didSet { restart() } }
    var hasAttachments = false { didSet { restart() } }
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

private final class PhoneCoreCallbacks: AppleTranslatorBridge, MailEventListener {
    let handle: @MainActor @Sendable (FfiMailEvent) -> Void

    init(handle: @escaping @MainActor @Sendable (FfiMailEvent) -> Void) { self.handle = handle }

    func onEvent(event: FfiMailEvent) { Task { @MainActor in handle(event) } }

    func detectSourceLanguage(text: String) -> String? { nil }

    func translateTexts(sourceLang: String, targetLang: String, texts: [String]) async throws -> [String] {
        throw MailError.Failed(message: "此版本未提供 Apple 翻译")
    }
}

func phoneError(_ error: any Error) -> String {
    if case let MailError.Failed(message) = error { return message }
    if case MailError.ArchiveDisabled = error { return "此账号已禁用归档。" }
    return error.localizedDescription
}
