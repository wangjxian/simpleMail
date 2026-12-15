import Foundation
import SimpleMailCore
import SQLite3
import Synchronization

@MainActor private final class Cloud: ConfigSyncProvider {
    var owner = accountDigest("synthetic-user")
    var data: Data?
    var calls = 0
    var writes = 0
    var offline = false
    var conflicts = 0
    var loseAck = false
    var afterRead: (() -> Void)?

    func identity() async throws -> String {
        calls += 1
        if offline { throw CloudFailure.unavailable }
        return owner
    }

    func read(owner: String, initial: Bool) async throws -> Data? {
        precondition(owner == self.owner)
        afterRead?()
        afterRead = nil
        return data
    }

    func save(_ data: Data, owner: String) async throws {
        precondition(owner == self.owner)
        if conflicts > 0 { conflicts -= 1; throw CloudFailure.conflict }
        self.data = data
        writes += 1
        if loseAck { loseAck = false; throw CloudFailure.unavailable }
    }
}

private final class Vault: SharedPasswords, SecretStore, AppleTranslatorBridge, SystemNotificationBridge, SystemProxyResolver {
    let values = Mutex([String: String]())
    let locked = Mutex(false)
    func read(_ key: String) throws -> String? {
        if locked.withLock({ $0 }) { throw CloudFailure.keychain }
        return values.withLock { $0[key] }
    }
    let tags = Mutex([String: Data]())
    let tagReads = Mutex(0)
    func tag(_ key: String) throws -> Data? {
        tagReads.withLock { $0 += 1 }
        if locked.withLock({ $0 }) { throw CloudFailure.locked }
        guard values.withLock({ $0[key] != nil }) else { return nil }
        guard let tag = tags.withLock({ $0[key] }), !tag.isEmpty else { throw CloudFailure.untagged }
        return tag
    }
    func add(_ password: String, key: String, tag: Data) throws {
        guard try read(key) == nil else { throw CloudFailure.duplicatePassword }
        tags.withLock { $0[key] = tag }
        values.withLock { $0[key] = password }
    }
    let block = Mutex(false)
    let entered = Mutex(false)
    let release = DispatchSemaphore(value: 0)
    let failWrite = Mutex(false)
    let failCleanup = Mutex(false)

    let replaceBeforeDelete = Mutex(false)
    let failDelete = Mutex(false)
    let removals = Mutex(0)
    func remove(_ key: String, matching tag: Data) throws -> Bool {
        if locked.withLock({ $0 }) { throw CloudFailure.locked }
        if failDelete.withLock({ $0 }) { throw CloudFailure.keychain }
        if replaceBeforeDelete.withLock({ $0 }) {
            values.withLock { $0[key] = UUID().uuidString }
            tags.withLock { $0[key] = Data(UUID().uuidString.utf8) }
        }
        guard tags.withLock({ $0[key] == tag }) else { return false }
        tags.withLock { $0[key] = nil }
        values.withLock { $0[key] = nil }
        removals.withLock { $0 += 1 }
        return true
    }
    func getSecret(key: String) throws -> String? { try read(key) }
    func setSecret(key: String, value: String) throws {
        if block.withLock({ $0 }) {
            entered.withLock { $0 = true }
            precondition(release.wait(timeout: .now() + 10) == .success)
        }
        values.withLock { $0[key] = value }
        if failWrite.withLock({ $0 }) { throw MailError.Failed(message: "simulated write failure") }
    }
    func deleteSecret(key: String) throws {
        if failCleanup.withLock({ $0 }) { throw MailError.Failed(message: "simulated cleanup failure") }
        values.withLock { $0[key] = nil }
    }
    func localMinute() -> UInt16 { 0 }
    func deliverNotification(notification: FfiSystemNotification) { preconditionFailure() }
    func resolve(url: String) throws -> ProxyOptions { preconditionFailure() }
    func detectSourceLanguage(text: String) -> String? { nil }
    func translateTexts(sourceLang: String, targetLang: String, texts: [String]) async throws -> [String] { preconditionFailure() }
}

private final class Listener: MailEventListener {
    let changed: @MainActor @Sendable () -> Void
    init(_ changed: @escaping @MainActor @Sendable () -> Void) { self.changed = changed }
    func onEvent(event: FfiMailEvent) {
        if case .accountsUpdated = event { Task { @MainActor in changed() } }
    }
}

@MainActor private final class Device {
    let folder: URL
    let defaults: UserDefaults
    let local = Vault()
    var sync = AccountSync()
    var engine: SimpleMailEngine!

    init(_ root: URL, _ name: String) throws {
        folder = root.appendingPathComponent(name)
        defaults = UserDefaults(suiteName: UUID().uuidString)!
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
    }

    func open(_ cloud: Cloud, _ vault: Vault) async throws {
        sync = AccountSync()
        engine = try await SimpleMailEngine.open(dbPath: folder.appendingPathComponent("mail.db").path,
            cacheDir: folder.appendingPathComponent("cache").path, proxyResolver: local, secretStore: local,
            appleTranslator: local, notificationBridge: local, eventListener: Listener { [weak sync] in sync?.accountsChanged() })
        sync.connect(engine: engine, support: folder, cloud: cloud, passwords: vault, defaults: defaults)
        try await settle()
    }

