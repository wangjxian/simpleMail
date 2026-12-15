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

private final class VerifiedTrash: EmptyFolderPlan, @unchecked Sendable {
    override func count() -> UInt64 { 2 }
}

private final class PartialPreview: SimpleMailEngine, @unchecked Sendable {
    override func previewEmptyFolder(target: FfiFolder) async throws -> EmptyFolderPlan {
        guard target.accountId == "fixture" else { throw MailError.Failed(message: "内容已变化") }
        return VerifiedTrash(noHandle: .init())
    }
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

    static func open(_ root: URL) async throws -> (AppStore, SimpleMailEngine) {
        let store = AppStore()
        let engine = try await SimpleMailEngine.open(
            dbPath: root.appendingPathComponent("mail.db").path, cacheDir: root.appendingPathComponent("cache").path,
            proxyResolver: SystemProxyBridge(), secretStore: Offline(), appleTranslator: AppleTranslationBridge(),
            notificationBridge: Offline(), eventListener: EventBridge { [weak store] in store?.receive($0) })
        store.engine = engine
        return (store, engine)
    }

    static func manual(_ mode: String, root: URL) async throws {
        let (store, engine) = try await open(root)
        let files = FileManager.default
        let ready = root.appendingPathComponent("ready")
        let account = try engine.listAccounts().first!
        if mode == "seed" {
            let draft = ComposeDraftState(store: store, account: account)
            let file = root.appendingPathComponent("manual.txt")
            try Data("manual".utf8).write(to: file)
            draft.attach([file])
            try await waitFor { !draft.busy }
            precondition(draft.input.attachments.count == 1 && draft.persistLocally(force: true))
        } else if mode == "prune" {
            await ComposeDraftState.pruneAttachmentCopies(support: root, engine: engine)
        } else if mode == "hold" {
            ComposeCopies.prune(support: root, references: {
                let snapshot = try engine.listComposeAttachmentPaths()
                try Data().write(to: root.appendingPathComponent("locked"))
                for _ in 0..<1500 {
                    if !files.fileExists(atPath: root.appendingPathComponent("locked").path) { return snapshot }
                    usleep(10_000)
                }
                preconditionFailure("prune barrier timed out")
            }, imported: { try engine.hasImportedShare(requestId: $0) })
        } else {
            let stale = try engine.getDraft(draftId: 3)!
            let target = ComposeWindowTarget(token: UUID(), draftID: 3)
            let original = ComposeDraftState(store: store, account: account)
            original.input.subject = "unsaved"
            store.inlineCompose = original
            if mode == "busy" || mode == "invalid" {
                if mode == "busy" { original.changed() }
                store.openDraft(stale)
                try await waitFor { store.toast != nil }
                precondition(store.toast?.text.contains(mode == "busy" ? "锁定" : "不可读") == true)
                precondition(store.inlineCompose === original && original.active && original.input.subject == "unsaved")
                do {
                    try store.restoreComposeWindow(target)
                    preconditionFailure("restored without a valid protected copy")
                } catch is AppError {}
                precondition(store.composeWindows.isEmpty)
                let plain = try ComposeDraftState(store: store, draftID: 1)
                precondition(plain.input.attachments.isEmpty)
                if mode == "busy" {
                    try Data().write(to: ready)
                    try await waitFor { !files.fileExists(atPath: ready.path) }
                    store.openDraft(stale)
                    precondition(store.inlineCompose?.input.subject == "removed" && store.inlineCompose?.input.attachments.isEmpty == true)
                    let previous = try engine.getDraft(draftId: original.draftID!)
                    precondition(previous?.input.subject == "unsaved")
                    try store.restoreComposeWindow(target)
                    precondition(store.composeWindows[target.token]?.input.attachments.isEmpty == true)
                }
            } else {
                try store.restoreComposeWindow(target)
                let editor = store.composeWindows[target.token]!
                let copy = URL(fileURLWithPath: editor.input.attachments[0].path)
                if mode == "remove" {
                    editor.input.attachments.removeAll()
                    editor.input.subject = "removed"
                } else if mode == "active" {
                    try Data().write(to: ready)
                    try await waitFor { !files.fileExists(atPath: ready.path) }
                    let bytes = try Data(contentsOf: copy)
                    precondition(bytes == Data("manual".utf8))
                    editor.input.subject = "protected"
                } else {
                    precondition(mode == "autosave")
                    let moved = root.appendingPathComponent("moved")
                    try files.moveItem(at: copy, to: moved)
                    editor.input.subject = "retry"
                    editor.changed()
                    try await waitFor { editor.statusIsError }
                    let unchanged = try engine.getDraft(draftId: 3)
                    precondition(unchanged == stale && editor.input.attachments == stale.input.attachments)
                    precondition(!editor.close() && editor.active && editor.input.subject == "retry")
                    try files.moveItem(at: moved, to: copy)
                }
                editor.changed()
                precondition(editor.persistLocally())
                precondition(store.inlineCompose === original && original.input.subject == "unsaved")
            }
        }
        let outbox = try engine.listOutbox(accountId: nil)
        precondition(outbox.isEmpty)
        await engine.shutdown()
    }

    static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        precondition(ComposeCopies.support.resolvingSymlinksInPath().path == root.resolvingSymlinksInPath().path)
        if CommandLine.arguments.count > 2 {
            try await manual(CommandLine.arguments[2], root: root)
            return
        }
        let path = root.appendingPathComponent("mail.db").path
        let files = FileManager.default
        precondition(!files.fileExists(atPath: path))
        var db: OpaquePointer?
        precondition(sqlite3_open(path, &db) == SQLITE_OK)
        precondition(sqlite3_busy_timeout(db, 5000) == SQLITE_OK)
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
        let (store, engine) = try await open(root)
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

