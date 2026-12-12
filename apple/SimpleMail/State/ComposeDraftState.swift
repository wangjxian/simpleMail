import AppKit
import Observation
import SimpleMailCore
import UniformTypeIdentifiers

enum ReplyMode { case reply, all, forward }

@MainActor @Observable
final class ComposeDraftState {
    let token = UUID()
    let editor = RichEditor()
    let store: AppStore
    var input: FfiComposeInput
    var draftID: Int64?
    var draftAccountID: String?
    var toEntry = ""
    var ccEntry = ""
    var bccEntry = ""
    private(set) var status = ""
    /// Set alongside `status`; the footer must not guess severity from the message text,
    /// since engine errors are not guaranteed to contain any particular wording.
    private(set) var statusIsError = false
    private var sending = false
    private(set) var addingAttachments = false
    var busy: Bool { sending || addingAttachments }
    var active = true
    private var needsSave = false
    private var saveTask: Task<Void, Never>?

    init(store: AppStore, draft: FfiDraft) {
        self.store = store
        input = draft.input
        draftID = draft.id
        draftAccountID = draft.input.accountId
        status = "已保存草稿"
    }

    init(store: AppStore, account: FfiAccount, replyingTo detail: FfiMessageDetail? = nil, mode: ReplyMode = .reply) {
        self.store = store
        var to: [FfiAddress] = []
        var cc: [FfiAddress] = []
        var subject = ""
        var quote = ""
        if let detail {
            let summary = detail.summary
            if mode != .forward {
                to = [FfiAddress(email: summary.fromAddr, name: summary.fromName)]
            }
            if mode == .all {
                var used = Set([summary.fromAddr.lowercased(), account.email.lowercased()])
                cc = (detail.to + detail.cc).filter { used.insert($0.email.lowercased()).inserted }
            }
            let prefix = mode == .forward ? "Fwd:" : "Re:"
            subject = prefixedMailSubject(summary.subject, prefix: prefix)
            quote = "<blockquote>\(escapeHTML(summary.fromAddr))<br>\(detail.html)</blockquote>"
        }
        let signature = account.signatureHtml.isEmpty ? "" : "<div data-sm-signature=''>\(escapeHTML(account.signatureHtml).replacingOccurrences(of: "\n", with: "<br>"))</div>"
        let body = signature + quote
        input = FfiComposeInput(accountId: account.id, to: to, cc: cc, bcc: [], subject: subject,
            bodyHtml: body.isEmpty ? "" : "<div><br></div>\(body)", importance: "normal",
            inReplyTo: mode == .forward ? nil : detail?.rfcMessageId,
            referencesHdr: mode == .forward ? nil : detail?.rfcMessageId, attachments: [])
        if detail != nil { changed() }
    }

