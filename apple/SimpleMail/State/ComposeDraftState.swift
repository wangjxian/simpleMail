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
    @ObservationIgnored private var attachmentLease: FileHandle?
    private var needsSave = false
    private var saveTask: Task<Void, Never>?

    init(store: AppStore, draftID: Int64) throws {
        func load() throws -> FfiDraft {
            guard let draft = try store.engine?.getDraft(draftId: draftID) else {
                throw AppError("草稿暂不可用，请刷新草稿箱后重试。")
            }
            return draft
        }
        var draft = try load()
        if draft.input.attachments.contains(where: Self.isManualCopy) {
            do { attachmentLease = try ComposeCopies.acquire(ComposeCopies.support) }
            catch { throw AppError("暂时无法锁定本机附件，请稍后重新打开草稿。") }
            draft = try load()
        }
        self.store = store
        input = draft.input
        self.draftID = draft.id
        draftAccountID = draft.input.accountId
        try validateManualCopies()
        status = "已保存草稿"
    }

    private nonisolated static func isManualCopy(_ file: FfiComposeAttachment) -> Bool {
        file.path.contains("/compose-files/manual-")
    }

    private func validateManualCopies() throws {
        let manual = input.attachments.filter(Self.isManualCopy)
        guard !manual.isEmpty else { return }
        let unavailable = AppError("本机附件缺失或不可读，请恢复附件后重试。原草稿未更改。")
        guard attachmentLease != nil else { throw unavailable }
        let support = ComposeCopies.support.resolvingSymlinksInPath()
        let root = Darwin.open(support.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        guard root >= 0 else { throw unavailable }
        defer { Darwin.close(root) }
        for file in manual {
            let url = URL(fileURLWithPath: file.path)
            let folder = url.deletingLastPathComponent()
            let copies = folder.deletingLastPathComponent()
            let name = folder.lastPathComponent
            guard !file.path.contains("\0"), copies.lastPathComponent == "compose-files",
                  copies.deletingLastPathComponent().resolvingSymlinksInPath().path == support.path,
                  name.hasPrefix("manual-"), UUID(uuidString: String(name.dropFirst(7))) != nil,
                  url.lastPathComponent == file.filename else { throw unavailable }
            let fd = openat(root, "compose-files/\(name)/\(file.filename)", O_RDONLY | O_CLOEXEC | O_NONBLOCK | O_NOFOLLOW_ANY)
            guard fd >= 0 else { throw unavailable }
            defer { Darwin.close(fd) }
            var info = stat()
            guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG else { throw unavailable }
        }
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
            try validateManualCopies()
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
                let (added, lease) = try await Task.detached(priority: .userInitiated) {
                    let budget = try Self.remainingAttachmentBytes(attachments, html: html, engine: engine)
                    let lease = try ComposeCopies.acquire(ComposeCopies.support)
                    let root = ComposeCopies.support.appendingPathComponent("compose-files", isDirectory: true)
                    let added = try Self.copyAttachments(urls, into: root, budget: budget)
                    return (added, lease)
                }.value
                attachmentLease = lease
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
                let folder = root.appendingPathComponent("manual-" + UUID().uuidString, isDirectory: true)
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

    static func pruneAttachmentCopies(support: URL, engine: SimpleMailEngine) async {
        await ComposeCopies.prune(support: support, engine: engine)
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