    func settle() async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        repeat {
            try await Task.sleep(for: .milliseconds(40))
            precondition(ContinuousClock.now < deadline, "sync did not settle")
        } while sync.busy
    }

    func run(_ action: AccountSync.Action = .sync) async throws {
        sync.request(action)
        try await settle()
    }

    func add(_ email: String, _ name: String, _ password: String, profile: String = "qq") async throws {
        let input = DirectAccountInput(profileId: profile, email: email, displayName: name, senderName: "Test",
                                       proxyId: nil, imap: nil, smtp: nil, colorHex: "#123456")
        let created = try await engine.importSyncedAccount(input: input, password: password, session: ConfigSyncSession())
        precondition(created.syncPaused)
        try await settle()
    }

    func edit(_ name: String) async throws {
        let a = try engine.listAccounts().first { $0.email == "a@example.test" }!
        _ = try await engine.updateAccount(input: UpdateAccountInput(id: a.id, displayName: name, senderName: "Test",
            proxyId: nil, signatureHtml: "local-only-signature", imap: nil, smtp: nil, colorHex: "#AB12CD"), newSecret: nil)
        try await settle()
    }
}

@main @MainActor
enum AccountSyncProbe {
    static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        try await cancellation(root)
        try await lostAcknowledgement(root)
        try await revocation(root)
        try await revocationEdges(root)
        try await legacyConnections(root)
        try await connections(root)
        let a = try Device(root, "a"), b = try Device(root, "b")
        let cloud = Cloud(), vault = Vault()
        let secret = UUID().uuidString
        let id = accountDigest("a@example.test")
        try await a.open(cloud, vault)
        try await b.open(cloud, vault)
        try await a.add("A@example.test", "first", secret)
        try await b.add("b@example.test", "second", UUID().uuidString)
        precondition(cloud.calls == 0)
        cloud.offline = true
        a.sync.setEnabled(true)
        try await a.settle()
        precondition(!a.sync.enabled && cloud.data == nil)
        cloud.offline = false
        a.sync.setEnabled(true)
        try await a.settle()
        b.sync.setEnabled(true)
        try await b.settle()
        try await a.run()
        precondition(a.sync.pending.count == 1 && b.sync.pending.first?.id == id && cloud.writes == 2)
        precondition(vault.values.withLock { $0.isEmpty })
        b.sync.setSharing(true)
        try await b.run(.retrieve(id))
        precondition(b.sync.status.contains("未找到"))
        a.sync.setSharing(true)
        vault.locked.withLock { $0 = true }
        try await a.run(.share(id))
        precondition(a.sync.status.contains("无法访问"))
        vault.locked.withLock { $0 = false }
        try await a.run(.share(id))
        try await a.run(.share(id))
        precondition(a.sync.status.contains("未覆盖"))
        try await b.run(.retrieve(id))
        try await b.run(.retrieve(id))
        var peer = try b.engine.listAccounts()
        precondition(peer.count == 2 && peer.allSatisfy(\.syncPaused))
        precondition(b.local.values.withLock { $0.values.contains(secret) })
        try await a.run(.forget(a.sync.sharedItem(id)!))
        precondition(vault.values.withLock { $0.isEmpty } && b.local.values.withLock { $0.values.contains(secret) })
        print("PASS disabled, first union, separate consent, missing/locked/duplicate, paused import and local retention")

        let custom = DirectAccountInput(profileId: "custom", email: "custom@example.test", displayName: "",
                                         senderName: "", proxyId: nil, imap: nil, smtp: nil)
        do {
            _ = try await b.engine.importSyncedAccount(input: custom, password: secret, session: ConfigSyncSession())
            preconditionFailure("custom server received a shared password")
        } catch {}
        let writes = cloud.writes
        cloud.conflicts = 1
        try await a.edit("edited")
        precondition(cloud.writes == writes + 1 && cloud.conflicts == 0)
        try await b.run()
        await b.engine.shutdown()
        try await b.open(cloud, vault)
        peer = try b.engine.listAccounts()
        let item = peer.first { $0.email == "a@example.test" }!
        precondition(item.displayName == "edited" && item.colorHex == "#AB12CD" && item.signatureHtml.isEmpty)
        precondition(cloud.writes == writes + 1)
        let payload = String(decoding: cloud.data!, as: UTF8.self)
        let disk = try String(contentsOf: b.folder.appendingPathComponent("account-sync-v1.json"), encoding: .utf8)
        for excluded in [secret, "local-only-signature", "proxy", "signature", "credential", "clientId", "token", "syncPaused", "body", "attachment"] {
            precondition(!payload.contains(excluded) && !disk.contains(excluded))
        }
        let backup = try await a.engine.exportAccountBackup()
        let recovery = String(repeating: "AB", count: 32)
        let sealed = try AccountBackup.seal(backup, recoveryKey: recovery)
        let opened = try AccountBackup.open(sealed, recoveryKey: recovery)
        let restored = try await b.engine.restoreAccountBackup(payload: opened)
        precondition(opened == backup && restored.skipped == 1 && restored.restored == 0)
        print("PASS real event, conflict retry, peer SQLite reopen, no echo, privacy and encrypted backup duplicate handling")

