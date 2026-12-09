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
    var busy = false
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
            subject = summary.subject.lowercased().hasPrefix(prefix.lowercased()) ? summary.subject : "\(prefix) \(summary.subject)"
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
        guard active, !busy else { return }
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

    func attach(_ urls: [URL]) {
        for url in urls {
            do {
                let allowed = url.startAccessingSecurityScopedResource()
                defer { if allowed { url.stopAccessingSecurityScopedResource() } }
                let info = try url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey, .fileSizeKey, .contentTypeKey])
                guard info.isRegularFile == true, info.isSymbolicLink != true,
                      let size = info.fileSize, size <= 20 * 1024 * 1024 else {
                    throw AppError("请选择不超过 20 MB 的普通文件")
                }
                let support = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
                let folder = support.appendingPathComponent("dev.wangjx.SimpleMail/compose-files/\(UUID().uuidString)", isDirectory: true)
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                let local = folder.appendingPathComponent(url.lastPathComponent)
                try FileManager.default.copyItem(at: url, to: local)
                input.attachments.append(FfiComposeAttachment(path: local.path, filename: url.lastPathComponent, mimeType: info.contentType?.preferredMIMEType ?? "application/octet-stream"))
                changed()
            } catch { store.showToast(message(for: error)) }
        }
    }

    func send(finish: @escaping @MainActor () -> Void) {
        guard active, !busy, let engine = store.engine else { return }
        let recipients = snapshot().to + snapshot().cc + snapshot().bcc
        guard !recipients.isEmpty, recipients.allSatisfy({ validEmail($0.email) }) else {
            report("请填写有效的收件人邮箱", isError: true)
            return
        }
        busy = true
        saveTask?.cancel()
        Task {
            if let latest = await editor.currentHTML() { input.bodyHtml = latest }
            guard persistLocally(force: true) else { busy = false; return }
            do {
                _ = try await engine.sendMessage(draftId: draftID, input: snapshot())
                active = false
                store.refresh()
                finish()
            } catch { report(message(for: error), isError: true) }
            busy = false
        }
    }

    private func report(_ text: String, isError: Bool = false) {
        status = text
        statusIsError = isError
    }

    func discard(finish: @escaping @MainActor () -> Void) {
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

func escapeHTML(_ value: String) -> String {
    value.replacingOccurrences(of: "&", with: "&amp;")
        .replacingOccurrences(of: "<", with: "&lt;")
        .replacingOccurrences(of: ">", with: "&gt;")
        .replacingOccurrences(of: "\"", with: "&quot;")
}
