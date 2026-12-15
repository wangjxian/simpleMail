import Foundation
import SQLite3
import SimpleMailCore
import UniformTypeIdentifiers

private final class Offline: SecretStore, SystemNotificationBridge, MailEventListener, SystemProxyResolver {
    func getSecret(key: String) throws -> String? { nil }
    func setSecret(key: String, value: String) throws { preconditionFailure() }
    func deleteSecret(key: String) throws { preconditionFailure() }
    func localMinute() -> UInt16 { 0 }
    func deliverNotification(notification: FfiSystemNotification) throws { preconditionFailure() }
    func onEvent(event: FfiMailEvent) {}
    func resolve(url: String) throws -> ProxyOptions { preconditionFailure() }
}

@main @MainActor
enum IncomingProbe {
    static func rejects(_ check: () throws -> Void) {
        do { try check(); preconditionFailure("invalid input accepted") } catch {}
    }

    static func copyPhase(root: URL, engine: SimpleMailEngine) async throws {
        let mode = CommandLine.arguments[2]
        let id = UUID(uuidString: CommandLine.arguments[3])!
        let group = root.appendingPathComponent("share")
        func barrier() throws {
            let marker = root.appendingPathComponent(mode + ".ready")
            try Data().write(to: marker)
            for _ in 0..<1500 {
                if !FileManager.default.fileExists(atPath: marker.path) { return }
                usleep(10_000)
            }
            preconditionFailure("barrier timeout")
        }
        switch mode {
        case "publish":
            let copies = ["one", "two"].map { MailShare.File(name: "same.txt", data: Data($0.utf8)) }
            try MailShare(files: copies).publish(in: group, id: id)
        case "prune":
            await ComposeCopies.prune(support: root, engine: engine)
        case "prune-first":
            ComposeCopies.prune(support: root, references: {
                try barrier()
                return try engine.listComposeAttachmentPaths()
            }, imported: { try engine.hasImportedShare(requestId: $0) })
        case "prune-wait":
            try barrier()
            await ComposeDraftState.pruneAttachmentCopies(support: root, engine: engine)
        default:
            let incoming = IncomingCompose(group: group, support: root)
            incoming.refresh()
            precondition(incoming.pending == [.share(id)])
            let owner = try engine.listAccounts().first!
            if mode == "import-wait" { try barrier() }
            let draft = await incoming.accept(.share(id), account: owner, engine: engine)
            if mode == "busy" {
                precondition(draft == nil && incoming.pending == [.share(id)] && incoming.error != nil)
            } else {
                precondition((draft == nil) == (mode == "replay") && incoming.pending.isEmpty)
            }
        }
    }