        cloud.offline = true
        try await b.edit("offline-B")
        precondition(b.sync.status.contains("重试"))
        await b.engine.shutdown()
        cloud.offline = false
        try await a.edit("concurrent-A")
        try await b.open(cloud, vault)
        try await a.run()
        try await b.run()
        let left = try a.engine.listAccounts().first!
        let right = try b.engine.listAccounts().first { $0.email == left.email }!
        precondition(left.displayName == right.displayName && ["offline-B", "concurrent-A"].contains(left.displayName))
        do {
            try await b.engine.applySyncedLabels(expected: item, session: ConfigSyncSession(), displayName: "stale", senderName: "", colorHex: "#FFFFFF")
            preconditionFailure("stale update")
        } catch {}
        cloud.offline = true
        try await b.edit("stale-device")
        cloud.offline = false
        try await a.engine.removeAccount(accountId: left.id)
        try await a.settle()
        try await b.run()
        precondition(b.sync.remote(id) == nil)
        let before = cloud.writes
        try await b.edit("local-only")
        await b.engine.shutdown()
        try await b.open(cloud, vault)
        peer = try b.engine.listAccounts()
        precondition(peer.count == 2 && b.sync.remote(id) == nil && cloud.writes == before)
        try await b.run(.publish(id))
        try await a.run()
        precondition(a.sync.pending.contains { $0.id == id })
        print("PASS offline restart, concurrent edits, stale CAS, deletion over stale edits, retained local account, explicit republish")

        let otherID = accountDigest("b@example.test")
        cloud.offline = true
        try await a.run(.delete(otherID))
        precondition(a.sync.status.contains("重试"))
        await a.engine.shutdown()
        cloud.offline = false
        try await a.open(cloud, vault)
        try await b.run()
        precondition(b.sync.remote(otherID) == nil && b.sync.linked.count == 2)
        print("PASS explicit offline removal survives restart without deleting local mail")

        let c = try Device(root, "c")
        let original = UUID().uuidString
        try await c.open(cloud, vault)
        try await c.add("A@example.test", "different", original)
        let unconfigured = AccountSync()
        unconfigured.connect(engine: c.engine, support: c.folder, cloud: nil, passwords: vault, defaults: c.defaults)
        unconfigured.setEnabled(true)
        precondition(!unconfigured.enabled && !unconfigured.available)
        c.sync.setEnabled(true)
        try await c.settle()
        let existing = try c.engine.listAccounts()
        precondition(existing.count == 1 && existing.first?.displayName == "local-only")
        precondition(c.local.values.withLock { $0.count == 1 && $0.values.first == original })
        c.sync.setEnabled(false)
        let calls = cloud.calls
        try await c.edit("changed while disabled")
        precondition(cloud.calls == calls)
        await c.engine.shutdown()
        print("PASS unconfigured build, initial same-address merge, local credential preserved, disabled edit")

        let good = cloud.data
        cloud.data = Data("{}".utf8)
        try await a.run()
        precondition(a.sync.status.contains("无效"))
        cloud.data = good
        let count = cloud.writes
        cloud.afterRead = { a.sync.setEnabled(false) }
        try await a.run(.delete(id))
        precondition(!a.sync.enabled && cloud.writes == count && a.sync.pending.isEmpty)
        cloud.afterRead = { cloud.owner = accountDigest("other-user") }
        try await b.run(.delete(id))
        precondition(!b.sync.enabled && !b.sync.sharing && b.sync.linked.isEmpty && cloud.writes == count)
        b.sync.setEnabled(true)
        try await b.settle()
        precondition(!b.sync.enabled && cloud.writes == count)
        await a.engine.shutdown()
        await b.engine.shutdown()
        print("PASS invalid payload, disable during read, account switch during read and owner pin")
    }
}

