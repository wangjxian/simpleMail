import Foundation
import SimpleMailCore
import SQLite3
import Synchronization

final class Offline: SecretStore, AppleTranslatorBridge, SystemNotificationBridge, SystemProxyResolver, MailEventListener {
    func getSecret(key: String) throws -> String? { nil }
    func setSecret(key: String, value: String) throws { preconditionFailure() }
    func deleteSecret(key: String) throws { preconditionFailure() }
    func localMinute() -> UInt16 { 0 }
    let deliveries = Mutex<[Int64]>([])
    func deliverNotification(notification: FfiSystemNotification) {
        deliveries.withLock { $0.append(notification.messageId) }
    }
    func resolve(url: String) throws -> ProxyOptions { preconditionFailure() }
    func detectSourceLanguage(text: String) -> String? { nil }
    func translateTexts(sourceLang: String, targetLang: String, texts: [String]) async throws -> [String] { preconditionFailure() }
    func onEvent(event: FfiMailEvent) {}
}

@main enum PushProbe {
    static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1])
        let data = try Data(contentsOf: root.appending(path: "push.json"))
        let info = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        let push = PushEnvelope(info)!
        precondition(PushEnvelope(info.merging(["messageId": 99]) { _, new in new }) == nil)
        precondition(PushEnvelope(["message": push.message, "account": push.account]) == nil)
        let path = root.appending(path: "phone.sqlite").path
        let offline = Offline()
        let engine = try await SimpleMailEngine.open(dbPath: path, cacheDir: root.appending(path: "cache").path,
            proxyResolver: offline, secretStore: offline, appleTranslator: offline, notificationBridge: offline, eventListener: offline)
        var db: OpaquePointer?
        precondition(sqlite3_open(path, &db) == SQLITE_OK)
        precondition(sqlite3_busy_timeout(db, 5000) == SQLITE_OK)
        defer { sqlite3_close(db) }
        func sql(_ query: String) {
            precondition(sqlite3_exec(db, query, nil, nil, nil) == SQLITE_OK, String(cString: sqlite3_errmsg(db)))
        }
        sql("""
        INSERT INTO accounts(id,email,provider_id,transport,keychain_ref,updated_at)
            VALUES ('phone','box@example.test','qq','imap_smtp','unused',0),('other','other@example.test','qq','imap_smtp','unused',0);
        INSERT INTO folders(id,account_id,remote_name,display_name,role,uid_validity)
            VALUES (8,'phone','INBOX','Inbox','inbox',17),(9,'other','INBOX','Inbox','inbox',17);
        INSERT INTO messages(id,account_id,thread_key,rfc_message_id,received_at)
            VALUES (2,'other','a','<2@example.test>',1),(88,'phone','b','<2@example.test>',1);
        INSERT INTO message_folders VALUES (2,9,2),(88,8,1);
        """)
        let config = PushConfiguration(localID: "phone", owner: push.account, namespace: String(repeating: "a", count: 64),
            server: "https://example.invalid", credential: String(repeating: "b", count: 64), environment: "development", forwarding: false)
        let bind = try config.deviceRequest(token: "abc0", revision: 10)
        let bound = try JSONSerialization.jsonObject(with: bind.httpBody!) as! [String: Any]
        precondition(bind.url?.path == "/device" && bound["account"] as? String == push.account)
        precondition(bound["token"] as? String == "abc0" && bound.count == 4)
        let removal = try config.deviceRequest(token: nil, revision: 11)
        let removed = try JSONSerialization.jsonObject(with: removal.httpBody!) as! [String: Any]
        precondition(removed["token"] is NSNull && removed["account"] is NSNull)
        precondition(config.matches(push, engine: engine))
        precondition(config.resolve(push, engine: engine) == nil)
        sql("""
        INSERT INTO messages(id,account_id,thread_key,rfc_message_id,received_at) VALUES (99,'phone','c','<2@example.test>',1);
        INSERT INTO message_folders VALUES (99,8,2);
        """)
        let local = config.resolve(push, engine: engine)!
        precondition(config.resolve(push, engine: engine, candidate: 88) == nil)
        precondition(config.resolve(push, engine: engine, candidate: 99) == 99)
        let summary = try engine.messageSummary(messageId: local)
        precondition(local == 99 && summary?.accountId == "phone")
        let badge = try engine.pushUnread(accountId: "phone")
        precondition((info["aps"] as? [String: Any])?["badge"] as? Int64 == badge && badge == 2)
        sql("UPDATE messages SET is_read=1 WHERE id=99")
        let remaining = try engine.pushUnread(accountId: "phone")
        precondition(remaining == 1)
        sql("UPDATE accounts SET sync_paused=1 WHERE id='phone'")
        precondition(config.resolve(push, engine: engine) == nil)
        sql("UPDATE accounts SET sync_paused=0, email='new@example.test' WHERE id='phone'")
        precondition(config.resolve(push, engine: engine) == nil)
        await engine.shutdown()
        try await PushLifecycle.run(root, offline)
        print("PASS Swift receiver, deferred lookup, cross-account and duplicate Message-ID isolation, badge 2 -> 1, pause and switch")
    }
}