    static func main() async throws {
        let root = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        let path = root.appendingPathComponent("mail.db").path
        let files = FileManager.default
        let group = root.appendingPathComponent("share")
        func open() async throws -> SimpleMailEngine {
            let offline = Offline()
            return try await SimpleMailEngine.open(dbPath: path, cacheDir: root.appendingPathComponent("cache").path,
                proxyResolver: offline, secretStore: offline, appleTranslator: AppleTranslationBridge(),
                notificationBridge: offline, eventListener: offline)
        }
        if CommandLine.arguments.count > 2 {
            let engine = try await open()
            try await copyPhase(root: root, engine: engine)
            await engine.shutdown()
            return
        }
        let widget = root.appendingPathComponent("widget")
        for dir in [group, widget] { try files.createDirectory(at: dir, withIntermediateDirectories: false) }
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
            VALUES ('a','a@example.test','custom','imap','unused',1,0),('b','b@example.test','custom','imap','unused',1,0);
        INSERT INTO folders(id,account_id,remote_name,display_name,role,uid_validity)
            VALUES (1,'a','INBOX','Inbox','inbox',1),(2,'b','INBOX','Inbox','inbox',1);
        INSERT INTO messages(id,account_id,thread_key,subject,from_addr,received_at)
            VALUES (1,'a','x','test','user@example.test',1);
        INSERT INTO message_folders VALUES (1,1,1);
        """)
        let incoming = IncomingCompose(group: group, support: root)
        let link = URL(string: "mailto:a+tag@example.test?to=b@example.test&cc=c@example.test&bcc=d@example.test&subject=%E6%B5%8B%26%2B&body=%3Cimg%3E%0D%0Ahello")!
        incoming.receive(link)
        incoming.receive(link)
        incoming.composePresented(incoming.composeTicket)
        precondition(incoming.pending.count == 1)
        let legal = try MailLink(URL(string: "mailto:first.last+news@sub.example.test")!)
        precondition(legal.to.first?.email == "first.last+news@sub.example.test")
        for raw in ["mailto:.a@example.test", "mailto:a.@example.test", "mailto:a..b@example.test",
                    "mailto:?cc=a@example..test", "mailto:?to=a@.example.test", "mailto:?bcc=a@example.test.",
                    "mailto://host/path", "mailto:a@example.test%0D%0Abcc:evil@example.test", "mailto:%FF",
                    "mailto:?subject=x%0Ay", "mailto:?body=%00", "mailto:?subject=x&subject=y",
                    "mailto:?attach=file:///x", "mailto:?from=a@example.test", "mailto:?cc=x",
                    "mailto:?body=" + String(repeating: "a", count: 65537), "simplemail://compose?send=1"] {
            rejects { _ = try MailLink(URL(string: raw)!) }
        }
        let engine = try await open()
        let account = try engine.listAccounts().first { $0.id == "a" }!
        let store = AppStore()
        store.engine = engine
        let original = ComposeDraftState(store: store, account: account)
        original.input.subject = "unsaved"
        store.inlineCompose = original
        var window: ComposeWindowTarget?
        store.openCompose = { window = $0 }
        let draft = await incoming.accept(incoming.pending[0], account: account, engine: engine)!
        store.openDraft(draft, preservingInline: true)
        precondition(window?.draftID == draft.id && store.inlineCompose === original && original.draftID == nil)
        precondition(draft.input.to.map(\.email) == ["a+tag@example.test", "b@example.test"])
        precondition(draft.input.cc.count == 1 && draft.input.bcc.count == 1 && draft.input.subject == "测&+")
        precondition(draft.input.bodyHtml == "<div>&lt;img&gt;<br>hello</div>")
        incoming.receive(UnreadSnapshot.compose)
        incoming.receive(link)
        precondition(incoming.pending.first == .compose)
        let ticket = incoming.composeTicket
        incoming.composePresented(ticket)
        precondition(incoming.pending.count == 1 && incoming.pending.first != .compose)
        incoming.dismiss()
        incoming.receive(UnreadSnapshot.compose)
        incoming.composePresented(ticket)
        precondition(incoming.pending.first == .compose)
        incoming.composePresented(incoming.composeTicket)
        precondition(incoming.pending.isEmpty)
        print("PASS cold and warm links, escaping, invalid URLs, widget action, existing editor preserved")

        var share = MailShare()
        func textItem(_ values: [String], attributed: String? = nil) -> NSExtensionItem {
            let item = NSExtensionItem()
            item.attributedContentText = attributed.map(NSAttributedString.init(string:))
            item.attachments = values.map { NSItemProvider(item: $0 as NSString, typeIdentifier: UTType.plainText.identifier) }
            return item
        }
        try await share.append(textItem(["text <html>", "text <html>"], attributed: "text <html>"))
        try await share.append(textItem(["text <html>", "next"]))
        try await share.append(textItem([], attributed: "next"))
        precondition(share.text == "text <html>\ntext <html>\ntext <html>\nnext\nnext")
        let png = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")!
        let photo = root.appendingPathComponent("photo.png")
        try png.write(to: photo)
        let image = NSItemProvider()
        image.suggestedName = "photo.png"
        image.registerFileRepresentation(forTypeIdentifier: UTType.png.identifier, fileOptions: [], visibility: .all) { done in
            done(photo, false, nil)
            return nil
        }
        let photoItem = NSExtensionItem()
        photoItem.attachments = [image]
        try await share.append(photoItem)
        share.files.append(.init(name: "report.pdf", data: Data("%PDF-1.7\n".utf8)))
        let id = UUID()
        try share.publish(in: group, id: id)
        rejects { try share.publish(in: group, id: id) }
        for name in ["../bad.png", "a.exe", "x\r.png", "fake.pdf", ".secret.png"] {
            rejects { try MailShare.File(name: name, data: png).validate() }
        }
        rejects { try MailShare(text: String(repeating: "x", count: 65537)).validate() }
        rejects { try MailShare(files: Array(repeating: share.files[0], count: 9)).validate() }
        rejects { try MailShare(files: [.init(name: "a.txt", data: Data(repeating: 65, count: MailShare.limit + 1))]).validate() }
        let symlink = root.appendingPathComponent("link")
        try files.createSymbolicLink(at: symlink, withDestinationURL: photo)
        rejects { _ = try MailShare.read(symlink, limit: 1000) }
        rejects { _ = try MailShare.read(photo, limit: 1) }
        let bad = UUID()
        try Data("bad".utf8).write(to: MailShare.destination(group, id: bad))
        rejects { _ = try MailShare.load(in: group, id: bad) }
        try files.removeItem(at: MailShare.destination(group, id: bad))
        let fake = MailShare.destination(group, id: UUID())
        try files.createDirectory(at: fake, withIntermediateDirectories: false)
        try files.createSymbolicLink(at: MailShare.destination(group, id: UUID()), withDestinationURL: photo)
        incoming.refresh()
        incoming.refresh()
        precondition(incoming.pending == [.share(id)])
        sql("CREATE TRIGGER fail_save BEFORE INSERT ON drafts BEGIN SELECT RAISE(ABORT,'disk failure'); END")
        let failedSave = await incoming.accept(.share(id), account: account, engine: engine)
        precondition(failedSave == nil)
        precondition(incoming.pending.count == 1 && files.fileExists(atPath: MailShare.destination(group, id: id).path))
        precondition(original.input.subject == "unsaved" && original.active)
        sql("DROP TRIGGER fail_save")
        let retried = IncomingCompose(group: group, support: root)
        retried.refresh()
        let locked = Darwin.open(MailShare.destination(group, id: id).path, O_RDONLY)
        precondition(locked >= 0 && flock(locked, LOCK_EX | LOCK_NB) == 0)
        let busy = await retried.accept(.share(id), account: account, engine: engine)
        precondition(busy == nil)
        retried.dismiss()
        precondition(retried.error != nil && retried.pending == [.share(id)])
        precondition(files.fileExists(atPath: MailShare.destination(group, id: id).path))
        close(locked)
        let shared = await retried.accept(.share(id), account: account, engine: engine)!
        precondition(shared.input.attachments.count == 2 && shared.input.bodyHtml.contains("text &lt;html&gt;"))
        precondition(shared.input.bodyHtml.components(separatedBy: "text &lt;html&gt;").count == 4)
        let imported = try engine.hasImportedShare(requestId: id.uuidString.lowercased())
        precondition(imported)
        rejects { _ = try engine.saveSharedDraft(requestId: "bad", input: shared.input) }
        try share.publish(in: group, id: id)
        retried.refresh()
        let replayed = await retried.accept(.share(id), account: account, engine: engine)
        precondition(replayed == nil)
        let plain = UUID()
        try MailShare(text: "text only").publish(in: group, id: plain)
        retried.refresh()
        let textOnly = await retried.accept(.share(plain), account: account, engine: engine)!
        precondition(textOnly.input.attachments.isEmpty && textOnly.input.bodyHtml == "<div>text only</div>")
        let cancel = UUID()
        try MailShare(text: "discard").publish(in: group, id: cancel)
        retried.refresh()
        let stale = IncomingCompose(group: group, support: root)
        stale.refresh()
        retried.dismiss()
        let cancelledImport = await stale.accept(.share(cancel), account: account, engine: engine)
        precondition(cancelledImport == nil)
        let cancelled = try engine.hasImportedShare(requestId: cancel.uuidString)
        precondition(!cancelled && retried.pending.isEmpty && original.input.subject == "unsaved")
        print("PASS provider, atomic handoff, hostile files, failure, retry, replay and cancellation")

        var reloads = 0
        let counts = WidgetCounts(root: widget) { reloads += 1 }
        func wait(_ value: Int64) async throws {
            for _ in 0..<200 {
                if UnreadSnapshot.read(in: widget) == value { return }
                try await Task.sleep(for: .milliseconds(10))
            }
            preconditionFailure("snapshot timeout")
        }
        counts.refresh(engine, account: "a")
        try await wait(1)
        counts.refresh(engine, account: "a")
        counts.clear()
        precondition(UnreadSnapshot.read(in: widget) == nil)
        counts.refresh(engine, account: "b")
        try await wait(0)
        let bytes = try Data(contentsOf: widget.appendingPathComponent("unread"))
        precondition(bytes == Data("0".utf8) && reloads == 3)
        await engine.shutdown()
        let reopened = try await open()
        let outbox = try reopened.listOutbox(accountId: nil)
        let drafts = try reopened.listDrafts(accountId: nil)
        precondition(outbox.isEmpty && drafts.count == 3 && drafts.contains { $0.input == draft.input })
        let restored = try reopened.getDraft(draftId: shared.id)!
        let copy = try Data(contentsOf: URL(fileURLWithPath: restored.input.attachments[0].path))
        precondition(copy == png && restored.input == shared.input && UnreadSnapshot.read(in: widget) == 0)
        let b = try reopened.listAccounts().first { $0.id == "b" }!
        let beforeCommit = UUID(), afterCommit = UUID()
        let same = MailShare(text: "identical")
        try same.publish(in: group, id: beforeCommit)
        try same.publish(in: group, id: afterCommit)
        let template = try MailLink(URL(string: "mailto:x@example.test?body=identical")!)
        let saved = try reopened.saveSharedDraft(requestId: afterCommit.uuidString, input: template.input(account))!
        await reopened.shutdown() // One handoff has no row. The other committed but wasn't acknowledged.
        let restarted = try await open()
        for owner in [account, b] { _ = try restarted.saveDraft(draftId: nil, input: template.input(owner)) }
        let other = IncomingCompose(group: group, support: root)
        other.refresh()
        for request in other.pending {
            let result = await other.accept(request, account: request == .share(afterCommit) ? b : account, engine: restarted)
            if request == .share(afterCommit) { precondition(result == nil) }
            else { precondition(request == .share(beforeCommit) && result?.input.accountId == "a") }
        }
        let existing = try restarted.getDraft(draftId: saved.id)
        precondition(existing?.input == saved.input && other.pending.isEmpty)
        let again = try restarted.saveSharedDraft(requestId: afterCommit.uuidString, input: template.input(b))
        precondition(again == nil)
        let legacy = UUID()
        let receipts = root.appendingPathComponent("share-receipts")
        try files.createDirectory(at: receipts, withIntermediateDirectories: true)
        let old = receipts.appendingPathComponent(legacy.uuidString)
        try same.publish(in: group, id: legacy)
        other.refresh()
        for value in ["done", "0:unknown", UUID().uuidString] {
            try value.write(to: old, atomically: true, encoding: .utf8)
            let unconfirmed = await other.accept(.share(legacy), account: account, engine: restarted)
            precondition(unconfirmed == nil)
            precondition(other.legacyConfirmation?.request == .share(legacy) && other.pending == [.share(legacy)])
            let retained = try String(contentsOf: old, encoding: .utf8)
            precondition(retained == value && files.fileExists(atPath: MailShare.destination(group, id: legacy).path))
            other.legacyConfirmation = nil
        }
        let confirmed = await other.accept(.share(legacy), account: account, engine: restarted, confirmedLegacy: true)
        precondition(confirmed != nil && other.pending.isEmpty && !files.fileExists(atPath: old.path))
        let aRows = try restarted.listDrafts(accountId: "a")
        let bRows = try restarted.listDrafts(accountId: "b")
        let waiting = try restarted.listOutbox(accountId: nil)
        precondition(aRows.count == 7 && bRows.count == 1 && waiting.isEmpty)
        precondition(original.input.subject == "unsaved" && original.draftID == nil)
        print("PASS interrupted before/after commit, same body across accounts, UUID replay, legacy confirmation, 7 + 1 drafts")
        sql("DELETE FROM accounts WHERE id='b'")
        counts.refresh(restarted, account: "b")
        for _ in 0..<200 where UnreadSnapshot.read(in: widget) != nil { try await Task.sleep(for: .milliseconds(10)) }
        precondition(UnreadSnapshot.read(in: widget) == nil)
        sql("DELETE FROM accounts")
        let noAccounts = try restarted.listAccounts()
        precondition(noAccounts.isEmpty)
        let empty = IncomingCompose(group: group, support: root)
        empty.receive(link)
        let missingAccount = await empty.accept(empty.pending[0], account: account, engine: restarted)
        precondition(missingAccount == nil && empty.pending.count == 1)
        let rows = try restarted.listOutbox(accountId: nil)
        precondition(rows.isEmpty)
        await restarted.shutdown()
        print("PASS persisted FFI drafts/attachments, restart, empty outbox, count-only widget, switch and removal")
    }
}