private extension AccountSyncProbe {
    static func cancellation(_ root: URL) async throws {
        let cloud = Cloud(), vault = Vault(), a = try Device(root, "source")
        let id = accountDigest("a@example.test"), secret = UUID().uuidString
        try await a.open(cloud, vault)
        try await a.add("a@example.test", "source", secret)
        a.sync.setEnabled(true)
        try await a.settle()
        a.sync.setSharing(true)
        try await a.run(.share(id))
        for mode in ["disable", "switch", "sharing", "interrupted", "failure"] {
            let b = try Device(root, mode), original = UUID().uuidString
            try await b.open(cloud, vault)
            try await b.add("\(mode)@example.test", "original", original)
            b.sync.setEnabled(true)
            try await b.settle()
            b.sync.setSharing(true)
            b.local.block.withLock { $0 = true }
            b.local.failCleanup.withLock { $0 = mode == "interrupted" }
            b.local.failWrite.withLock { $0 = mode == "failure" }
            let owner = cloud.owner
            b.sync.request(.retrieve(id))
            let deadline = ContinuousClock.now + .seconds(6)
            while !b.local.entered.withLock({ $0 }) {
                precondition(ContinuousClock.now < deadline, "import never reached local write")
                try await Task.sleep(for: .milliseconds(5))
            }
            switch mode {
            case "switch":
                cloud.owner = accountDigest("new-owner")
                b.sync.accountChanged()
            case "sharing":
                b.sync.setSharing(false)
                b.sync.setSharing(true)
            case "failure": break
            default: b.sync.setEnabled(false)
            }
            b.local.release.signal()
            try await b.settle()
            await b.engine.shutdown()
            let stranded = b.local.values.withLock { $0.values.contains(secret) }
            precondition(stranded == (mode == "interrupted"))
            b.local.failCleanup.withLock { $0 = false }
            b.local.block.withLock { $0 = false }
            try await b.open(cloud, vault)
            let rows = try b.engine.listAccounts()
            precondition(rows.count == 1 && rows[0].displayName == "original")
            precondition(b.local.values.withLock { $0.count == 1 && $0.values.first == original })
            let ended = ConfigSyncSession()
            ended.invalidate()
            do {
                try await b.engine.applySyncedLabels(expected: rows[0], session: ended, displayName: "invalid",
                                                    senderName: "invalid", colorHex: "#333333")
                preconditionFailure("invalidated session wrote labels")
            } catch {}
            if mode == "sharing" {
                try await b.run(.retrieve(id))
                let fresh = try b.engine.listAccounts()
                precondition(fresh.count == 2 && b.local.values.withLock { $0.values.contains(secret) })
            }
            cloud.owner = owner
            await b.engine.shutdown()
            try await b.open(cloud, vault)
            let reopened = try b.engine.listAccounts()
            precondition(reopened.first(where: { $0.id == rows[0].id }) == rows[0])
            precondition(reopened.count == (mode == "sharing" ? 2 : 1))
            await b.engine.shutdown()
        }
        await a.engine.shutdown()
        print("PASS blocked writes, disable/switch/sharing epoch, cleanup recovery, failed write, labels and fresh session")
    }

    static func lostAcknowledgement(_ root: URL) async throws {
        for populated in [false, true] {
            let cloud = Cloud(), vault = Vault()
            let a = try Device(root, "ack-\(populated)"), b = try Device(root, "ack-peer-\(populated)")
            let id = accountDigest("a@example.test")
            try await a.open(cloud, vault)
            if populated {
                try await a.add("previous@example.test", "previous", UUID().uuidString)
                a.sync.setEnabled(true)
                try await a.settle()
            }
            cloud.loseAck = true
            try await a.add("a@example.test", "initial", UUID().uuidString)
            if !populated { a.sync.setEnabled(true); try await a.settle() }
            precondition(!cloud.loseAck && a.sync.status.contains("重试"))
            if populated {
                cloud.loseAck = true
                try await a.add("second@example.test", "also unconfirmed", UUID().uuidString)
                precondition(!cloud.loseAck && a.sync.status.contains("重试"))
            }
            try await b.open(cloud, vault)
            b.sync.setEnabled(true)
            try await b.settle()
            precondition(b.sync.remote(id)?.name == "initial")
            try await b.add("a@example.test", "peer", UUID().uuidString)
            cloud.offline = true
            try await a.edit("changed offline")
            await a.engine.shutdown()
            cloud.offline = false
            try await b.add("other@example.test", "independent", UUID().uuidString)
            try await a.open(cloud, vault)
            try await b.run()
            await b.engine.shutdown()
            try await b.open(cloud, vault)
            let rows = try b.engine.listAccounts()
            precondition(rows.first(where: { $0.email == "a@example.test" })?.displayName == "changed offline")
            precondition(a.sync.pending.contains { $0.email == "other@example.test" })
            let writes = cloud.writes
            try await a.run()
            try await b.run()
            precondition(cloud.writes == writes && a.sync.remote(id) == b.sync.remote(id))
            let good = cloud.data!
            var json = try JSONSerialization.jsonObject(with: good) as! [String: Any]
            var records = json["records"] as! [String: [String: Any]]
            var value = records[id]!["value"] as! [String: Any]
            value["name"] = "different same stamp"
            records[id]!["value"] = value
            json["records"] = records
            cloud.data = try JSONSerialization.data(withJSONObject: json)
            try await a.run()
            precondition(a.sync.status.contains("无效") && cloud.writes == writes)
            await a.engine.shutdown()
            await b.engine.shutdown()
        }
        print("PASS lost acknowledgement on first and later insert, offline edit, restart convergence, unrelated change and corruption rejection")
    }

