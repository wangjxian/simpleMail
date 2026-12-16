import AppKit
import CryptoKit
import Quartz
import SQLite3
import WebKit

// Compiled by bench-m25.py into an isolated copy of the production window group.
@MainActor
enum M25Probe {
    private static var started = false
    private static let files = FileManager.default
    private static var support: URL {
        files.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("dev.wangjx.SimpleMail", isDirectory: true)
    }

    static func seed() {
        precondition(Bundle.main.bundleIdentifier?.hasPrefix("dev.wangjx.SimpleMail.m25.") == true)
        do { try writeFixture() }
        catch { fatalError("fixture: \(error)") }
    }

    private static func writeFixture() throws {
        try files.createDirectory(at: support, withIntermediateDirectories: true)
        let dbPath = support.appendingPathComponent("mail.db").path
        precondition(!files.fileExists(atPath: dbPath))
        var db: OpaquePointer?
        precondition(sqlite3_open(dbPath, &db) == SQLITE_OK)
        defer { sqlite3_close(db) }
        func sql(_ statement: String) {
            precondition(sqlite3_exec(db, statement, nil, nil, nil) == SQLITE_OK,
                         String(cString: sqlite3_errmsg(db)))
        }
        for name in ["schema", "schema_m23"] {
            let path = Bundle.main.url(forResource: name, withExtension: "sql")!
            sql(try String(contentsOf: path, encoding: .utf8))
        }
        sql("""
        PRAGMA user_version=2;
        BEGIN;
        INSERT INTO accounts(id,email,display_name,provider_id,transport,keychain_ref,sync_paused,updated_at)
        VALUES ('fixture','mailbox@example.test','Offline benchmark','custom','imap','unused-m25-fixture',1,0);
        INSERT INTO folders(id,account_id,remote_name,display_name,role,total_count)
        VALUES (1,'fixture','INBOX','Inbox','inbox',60);
        """)
        let digest = SHA256.hash(data: Data("fixture".utf8)).map { String(format: "%02x", $0) }.joined()
        let bodies = support.appendingPathComponent("cache/bodies/\(digest)", isDirectory: true)
        try files.createDirectory(at: bodies, withIntermediateDirectories: true)
        for id in 1...60 {
            let path = bodies.appendingPathComponent("\(id)", isDirectory: true)
            try files.createDirectory(at: path, withIntermediateDirectories: false)
            let body = path.appendingPathComponent("body.json").resolvingSymlinksInPath()
            let subject = "Fixture message \(id)"
            let text = "This offline message contains a short benchmark reading sample."
            let html = "<article data-fixture=\"\(id)\"><h1>\(subject)</h1>"
                + (id == 60 ? "<p>验证：https://example.test/verify?t=A_b-1&amp;x=2。<a href=\"/existing\">https://example.test</a></p>" : "")
                + String(repeating: "<p>\(text)</p>", count: 48) + "</article>"
            let json: [String: Any] = [
                "subject": subject, "from_name": "Fixture", "from_addr": "sender@example.test",
                "html": html, "plain_text": text, "snippet": text, "blocks": [],
                "privacy": ["has_remote_images": false, "remote_image_count": 0, "tracker_count": 0],
                "content_hash": "fixture-\(id)",
            ]
            try JSONSerialization.data(withJSONObject: json).write(to: body)
            let escapedPath = body.path.replacingOccurrences(of: "'", with: "''")
            sql("""
            INSERT INTO messages(id,account_id,thread_key,subject,from_addr,received_at,is_read,body_path)
            VALUES (\(id),'fixture','thread-\(id)','\(subject)','sender@example.test',\(1_760_000_000 + id),1,'\(escapedPath)');
            INSERT INTO message_folders VALUES (\(id),1,\(id));
            """)
        }
        sql("COMMIT")
    }

    static func start(_ store: AppStore) {
        guard !started else { return }
        started = true
        Task {
            do {
                try await exercise(store)
                await store.shutdown()
                store.engine = nil
                try signal("done")
                exit(EXIT_SUCCESS)
            } catch {
                try? signal("error \(error)")
                await store.shutdown()
                store.engine = nil
                exit(EXIT_FAILURE)
            }
        }
    }

