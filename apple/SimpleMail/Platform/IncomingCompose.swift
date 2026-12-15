import SimpleMailCore
import SwiftUI
import WidgetKit

struct MailLink: Equatable {
    var to: [FfiAddress] = []
    var cc: [FfiAddress] = []
    var bcc: [FfiAddress] = []
    var subject = ""
    var body = ""

    init() {}

    init(_ url: URL) throws {
        guard url.absoluteString.utf8.count <= 65536, url.scheme?.lowercased() == "mailto",
              let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              parts.percentEncodedPath.removingPercentEncoding != nil,
              (parts.percentEncodedQuery ?? "").removingPercentEncoding != nil,
              parts.host == nil, parts.fragment == nil, !parts.path.contains("/") else { throw ShareError.invalid }
        var fields = Set<String>()
        if !parts.path.isEmpty { to = try Self.addresses(parts.path) }
        for item in parts.queryItems ?? [] {
            let key = item.name.lowercased()
            guard fields.insert(key).inserted, let value = item.value, !value.contains("\0") else { throw ShareError.invalid }
            switch key {
            case "to": to += try Self.addresses(value)
            case "cc": cc = try Self.addresses(value)
            case "bcc": bcc = try Self.addresses(value)
            case "subject":
                guard value.utf8.count <= 998, !value.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains),
                      !value.contains(where: \.isNewline) else { throw ShareError.invalid }
                subject = value
            case "body": body = value
            default: throw ShareError.invalid
            }
        }
        guard to.count + cc.count + bcc.count <= 100 else { throw ShareError.invalid }
    }

    private static func addresses(_ raw: String) throws -> [FfiAddress] {
        guard !raw.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains) else { throw ShareError.invalid }
        return try raw.split(separator: ",", omittingEmptySubsequences: false).map {
            let email = $0.trimmingCharacters(in: .whitespaces)
            guard email.utf8.count <= 254, validEmail(email),
                  !email.contains(".."), !email.hasPrefix("."), !email.hasSuffix("."),
                  !email.contains(".@"), !email.contains("@."),
                  email.rangeOfCharacter(from: CharacterSet(charactersIn: ";；，:\"()\\")) == nil
            else { throw ShareError.invalid }
            return FfiAddress(email: email, name: "")
        }
    }

    func input(_ account: FfiAccount) -> FfiComposeInput {
        func html(_ text: String) -> String {
            escapeHTML(text.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n"))
                .replacingOccurrences(of: "\n", with: "<br>")
        }
        let signature = account.signatureHtml.isEmpty ? "" : "<div data-sm-signature=''>\(html(account.signatureHtml))</div>"
        let content = body.isEmpty ? (signature.isEmpty ? "" : "<div><br></div>") : "<div>\(html(body))</div>"
        return FfiComposeInput(accountId: account.id, to: to, cc: cc, bcc: bcc, subject: subject,
                               bodyHtml: content + signature, importance: "normal", inReplyTo: nil,
                               referencesHdr: nil, attachments: [])
    }
}

enum ComposeCopies {
    static let support = URL.applicationSupportDirectory.appendingPathComponent("dev.wangjx.SimpleMail")

