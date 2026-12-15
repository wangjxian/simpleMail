import CloudKit
import Foundation
import Observation
import SimpleMailCore

// Deliberately independent of FfiAccount and the credential-bearing backup schema.
struct SyncedAccount: Codable, Equatable, Identifiable {
    struct Server: Codable, Equatable {
        let host: String
        let port: UInt16
        let startTLS: Bool

        init(_ value: Endpoint) {
            host = value.host
            port = value.port
            startTLS = value.starttls
        }
        var endpoint: Endpoint { Endpoint(host: host, port: port, starttls: startTLS) }
        var valid: Bool {
            validMailServer(host: host, port: port)
        }
    }

    let email: String
    let profile: String
    let oauth: Bool
    var imap: Server?
    var smtp: Server?
    var name: String
    var sender: String
    var color: String
    var id: String { accountDigest(email) }
    var shareable: Bool { !oauth && profile != "custom" && imap == nil && smtp == nil }

    init(_ account: FfiAccount) {
        email = account.email.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        profile = account.profileId
        oauth = account.transport == "gmail_api"
        imap = account.imap.map(Server.init)
        smtp = account.smtp.map(Server.init)
        name = account.displayName
        sender = account.senderName
        color = account.colorHex.uppercased()
    }

    var needsRepair: Bool { profile == "custom" && (imap?.valid != true || smtp?.valid != true) }

    // Only local v1 snapshots may contain obsolete preset fields or invalid custom hosts.
    mutating func normalizeLocalServers() {
        if profile != "custom" || needsRepair {
            imap = nil
            smtp = nil
        }
    }

    func validate(_ profiles: Set<String>, local: Bool = false) throws {
        guard validEmail(email), email == email.lowercased(), email.utf8.count <= 320,
              [email, name, sender].allSatisfy({ $0.utf8.count <= 1024 && $0.rangeOfCharacter(from: .controlCharacters) == nil }),
              color.range(of: #"^#[A-F0-9]{6}$"#, options: .regularExpression) != nil,
              oauth ? profile == "gmail" : profiles.contains(profile) || profile == "custom",
              profile == "custom" ? local || !needsRepair : imap == nil && smtp == nil
        else { throw CloudFailure.invalid }
    }

    func connectionDescription(_ profiles: [ProviderProfile]) -> String {
        if oauth { return "Gmail · Google OAuth 2.0（HTTPS 443，TLS）" }
        let preset = profiles.first { $0.id == profile }
        let provider = profile == "custom" ? "自定义" : preset?.name ?? profile
        func describe(_ server: Server?) -> String {
            guard let server else { return "未配置" }
            return "\(server.host) · \(server.port) · \(server.startTLS ? "STARTTLS" : "SSL/TLS")"
        }
        return "\(provider) · IMAP/SMTP 授权码或密码\nIMAP \(describe(imap ?? preset.map { Server($0.imap) }))\nSMTP \(describe(smtp ?? preset.map { Server($0.smtp) }))"
    }

    func matchesConnection(_ other: Self) -> Bool {
        email == other.email && profile == other.profile && oauth == other.oauth && imap == other.imap && smtp == other.smtp
    }
}

struct SharedItem: Codable, Hashable {
    let owner: String
    let email: String
    let profile: String
    let generation: UInt64
    var key: String { accountDigest("\(owner):\(accountDigest(email)):\(profile):\(generation)") }
}

private enum RevocationNotice: String, Codable {
    case missing, legacy, confirm, changed, retry

    var message: String {
        switch self {
        case .missing: "本机未找到共享副本，无法确认其他设备的钥匙串状态。请在有副本的设备上检查。"
        case .legacy: "旧共享副本没有标记，无法安全撤销。请在邮箱服务商处停用旧授权码，再在本机重新授权。"
        case .confirm: "未能确认共享副本，尚未撤销。请解锁钥匙串并重新确认移除。"
        case .changed: "共享副本已更换，未删除新副本。需要移除时请重新确认。"
        case .retry: "授权码尚未撤销。请解锁钥匙串并重试。"
        }
    }
}

private struct Revocation: Codable, Hashable {
    let item: SharedItem
    let tag: Data?
}

private struct AccountRecord: Codable, Equatable {
    // Odd generations are permanent deletions until the user explicitly republishes.
    var generation: UInt64
    var revision: UInt64
    var writer: UUID
    var value: SyncedAccount?

