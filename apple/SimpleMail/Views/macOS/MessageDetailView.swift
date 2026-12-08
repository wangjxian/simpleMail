import AppKit
import SimpleMailCore
import SwiftUI

struct MessageDetailView: View {
    @Environment(AppStore.self) private var store
    @FocusState private var paneFocused: Bool

    var body: some View {
        Group {
            if store.selection.count > 1 {
                bulk
            } else if let detail = store.detail {
                ReadingPane(detail: detail)
                    .allowsHitTesting(store.selection == [detail.summary.id])
                    .accessibilityHidden(store.selection != [detail.summary.id])
                    .opacity(store.detailLoading ? 0.35 : 1)
                    .overlay(alignment: .topTrailing) {
                        if store.detailLoading {
                            ProgressView().controlSize(.small).padding(8)
                                .background(.regularMaterial, in: Capsule()).padding(8)
                                .accessibilityLabel("正在加载邮件")
                        }
                    }
            } else if store.detailLoading {
                ProgressView("正在加载邮件…").frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let error = store.detailError, let id = store.selection.first {
                ContentUnavailableView {
                    Label("无法加载邮件", systemImage: "exclamationmark.triangle")
                } description: { Text(error) } actions: {
                    if let account = store.selectedAccountID {
                        Button("重试") { store.loadDetail(account: account, id: id) }
                    }
                }
            } else {
                ContentUnavailableView("选择一封邮件", systemImage: "envelope.open")
            }
        }
        .focusable()
        .focused($paneFocused)
        .onKeyPress(phases: .down) { key in
            guard paneFocused, store.inlineCompose == nil else { return .ignored }
            return mailKey(key, store: store)
        }
    }

    private var bulk: some View {
        let selected = store.messages.filter { store.selection.contains($0.id) }
        let account = selected.first?.accountId
        let sameAccount = selected.allSatisfy { $0.accountId == account }
        return VStack(spacing: 15) {
            Image(systemName: "envelope.stack").font(.system(size: 38)).foregroundStyle(.secondary)
            Text("已选择 \(store.selection.count) 封邮件").font(.title2.bold())
            HStack {
                if selected.allSatisfy({ store.supportsArchive($0.accountId) }) {
                    Button("归档") { store.run { try store.engine?.archiveMessages(messageIds: Array(store.selection)) } }
                }
                Button("删除") { store.run { try store.engine?.trashMessages(messageIds: Array(store.selection)) } }
                Menu("移动") {
                    if sameAccount, let account {
                        ForEach(store.folders[account] ?? [], id: \.id) { folder in
                            Button(folder.name) { store.run {
                                try store.engine?.moveMessages(messageIds: Array(store.selection), toFolderId: folder.id)
                            } }
                        }
                    }
                }
                .fixedSize().disabled(!sameAccount)
                Menu("已读状态") {
                    Button("标为已读") { read(true) }
                    Button("标为未读") { read(false) }
                }
                .fixedSize()
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func read(_ value: Bool) {
        store.run { try store.engine?.markMessagesRead(messageIds: Array(store.selection), isRead: value) }
    }
}

private struct ReadingPane: View {
    @Environment(AppStore.self) private var store
    @Environment(\.openSettings) private var openSettings
    let detail: FfiMessageDetail
    @State private var showSender = false
    @State private var allRecipients = false
    @State private var allowOnceMessageID: Int64?
    @State private var trustedOverride: (messageID: Int64, trusted: Bool)?
    @State private var downloads: [Int64: URL] = [:]
    @State private var downloading: Set<Int64> = []
    @State private var selectedAttachments: Set<Int64> = []
    @State private var attachmentSession = UUID()
    @State private var preview = QuickLookPreview()
    @FocusState private var attachmentFocused: Bool

    private var translation: ReadingTranslation { store.translations[detail.summary.id] ?? .idle }
    private var translated: (subject: String?, blocks: [FfiTranslatedBlock], engine: String, target: String)? {
        if case let .translated(.translated(subject, blocks, engine, target, _)) = translation {
            return (subject, blocks, engine, target)
        }
        return nil
    }
    private var remoteImages: Bool {
        let id = detail.summary.id
        let trusted = trustedOverride?.messageID == id ? trustedOverride?.trusted : nil
        return allowOnceMessageID == id || (trusted ?? detail.senderTrusted) || !store.blockRemoteImages
    }
    private var sender: String { detail.summary.fromName.isEmpty ? detail.summary.fromAddr : detail.summary.fromName }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            if detail.hasRemoteImages && !remoteImages {
                HStack {
                    Label("已拦截远程图片与追踪像素", systemImage: "shield.lefthalf.filled")
                    Spacer(minLength: 4)
                    Button("显示图片") { allowOnceMessageID = detail.summary.id }
                    Button("始终信任此发件人", action: trust)
                }
                .padding(9).background(.quaternary)
            }
            if case let .failed(error) = translation {
                HStack {
                    Label(error, systemImage: "exclamationmark.circle")
                    Spacer()
                    Button("重试") { store.translate(detail) }
                    Button("去设置") { store.settingsTab = .translation; openSettings() }
                }
                .padding(9).background(.orange.opacity(0.12))
            }
            Divider()
            if let engine = store.engine {
                MailWebView(engine: engine, detail: detail, showRemoteImages: remoteImages, blocks: translated?.blocks)
            }
            if !detail.attachments.isEmpty { attachments }
        }
        .onChange(of: detail.summary.id) { resetMessageScopedState() }
        .onChange(of: store.selection) { resetSelectionScopedState() }
        .onDisappear { resetMessageScopedState() }
    }

    private func resetMessageScopedState() {
        allowOnceMessageID = nil
        trustedOverride = nil
        resetSelectionScopedState()
    }

    private func resetSelectionScopedState() {
        showSender = false
        allRecipients = false
        downloads = [:]
        downloading = []
        selectedAttachments = []
        attachmentSession = UUID()
        preview.dismiss()
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Button(sender, systemImage: "person.crop.circle") { showSender.toggle() }
                    .buttonStyle(.plain).fontWeight(.semibold)
                    .popover(isPresented: $showSender) { senderCard }
                Spacer()
                actions
            }
            Text(verbatim: translated?.subject ?? (detail.summary.subject.isEmpty ? "无主题" : detail.summary.subject))
                .font(.title2.bold()).textSelection(.enabled)
            if let translated {
                Text("已译为\(languageName(translated.target)) · \(translated.engine)")
                    .font(.caption2).foregroundStyle(.tertiary)
            }
            HStack(alignment: .top) {
                let recipients = detail.to + detail.cc
                Text("到：\((allRecipients ? recipients : Array(recipients.prefix(2))).map { $0.name.isEmpty ? $0.email : $0.name }.joined(separator: "、"))")
                    .lineLimit(allRecipients ? nil : 1)
                if recipients.count > 2 {
                    Button(allRecipients ? "收起" : "等 \(recipients.count) 人 ▾") { allRecipients.toggle() }
                        .buttonStyle(.link)
                }
                if let accountName = store.accountNames[detail.summary.accountId] {
                    HStack(spacing: 4) {
                        Circle().fill(store.accountColors[detail.summary.accountId] ?? .secondary).frame(width: 6, height: 6)
                            .accessibilityHidden(true)
                        Text(accountName).lineLimit(1)
                    }
                    .help(accountName)
                }
                Spacer()
                Text(Date(timeIntervalSince1970: Double(detail.summary.receivedAt)), format: .dateTime.year().month().day().hour().minute())
            }
            .font(.caption).foregroundStyle(.secondary)
        }
        .padding(14)
    }