    private static func exercise(_ store: AppStore) async throws {
        try await waitFor("60 seeded messages and a visible window") {
            store.messages.count == 60 && store.mainWindow?.isVisible == true
        }
        // Use a specific folder so reopen verifies a meaningful mailbox anchor.
        store.mailbox = .folder(1, "fixture", "inbox")
        try await waitFor("folder contents") { store.messages.count == 60 }
        for step in 1...50 {
            let id = Int64(61 - step)
            store.stepSelection(1)
            try await waitFor("render message \(id), detail error: \(store.detailError ?? "none")") {
                await rendered(store, id: id)
            }
            #if !M25_BASELINE
            if id == 60 {
                try await waitFor("clickable verification URL and unchanged existing link") {
                    guard let web = store.mainWindow?.contentView.flatMap({ webView($0) }) else { return false }
                    let links = try? await web.evaluateJavaScript("Array.from(document.links, a => a.getAttribute('href'))")
                    return links as? [String] == ["https://example.test/verify?t=A_b-1&x=2", "/existing"]
                }
            }
            #endif
            let history = store.mainWindow?.contentView.flatMap { webView($0)?.backForwardList.backList.count }
            try await checkpoint(step, detail: "back=\(history ?? -1)")
        }
        store.mainWindow!.close()
        #if !M25_BASELINE
        precondition(!store.isMainWindowVisible && store.messages.isEmpty && store.detail == nil)
        #endif
        try await Task.sleep(for: .seconds(10))
        try await checkpoint(51)
        store.openMain?()
        #if !M25_BASELINE
        try await waitFor("restore selected message and mailbox") {
            guard store.mailbox == .folder(1, "fixture", "inbox"), store.messages.count == 60 else { return false }
            return await rendered(store, id: 11)
        }
        #else
        try await waitFor("reopen baseline window") { store.mainWindow?.isVisible == true }
        #endif
        try await checkpoint(52)
        #if !M25_BASELINE
        let marker = support.appendingPathComponent("preview.txt")
        try "Offline Quick Look fixture".write(to: marker, atomically: true, encoding: .utf8)
        let preview = QuickLookPreview()
        let responder = QuickLookAnchor.PreviewResponder()
        responder.preview = preview
        let panel = QLPreviewPanel.shared()!
        responder.beginPreviewPanelControl(panel)
        preview.show([marker])
        panel.orderFrontRegardless()
        try await waitFor("visible Quick Look fixture") {
            panel.isVisible && panel.dataSource === preview && preview.numberOfPreviewItems(in: panel) == 1
        }
        preview.dismiss()
        try await waitFor("hidden Quick Look panel with cleared ownership") {
            !panel.isVisible && panel.dataSource == nil && panel.delegate == nil
                && preview.numberOfPreviewItems(in: panel) == 0
        }
        store.refreshList()
        store.listFilter = .unread
        try await waitFor("superseded page discarded") {
            !store.loadingMessages && store.messages.isEmpty && store.dateSections.isEmpty
        }
        store.listFilter = .all
        try await waitFor("restored folder contents") { store.messages.count == 60 }
        store.setScrollingMessages(true)
        try store.engine!.setMessagesStarred(messageIds: [60], isStarred: true)
        try await Task.sleep(for: .milliseconds(250))
        precondition(store.messages.first?.isStarred == false)
        store.setScrollingMessages(false)
        try await waitFor("sync applied after scrolling") { store.messages.first?.isStarred == true }
        store.choose([60])
        try await waitFor("single message") { await rendered(store, id: 60) }
        // Simulate a sync backfilling an older member without changing the selected row ID.
        var db: OpaquePointer?
        precondition(sqlite3_open(support.appendingPathComponent("mail.db").path, &db) == SQLITE_OK)
        precondition(sqlite3_exec(db, "UPDATE messages SET thread_key='thread-60' WHERE id=59", nil, nil, nil) == SQLITE_OK)
        sqlite3_close(db)
        store.receive(.messagesUpdated(accountId: "fixture", folderIds: [1]))
        try await waitFor("thread updated with the list") {
            store.messages.first?.threadCount == 2 && store.threadMessages.map(\.id) == [59, 60]
        }
        store.refreshList()
        store.snooze(messageIDs: [60], wakeAt: Int64(Date.now.timeIntervalSince1970) + 3600)
        store.mainWindow!.close()
        precondition(!store.isMainWindowVisible && store.selection.isEmpty)
        store.openMain?()
        try await waitFor("reopen after snooze during refresh") {
            store.isMainWindowVisible && store.selection.isEmpty && store.messages.first?.id == 59
                && store.dateSections.flatMap(\.messages) == store.messages
        }
        try await checkpoint(53)
        #endif
    }

    private static func rendered(_ store: AppStore, id: Int64) async -> Bool {
        guard store.selection == [id], store.detail?.summary.id == id,
              let window = store.mainWindow, window.isVisible, let view = window.contentView,
              let web = webView(view), !web.isLoading else { return false }
        let value = try? await web.evaluateJavaScript("document.querySelector('[data-fixture]')?.dataset.fixture")
        return value as? String == String(id)
    }

    private static func webView(_ view: NSView) -> WKWebView? {
        if let web = view as? WKWebView { return web }
        return view.subviews.lazy.compactMap { webView($0) }.first
    }

    private static func waitFor(_ label: String, _ test: () async -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(20)
        while !(await test()) {
            guard ContinuousClock.now < deadline else {
                throw NSError(domain: "M25Probe: \(label)", code: 1)
            }
            try await Task.sleep(for: .milliseconds(25))
        }
    }

    private static func signal(_ value: String) throws {
        try value.write(to: support.appendingPathComponent("m25-progress"), atomically: true, encoding: .utf8)
    }

    private static func checkpoint(_ step: Int, detail: String = "") async throws {
        try signal("\(step) \(detail)")
        let ack = support.appendingPathComponent("m25-continue")
        try await waitFor("parent acknowledged step \(step)") {
            (try? String(contentsOf: ack, encoding: .utf8)) == String(step)
        }
    }
}