    static func revocation(_ root: URL) async throws {
        let cloud = Cloud(), vault = Vault(), a = try Device(root, "revoke"), b = try Device(root, "check-revoke")
        let email = "a@example.test", id = accountDigest(email), original = UUID().uuidString
        try await a.open(cloud, vault)
        try await a.add(email, "a", original)
        a.sync.setEnabled(true)
        try await a.settle()
        a.sync.setSharing(true)
        try await a.run(.share(id))
        let old = a.sync.sharedItem(id)!
        cloud.offline = true
        a.sync.request()
        try await a.run(.forget(old))
        precondition(a.sync.hasRevocations && a.sync.status.contains("尚未撤销"))
        await a.engine.shutdown()
        cloud.offline = false
        try await a.open(cloud, vault)
        precondition(!a.sync.hasRevocations && vault.values.withLock { $0.isEmpty })
        try await b.open(cloud, vault)
        b.sync.setEnabled(true)
        try await b.settle()
        b.sync.setSharing(true)
        try await b.run(.retrieve(id))
        let empty = try b.engine.listAccounts()
        precondition(empty.isEmpty && b.local.values.withLock { $0.isEmpty } && b.sync.status.contains("未找到"))

        try await a.run(.share(id))
        cloud.offline = true
        try await a.run(.forget(old))
        let tag = try vault.tag(old.key)!
        let removed = try vault.remove(old.key, matching: tag)
        precondition(removed)
        try vault.add(UUID().uuidString, key: old.key, tag: Data(UUID().uuidString.utf8))
        cloud.offline = false
        try await a.run()
        precondition(!a.sync.hasRevocations && a.sync.status.contains("更换") && vault.values.withLock { $0.count == 1 })
        try await a.run(.forget(old))
        try await a.run(.share(id))
        try await a.run(.delete(id))
        await a.engine.shutdown()
        try await a.open(cloud, vault)
        precondition(a.sync.retired.contains(old))
        vault.locked.withLock { $0 = true }
        try await a.run(.forget(old))
        precondition(a.sync.hasRevocations && vault.values.withLock { $0.count == 1 })
        vault.locked.withLock { $0 = false }
        await a.engine.shutdown()
        let fresh = UUID().uuidString
        try await b.run()
        try await b.add(email, "b", fresh)
        try await b.run(.publish(id))
        try await b.run(.share(id))
        let current = b.sync.sharedItem(id)!
        precondition(current.key != old.key && vault.values.withLock { $0.count == 2 })
        let owner = cloud.owner
        cloud.owner = accountDigest("different")
        try await a.open(cloud, vault)
        precondition(!a.sync.enabled && a.sync.hasRevocations && vault.values.withLock { $0.count == 2 })
        cloud.owner = owner
        a.sync.setEnabled(true)
        try await a.settle()
        precondition(a.sync.hasRevocations && vault.values.withLock { $0.count == 2 })
        a.sync.setSharing(true)
        try await a.settle()
        precondition(!a.sync.hasRevocations && vault.values.withLock { $0.count == 1 && $0[current.key] == fresh })
        precondition(a.local.values.withLock { $0.count == 1 && $0.values.first == original })
        let c = try Device(root, "fresh-import")
        try await c.open(cloud, vault)
        c.sync.setEnabled(true)
        try await c.settle()
        c.sync.setSharing(true)
        try await c.run(.retrieve(id))
        let imported = try c.engine.listAccounts()
        precondition(imported.count == 1 && c.local.values.withLock { $0.values.first == fresh })
        await a.engine.shutdown()
        await b.engine.shutdown()
        await c.engine.shutdown()
        print("PASS offline revocation, real import denied, retired key, locked retry, owner pin, new generation imports")
    }