        store.receive(.syncStatusChanged(accountId: "removed", status: .syncing))
        store.receive(.syncStatusChanged(accountId: "fixture", status: .syncing))
        precondition(store.syncingAccounts.isEmpty)
        store.refresh()
        precondition(store.statuses.isEmpty)
        store.mailbox = .unified("trash")
        store.listFilter = .starred
        store.requestEmptyFolder(store.mailbox)
        precondition(!store.canEmptyFolders && !store.checkingFolders && store.pendingEmptyFolderPrompt == nil)
        store.listFilter = .all
        precondition(store.canEmptyFolders)
        sql("INSERT OR REPLACE INTO messages_fts(rowid,subject,sender,body) SELECT id,subject,'tester','' FROM messages")
        store.searchQuery = "mail"
        store.searchUnreadOnly = true
        try await waitFor { !store.searchLocalLoading && store.searchResults.count == 150 }
        precondition(!store.canEmptyFolders)
        let ids = store.searchResults.map(\.id)
        store.markRead(ids, isRead: true)
        try await waitFor { store.searchResults.isEmpty && store.pendingSync["fixture"] != nil }
        let confirmed = try ids.allSatisfy { try engine.messageSummary(messageId: $0)?.isRead == true }
        precondition(confirmed)
        store.searchUnreadOnly = false
        try await waitFor { !store.searchLocalLoading && store.searchResults.count == 150 }
        store.searchQuery = "xyznotfound"
        precondition(store.visibleMessages.isEmpty && store.searchLocalLoading)
        store.endSearch()
        store.setStarred(ids, isStarred: true)
        store.setStarred([ids[0]], isStarred: false)
        try await waitFor {
            (try? engine.messageSummary(messageId: ids[1])?.isStarred) == true
                && (try? engine.messageSummary(messageId: ids[0])?.isStarred) == false
        }
        store.mailbox = .folder(2, "fixture", nil)
        try await waitFor { !store.loadingMessages }
        let readIDs = [ids[0], ids[1]]
        store.markRead(readIDs, isRead: false)
        store.markFolderAllRead(1)
        store.setStarred([ids[0]], isStarred: true)
        try await waitFor {
            (try? engine.messageSummary(messageId: ids[0])?.isStarred) == true
                && (try? engine.messageSummary(messageId: ids[0])?.isRead) == true
                && (try? engine.messageSummary(messageId: ids[1])?.isRead) == true
        }
        print("PASS: filtered trash, pending sync, stale status, unread search and ordered flag writes")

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
        let orphans = try ComposeCopies.orphans(in: directory, references: engine.listComposeAttachmentPaths,
                                                imported: { try engine.hasImportedShare(requestId: $0) })
        precondition(orphans.map(\.path) == [URL(fileURLWithPath: copies[1].path).deletingLastPathComponent().path])
        let external = root.appendingPathComponent("external", isDirectory: true)
        try files.createDirectory(at: external, withIntermediateDirectories: true)
        let link = directory.appendingPathComponent(UUID().uuidString)
        try files.createSymbolicLink(at: link, withDestinationURL: external)
        let editorLease = try ComposeCopies.acquire(root)
        await ComposeDraftState.pruneAttachmentCopies(support: root, engine: engine)
        precondition(files.fileExists(atPath: copies[1].path))
        try editorLease.close()
        for paths in [[], [copies[0].path, "bad"], [external.appendingPathComponent("a").path]] {
            ComposeCopies.prune(support: root, references: { paths }, imported: { _ in false })
            precondition(files.fileExists(atPath: copies[1].path))
        }
        ComposeCopies.prune(support: root, references: { throw ShareError.invalid }, imported: { _ in false })
        precondition(files.fileExists(atPath: copies[1].path))
        await ComposeDraftState.pruneAttachmentCopies(support: root, engine: engine)
        precondition(!files.fileExists(atPath: copies[1].path))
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
        sql("""
        INSERT INTO accounts(id,email,provider_id,transport,keychain_ref,sync_paused,updated_at)
            VALUES ('skipped','failed@example.test','custom','imap','unused',1,0);
        INSERT INTO folders(id,account_id,remote_name,display_name,role)
            VALUES (3,'fixture','Trash','Trash','trash'), (4,'skipped','Trash','Trash','trash');
        """)
        let preview = AppStore()
        preview.engine = engine
        preview.refresh()
        try await waitFor { !preview.loadingMessages }
        preview.engine = PartialPreview(noHandle: .init())
        preview.requestEmptyFolder(.unified("trash"))
        try await waitFor { !preview.checkingFolders }
        let prompt = preview.pendingEmptyFolderPrompt!
        precondition(prompt.targets.map { $0.folder.id } == [3] && prompt.count == 2)
        precondition(prompt.action == "仅清空已核对的账户" && prompt.scope.contains("box@example.test"))
        precondition(!prompt.scope.contains("failed@example.test") && prompt.confirmation.contains("failed@example.test"))
        preview.pendingEmptyFolderPrompt = nil
        preview.requestEmptyFolder(.folder(4, "skipped", "trash"))
        try await waitFor { !preview.checkingFolders }
        precondition(preview.pendingEmptyFolderPrompt == nil)
        preview.engine = nil
        print("PASS: partial trash preview names and limits scope, no prompt when all checks fail")
        let shutdownError = await store.shutdown()
        precondition(shutdownError == nil)
        print("PASS: inline image, batch limits, cleanup and recall with attachment")
    }
}