    func newer(than other: Self) -> Bool {
        (generation, revision, writer.uuidString) > (other.generation, other.revision, other.writer.uuidString)
    }
}

private struct AccountDocument: Codable, Equatable {
    let version: Int
    let owner: String
    var records: [String: AccountRecord]

    func sharedItem(_ id: String) -> SharedItem? {
        guard let record = records[id], let value = record.value, value.shareable else { return nil }
        return SharedItem(owner: owner, email: value.email, profile: value.profile, generation: record.generation)
    }

    func validate(owner: String, profiles: Set<String>, local: Bool = false) throws {
        guard version == 1, self.owner == owner, records.count <= 2048 else { throw CloudFailure.invalid }
        for (id, record) in records {
            guard id.range(of: "^[0-9a-f]{64}$", options: .regularExpression) != nil,
                  record.generation < UInt64.max - 1, record.revision < UInt64.max - 1,
                  (record.generation % 2 == 0) == (record.value != nil) else { throw CloudFailure.invalid }
            if let value = record.value {
                guard value.id == id else { throw CloudFailure.invalid }
                try value.validate(profiles, local: local)
            }
        }
    }
}

private struct AccountJournal: Codable, Equatable {
    let device: UUID
    var document: AccountDocument
    var observed: [String: SyncedAccount] = [:]
    var initialized = false
    // Optional so existing journals decode without migrating or losing tombstones.
    var proposed: Set<String>?
    var retired: Set<SharedItem>?
    var revocations: Set<Revocation>?
    var issuedTags: [String: Data]?
    var notices: [String: RevocationNotice]?

    mutating func note(_ notice: RevocationNotice?, for item: SharedItem) {
        if notices == nil { notices = [:] }
        notices?[item.key] = notice
    }

    mutating func rememberRetired(from previous: AccountDocument) {
        for id in previous.records.keys {
            guard let old = previous.sharedItem(id), old != document.sharedItem(id) else { continue }
            if retired == nil { retired = [] }
            retired?.insert(old)
        }
    }

    var isolated: Set<String> {
        Set(observed.compactMap { $0.value.needsRepair ? $0.key : nil })
            .union(document.records.compactMap { $0.value.value?.needsRepair == true ? $0.key : nil })
    }

    mutating func capture(_ local: [String: SyncedAccount]) {
        for (id, value) in local where !value.needsRepair {
            if let record = document.records[id] {
                guard let cloud = record.value, value != cloud else { continue }
                let old = observed[id]
                guard cloud.needsRepair || (old != nil && old != value) else { continue }
                // A connection mismatch requires local confirmation. Never echo it on a label edit.
                var update = value
                if !cloud.needsRepair, let old, value.matchesConnection(old) {
                    update = cloud
                    update.name = value.name
                    update.sender = value.sender
                    update.color = value.color
                }
                if update != cloud {
                    // Revision 1 may already have committed even when its acknowledgement was lost.
                    let revision = record.revision == 0 ? (proposed?.contains(id) == true ? 2 : 0) : record.revision + 1
                    document.records[id] = AccountRecord(generation: record.generation, revision: revision,
                                                         writer: device, value: update)
                }
            } else {
                document.records[id] = AccountRecord(generation: 0, revision: 0, writer: device, value: value)
            }
        }
        for id in observed.keys where local[id] == nil { delete(id) }
        observed = local
    }

    mutating func delete(_ id: String) {
        guard let record = document.records[id], record.value != nil else { return }
        document.records[id] = AccountRecord(generation: record.generation + 1, revision: 1, writer: device, value: nil)
    }

    mutating func merge(_ remote: AccountDocument) throws {
        for (id, other) in remote.records {
            if let mine = document.records[id] {
                if mine.revision == 0, proposed?.contains(id) == true, other.writer == mine.writer,
                   other.revision == 1, other.generation == mine.generation, other.value != mine.value {
                    throw CloudFailure.invalid
                }
                if mine.newer(than: other) { continue }
                guard other.newer(than: mine) || other == mine else { throw CloudFailure.invalid }
            }
            document.records[id] = other
        }
        for id in document.records.keys where document.records[id]?.revision == 0 {
            document.records[id]?.revision = 1
        }
    }
}

@MainActor @Observable
final class AccountSync {
    enum Action { case sync, delete(String), publish(String), share(String), retrieve(String), forget(SharedItem) }
    private(set) var profiles: [ProviderProfile] = []
    private(set) var unverifiedPresets = Set<String>()