    static func connections(_ root: URL) async throws {
        let cloud = Cloud(), vault = Vault(), a = try Device(root, "hosts"), b = try Device(root, "services")
        let email = "a@example.test", id = accountDigest(email), secret = UUID().uuidString
        try await a.open(cloud, vault)
        try await b.open(cloud, vault)
        try await a.add(email, "a", secret)
        a.sync.setEnabled(true)
        try await a.settle()
        let other = UUID().uuidString
        try await b.add(email, "b", other, profile: "163")
        b.sync.setEnabled(true)
        try await b.settle()
        let rows = try b.engine.listAccounts()
        var row = rows[0]
        precondition(row.profileId == "163" && row.displayName == "a" && b.local.values.withLock { $0.values.first == other })
        let local = SyncedAccount(row), remote = b.sync.remote(id)!, profiles = b.sync.profiles
        let left = local.connectionDescription(profiles), right = remote.connectionDescription(profiles)
        precondition(!local.matchesConnection(remote) && left.contains("163") && right.contains("QQ") && right.contains("993"))
        row.transport = "gmail_api"
        row.profileId = "gmail"
        precondition(SyncedAccount(row).connectionDescription(profiles).contains("OAuth"))
        row.transport = "imap_smtp"
        row.profileId = "custom"
        let marker = UUID().uuidString
        for host in ["name:" + marker, "name:443", "a@host", "smtp://host", "a..test", "a.test\n", "a b", "-a", "999.1.2.3", "[::1]"] {
            precondition(!validMailServer(host: host, port: 993))
        }
        for host in ["::1", "2001:db8::1", "::ffff:192.0.2.1", "mail.example.test", "127.0.0.1"] {
            precondition(validMailServer(host: host, port: 993))
        }
        let invalid = Endpoint(host: "name:" + marker, port: 993, starttls: false)
        let valid = Endpoint(host: "2001:db8::1", port: 993, starttls: false)
        row.imap = invalid
        row.smtp = valid
        precondition((try? SyncedAccount(row).validate(Set(profiles.map(\.id)))) == nil)
        let input = DirectAccountInput(profileId: "custom", email: "custom@example.test", displayName: "",
                                       senderName: "", proxyId: nil, imap: invalid, smtp: valid)
        do {
            _ = try await a.engine.addDirectAccount(input: input, password: secret)
            preconditionFailure("invalid custom host accepted")
        } catch {}
        let cloudBefore = cloud.data!
        var json = try JSONSerialization.jsonObject(with: cloudBefore) as! [String: Any]
        var records = json["records"] as! [String: [String: Any]]
        records[id]!["value"] = try JSONSerialization.jsonObject(with: JSONEncoder().encode(SyncedAccount(row)))
        json["records"] = records
        cloud.data = try JSONSerialization.data(withJSONObject: json)
        let writes = cloud.writes
        try await b.run()
        let disk = try String(contentsOf: b.folder.appendingPathComponent("account-sync-v1.json"), encoding: .utf8)
        precondition(b.sync.status.contains("无效") && !disk.contains(marker) && cloud.writes == writes)
        cloud.data = cloudBefore
        try await a.run()
        precondition(!String(decoding: cloud.data!, as: UTF8.self).contains(marker))
        row.imap = valid
        let implicit = SyncedAccount(row)
        row.imap?.starttls = true
        let upgraded = SyncedAccount(row)
        precondition(!implicit.matchesConnection(upgraded) && implicit.connectionDescription(profiles).contains("993 · SSL/TLS"))
        precondition(upgraded.connectionDescription(profiles).contains("993 · STARTTLS"))
        try upgraded.validate(Set(profiles.map(\.id)))
        var custom = input
        custom.imap = valid
        let added = try await a.engine.addDirectAccount(input: custom, password: secret)
        try await a.engine.setAccountSyncPaused(accountId: added.id, paused: true)
        try await a.settle()
        try await b.run()
        let customID = accountDigest(custom.email)
        precondition(b.sync.remote(customID)?.imap?.host == valid.host)
        let saved = try await a.engine.exportAccountBackup()
        let beforeUpdate = cloud.writes
        do {
            _ = try await a.engine.updateAccount(input: UpdateAccountInput(id: added.id, displayName: "bad", senderName: "",
                proxyId: nil, signatureHtml: "", imap: valid, smtp: invalid), newSecret: nil)
            preconditionFailure("invalid update accepted")
        } catch {}
        try await a.run()
        precondition(cloud.writes == beforeUpdate && !String(decoding: cloud.data!, as: UTF8.self).contains(marker))
        let restored = try await b.engine.restoreAccountBackup(payload: saved)
        precondition(restored.restored == 1 && restored.skipped == 1)
        try await b.settle()
        let restoredRow = try b.engine.listAccounts().first { $0.email == custom.email }!
        try await b.engine.setAccountSyncPaused(accountId: restoredRow.id, paused: true)
        _ = try await a.engine.updateAccount(input: UpdateAccountInput(id: added.id, displayName: "changed", senderName: "",
            proxyId: nil, signatureHtml: "", imap: row.imap, smtp: valid), newSecret: nil)
        try await a.settle()
        try await b.run()
        await b.engine.shutdown()
        try await b.open(cloud, vault)
        let retained = try b.engine.listAccounts().first { $0.email == custom.email }!
        precondition(retained.imap == valid && retained.displayName == "changed")
        precondition(b.sync.remote(customID)?.imap?.startTLS == true)
        await a.engine.shutdown()
        await b.engine.shutdown()
        print("PASS host rejection at input/export/import, IPv6, preset/login/port/TLS comparison, no credential redirect")
    }
}