    private var actions: some View {
        HStack(spacing: 8) {
            switch translation {
            case .translating: ProgressView().controlSize(.small).help("正在翻译")
            case .sameLanguage: Text("已是目标语言").font(.caption).foregroundStyle(.secondary)
            default:
                Button(translated == nil ? "翻译" : "查看原文", systemImage: "globe") { store.translate(detail) }.help("翻译 / 查看原文")
            }
            Button("回复", systemImage: "arrowshape.turn.up.left") { store.respond(to: detail, mode: .reply) }.labelStyle(.iconOnly).help("回复")
            Button("全部回复", systemImage: "arrowshape.turn.up.left.2") { store.respond(to: detail, mode: .all) }.labelStyle(.iconOnly).help("全部回复")
            Button("转发", systemImage: "arrowshape.turn.up.right") { store.respond(to: detail, mode: .forward) }.labelStyle(.iconOnly).help("转发")
        }
        .buttonStyle(.borderless)
    }

    private var senderCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(detail.summary.fromAddr).fontWeight(.semibold).textSelection(.enabled)
            Button("复制邮箱") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(detail.summary.fromAddr, forType: .string)
            }
            Button("始终信任远程图片", action: trust)
            Button("阻止此发件人") {
                store.run { try store.engine?.setSenderBlocked(email: detail.summary.fromAddr, blocked: true) }
                showSender = false
            }
        }
        .padding()
    }

    private func trust() {
        store.run {
            try store.engine?.setSenderTrustRemoteImages(email: detail.summary.fromAddr, trusted: true)
            trustedOverride = (detail.summary.id, true)
        }
    }

    private var attachments: some View {
        ScrollView(.horizontal) {
            HStack {
                ForEach(detail.attachments, id: \.id) { attachment in
                    if let url = downloads[attachment.id] {
                        chip(attachment).draggable(url)
                    } else {
                        chip(attachment)
                    }
                }
            }
            .padding(10)
        }
        .background(QuickLookAnchor(preview: preview).frame(width: 0, height: 0))
        .focusable()
        .focused($attachmentFocused)
        .onKeyPress(.space) {
            let selected = detail.attachments.filter { selectedAttachments.contains($0.id) }
            guard !selected.isEmpty else { return .ignored }
            previewFiles(selected)
            return .handled
        }
    }

    private func chip(_ attachment: FfiAttachment) -> some View {
        Button {
            if NSEvent.modifierFlags.contains(.command) {
                if selectedAttachments.remove(attachment.id) == nil { selectedAttachments.insert(attachment.id) }
            } else { selectedAttachments = [attachment.id] }
            attachmentFocused = true
            open(attachment)
        } label: {
            Label("\(attachment.filename) · \(ByteCountFormatter.string(fromByteCount: attachment.size, countStyle: .file))",
                  systemImage: downloading.contains(attachment.id) ? "ellipsis" : "paperclip")
                .padding(6)
        }
        .buttonStyle(.plain)
        .background(selectedAttachments.contains(attachment.id) ? Color.accentColor.opacity(0.2) : .secondary.opacity(0.12), in: Capsule())
        .contextMenu {
            Button("快速查看") { previewFiles([attachment]) }
            Button("另存为…") { open(attachment, saveAs: true) }
        }
    }

    private func previewFiles(_ attachments: [FfiAttachment]) {
        let session = attachmentSession
        store.perform {
            var urls: [URL] = []
            for attachment in attachments {
                guard let url = try await download(attachment, session: session) else { return }
                urls.append(url)
            }
            if isCurrentAttachmentSession(session) { preview.show(urls) }
        }
    }

    private func isCurrentAttachmentSession(_ session: UUID) -> Bool {
        session == attachmentSession && store.isMainWindowVisible && store.inlineCompose == nil
            && store.selection == [detail.summary.id] && store.detail?.summary.id == detail.summary.id
    }

    private func download(_ attachment: FfiAttachment, session: UUID) async throws -> URL? {
        guard isCurrentAttachmentSession(session) else { return nil }
        guard let engine = store.engine else { throw AppError("邮件资料库尚未打开") }
        downloading.insert(attachment.id)
        defer { if isCurrentAttachmentSession(session) { downloading.remove(attachment.id) } }
        let path: String
        do {
            path = try await engine.downloadAttachment(accountId: detail.summary.accountId, attachmentId: attachment.id)
        } catch {
            guard isCurrentAttachmentSession(session) else { return nil }
            throw error
        }
        guard isCurrentAttachmentSession(session) else { return nil }
        let url = URL(fileURLWithPath: path)
        try QuarantineHelper.apply(to: url)
        downloads[attachment.id] = url
        return url
    }

    private func open(_ attachment: FfiAttachment, saveAs: Bool = false) {
        guard !downloading.contains(attachment.id) else { return }
        let session = attachmentSession
        store.perform {
            guard let url = try await download(attachment, session: session) else { return }
            if saveAs {
                let panel = NSSavePanel()
                panel.nameFieldStringValue = attachment.filename
                if panel.runModal() == .OK, let output = panel.url {
                    if FileManager.default.fileExists(atPath: output.path) {
                        let files = FileManager.default
                        let temporary = try files.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: output, create: true)
                        defer { try? files.removeItem(at: temporary) }
                        let copy = temporary.appendingPathComponent(url.lastPathComponent)
                        try files.copyItem(at: url, to: copy)
                        _ = try files.replaceItemAt(output, withItemAt: copy)
                    } else {
                        try FileManager.default.copyItem(at: url, to: output)
                    }
                    try QuarantineHelper.apply(to: output)
                }
            }
        }
    }
}

func languageName(_ code: String) -> String {
    Locale(identifier: "zh-Hans").localizedString(forIdentifier: code) ?? code
}
