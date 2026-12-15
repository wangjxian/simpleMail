import Foundation
import SimpleMailCore
import SQLite3

// Host substitutes for the iOS registration boundary. Channel writes use the real engine.
struct AppError: Error { init(_ message: String) {} }
struct NoPushRedirect {}
enum NotificationBridge { static func authorize() async throws -> Bool { true } }
enum ProbeBundle {
    static func object(forInfoDictionaryKey key: String) -> Any? { key == "SMCloudSigning" ? "YES" : "development" }
}
@MainActor enum ProbeDefaults {
    static let standard = UserDefaults(suiteName: UUID().uuidString)!
}
@MainActor enum KeychainStore {
    static var raw: String?
    static var locked = false
    static var failRemoval = false
    static var removals = 0
    static func get(_ key: String) throws -> String? {
        if locked { throw AppError("locked") }
        return raw
    }
    static func set(_ value: String, for key: String) throws { precondition(!locked); raw = value }
    static func remove(_ key: String) throws {
        precondition(!locked)
        removals += 1
        if failRemoval { throw AppError("remove") }
        raw = nil
    }
}
@MainActor final class UIApplication {
    static let shared = UIApplication()
    var registrations = 0
    func registerForRemoteNotifications() { registrations += 1 }
    func unregisterForRemoteNotifications() {}
}
@MainActor final class UNUserNotificationCenter {
    static let instance = UNUserNotificationCenter()
    static func current() -> UNUserNotificationCenter { instance }
    enum Permission { case authorized, provisional }
    let authorizationStatus = Permission.authorized
    var beforeReturn: (() -> Void)?
    func notificationSettings() async -> UNUserNotificationCenter {
        beforeReturn?()
        beforeReturn = nil
        return self
    }
    func setBadgeCount(_ count: Int) async throws {}
}
@MainActor final class ProbeSession {
    static var requests: [String] = []
    static var code = 204
    static var hold = false
    static var pending: CheckedContinuation<Int, Never>?
    init(configuration: URLSessionConfiguration, delegate: NoPushRedirect, delegateQueue: OperationQueue?) {}
    func invalidateAndCancel() {}
    func data(for request: URLRequest) async throws -> (Data, URLResponse) {
        let data = try JSONSerialization.jsonObject(with: request.httpBody!) as! [String: Any]
        Self.requests.append(data["token"] as? String ?? "remove")
        let code = Self.hold ? await withCheckedContinuation { Self.pending = $0 } : Self.code
        if code == 0 { throw URLError(.timedOut) }
        if code == -1 { throw URLError(.notConnectedToInternet) }
        return (Data(), HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: nil, headerFields: nil)!)
    }
}

@MainActor enum PushLifecycle {
    static func wait(_ condition: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while !condition() {
            precondition(ContinuousClock.now < deadline)
            try await Task.sleep(for: .milliseconds(5))
        }
    }