    private func refreshPresetFlags(_ accounts: [FfiAccount]) {
        unverifiedPresets = Set(accounts.filter(\.requiresPresetVerification).map { SyncedAccount($0).id })
    }
    private var writeSession: ConfigSyncSession?
    private var passwordAction = false

    func revocationNotice(_ item: SharedItem) -> String? {
        verified && sharing ? journal?.notices?[item.key]?.message : nil
    }

    var hasRevocations: Bool { journal?.revocations?.isEmpty == false }
    var retired: [SharedItem] {
        guard verified && sharing else { return [] }
        return (journal?.retired ?? []).sorted { ($0.email, $0.generation, $0.profile) < ($1.email, $1.generation, $1.profile) }
    }
    func sharedItem(_ id: String) -> SharedItem? {
        verified && sharing ? journal?.document.sharedItem(id) : nil
    }
    private(set) var enabled = false
    private(set) var busy = false
    private(set) var sharing = false
    private(set) var status = "仅保存在本机"
    private(set) var available = false
    private(set) var verified = false
    private var journal: AccountJournal?
    private var engine: SimpleMailEngine?
    private var cloud: ConfigSyncProvider?
    private var passwords: SharedPasswords = CloudPasswords()
    private var file: URL?
    private var defaults = UserDefaults.standard
    private static let optIn = "accountSyncOwner.v1"
    private static let keyOptIn = "accountSyncPasswords.v1"
    @ObservationIgnored private var work: Task<Void, Never>?
    @ObservationIgnored private var retry: Task<Void, Never>?
    @ObservationIgnored private var watcher: Task<Void, Never>?
    private var queued = false
    private var localChanged = false

    var isolated: [SyncedAccount] {
        guard verified, let journal else { return [] }
        return journal.isolated.compactMap { journal.observed[$0] ?? journal.document.records[$0]?.value }
            .sorted { $0.email < $1.email }
    }

    var pending: [SyncedAccount] {
        guard verified, let journal else { return [] }
        return journal.document.records.values.compactMap(\.value).filter { !$0.needsRepair && journal.observed[$0.id] == nil }
            .sorted { $0.email < $1.email }
    }
    var linked: [SyncedAccount] {
        guard verified, let journal else { return [] }
        return journal.observed.values.filter { !$0.needsRepair }.sorted { $0.email < $1.email }
    }
    func remote(_ id: String) -> SyncedAccount? { verified ? journal?.document.records[id]?.value : nil }

    func connect(engine: SimpleMailEngine, support: URL, cloud: ConfigSyncProvider? = CloudAccounts.configured(),
                 passwords: SharedPasswords = CloudPasswords(), defaults: UserDefaults = .standard) {
        guard let cloud else {
            status = "此构建未配置 CloudKit。可继续使用本机邮箱和加密备份。"
            return
        }
        self.engine = engine
        self.cloud = cloud
        self.passwords = passwords
        self.defaults = defaults
        let file = support.appendingPathComponent("account-sync-v1.json")
        self.file = file
        do {
            if FileManager.default.fileExists(atPath: file.path) {
                journal = try JSONDecoder().decode(AccountJournal.self, from: Data(contentsOf: file))
            }
            if let owner = defaults.string(forKey: Self.optIn) {
                guard journal?.document.owner == owner else { throw CloudFailure.invalid }
                enabled = true
                sharing = defaults.bool(forKey: Self.keyOptIn)
            }
        } catch {
            status = "同步记录缺失或损坏，已停止同步。请保留本机数据。"
            return
        }
        available = true
        watcher = Task { [weak self] in
            for await _ in NotificationCenter.default.notifications(named: .CKAccountChanged) {
                self?.accountChanged()
            }
        }
        request()
    }

    func accountChanged() {
        guard enabled else { return }
        setEnabled(false)
        status = "iCloud 已退出或更换。请登录原账号后重新开启。"
    }

    func setEnabled(_ on: Bool) {
        guard available else { return }
        enabled = on
        if on { request() }
        else {
            writeSession?.invalidate()
            work?.cancel()
            retry?.cancel()
            queued = false
            verified = false
            setSharing(false)
            defaults.removeObject(forKey: Self.optIn)
            status = "已停止同步，保留本机及云端数据。"
        }
    }