private extension AccountSyncProbe {
    static func revocationEdges(_ root: URL) async throws {
        for mode in ["active", "retired", "locked", "legacy", "absent", "failed"] {
            let cloud = Cloud(), vault = Vault()
            let a = try Device(root, "issue-" + mode), b = try Device(root, "revoke-" + mode)
            let secret = UUID().uuidString
            let email = "a@example.test", id = accountDigest(email)
            try await a.open(cloud, vault)
            try await a.add(email, "sender", secret)
            a.sync.setEnabled(true)
            try await a.settle()
            a.sync.setSharing(true)
            if mode != "absent" { try await a.run(.share(id)) }
            try await b.open(cloud, vault)
            b.sync.setEnabled(true)
            try await b.settle()
            b.sync.setSharing(true)
            let item = b.sync.sharedItem(id)!
            switch mode {
            case "retired":
                try await a.run(.delete(id))
                try await b.run()
                precondition(b.sync.retired.contains(item))
                fallthrough
            case "active": vault.replaceBeforeDelete.withLock { $0 = true }
            case "legacy": vault.tags.withLock { $0[item.key] = nil }
            case "locked": vault.locked.withLock { $0 = true }
            case "failed": vault.failDelete.withLock { $0 = true }
            default: break
            }
            let reads = vault.tagReads.withLock { $0 }
            try await b.run(.forget(item))
            precondition(vault.removals.withLock { $0 == 0 })
            precondition(b.sync.hasRevocations == (mode == "failed"))
            let notice = b.sync.revocationNotice(item)
            switch mode {
            case "active", "retired":
                precondition(vault.tagReads.withLock { $0 - reads == 3 })
                precondition(notice?.contains("更换") == true && !b.sync.status.contains("已移除"))
                vault.replaceBeforeDelete.withLock { $0 = false }
            case "legacy": precondition(notice?.contains("没有标记") == true)
            case "locked":
                precondition(notice?.contains("重新确认") == true)
                vault.locked.withLock { $0 = false }
            case "absent": precondition(notice?.contains("未找到") == true)
            default: precondition(notice?.contains("重试") == true)
            }
            let other = "normal-" + email
            try await a.add(other, "unrelated", UUID().uuidString)
            await b.engine.shutdown()
            if mode == "legacy" || mode == "locked" {
                // Earlier journals queued unknown targets even when no tag had been read.
                let file = b.folder.appendingPathComponent("account-sync-v1.json")
                var log = try JSONSerialization.jsonObject(with: Data(contentsOf: file)) as! [String: Any]
                log["revocations"] = [["item": try JSONSerialization.jsonObject(with: JSONEncoder().encode(item))]]
                log["notices"] = nil
                try JSONSerialization.data(withJSONObject: log).write(to: file, options: .atomic)
            }
            try await b.open(cloud, vault)
            precondition(b.sync.verified && b.sync.remote(accountDigest(other))?.name == "unrelated")
            precondition(b.sync.revocationNotice(item) == notice && vault.removals.withLock { $0 == 0 })
            if mode == "retired" {
                precondition(b.sync.retired.contains(item))
                try await b.run(.forget(item))
                precondition(!b.sync.retired.contains(item) && vault.removals.withLock { $0 == 1 })
                await b.engine.shutdown()
                try await b.open(cloud, vault)
                precondition(!b.sync.retired.contains(item))
            } else {
                let c = try Device(root, "before-" + mode)
                try await c.open(cloud, vault)
                c.sync.setEnabled(true)
                try await c.settle()
                c.sync.setSharing(true)
                try await c.run(.retrieve(id))
                let before = try c.engine.listAccounts()
                precondition(before.count == (mode == "absent" ? 0 : 1))
                if mode == "active" {
                    let replacement = vault.values.withLock { $0[item.key] }
                    precondition(replacement != secret && c.local.values.withLock { $0.values.first == replacement })
                }
                await c.engine.shutdown()
                if mode == "failed" {
                    vault.failDelete.withLock { $0 = false }
                    try await b.run()
                } else if mode != "absent" {
                    try await b.run(.forget(item))
                }
                try await b.run(.retrieve(id))
                let after = try b.engine.listAccounts()
                precondition(after.count == (mode == "legacy" ? 1 : 0))
                precondition(vault.removals.withLock { $0 == (mode == "legacy" || mode == "absent" ? 0 : 1) })
            }
            precondition(a.local.values.withLock { $0.values.contains(secret) })
            await a.engine.shutdown()
            await b.engine.shutdown()
        }
        print("PASS conditional delete race and reread, retired retry after restart, locked peer, untagged, absent, failed delete and peer imports")
    }

