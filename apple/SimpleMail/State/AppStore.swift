import AppKit
import Observation
import SimpleMailCore
import SwiftUI

enum Mailbox: Hashable {
    case unified(String)
    case folder(Int64, String, String?)

    var accountID: String? {
        if case let .folder(_, account, _) = self { return account }
        return nil
    }

    var role: String? {
        switch self {
        case let .unified(role), let .folder(_, _, role?): role
        case .folder: nil
        }
    }
}

enum ReadingTranslation {
    case idle, translating, translated(FfiTranslationOutcome), sameLanguage, failed(String)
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
    var engine: SimpleMailEngine?
    var startupError: String?
    var accounts: [FfiAccount] = []
    var proxies: [ProxyInput] = []
    var folders: [String: [FfiFolder]] = [:]
    var favorites: [FfiFolder] = []
    var counts = FfiUnifiedCounts(inbox: 0, drafts: 0, outbox: 0, archive: 0, sent: 0, trash: 0, junk: 0)
    var statuses: [String: FfiSyncStatus] = [:]
    var accountErrors: [String: String] = [:]
    var mailbox: Mailbox = .unified("inbox") {
        didSet {
            guard mailbox != oldValue else { return }
            selection = []
            detail = nil
            messages = []
            olderMessagesAvailable = true
            refreshList()
        }
    }
    var filter: MessageFilter = .all {
        didSet {
            selection = []
            detail = nil
            messages = []
            olderMessagesAvailable = true
            refreshList()
        }
    }
    var messages: [FfiMessageSummary] = []
    var olderMessagesAvailable = true
    var selection: Set<Int64> = []
    var detail: FfiMessageDetail?
    var detailLoading = false
    var detailError: String?
    var translations: [Int64: ReadingTranslation] = [:]
    var drafts: [FfiDraft] = []
    var outbox: [FfiOutboxItem] = []
    var allOutbox: [FfiOutboxItem] = []
    var toast: Toast?
    var inlineCompose: ComposeDraftState?
    var composeWindows: [UUID: ComposeDraftState] = [:]
    var accountSheet = false
    var settingsTab = SettingsTab.accounts
    var editingAccount: FfiAccount?
    weak var mainWindow: NSWindow?
    var openMain: (@MainActor () -> Void)? {
        didSet { routeNotificationClicksIfReady() }
    }
    var openCompose: (@MainActor (ComposeWindowTarget) -> Void)?
    private var expanded = UserDefaults.standard.dictionary(forKey: "mailboxExpansion") as? [String: Bool] ?? [:]
    private var toastQueue: [Toast] = []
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
            accounts = try engine.listAccounts()
            proxies = try engine.listProxies()
            folders = try Dictionary(uniqueKeysWithValues: accounts.map { ($0.id, try engine.listFolders(accountId: $0.id)) })
            favorites = try engine.listFavoriteFolders()
            counts = try engine.unifiedCounts()
            allOutbox = try engine.listOutbox(accountId: nil)
            if case let .folder(id, account, _) = mailbox, folders[account]?.contains(where: { $0.id == id }) != true {
                mailbox = .unified("inbox")
            }
            refreshList()
        }
    }

    func refreshList(older: Bool = false) {
        guard let engine else { return }
        run {
            switch mailbox.role {
            case "drafts":
                drafts = try engine.listDrafts(accountId: mailbox.accountID)
                if mailbox.accountID == nil { messages = []; return }
            case "outbox":
                outbox = try engine.listOutbox(accountId: mailbox.accountID)
                messages = []
                return
            default: break
            }
            let scope: MessageListScope = switch mailbox {
            case let .unified(role): .unified(role: role)
            case let .folder(id, _, _): .folder(folderId: id)
            }
            let pageSize = 150
            let limit = older ? pageSize : max(messages.count, pageSize)
            let page = try engine.listMessages(scope: scope, filter: filter, limit: UInt32(limit), offset: older ? UInt32(messages.count) : 0)
            olderMessagesAvailable = page.count == limit
            if older { messages += page } else { messages = page }
        }
    }

    private func receive(_ event: FfiMailEvent) {
        switch event {
        case let .syncStatusChanged(id, status):
            statuses[id] = status
            if status == .idle { accountErrors[id] = nil }
        case let .accountAuthError(id, message):
            accountErrors[id] = message
        case let .toast(_, message), let .outboxFailed(_, _, message):
            showToast(message)
        default: break
        }
        if refreshTask == nil {
            refreshTask = Task {
                try? await Task.sleep(for: .milliseconds(80))
                refreshTask = nil
                refresh()
            }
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
        guard ids != selection else { return }
        selection = ids
        detail = nil
        detailError = nil
        detailTask?.cancel()
        detailLoading = false
        guard ids.count == 1, let id = ids.first, let message = messages.first(where: { $0.id == id }) else { return }
        loadDetail(account: message.accountId, id: id)
    }

    func loadDetail(account: String, id: Int64) {
        guard let engine else { return }
        detailTask?.cancel()
        detailLoading = true
        detailError = nil
        detailTask = Task {
            do {
                let loaded = try await engine.loadMessageDetail(accountId: account, messageId: id)
                guard !Task.isCancelled, selection == [id] else { return }
                detail = loaded
                if !loaded.summary.isRead { try engine.markMessagesRead(messageIds: [id], isRead: true) }
            } catch {
                if !Task.isCancelled { detailError = message(for: error) }
            }
            if !Task.isCancelled { detailLoading = false }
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
        detail = nil
        loadDetail(account: account, id: message)
    }

    private func routeNotificationClicksIfReady() {
        guard engine != nil, openMain != nil else { return }
        NotificationBridge.shared.routeClicks { [weak self] account, message, outbox in
            self?.showNotification(account: account, message: message, outbox: outbox)
        }
    }

    func translate(_ detail: FfiMessageDetail) {
        guard let engine else { return }
        let id = detail.summary.id
        switch translations[id] ?? .idle {
        case .translated:
            translations[id] = .idle
        case .translating, .sameLanguage:
            break
        case .idle, .failed:
            translations[id] = .translating
            Task {
                do {
                    let result = try await engine.translateMessage(accountId: detail.summary.accountId, messageId: id)
                    switch result {
                    case .alreadyTargetLanguage: translations[id] = .sameLanguage
                    case .translated: translations[id] = .translated(result)
                    }
                } catch { translations[id] = .failed(message(for: error)) }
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
        case let .LanguagePackMissing(source, target): return "请先在翻译设置下载语言包（\(source) → \(target)）"
        }
    }
    return error.localizedDescription
}