    // Never unlink this lock. Imports take the handoff lock first; pruning only takes this one.
    static func acquire(_ support: URL, exclusive: Bool = false) throws -> FileHandle {
        try FileManager.default.createDirectory(at: support, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        let fd = open(support.appendingPathComponent(".compose.lock").path,
                      O_CREAT | O_RDWR | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, 0o600)
        guard fd >= 0 else { throw ShareError.invalid }
        guard flock(fd, (exclusive ? LOCK_EX : LOCK_SH) | LOCK_NB) == 0 else {
            close(fd)
            throw ShareError.busy
        }
        return FileHandle(fileDescriptor: fd, closeOnDealloc: true)
    }

    @concurrent static func prune(support: URL, engine: SimpleMailEngine) async {
        prune(support: support, references: engine.listComposeAttachmentPaths,
              imported: { try engine.hasImportedShare(requestId: $0) })
    }

    static func prune(support: URL, references: () throws -> [String], imported: (String) throws -> Bool) {
        do {
            let lease = try acquire(support, exclusive: true)
            defer { try? lease.close() }
            let root = support.appendingPathComponent("compose-files", isDirectory: true)
            let obsolete = try orphans(in: root, references: references, imported: imported)
            for folder in obsolete { try? FileManager.default.removeItem(at: folder) }
        } catch { return } // Busy, unreadable or incomplete snapshots must not authorize deletion.
    }

    static func orphans(in root: URL, references: () throws -> [String],
                        imported: (String) throws -> Bool) throws -> [URL] {
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .isSymbolicLinkKey]
        let info = try root.resourceValues(forKeys: keys)
        guard info.isDirectory == true, info.isSymbolicLink != true else { return [] }
        let folders = try FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: Array(keys))
        guard !folders.isEmpty else { return [] }
        let paths = try references()
        let prefix = root.resolvingSymlinksInPath().path + "/"
        var retained = Set<String>()
        for path in paths {
            guard path.hasPrefix("/"), !path.contains("\0") else { throw ShareError.invalid }
            let canonical = URL(fileURLWithPath: path).resolvingSymlinksInPath().path
            let parts = canonical.dropFirst(prefix.count).split(separator: "/")
            guard canonical.hasPrefix(prefix), parts.count >= 2 else { throw ShareError.invalid }
            retained.insert(parts[0].lowercased())
        }
        return try folders.filter { folder in
            let name = folder.lastPathComponent
            guard !retained.contains(name.lowercased()),
                  let info = try? folder.resourceValues(forKeys: keys),
                  info.isDirectory == true && info.isSymbolicLink != true else { return false }
            #if os(macOS)
            if name.hasPrefix("manual-") {
                return !paths.isEmpty && UUID(uuidString: String(name.dropFirst(7))) != nil
            }
            #endif
            guard name.hasPrefix("share-"),
                  let marker = try? MailShare.read(folder.appendingPathComponent(".pending"), limit: 36),
                  let request = UUID(uuidString: String(decoding: marker, as: UTF8.self)) else { return false }
            let prefix = "share-" + request.uuidString + "-"
            guard name.hasPrefix(prefix), UUID(uuidString: String(name.dropFirst(prefix.count))) != nil else { return false }
            // A direct retry can commit a different copy before the next startup.
            if try !imported(request.uuidString) { return true }
            return retained.contains { $0.hasPrefix(prefix.lowercased()) }
        }
    }
}

@MainActor @Observable
final class IncomingCompose {
    enum Request: Equatable {
        case link(MailLink), share(UUID), compose
    }

    private(set) var pending: [Request] = []
    private(set) var importing = false
    private(set) var composeTicket = UUID()
    var error: String?
    var legacyConfirmation: (request: Request, account: FfiAccount)?
    private let group: URL?
    private let support: URL

    init(group: URL? = nil, support: URL? = nil) {
        #if SIMPLEMAIL_EXTENSIONS
        self.group = group ?? (Bundle.main.object(forInfoDictionaryKey: "SMCloudSigning") as? String == "YES" ? MailShare.container : nil)
        #else
        self.group = group
        #endif
        self.support = support ?? ComposeCopies.support
    }

    func receive(_ url: URL) {
        do {
            let request: Request = url == UnreadSnapshot.compose ? .compose : .link(try MailLink(url))
            guard pending.count < 32 else { throw ShareError.invalid }
            if !pending.contains(request) { pending.append(request) }
        } catch { self.error = "无法打开此写信链接，请检查内容或先处理待办。" }
    }

