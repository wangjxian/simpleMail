import CryptoKit
import Foundation
import SQLite3
import SimpleMailCore

private final class Offline: SecretStore, SystemNotificationBridge {
    func getSecret(key: String) throws -> String? { nil }
    func setSecret(key: String, value: String) throws { preconditionFailure() }
    func deleteSecret(key: String) throws { preconditionFailure() }
    func localMinute() -> UInt16 { 0 }
    func deliverNotification(notification: FfiSystemNotification) throws { preconditionFailure() }
}

@main @MainActor
enum MacMailboxProbe {
    static func waitFor(_ condition: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !condition() {
            precondition(ContinuousClock.now < deadline, "Mailbox state did not converge")
            try await Task.sleep(for: .milliseconds(20))
        }
    }

    static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        let path = root.appendingPathComponent("mail.db").path
        let files = FileManager.default
        precondition(!files.fileExists(atPath: path))
        var db: OpaquePointer?
        precondition(sqlite3_open(path, &db) == SQLITE_OK)
        defer { sqlite3_close(db) }
        func sql(_ query: String) {
            precondition(sqlite3_exec(db, query, nil, nil, nil) == SQLITE_OK, String(cString: sqlite3_errmsg(db)))
        }
        for name in ["schema", "schema_m23"] {
            sql(try String(contentsOfFile: "rust/crates/simplemail-core/src/\(name).sql", encoding: .utf8))
        }
        sql("""
        PRAGMA user_version=2;
        INSERT INTO accounts(id,email,provider_id,transport,keychain_ref,sync_paused,updated_at)
            VALUES ('fixture','box@example.test','custom','imap','unused',1,0);
        INSERT INTO folders(id,account_id,remote_name,display_name,role,uid_validity)
            VALUES (1,'fixture','INBOX','Inbox','inbox',1),(2,'fixture','Work','Work',NULL,1);
        WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<10000)
        INSERT INTO messages(id,account_id,thread_key,subject,from_addr,received_at)
            SELECT i,'fixture','k-'||min(i,9999),'mail '||i,'test@example.test',unixepoch()-60-(10000-i)*400 FROM c;
        INSERT INTO message_folders SELECT id,1,id FROM messages;
        """)
        let digest = SHA256.hash(data: Data("fixture".utf8)).map { String(format: "%02x", $0) }.joined()
        for id in [9999, 10000] {
            let body = root.appendingPathComponent("cache/bodies/\(digest)/\(id)/body.json")
            try files.createDirectory(at: body.deletingLastPathComponent(), withIntermediateDirectories: true)
            let json: [String: Any] = [
                "subject": "mail \(id)", "from_name": "Fixture", "from_addr": "test@example.test",
                "html": "<p>hello</p>", "plain_text": "hello", "snippet": "hello", "blocks": [],
                "privacy": ["has_remote_images": false, "remote_image_count": 0, "tracker_count": 0],
                "content_hash": "fixture-\(id)",
            ]
            try JSONSerialization.data(withJSONObject: json).write(to: body)
            sql("UPDATE messages SET body_path='\(body.path.replacingOccurrences(of: "'", with: "''"))' WHERE id=\(id)")
        }
        let store = AppStore()
        let engine = try await SimpleMailEngine.open(
            dbPath: path, cacheDir: root.appendingPathComponent("cache").path,
            proxyResolver: SystemProxyBridge(), secretStore: Offline(), appleTranslator: AppleTranslationBridge(),
            notificationBridge: Offline(), eventListener: EventBridge { [weak store] in store?.receive($0) })
        store.engine = engine
        sql("UPDATE messages SET snooze_woke_at=unixepoch() WHERE id=1")
        store.refresh()
        try await waitFor { store.dateSections.first?.messages.first?.id == 1 && !store.loadingMessages }
        precondition(store.messages[0].receivedAt < store.messages[0].listSortAt)
        store.showNotification(account: "fixture", message: 10000, outbox: false)
        try await waitFor { !store.detailLoading }
        let older = try engine.messageSummary(messageId: 9999)
        let latest = try engine.messageSummary(messageId: 10000)
        precondition(store.currentDetail?.summary.id == 10000 && older?.isRead == false && latest?.isRead == true,
                     "notification opened \(store.detail?.summary.id ?? -1), \(store.detailError ?? "wrong read flags")")
        store.choose([])
        store.choose([10000])
        try await waitFor { !store.detailLoading }
        precondition(store.currentDetail?.summary.id == 9999)
        store.loadOlderIfNeeded(appearing: store.messages[0].id)
        precondition(store.messages.count == 150)
        for count in [300, 450, 600] {
            let trigger = store.messages.suffix(10).first!.id
            store.loadOlderIfNeeded(appearing: trigger)
            store.loadOlderIfNeeded(appearing: trigger)
            try await waitFor { store.messages.count >= count && !store.loadingMessages }
            precondition(store.messages.count == count)
        }
        let target = store.messages[499].id
        store.setStarred([target], isStarred: true)
        try await waitFor { store.messages[499].isStarred }
        precondition(store.move(ids: [target], to: 2))
        try await waitFor { !store.messages.contains { $0.id == target } }
        store.refreshList()
        store.mailbox = .folder(2, "fixture", nil)
        try await waitFor { store.messages.map(\.id) == [target] }
        print("PASS: snooze, notification, conversation, automatic paging, deep refresh, folder switch")

        let draft = ComposeDraftState(store: store, account: store.accounts[0])
        store.composeWindows[draft.token] = draft
        draft.input.subject = "first"
        precondition(draft.persistLocally(force: true))
        draft.input.subject = "edited"
        draft.changed()
        sql("CREATE TRIGGER fail_save BEFORE UPDATE ON drafts BEGIN SELECT RAISE(ABORT,'disk failure'); END")
        precondition(!draft.close() && draft.active && draft.statusIsError)
        let failure = await store.shutdown()
        precondition(failure != nil && store.composeWindows[draft.token] === draft)
        sql("DROP TRIGGER fail_save")
        precondition(draft.close())
        let saved = try engine.getDraft(draftId: draft.draftID!)
        precondition(saved?.input.subject == "edited")
        store.composeWindows[draft.token] = nil
        print("PASS: failed close, denied quit and retry")

        let directory = root.appendingPathComponent("compose-files")
        let file = root.appendingPathComponent("file.txt")
        try Data(repeating: 65, count: 12 * 1024 * 1024).write(to: file)
        let budget = try engine.composeAttachmentBudget(bodyHtml: "<img src='data:image/png;base64,iVBORw0KGgo='>")
        precondition(budget == 20 * 1024 * 1024 - 8)
        do {
            _ = try ComposeDraftState.copyAttachments([file, file], into: directory, budget: budget)
            preconditionFailure("accepted two files over the combined budget")
        } catch is AppError {}
        let leftovers = try files.contentsOfDirectory(atPath: directory.path)
        precondition(leftovers.isEmpty)
        try Data(repeating: 65, count: 12).write(to: file)
        let copies = try ComposeDraftState.copyAttachments([file, file], into: directory, budget: 24)
        var input = saved!.input
        input.attachments = [copies[0]]
        input.to = [FfiAddress(email: "offline@example.test", name: "")]
        let waiting = try await engine.sendMessage(draftId: draft.draftID, input: input)
        let orphans = try ComposeDraftState.orphanAttachmentDirectories(in: directory, referencedPaths: engine.listComposeAttachmentPaths)
        precondition(orphans.map(\.path) == [URL(fileURLWithPath: copies[1].path).deletingLastPathComponent().path])
        let external = root.appendingPathComponent("external", isDirectory: true)
        try files.createDirectory(at: external, withIntermediateDirectories: true)
        let link = directory.appendingPathComponent(UUID().uuidString)
        try files.createSymbolicLink(at: link, withDestinationURL: external)
        await ComposeDraftState.pruneAttachmentCopies(support: root, engine: engine)
        try await waitFor { !files.fileExists(atPath: copies[1].path) }
        precondition(files.fileExists(atPath: copies[0].path) && files.fileExists(atPath: link.path))
        store.enterTrayBackgroundMode()
        try await waitFor { store.allOutbox.contains { $0.id == waiting.id } }
        store.restoreFromTrayBackgroundMode()
        store.recall(waiting)
        try await waitFor { store.inlineCompose?.draftID == waiting.draftId }
        precondition(store.inlineCompose?.input.attachments == [copies[0]] && store.allOutbox.isEmpty)
        let existing = store.inlineCompose
        var reopened: ComposeWindowTarget?
        store.openCompose = { reopened = $0 }
        let next = try await engine.sendMessage(draftId: nil, input: input)
        store.recall(next)
        try await waitFor { reopened != nil }
        precondition(reopened?.draftID == next.draftId && store.inlineCompose === existing)
        let shutdownError = await store.shutdown()
        precondition(shutdownError == nil)
        print("PASS: inline image, batch limits, cleanup and recall with attachment")
    }
}