    func setSharing(_ on: Bool) {
        sharing = on && enabled
        defaults.set(sharing, forKey: Self.keyOptIn)
        if !sharing && passwordAction {
            writeSession?.invalidate()
            work?.cancel()
            status = "已停止授权码操作。"
        }
        if sharing && hasRevocations { request() }
    }

    func accountsChanged() {
        guard enabled, let engine else { return }
        if busy { localChanged = true; return }
        guard let accounts = try? engine.listAccounts() else { request(); return }
        refreshPresetFlags(accounts)
        if let observed = journal?.observed,
           observed.count == accounts.count, accounts.allSatisfy({ account in
               var value = SyncedAccount(account)
               value.normalizeLocalServers()
               return observed[value.id] == value
           }) {
            return
        }
        request()
    }

    func request(_ action: Action = .sync) {
        guard enabled, let cloud, let engine else { return }
        retry?.cancel()
        if case .forget(let item) = action {
            guard sharing, verified, var next = journal, next.document.owner == item.owner,
                  next.document.sharedItem(accountDigest(item.email)) == item || next.retired?.contains(item) == true else { return }
            // Only a previously issued tag can identify the target while the keychain is locked.
            var tag: Data?
            var notice: RevocationNotice?
            do {
                tag = try passwords.tag(item.key)
                if tag == nil { notice = .missing }
            } catch CloudFailure.untagged { notice = .legacy }
            catch CloudFailure.locked {
                tag = next.issuedTags?[item.key]
                if tag == nil { notice = .confirm }
            } catch { notice = .confirm }
            next.revocations = (next.revocations ?? []).filter { $0.item != item }
            if let tag, !tag.isEmpty { next.revocations?.insert(Revocation(item: item, tag: tag)) }
            next.note(notice, for: item)
            do { try persist(next) }
            catch { status = "撤销未保存，请检查本机存储后重试。"; return }
            if busy {
                // A confirmation can arrive during an automatic refresh. Don't let its stale snapshot overwrite the queue.
                writeSession?.invalidate()
                work?.cancel()
            }
        }
        if busy { queued = true; return }
        let session = ConfigSyncSession()
        writeSession = session
        switch action {
        case .share, .retrieve, .forget: passwordAction = true
        default: passwordAction = false
        }
        busy = true
        status = "正在同步…"
        work = Task { [self] in
            defer {
                writeSession = nil
                passwordAction = false
                busy = false
                if queued { queued = false; request() }
                else if localChanged { localChanged = false; accountsChanged() }
            }
            do {
                try Task.checkCancellation()
                let owner: String
                if verified, let journal {
                    // Stage user changes even offline. Recheck the pin before each cloud operation.
                    owner = journal.document.owner
                } else {
                    owner = try await cloud.identity()
                    try Task.checkCancellation()
                    if let journal {
                        guard journal.document.owner == owner else { throw CloudFailure.switched }
                    } else {
                        try persist(AccountJournal(device: UUID(), document: AccountDocument(version: 1, owner: owner, records: [:])))
                    }
                    defaults.set(owner, forKey: Self.optIn)
                }
                try await synchronize(engine, cloud, owner, action, session)
            } catch {
                guard !Task.isCancelled else { return }
                if journal == nil {
                    setEnabled(false)
                    status = "无法确认 iCloud 账号，请检查登录和网络后重新开启。"
                    return
                }
                switch error {
                case CloudFailure.switched: accountChanged()
                case let failure as CKError where failure.code == .notAuthenticated: accountChanged()
                case CloudFailure.invalid: status = "同步数据无效或过大，已保留原数据。请检查配置后重试。"
                case CloudFailure.missingPassword: status = "未找到可用授权码，请在本机重新授权。"
                case CloudFailure.duplicatePassword: status = "共享副本已存在，未覆盖。更新前请先移除共享副本。"
                case CloudFailure.keychain:
                    status = hasRevocations ? "授权码尚未撤销，请解锁钥匙串后重试。" : "无法访问共享钥匙串，请检查权限或在本机重新授权。"
                default:
                    status = hasRevocations ? "授权码尚未撤销。恢复网络后将重试，也可手动重试。" : "同步未完成，请检查 iCloud 登录、网络及本机存储。稍后自动重试配置同步。"
                    let delay = max(60, (error as? CKError)?.retryAfterSeconds ?? 0)
                    retry = Task { [weak self] in
                        do { try await Task.sleep(for: .seconds(delay)) } catch { return }
                        self?.request()
                    }
                }
            }
        }
    }