    func changed() {
        guard active, !sending else { return }
        needsSave = true
        saveTask?.cancel()
        saveTask = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(1500)) } catch { return }
            self?.persistLocally()
        }
    }

    private func snapshot() -> FfiComposeInput {
        var snapshot = input
        snapshot.to += splitAddresses(toEntry)
        snapshot.cc += splitAddresses(ccEntry)
        snapshot.bcc += splitAddresses(bccEntry)
        return snapshot
    }

    @discardableResult
    func persistLocally(force: Bool = false) -> Bool {
        guard active, let engine = store.engine else { return false }
        guard force || needsSave else { return true }
        do {
            let previous = draftID
            let draft = try engine.saveDraft(draftId: draftAccountID == input.accountId ? draftID : nil, input: snapshot())
            draftID = draft.id
            if draftAccountID != input.accountId, let previous {
                store.perform { try await engine.discardDraft(draftId: previous) }
            }
            draftAccountID = input.accountId
            needsSave = false
            report("刚刚已保存草稿")
            return true
        } catch {
            report(message(for: error), isError: true)
            return false
        }
    }

    func accountChanged() {
        if let account = store.accounts.first(where: { $0.id == input.accountId }) {
            editor.signature(escapeHTML(account.signatureHtml).replacingOccurrences(of: "\n", with: "<br>"))
        }
        changed()
    }

    func insertSignature() {
        guard let account = store.accounts.first(where: { $0.id == input.accountId }) else { return }
        editor.signature(escapeHTML(account.signatureHtml).replacingOccurrences(of: "\n", with: "<br>"))
    }

    func bodyChanged(_ html: String, pastedImage: Bool) {
        if html != input.bodyHtml {
            input.bodyHtml = html
            changed()
        }
        guard pastedImage, active, !busy, let engine = store.engine else { return }
        let attachments = input.attachments
        Task {
            do {
                try await Task.detached(priority: .userInitiated) {
                    _ = try Self.remainingAttachmentBytes(attachments, html: html, engine: engine)
                }.value
            } catch {
                guard active, !busy, attachments == input.attachments else { return }
                report(message(for: error), isError: true)
            }
        }
    }

    func attach(_ urls: [URL]) {
        guard active, !busy, !urls.isEmpty, let engine = store.engine else { return }
        addingAttachments = true
        Task {
            defer { addingAttachments = false }
            let html = await editor.currentHTML() ?? input.bodyHtml
            let attachments = input.attachments
            do {
                let added = try await Task.detached(priority: .userInitiated) {
                    let budget = try Self.remainingAttachmentBytes(attachments, html: html, engine: engine)
                    let support = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
                        .appendingPathComponent("dev.wangjx.SimpleMail", isDirectory: true)
                    return try Self.copyAttachments(urls, into: Self.attachmentDirectory(support), budget: budget)
                }.value
                var checkedHTML = html
                while checkedHTML != input.bodyHtml {
                    let latestHTML = input.bodyHtml
                    try await Task.detached(priority: .userInitiated) {
                        do {
                            _ = try Self.remainingAttachmentBytes(attachments + added, html: latestHTML, engine: engine)
                        } catch {
                            for file in added {
                                try? FileManager.default.removeItem(at: URL(fileURLWithPath: file.path).deletingLastPathComponent())
                            }
                            throw error
                        }
                    }.value
                    checkedHTML = latestHTML
                }
                input.attachments += added
                changed()
            } catch { report(message(for: error), isError: true) }
        }
    }

    private nonisolated static func remainingAttachmentBytes(
        _ attachments: [FfiComposeAttachment], html: String, engine: SimpleMailEngine
    ) throws -> UInt64 {
        var budget = try engine.composeAttachmentBudget(bodyHtml: html)
        for attachment in attachments {
            try useAttachmentBytes(at: URL(fileURLWithPath: attachment.path), budget: &budget)
        }
        return budget
    }

    private nonisolated static func useAttachmentBytes(at url: URL, budget: inout UInt64) throws {
        var current = url
        current.removeAllCachedResourceValues()
        let info = try current.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey])
        guard info.isRegularFile == true, info.isSymbolicLink != true, let size = info.fileSize, size >= 0 else {
            throw AppError("只能添加普通文件")
        }
        guard UInt64(size) <= budget else {
            throw AppError("附件和内联图片合计不能超过 20 MiB")
        }
        budget -= UInt64(size)
    }

    nonisolated static func copyAttachments(_ urls: [URL], into root: URL, budget: UInt64) throws -> [FfiComposeAttachment] {
        let files = FileManager.default
        var remaining = budget
        var created: [URL] = []
        do {
            return try urls.map { url in
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                var available = remaining
                try useAttachmentBytes(at: url, budget: &available)
                let mimeType = try url.resourceValues(forKeys: [.contentTypeKey]).contentType?.preferredMIMEType
                let folder = root.appendingPathComponent(UUID().uuidString, isDirectory: true)
                try files.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                created.append(folder)
                let local = folder.appendingPathComponent(url.lastPathComponent)
                try files.copyItem(at: url, to: local)
                try useAttachmentBytes(at: local, budget: &remaining)
                return FfiComposeAttachment(path: local.path, filename: url.lastPathComponent, mimeType: mimeType ?? "application/octet-stream")
            }
        } catch {
            for folder in created { try? files.removeItem(at: folder) }
            throw error
        }
    }

    private nonisolated static func attachmentDirectory(_ support: URL) -> URL {
        support.appendingPathComponent("compose-files", isDirectory: true)
    }

    // The directory snapshot must precede any in-memory drafts using these files.
    static func pruneAttachmentCopies(support: URL, engine: SimpleMailEngine) async {
        let root = attachmentDirectory(support)
        let obsolete = await Task.detached(priority: .utility) {
            (try? Self.orphanAttachmentDirectories(in: root, referencedPaths: engine.listComposeAttachmentPaths)) ?? []
        }.value
        _ = Task.detached(priority: .utility) {
            for folder in obsolete { try? FileManager.default.removeItem(at: folder) }
        }
    }

    nonisolated static func orphanAttachmentDirectories(
        in root: URL, referencedPaths: () throws -> [String]
    ) throws -> [URL] {
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .isSymbolicLinkKey]
        let rootInfo = try root.resourceValues(forKeys: keys)
        guard rootInfo.isDirectory == true, rootInfo.isSymbolicLink != true else { return [] }
        let folders = try FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: Array(keys))
            .filter { folder in
                guard UUID(uuidString: folder.lastPathComponent) != nil,
                      let info = try? folder.resourceValues(forKeys: keys) else { return false }
                return info.isDirectory == true && info.isSymbolicLink != true
            }
        guard !folders.isEmpty else { return [] }
        let prefix = root.resolvingSymlinksInPath().path + "/"
        let retained = try Set(referencedPaths().compactMap { path -> UUID? in
            let parent = URL(fileURLWithPath: path).deletingLastPathComponent().resolvingSymlinksInPath().path
            guard parent.hasPrefix(prefix), let folder = parent.dropFirst(prefix.count).split(separator: "/").first else { return nil }
            return UUID(uuidString: String(folder))
        })
        return folders.filter { folder in
            UUID(uuidString: folder.lastPathComponent).map { !retained.contains($0) } ?? false
        }
    }

    func send(finish: @escaping @MainActor () -> Void) {
        guard active, !busy, let engine = store.engine else { return }
        let recipients = snapshot().to + snapshot().cc + snapshot().bcc
        guard !recipients.isEmpty, recipients.allSatisfy({ validEmail($0.email) }) else {
            report("请填写有效的收件人邮箱", isError: true)
            return
        }
        sending = true
        saveTask?.cancel()
        Task {
            defer { sending = false }
            if let latest = await editor.currentHTML() { input.bodyHtml = latest }
            guard persistLocally(force: true) else { return }
            do {
                _ = try await engine.sendMessage(draftId: draftID, input: snapshot())
                active = false
                store.refresh()
                finish()
            } catch { report(message(for: error), isError: true) }
        }
    }

    private func report(_ text: String, isError: Bool = false) {
        status = text
        statusIsError = isError
    }

    func discard(finish: @escaping @MainActor () -> Void) {
        guard !busy else { return }
        saveTask?.cancel()
        active = false
        if let id = draftID, let engine = store.engine {
            store.perform { try await engine.discardDraft(draftId: id) }
        }
        finish()
    }

    @discardableResult
    func close() -> Bool {
        guard active else { return true }
        guard !busy else { return false }
        saveTask?.cancel()
        guard persistLocally() else { return false }
        active = false
        if let id = draftID, let engine = store.engine {
            store.perform { try await engine.flushDraft(draftId: id) }
        }
        return true
    }
}