    static func legacyConnections(_ root: URL) async throws {
        for repair in [true, false] {
            let cloud = Cloud(), vault = Vault()
            let a = try Device(root, "old-\(repair)"), b = try Device(root, "clean-\(repair)")
            let normal = "a@example.test", custom = "custom-" + normal, id = accountDigest(custom)
            let valid = Endpoint(host: "mail.example.invalid", port: 993, starttls: false)
            let marker = "bad:" + UUID().uuidString
            let bad = Endpoint(host: marker, port: 993, starttls: false)
            try await a.open(cloud, vault)
            try await a.add(normal, "normal", UUID().uuidString)
            let preset = try a.engine.listAccounts()[0]
            let input = DirectAccountInput(profileId: "custom", email: custom, displayName: "original",
                                           senderName: "", proxyId: nil, imap: valid, smtp: valid)
            let row = try await a.engine.addDirectAccount(input: input, password: UUID().uuidString)
            try await a.engine.setAccountSyncPaused(accountId: row.id, paused: true)
            try await a.settle()
            a.sync.setEnabled(true)
            try await a.settle()
            try await a.run(.delete(id))
            try await a.run(.publish(id))
            let backup = try await a.engine.exportAccountBackup()
            let original = a.local.values.withLock { $0 }
            let baseline = try a.engine.listAccounts()
            let malformed: [(String, Endpoint?, Endpoint?)] = [
                ("qq", bad, valid), ("qq", nil, valid), ("qq", valid, valid),
                ("custom", nil, nil), ("custom", valid, nil), ("custom", bad, valid)
            ]
            for (profile, imap, smtp) in malformed {
                var invalid = input
                invalid.email = "invalid-" + custom
                invalid.profileId = profile
                invalid.imap = imap
                invalid.smtp = smtp
                let added = try? await a.engine.addDirectAccount(input: invalid, password: UUID().uuidString)
                let edit = UpdateAccountInput(id: profile == "qq" ? preset.id : row.id, displayName: "rejected",
                    senderName: "", proxyId: nil, signatureHtml: "", imap: imap, smtp: smtp)
                let changed = try? await a.engine.updateAccount(input: edit, newSecret: UUID().uuidString)
                var json = try JSONSerialization.jsonObject(with: backup) as! [String: Any]
                var records = json["accounts"] as! [[String: Any]]
                let index = records.firstIndex { ($0["email"] as? String) == custom }!
                records[index]["email"] = invalid.email
                var config = records[index]["connection"] as! [String: Any]
                config["profile_id"] = profile
                func encode(_ server: Endpoint?) -> [String: Any]? {
                    server.map { ["host": $0.host, "port": Int($0.port), "starttls": $0.starttls] }
                }
                config["imap"] = encode(imap)
                config["smtp"] = encode(smtp)
                records[index]["connection"] = config
                json["accounts"] = records
                let payload = try JSONSerialization.data(withJSONObject: json)
                let restored = try? await a.engine.restoreAccountBackup(payload: payload)
                let current = try a.engine.listAccounts()
                precondition(added == nil && changed == nil && restored == nil && current == baseline)
                precondition(a.local.values.withLock { $0 == original })
            }
            let file = a.folder.appendingPathComponent("account-sync-v1.json")
            let initial = cloud.data!
            func stamp(_ data: Data) throws -> (String, Int, Int) {
                let doc = try JSONSerialization.jsonObject(with: data) as! [String: Any]
                let records = doc["records"] as! [String: [String: Any]]
                let r = records[id]!
                return (doc["owner"] as! String, r["generation"] as! Int, r["revision"] as! Int)
            }
            let start = try stamp(initial)
            precondition(start.1 == 2)
            await a.engine.shutdown()
            let text = try String(contentsOf: file, encoding: .utf8)
            var log = try JSONSerialization.jsonObject(with: Data(text.replacingOccurrences(of: valid.host, with: marker).utf8)) as! [String: Any]
            var document = log["document"] as! [String: Any]
            var entries = document["records"] as! [String: [String: Any]]
            var redundant = entries[accountDigest(normal)]!["value"] as! [String: Any]
            redundant["imap"] = ["host": marker, "port": 993, "startTLS": false]
            entries[accountDigest(normal)]!["value"] = redundant
            document["records"] = entries
            log["document"] = document
            try JSONSerialization.data(withJSONObject: log).write(to: file, options: .atomic)
            var db: OpaquePointer?
            precondition(sqlite3_open(a.folder.appendingPathComponent("mail.db").path, &db) == SQLITE_OK)
            let inject = "UPDATE accounts SET imap_host='\(marker)',smtp_host='\(marker)',imap_port=993,smtp_port=465"
            precondition(sqlite3_exec(db, inject, nil, nil, nil) == SQLITE_OK)
            sqlite3_close(db)
            try await a.open(cloud, vault)
            precondition(a.sync.verified && a.sync.isolated.map(\.id) == [id] && cloud.data == initial)
            let invalidBackup = try? await a.engine.exportAccountBackup()
            precondition(invalidBackup == nil)
            let loaded = try a.engine.listAccounts().first { $0.id == preset.id }!
            precondition(loaded.imap == nil && loaded.smtp == nil && loaded.requiresPresetVerification)
            let normalID = accountDigest(normal)
            a.sync.setSharing(true)
            try await a.run(.share(normalID))
            let refused = try await a.engine.shareablePassword(accountId: loaded.id)
            precondition(refused == nil && a.sync.status == presetVerificationNotice)
            precondition(a.sync.unverifiedPresets.contains(normalID) && vault.values.withLock { $0.isEmpty })
            let cancelled = ConfigSyncSession()
            cancelled.invalidate()
            do {
                try await a.engine.reauthorizeDirectAccount(accountId: loaded.id, password: UUID().uuidString, session: cancelled)
                preconditionFailure("cancelled reauthorization was accepted")
            } catch {}
            try await a.edit("normal changed")
            let afterEdit = try a.engine.listAccounts().first { $0.id == loaded.id }!
            precondition(afterEdit.requiresPresetVerification && a.local.values.withLock { $0 == original })
            try await b.open(cloud, vault)
            b.sync.setEnabled(true)
            try await b.settle()
            precondition(b.sync.remote(accountDigest(normal))?.name == "normal changed")
            precondition(b.sync.remote(id)?.imap?.host == valid.host && !String(decoding: cloud.data!, as: UTF8.self).contains(marker))
            let held = try stamp(cloud.data!)
            precondition(held == start)
            await a.engine.shutdown()
            try await a.open(cloud, vault)
            precondition(a.sync.isolated.map(\.id) == [id])
            if repair {
                let edit = UpdateAccountInput(id: row.id, displayName: "repaired", senderName: "",
                                              proxyId: nil, signatureHtml: "", imap: valid, smtp: valid)
                _ = try await a.engine.updateAccount(input: edit, newSecret: nil)
            } else {
                try await a.engine.removeAccount(accountId: row.id)
            }
            try await a.settle()
            try await a.run()
            await a.engine.shutdown()
            try await a.open(cloud, vault)
            try await b.run()
            let end = try stamp(cloud.data!)
            precondition(end.0 == start.0 && a.sync.isolated.isEmpty)
            if repair {
                precondition(end.1 == start.1 && end.2 > start.2 && b.sync.remote(id)?.name == "repaired")
                precondition(a.local.values.withLock { $0 == original })
            } else {
                precondition(end.1 == start.1 + 1 && b.sync.remote(id) == nil)
                precondition(a.local.values.withLock { $0.count == 1 })
            }
            let clean = try await a.engine.exportAccountBackup()
            precondition(!String(decoding: clean, as: UTF8.self).contains(marker))
            precondition(!String(decoding: cloud.data!, as: UTF8.self).contains(marker))
            await a.engine.shutdown()
            await b.engine.shutdown()
        }
        print("PASS connection shape rejection before writes, legacy preset projection, isolated invalid journal, correction and deletion across restarts")
    }
}