    static func run(_ root: URL, _ offline: Offline) async throws {
        let path = root.appending(path: "lifecycle.sqlite").path
        func open() async throws -> SimpleMailEngine {
            try await SimpleMailEngine.open(dbPath: path, cacheDir: root.appending(path: "probe-cache").path,
                proxyResolver: offline, secretStore: offline, appleTranslator: offline,
                notificationBridge: offline, eventListener: offline)
        }
        var engine = try await open()
        var handle: OpaquePointer?
        precondition(sqlite3_open(path, &handle) == SQLITE_OK)
        precondition(sqlite3_busy_timeout(handle, 5000) == SQLITE_OK)
        defer { sqlite3_close(handle) }
        func sql(_ query: String) { precondition(sqlite3_exec(handle, query, nil, nil, nil) == SQLITE_OK) }
        func channel() -> String? {
            var statement: OpaquePointer?
            let query = "SELECT value_json FROM settings WHERE key='notification:push:v1'"
            precondition(sqlite3_prepare_v2(handle, query, -1, &statement, nil) == SQLITE_OK)
            defer { sqlite3_finalize(statement) }
            guard sqlite3_step(statement) == SQLITE_ROW else { return nil }
            return String(cString: sqlite3_column_text(statement, 0))
        }
        func reopen() async throws {
            sql("UPDATE accounts SET sync_paused=1")
            await engine.shutdown()
            engine = try await open()
            sql("UPDATE accounts SET sync_paused=0")
        }
        let insert = "INSERT INTO accounts(id,email,provider_id,transport,keychain_ref,updated_at) VALUES ('one','a@example.test','qq','imap_smtp','unused',0)"
        sql(insert)
        sql(insert.replacingOccurrences(of: "'one'", with: "'two'").replacingOccurrences(of: "a@", with: "b@"))
        let ns = String(repeating: "a", count: 64)
        func config(_ id: String) throws -> PushConfiguration {
            let owner = try engine.pushAccountKey(accountId: id, namespace: ns)!
            return PushConfiguration(localID: id, owner: owner, namespace: ns, server: "https://example.invalid",
                credential: String(repeating: id == "one" ? "b" : "c", count: 64), environment: "development", forwarding: false)
        }
        let first = try config("one"), second = try config("two")
        let app = UIApplication.shared
        var push = RemotePush()
        func start(_ value: PushConfiguration) async throws {
            let before = app.registrations
            push.enable(value, engine: engine)
            try await wait { app.registrations == before + 1 }
        }
        var original = try engine.getNotificationSettings()
        original.systemEnabled = true
        original.enabledAccounts = ["one", "two"]
        try engine.saveNotificationSettings(settings: original)
        for change in ["sync_paused=1", "email='changed@example.test'", "delete"] {
            try await start(first)
            sql(change == "delete" ? "DELETE FROM accounts WHERE id='one'" : "UPDATE accounts SET \(change) WHERE id='one'")
            push.registered(Data([1]))
            precondition(push.config == nil && channel() == nil)
            sql(change == "delete" ? insert : "UPDATE accounts SET email='a@example.test',sync_paused=0 WHERE id='one'")
        }
        let before = app.registrations
        UNUserNotificationCenter.current().beforeReturn = { sql("UPDATE accounts SET sync_paused=1 WHERE id='one'") }
        push.enable(first, engine: engine)
        try await wait { push.config == nil }
        precondition(app.registrations == before)
        sql("UPDATE accounts SET sync_paused=0 WHERE id='one'")
        try await start(first)
        push.registered(Data([2]))
        sql("UPDATE accounts SET sync_paused=1 WHERE id='one'")
        try await wait { push.config == nil }
        sql("UPDATE accounts SET sync_paused=0 WHERE id='one'")
        try await start(first)
        push.disable()
        push.enable(second, engine: engine)
        try await wait { push.status.contains("等待上次") }
        push.registered(Data([3]))
        precondition(ProbeSession.requests.isEmpty && push.config == second)
        ProbeSession.hold = true
        push.registered(Data([4]))
        try await wait { ProbeSession.pending != nil }
        ProbeSession.hold = false
        push.disable()
        try await wait { push.config == nil }
        try await start(first)
        push.registered(Data([5]))
        try await wait { push.status == "设备绑定已确认。" }
        ProbeSession.pending?.resume(returning: 403)
        ProbeSession.pending = nil
        await Task.yield()
        precondition(push.config == first && channel() == #"["one",true,false]"#)
        precondition(ProbeSession.requests == ["04", "remove", "05"])
        print("PASS first callback pause/delete/switch, suspended resume, queued bind and stale callback: 0 stale binds, 2 valid binds")

        for code in [403, 0, -1] {
            ProbeSession.code = code
            let previous = ProbeSession.requests.count
            push.disable()
            try await wait { ProbeSession.requests.count == previous + 1 }
            precondition(push.stopping && channel() != nil && KeychainStore.raw != nil)
        }
        // Startup replays pending wakeups through the real notification dispatcher.
        sql("""
        INSERT INTO folders(id,account_id,remote_name,display_name,role,uid_validity)
            VALUES (1,'one','INBOX','Inbox','inbox',17),(2,'two','INBOX','Inbox','inbox',17);
        INSERT INTO messages(id,account_id,thread_key,received_at,snooze_woke_at)
            VALUES (1,'one','a',1,unixepoch()),(2,'two','b',1,unixepoch());
        INSERT INTO message_folders VALUES (1,1,1),(2,2,1);
        """)
        try await reopen()
        try await wait { offline.deliveries.withLock { $0.contains(2) } }
        push = RemotePush()
        ProbeSession.code = 403
        push.connect(engine)
        push.resume()
        try await wait { push.status.contains("待重试") }
        let stale = push.cleanupID!
        precondition(ProbeSession.requests.suffix(4).allSatisfy { $0 == "remove" })
        precondition(push.stopping && channel() != nil)
        precondition(offline.deliveries.withLock { $0 } == [2])
        push.confirmLocalRemoval(stale)
        try await reopen()
        try await wait { offline.deliveries.withLock { $0.contains(1) } }
        precondition(offline.deliveries.withLock { $0 } == [2, 1])
        precondition(channel() == nil && KeychainStore.raw == nil && !push.stopping)
        let restored = try engine.getNotificationSettings()
        precondition(restored.systemEnabled && restored.enabledAccounts == original.enabledAccounts)
        push = RemotePush()
        push.connect(engine)
        ProbeSession.code = 204
        try await start(second)
        push.registered(Data([6]))
        try await wait { push.status == "设备绑定已确认。" }
        push.confirmLocalRemoval(stale)
        precondition(push.config == second && channel() == #"["two",true,false]"#)
        ProbeSession.hold = true
        push.disable()
        try await wait { ProbeSession.pending != nil }
        push.confirmLocalRemoval(stale)
        precondition(push.config == second && push.stopping)
        push.confirmLocalRemoval(push.cleanupID!)
        ProbeSession.hold = false
        try await start(second)
        push.registered(Data([8]))
        try await wait { push.status == "设备绑定已确认。" }
        ProbeSession.pending?.resume(returning: 204)
        ProbeSession.pending = nil
        await Task.yield()
        precondition(push.config == second && channel() == #"["two",true,false]"# && !push.stopping)
        print("PASS revoke 403, timeout, offline and restart 403 keep channel; local sink [2] -> [2,1] after confirmed cleanup; re-pair successful")

        original.systemEnabled = false
        original.dndEnabled = true
        try engine.saveNotificationSettings(settings: original)
        try await reopen()
        KeychainStore.locked = true
        push = RemotePush()
        push.connect(engine)
        precondition(push.locked && !push.missing && push.cleanupID == nil && channel() != nil)
        KeychainStore.locked = false
        push.connect(engine)
        precondition(push.config == second)
        let saved = KeychainStore.raw
        KeychainStore.raw = nil
        push = RemotePush()
        push.connect(engine)
        precondition(push.missing && !push.locked && channel() != nil)
        let missing = push.cleanupID!
        KeychainStore.locked = true
        push.confirmLocalRemoval(missing)
        precondition(channel() != nil)
        KeychainStore.locked = false
        KeychainStore.raw = saved
        push.confirmLocalRemoval(missing)
        precondition(KeychainStore.raw == saved && channel() != nil)
        KeychainStore.raw = nil
        push.confirmLocalRemoval(missing)
        try await reopen()
        precondition(channel() == nil)
        let preferences = try engine.getNotificationSettings()
        precondition(!preferences.systemEnabled && preferences.dndEnabled)
        push = RemotePush()
        push.connect(engine)
        try await start(first)
        push.registered(Data([7]))
        try await wait { push.status == "设备绑定已确认。" }
        push.disable()
        try await wait { push.config == nil }
        precondition(ProbeSession.requests == ["04", "remove", "05", "remove", "remove", "remove", "remove", "06", "remove", "08", "07", "remove"])
        precondition(channel() == nil && KeychainStore.raw == nil)
        print("PASS locked preserved, missing confirmed, restored item protected; local off/DND on preserved; re-pair and 204 removal; 5 binds / 7 unbinds total")

        try await start(first)
        push.registered(Data([9]))
        try await wait { push.status == "设备绑定已确认。" }
        let valid = KeychainStore.raw!
        let requests = ProbeSession.requests, registrations = app.registrations, removals = KeychainStore.removals
        let storedChannel = channel()
        let defaults = ProbeDefaults.standard.dictionaryRepresentation() as NSDictionary
        KeychainStore.raw = "{}"
        for _ in 0..<2 {
            try await reopen()
            push = RemotePush()
            push.connect(engine)
            push.resume()
            push.enable(second, engine: engine)
            precondition(push.corrupt && !push.locked && !push.missing && push.config == nil)
            precondition(push.cleanupID != nil && push.status.contains("损坏"))
            precondition(KeychainStore.raw == "{}" && channel() == storedChannel && storedChannel != nil)
        }
        let staleCorrupt = push.cleanupID!
        KeychainStore.locked = true
        push.confirmLocalRemoval(staleCorrupt)
        precondition(channel() == storedChannel && KeychainStore.raw == "{}")
        KeychainStore.locked = false
        var partial = try JSONSerialization.jsonObject(with: Data(valid.utf8)) as! [String: Any]
        partial.removeValue(forKey: "localID")
        let incomplete = String(decoding: try JSONSerialization.data(withJSONObject: partial), as: UTF8.self)
        precondition(PushConfiguration.decode(incomplete) == nil)
        for replacement: String? in [nil, incomplete, valid] {
            KeychainStore.raw = replacement
            push.confirmLocalRemoval(staleCorrupt)
            precondition(channel() == storedChannel && KeychainStore.raw == replacement)
        }
        push.connect(engine)
        precondition(push.config == first && !push.corrupt && push.cleanupID == nil)
        KeychainStore.raw = "{}"
        push.connect(engine)
        push.confirmLocalRemoval(staleCorrupt)
        precondition(KeychainStore.removals == removals && channel() == storedChannel)
        let confirmed = push.cleanupID!
        KeychainStore.failRemoval = true
        push.confirmLocalRemoval(confirmed)
        precondition(push.corrupt && KeychainStore.raw == "{}" && channel() == storedChannel)
        precondition(push.status.contains("清理未完成"))
        precondition(KeychainStore.removals == removals + 1 && defaults == ProbeDefaults.standard.dictionaryRepresentation() as NSDictionary)
        KeychainStore.failRemoval = false
        push.confirmLocalRemoval(confirmed)
        precondition(KeychainStore.removals == removals + 2 && KeychainStore.raw == nil && channel() == nil)
        precondition(!push.corrupt && push.cleanupID == nil && push.status.contains("未确认服务端注销"))
        try await reopen()
        push = RemotePush()
        push.connect(engine)
        let retained = try engine.getNotificationSettings()
        precondition(channel() == nil && !retained.systemEnabled && retained.dndEnabled)
        precondition(ProbeSession.requests == requests && app.registrations == registrations)
        try await start(second)
        push.registered(Data([10]))
        try await wait { push.status == "设备绑定已确认。" }
        push.confirmLocalRemoval(confirmed)
        precondition(push.config == second && channel() == #"["two",true,false]"# && KeychainStore.raw != nil)
        precondition(ProbeSession.requests == requests + ["0a"])
        await engine.shutdown()
        print("PASS corrupt over 2 reopens, locked/changed/restored/stale refused, removal failure preserved state; 0 HTTP until re-pair, 1 new bind")
    }
}