    private func persist(_ next: AccountJournal) throws {
        guard next != journal else { return }
        guard let file else { throw CloudFailure.invalid }
        try JSONEncoder().encode(next).write(to: file, options: [.atomic, .completeFileProtection])
        journal = next
    }

    private func check(_ cloud: ConfigSyncProvider, _ owner: String) async throws {
        try Task.checkCancellation()
        guard try await cloud.identity() == owner else { throw CloudFailure.switched }
        try Task.checkCancellation()
    }

    private func revoke(_ request: Revocation) -> RevocationNotice? {
        let key = request.item.key
        do {
            guard let current = try passwords.tag(key) else { return .missing }
            guard let tag = request.tag, !tag.isEmpty else { return .confirm }
            guard current == tag else { return .changed }
            if try passwords.remove(key, matching: tag) { return nil }
            // A failed comparison consumes consent. Never retry against the replacement.
            do {
                guard let now = try passwords.tag(key) else { return .missing }
                return now == tag ? .confirm : .changed
            } catch CloudFailure.untagged { return .legacy }
            catch { return .confirm }
        } catch CloudFailure.untagged { return .legacy }
        catch { return request.tag?.isEmpty == false ? .retry : .confirm }
    }

    private func synchronize(_ engine: SimpleMailEngine, _ cloud: ConfigSyncProvider, _ owner: String,
                             _ action: Action, _ session: ConfigSyncSession) async throws {
        guard var next = journal else { throw CloudFailure.invalid }
        if profiles.isEmpty { profiles = await providerProfiles() }
        let profiles = Set(profiles.map(\.id))
        try Task.checkCancellation()
        for id in next.document.records.keys {
            next.document.records[id]?.value?.normalizeLocalServers()
        }
        for id in next.observed.keys { next.observed[id]?.normalizeLocalServers() }
        try next.document.validate(owner: owner, profiles: profiles, local: true)
        var removalStatus: String?
        for request in next.revocations ?? [] {
            let item = request.item
            guard sharing else { break }
            guard item.owner == owner, profiles.contains(item.profile), item.generation.isMultiple(of: 2),
                  next.document.sharedItem(accountDigest(item.email)) == item || next.retired?.contains(item) == true
            else { throw CloudFailure.invalid }
            try await check(cloud, owner)
            guard sharing else { break }
            let notice = revoke(request)
            next.note(notice, for: item)
            if let notice {
                removalStatus = notice.message
            } else {
                next.retired?.remove(item)
                if removalStatus == nil { removalStatus = "已移除指定共享副本，本机授权码未变。" }
            }
            if notice != .retry {
                next.revocations?.remove(request)
                next.issuedTags?[item.key] = nil
            }
            try persist(next)
        }
        var local = [String: SyncedAccount]()
        let accounts = try engine.listAccounts()
        refreshPresetFlags(accounts)
        for account in accounts {
            var value = SyncedAccount(account)
            value.normalizeLocalServers()
            guard ["gmail_api", "imap_smtp"].contains(account.transport),
                  local.updateValue(value, forKey: value.id) == nil else { throw CloudFailure.invalid }
            try value.validate(profiles, local: true)
        }
        let previous = next.document
        let requested = previous.records
        next.capture(local)
        switch action {
        case .delete(let id): next.delete(id)
        case .publish(let id):
            guard let old = next.document.records[id], old.value == nil, let value = local[id], !value.needsRepair else { throw CloudFailure.invalid }
            next.document.records[id] = AccountRecord(generation: old.generation + 1, revision: 1, writer: next.device, value: value)
        default: break
        }
        let isolated = next.isolated
        next.rememberRetired(from: previous)
        try persist(next)
        for attempt in 0..<3 {
            try await check(cloud, owner)
            let data = try await cloud.read(owner: owner, initial: !next.initialized)
            try await check(cloud, owner)
            let remote: AccountDocument
            if let data {
                guard data.count <= 800_000, let decoded = try? JSONDecoder().decode(AccountDocument.self, from: data)
                else { throw CloudFailure.invalid }
                remote = decoded
            } else {
                guard !next.initialized else { throw CloudFailure.invalid }
                remote = AccountDocument(version: 1, owner: owner, records: [:])
            }
            try remote.validate(owner: owner, profiles: profiles)
            var merged = next
            // Leave each affected cloud record untouched. A real deletion must still propagate.
            for id in isolated where next.document.records[id]?.value != nil {
                merged.document.records[id] = nil
            }
            try merged.merge(remote)
            try merged.document.validate(owner: owner, profiles: profiles)
            if merged.document != remote || data == nil {
                let encoded = try JSONEncoder().encode(merged.document)
                guard encoded.count <= 800_000 else { throw CloudFailure.invalid }
                // Keep unseen records at revision zero for first-merge priority, but reserve their first write.
                next.proposed = (next.proposed ?? []).union(next.document.records.compactMap { id, entry in
                    !isolated.contains(id) && entry.revision == 0 && remote.records[id] == nil ? id : nil
                })
                try persist(next)
                do { try await cloud.save(encoded, owner: owner) }
                catch CloudFailure.conflict where attempt < 2 { continue }
                try await check(cloud, owner)
            }
            for id in isolated {
                guard let original = next.document.records[id], original.value != nil,
                      remote.records[id]?.newer(than: original) != true else { continue }
                merged.document.records[id] = original
            }
            merged.proposed = next.proposed?.intersection(isolated)
            if merged.proposed?.isEmpty == true { merged.proposed = nil }
            merged.rememberRetired(from: next.document)
            merged.initialized = true
            try persist(merged)
            next = merged
            break
        }
        for account in accounts {
            var current = SyncedAccount(account)
            guard !isolated.contains(current.id), let value = next.document.records[current.id]?.value, current != value else { continue }
            current.name = value.name
            current.sender = value.sender
            current.color = value.color
            guard current != local[current.id] else { continue }
            try await check(cloud, owner)
            try await engine.applySyncedLabels(expected: account, session: session, displayName: value.name, senderName: value.sender, colorHex: value.color)
            try Task.checkCancellation()
            next.observed[current.id] = current
            try persist(next)
        }
        verified = true
        if case .forget(let item) = action, let notice = next.notices?[item.key] {
            removalStatus = notice.message
        }
        status = removalStatus ?? (next.isolated.isEmpty ? "已同步账号配置" : "部分本机服务器设置无效，已隔离。其他账号已同步。")
        switch action {
        case .share(let id), .retrieve(let id):
            guard sharing, !isolated.contains(id), let record = next.document.records[id], let value = record.value, value.shareable,
                  requested[id]?.generation == record.generation,
                  requested[id]?.value?.matchesConnection(value) == true
            else { throw CloudFailure.missingPassword }
            guard let key = next.document.sharedItem(id)?.key else { throw CloudFailure.missingPassword }
            let passwords = passwords
            switch action {
            case .share:
                guard let account = accounts.first(where: { value.matchesConnection(SyncedAccount($0)) }),
                      !account.requiresPresetVerification else {
                    status = presetVerificationNotice
                    return
                }
                guard let password = try await engine.shareablePassword(accountId: account.id), !password.isEmpty
                else { throw CloudFailure.missingPassword }
                try await check(cloud, owner)
                guard sharing else { return }
                let tag = Data(UUID().uuidString.utf8)
                try passwords.add(password, key: key, tag: tag)
                if next.issuedTags == nil { next.issuedTags = [:] }
                next.issuedTags?[key] = tag
                next.notices?[key] = nil
                try persist(next)
                status = "共享副本已存入钥匙串，请等待系统同步。"
            case .retrieve:
                guard local[id] == nil else { throw CloudFailure.duplicatePassword }
                try await check(cloud, owner)
                guard sharing, let password = try passwords.read(key) else { throw CloudFailure.missingPassword }
                let input = DirectAccountInput(profileId: value.profile, email: value.email, displayName: value.name,
                                               senderName: value.sender, proxyId: nil, imap: nil, smtp: nil, colorHex: value.color)
                _ = try await engine.importSyncedAccount(input: input, password: password, session: session)
                try Task.checkCancellation()
                next.observed[id] = value
                try persist(next)
                status = "已添加并暂停邮箱。请检查本机设置后恢复邮件同步。"
            default: break
            }
        default: break
        }
    }
}