    func refresh() {
        guard let group else { return }
        do {
            let names = try FileManager.default.contentsOfDirectory(atPath: group.path)
            for name in names.sorted() where name.hasSuffix(".smshare") {
                guard pending.count < 32 else { break }
                guard let id = UUID(uuidString: String(name.dropLast(8))) else { continue }
                let url = MailShare.destination(group, id: id)
                guard name == url.lastPathComponent,
                      let info = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey]),
                      info.isRegularFile == true, info.isSymbolicLink != true else { continue }
                if !pending.contains(.share(id)) { pending.append(.share(id)) }
            }
        } catch { self.error = "暂时无法读取分享内容，请稍后重试。" }
    }

    private func advance() {
        if pending.removeFirst() == .compose { composeTicket = UUID() }
        legacyConfirmation = nil
        error = nil
        if pending.isEmpty { refresh() }
    }

    func composePresented(_ ticket: UUID) {
        if pending.first == .compose && ticket == composeTicket { advance() }
    }

    func dismiss() {
        guard !importing else { error = "此分享正在处理中，请稍后重试。"; return }
        guard let request = pending.first else { return }
        if case .share(let id) = request {
            do {
                guard let group else { throw ShareError.invalid }
                let lock = try Self.lockHandoff(group, id)
                defer { try? lock.close() }
                guard unlink(MailShare.destination(group, id: id).path) == 0 else { throw ShareError.invalid }
                advance()
            } catch { handle(error, fallback: "未能移除分享内容。") }
        } else { advance() }
    }

    private func handle(_ cause: Error, fallback: String) {
        switch cause {
        case ShareError.busy: error = "此分享正在处理中，请稍后重试。"
        case ShareError.gone:
            advance()
            error = "此分享已由其他窗口处理。"
        default: error = fallback
        }
    }

    func accept(_ request: Request, account: FfiAccount, engine: SimpleMailEngine,
                confirmedLegacy: Bool = false) async -> FfiDraft? {
        guard !importing, request == pending.first else { return nil }
        importing = true
        defer { importing = false }
        do {
            let (draft, removed) = try await Self.save(request, account: account, engine: engine, group: group,
                                                       support: support, confirmedLegacy: confirmedLegacy)
            if removed {
                advance()
                if draft == nil { error = "此分享已处理，请查看草稿箱。" }
            } else { error = "未能移除分享内容，请稍后重试。" }
            return draft
        } catch ShareError.legacy {
            legacyConfirmation = (request, account)
        } catch { handle(error, fallback: "未能创建草稿。请检查邮箱、文件类型和存储空间后重试。") }
        return nil
    }

    private nonisolated static func lockHandoff(_ group: URL, _ id: UUID) throws -> FileHandle {
        let path = MailShare.destination(group, id: id).path
        let fd = open(path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw errno == ENOENT ? ShareError.gone : ShareError.invalid }
        let lock = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var locked = stat(), current = stat()
        guard flock(fd, LOCK_EX | LOCK_NB) == 0,
              fstat(fd, &locked) == 0, lstat(path, &current) == 0,
              current.st_dev == locked.st_dev, current.st_ino == locked.st_ino else { throw ShareError.busy }
        return lock
    }

    @concurrent private static func save(_ request: Request, account: FfiAccount, engine: SimpleMailEngine,
                                         group: URL?, support: URL, confirmedLegacy: Bool) async throws -> (FfiDraft?, Bool) {
        guard try engine.listAccounts().contains(account) else { throw ShareError.invalid }
        if case .link(let link) = request {
            return (try engine.saveDraft(draftId: nil, input: link.input(account)), true)
        }
        guard case .share(let id) = request, let group else { throw ShareError.invalid }
        let lock = try lockHandoff(group, id)
        defer { try? lock.close() }
        var draft: FfiDraft?
        if try !engine.hasImportedShare(requestId: id.uuidString) {
            let receipt = support.appendingPathComponent("share-receipts/\(id.uuidString)")
            if !confirmedLegacy {
                var info = stat()
                if lstat(receipt.path, &info) == 0 { throw ShareError.legacy }
                guard errno == ENOENT else { throw ShareError.invalid }
            }
            draft = try importShare(id, group: group, support: support, account: account, engine: engine)
            if confirmedLegacy { _ = unlink(receipt.path) }
        }
        return (draft, unlink(MailShare.destination(group, id: id).path) == 0)
    }

    private nonisolated static func importShare(_ id: UUID, group: URL, support: URL, account: FfiAccount, engine: SimpleMailEngine) throws -> FfiDraft? {
        let files = FileManager.default
        let copies = support.appendingPathComponent("compose-files")
        let folder = copies.appendingPathComponent("share-" + id.uuidString + "-" + UUID().uuidString)
        let share = try MailShare.load(in: group, id: id)
        var link = MailLink()
        link.body = share.text
        var input = link.input(account)
        if share.files.isEmpty { return try engine.saveSharedDraft(requestId: id.uuidString, input: input) }
        let lease = try ComposeCopies.acquire(support)
        defer { try? lease.close() }
        let marker = folder.appendingPathComponent(".pending")
        try files.createDirectory(at: copies, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        guard try copies.resourceValues(forKeys: [.isSymbolicLinkKey]).isSymbolicLink == false else { throw ShareError.invalid }
        try files.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        do {
            try Data(id.uuidString.utf8).write(to: marker, options: .withoutOverwriting)
            for (index, file) in share.files.enumerated() {
                let parent = folder.appendingPathComponent(String(index))
                try files.createDirectory(at: parent, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                let local = parent.appendingPathComponent(file.name)
                try file.data.write(to: local, options: [.atomic, .completeFileProtection])
                input.attachments.append(FfiComposeAttachment(path: local.path, filename: file.name,
                                                               mimeType: file.type?.preferredMIMEType ?? "application/octet-stream"))
            }
            let draft = try engine.saveSharedDraft(requestId: id.uuidString, input: input)
            if draft == nil { try? files.removeItem(at: folder) }
            else { try? files.removeItem(at: marker) }
            return draft
        } catch {
            try? files.removeItem(at: folder)
            throw error
        }
    }
}

struct IncomingBar: View {
    let incoming: IncomingCompose
    let accounts: [FfiAccount]
    let engine: SimpleMailEngine?
    let canCompose: Bool
    let openDraft: (FfiDraft) -> Void
    let compose: (UUID) -> Void

    var body: some View {
        if let message = incoming.error {
            HStack {
                Text(message)
                Button("关闭") { incoming.error = nil }
            }.padding().background(.regularMaterial)
        } else if let request = incoming.pending.first {
            HStack {
                Text(accounts.isEmpty ? "请先添加邮箱" : title(request))
                Spacer()
                if let engine, !accounts.isEmpty, request != .compose {
                    Menu("保存并写信") {
                        ForEach(accounts, id: \.id) { account in
                            Button(account.email) {
                                Task {
                                    if let draft = await incoming.accept(request, account: account, engine: engine) { openDraft(draft) }
                                }
                            }
                        }
                    }
                }
                Button("取消") {
                    if request == incoming.pending.first { incoming.dismiss() }
                }
            }
            .disabled(incoming.importing)
            .padding().background(.regularMaterial)
            .alert("旧版分享可能已保存", isPresented: Binding(get: { incoming.legacyConfirmation != nil }, set: {
                if !$0 { incoming.legacyConfirmation = nil }
            }), presenting: incoming.legacyConfirmation) { confirmation in
                Button("仍要新建草稿") {
                    Task {
                        if let engine, let draft = await incoming.accept(confirmation.request, account: confirmation.account,
                                                                         engine: engine, confirmedLegacy: true) {
                            openDraft(draft)
                        }
                    }
                }
                Button("稍后处理", role: .cancel) {}
            } message: { _ in
                Text("无法确认旧版导入结果。请先检查草稿箱，继续可能产生重复草稿。")
            }
            .onChange(of: request == .compose && canCompose && engine != nil && !accounts.isEmpty, initial: true) { _, ready in
                guard ready, incoming.pending.first == .compose else { return }
                compose(incoming.composeTicket)
            }
        }
    }

    private func title(_ request: IncomingCompose.Request) -> String {
        switch request {
        case .compose: canCompose ? "新邮件" : "请先关闭当前写信窗口"
        case .link(let link): link.bcc.isEmpty ? "邮件链接" : "邮件链接含密送"
        case .share: "收到分享"
        }
    }
}

@MainActor
final class WidgetCounts {
    private var job: Task<Void, Never>?
    private let root: URL?
    private let reload: () -> Void

    init(root: URL? = nil, reload: @escaping () -> Void = {
        WidgetCenter.shared.reloadTimelines(ofKind: UnreadSnapshot.kind)
    }) {
        #if SIMPLEMAIL_EXTENSIONS
        self.root = root ?? (Bundle.main.object(forInfoDictionaryKey: "SMCloudSigning") as? String == "YES" ? UnreadSnapshot.container : nil)
        #else
        self.root = root
        #endif
        self.reload = reload
    }

    func clear() {
        job?.cancel()
        publish(nil)
    }

    func refresh(_ engine: SimpleMailEngine?, account: String?) {
        guard root != nil, let engine else { return }
        job?.cancel()
        job = Task {
            let value = try? await Self.count(engine, account: account)
            if !Task.isCancelled { publish(value) }
        }
    }

    @concurrent private static func count(_ engine: SimpleMailEngine, account: String?) async throws -> Int64? {
        try Task.checkCancellation()
        let accounts = try engine.listAccounts()
        guard !accounts.isEmpty else { return nil }
        guard let account else { return try engine.unifiedCounts().inbox }
        guard accounts.contains(where: { $0.id == account }) else { return nil }
        return try engine.pushUnread(accountId: account)
    }

    private func publish(_ count: Int64?) {
        guard let root else { return }
        do {
            if try UnreadSnapshot.write(count, in: root) { reload() }
        } catch {
            try? FileManager.default.removeItem(at: root.appendingPathComponent("unread"))
            reload()
        }
    }
}
