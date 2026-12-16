import QuickLook
import SimpleMailCore
import SwiftUI
import UIKit

struct PhoneConversationView: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine
    let anchor: FfiMessageSummary
    let isCurrent: () -> Bool
    let move: ([Int64], [FfiFolder]) -> Void
    let snooze: ([Int64]) -> Void
    let filterSender: (FfiAddress) -> Void
    let composeReply: (FfiComposeInput) -> Void

    @State private var members: [FfiMessageSummary] = []
    @State private var selected: FfiMessageSummary?
    @State private var historyError: String?
    @State private var ready = false
    @State private var showingConversation = false

    var body: some View {
        let message = selected ?? anchor
        Group {
            if anchor.threadCount <= 1 || ready {
                PhoneMessageView(mailbox: mailbox, engine: engine, message: message,
                    isCurrent: { isCurrent() && (selected ?? anchor).id == message.id },
                    move: move, snooze: snooze, filterSender: filterSender, composeReply: composeReply
                ) { summary in
                    if let index = members.firstIndex(where: { $0.id == summary.id }) {
                        members[index] = summary
                    }
                }
            } else {
                ProgressView("正在读取会话…").frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .toolbar {
            if members.count > 1 {
                ToolbarItem(placement: .principal) {
                    Button {
                        mailbox.presentingMessagePanel = true
                        showingConversation = true
                    } label: {
                        HStack(spacing: 4) {
                            Text("会话 · \(members.count) 封")
                            Image(systemName: "chevron.down").font(.caption2)
                        }
                        .font(.subheadline.weight(.semibold))
                        .frame(minHeight: 44)
                    }
                    .accessibilityHint("查看会话中的全部邮件")
                }
            }
        }
        .sheet(isPresented: $showingConversation, onDismiss: { mailbox.presentingMessagePanel = false }) {
            NavigationStack {
                ScrollViewReader { proxy in
                    List(members, id: \.id) { member in
                        let current = member.id == message.id
                        Button {
                            selected = member
                            showingConversation = false
                        } label: {
                            HStack {
                                PhoneMessageRow(message: member, grouped: false, account: nil)
                                if current {
                                    Image(systemName: "checkmark").foregroundStyle(MailTheme.Colors.accent)
                                }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(current ? .isSelected : [])
                    }
                    .onAppear { proxy.scrollTo(message.id, anchor: .center) }
                }
                .navigationTitle("会话 · \(members.count) 封")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("完成") { showingConversation = false }
                    }
                }
            }
            .presentationDetents([.medium, .large])
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            if let historyError {
                Text(historyError).font(.footnote).foregroundStyle(.secondary).padding(.horizontal)
            }
        }
        .task(id: anchor.id) {
            guard anchor.threadCount > 1 else { return }
            do {
                let history = try await Task.detached(priority: .userInitiated) { [engine, id = anchor.id] in
                    try engine.listThreadMessages(messageId: id)
                }.value
                guard !Task.isCancelled, isCurrent() else { return }
                members = history
                selected = members.first(where: { !$0.isRead }) ?? members.first(where: { $0.id == anchor.id }) ?? members.last
            } catch {
                guard !Task.isCancelled else { return }
                historyError = "无法读取会话。\(phoneError(error))"
            }
            ready = true
        }
    }
}

private struct PhoneMessageView: View {
    let mailbox: PhoneMailbox
    let engine: SimpleMailEngine
    let message: FfiMessageSummary
    let isCurrent: () -> Bool
    let move: ([Int64], [FfiFolder]) -> Void
    let snooze: ([Int64]) -> Void
    let filterSender: (FfiAddress) -> Void
    let composeReply: (FfiComposeInput) -> Void
    let updateMember: (FfiMessageSummary) -> Void
    @Environment(\.dynamicTypeSize) private var dynamicType
    @Environment(\.colorScheme) private var colorScheme
    @State private var loaded: FfiMessageDetail?
    @State private var error: String?
    @State private var feedback: String?
    @State private var retry = 0
    @State private var remoteAllowed = false
    @State private var remoteFailed = false
    @State private var reloadToken = 0
    @State private var paperOverride: (messageID: Int64, light: Bool)?
    @State private var showingHeaders = false
    @State private var copiedAddress: String?
    @State private var showingAttachments = false
    @State private var showTranslation = false
    @State private var translatedBlocks: [FfiTranslatedBlock]?
    @State private var translatedSubject: String?
    @State private var translationEngine: String?
    @State private var actionTask: Task<Void, Never>?

    private enum ResponseMode { case reply, all, forward }
    private struct LoadKey: Equatable { let id: Int64; let retry: Int }

    private var detail: FfiMessageDetail? { loaded?.summary.id == message.id ? loaded : nil }
    private var showRemoteImages: Bool {
        detail != nil && (remoteAllowed || detail?.senderTrusted == true || mailbox.general?.blockRemoteImages == false)
    }
    /// Light paper only applies in dark mode, where it follows the colors the message keeps.
    private func lightPaper(_ detail: FfiMessageDetail) -> Bool {
        let preferred = paperOverride?.messageID == detail.summary.id ? paperOverride?.light : nil
        return colorScheme == .dark && (preferred ?? detail.prefersLightPaper)
    }

    var body: some View {
        ZStack {
            if let loaded {
                // Keep the existing reading WebView while fetching the next message.
                MailWebView(engine: engine, detail: loaded, showRemoteImages: showRemoteImages,
                    blocks: showTranslation ? translatedBlocks : nil, preferLightPaper: lightPaper(loaded),
                    reloadToken: reloadToken, remoteImageLoadFailed: { remoteFailed = $0 },
                    header: detail.map { AnyView(header($0)) })
                    .opacity(detail == nil ? 0 : 1)
                    .accessibilityHidden(detail == nil)
                    .allowsHitTesting(detail != nil)
            }
            if detail == nil {
                if let error {
                    ContentUnavailableView {
                        Label("无法打开邮件", systemImage: "exclamationmark.circle")
                    } description: {
                        Text(error)
                    } actions: {
                        Button("重试") { retry += 1 }
                    }
                } else {
                    ProgressView("正在读取邮件…")
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(MailTheme.Colors.surfaceCanvas)
        .navigationTitle("邮件")
        .phoneTranslation(mailbox.translation)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if let detail {
                    let actions = PhoneMailActions(mailbox: mailbox, message: detail.summary, grouped: false,
                                                   move: move, snooze: snooze) { loaded?.summary = $0 }
                    actions.starButton
                        .tint(actions.starred ? MailTheme.Colors.star : MailTheme.Colors.accent)
                    Menu("回复与转发", systemImage: "arrowshape.turn.up.left") {
                        Button("回复", systemImage: "arrowshape.turn.up.left") { respond(to: detail, mode: .reply) }
                            .keyboardShortcut("r", modifiers: .command)
                        Button("全部回复", systemImage: "arrowshape.turn.up.left.2") { respond(to: detail, mode: .all) }
                            .keyboardShortcut("r", modifiers: [.command, .shift])
                        Button("转发", systemImage: "arrowshape.turn.up.right") { respond(to: detail, mode: .forward) }
                            .keyboardShortcut("f", modifiers: [.command, .shift])
                    }
                    .disabled(actionTask != nil)
                    Menu("这封邮件", systemImage: "ellipsis.circle") {
                        actions
                        Section("显示") { readingLinks(detail) }
                        Section("发件人") { senderActions(detail) }
                    }
                }
            }
        }
        .sheet(isPresented: $showingHeaders, onDismiss: { copiedAddress = nil; mailbox.presentingMessagePanel = false }) {
            if let detail { headers(detail) }
        }
        .sheet(isPresented: $showingAttachments, onDismiss: { mailbox.presentingMessagePanel = false }) {
            if let detail {
                PhoneAttachmentSheet(engine: engine, accountID: message.accountId, attachments: detail.attachments)
            }
        }
        .task(id: LoadKey(id: message.id, retry: retry)) { await readMessage() }
        .onChange(of: detail?.summary) { _, summary in
            if let summary { updateMember(summary) }
        }
        .onChange(of: mailbox.messageRevision) { _, _ in refreshFlags() }
        .onChange(of: showRemoteImages) { _, _ in remoteFailed = false }
        .onDisappear { actionTask?.cancel(); actionTask = nil }
    }

    /// Subject, sender card and reading controls. The view is hosted inside the reading web view,
    /// so it reads state from here and scrolls away with the message.
    private func header(_ detail: FfiMessageDetail) -> some View {
        VStack(alignment: .leading, spacing: MailTheme.Spacing.md) {
            Text((showTranslation ? translatedSubject : nil) ?? detail.summary.displaySubject)
                .font(.title2.weight(.bold))
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityAddTraits(.isHeader)
            messageChips(detail)
            senderCard(detail)
            readingBar(detail)
            if let feedback {
                Text(feedback).font(.footnote).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            if let notice = mailbox.notice {
                HStack {
                    Text(notice).font(.footnote).foregroundStyle(.secondary)
                    Spacer()
                    Button("关闭提示", systemImage: "xmark") { mailbox.notice = nil }
                        .labelStyle(.iconOnly).frame(minWidth: 44, minHeight: 44)
                }
            }
        }
        .padding(.horizontal, MailTheme.Spacing.lg)
        .padding(.top, MailTheme.Spacing.sm)
        .padding(.bottom, MailTheme.Spacing.md)
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(alignment: .bottom) { Rectangle().fill(MailTheme.Colors.hairline).frame(height: 1) }
        .tint(MailTheme.Colors.accent)
    }

    @ViewBuilder
    private func messageChips(_ detail: FfiMessageDetail) -> some View {
        let account = mailbox.accounts.count > 1 ? mailbox.accounts.first(where: { $0.id == detail.summary.accountId }) : nil
        let wake = detail.summary.snoozeWakeAt
        if account != nil || wake != nil {
            HStack(spacing: MailTheme.Spacing.sm) {
                if let account {
                    chip(account.displayName.isEmpty ? account.email : account.displayName,
                         tint: Color(hex: account.colorHex) ?? .secondary, symbol: "circle.fill")
                }
                if let wake {
                    chip("推迟至 \(MailDateFormatter.wakeTimestamp(for: wake))", tint: MailTheme.Colors.warning, symbol: "clock")
                }
            }
        }
    }

    private func chip(_ title: String, tint: Color, symbol: String) -> some View {
        Label {
            Text(title).lineLimit(1)
        } icon: {
            Image(systemName: symbol).imageScale(symbol == "circle.fill" ? .small : .medium).foregroundStyle(tint)
        }
        .font(.footnote.weight(.medium))
        .padding(.horizontal, MailTheme.Spacing.sm)
        .padding(.vertical, MailTheme.Spacing.xs)
        .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous))
    }

    private func senderCard(_ detail: FfiMessageDetail) -> some View {
        let summary = detail.summary
        let sender = summary.fromName.isEmpty ? summary.fromAddr : summary.fromName
        let large = dynamicType.isAccessibilitySize
        let shape = RoundedRectangle(cornerRadius: MailTheme.Radius.lg, style: .continuous)
        return Button { mailbox.presentingMessagePanel = true; showingHeaders = true } label: {
            HStack(alignment: .top, spacing: MailTheme.Spacing.md) {
                if !large {
                    SenderAvatar(name: sender, email: summary.fromAddr, size: 40)
                }
                VStack(alignment: .leading, spacing: 3) {
                    let names = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
                        : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: MailTheme.Spacing.sm))
                    names {
                        Text(sender)
                            .font(.body.weight(.semibold))
                            .lineLimit(large ? 3 : 1)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        Text(MailDateFormatter.detailTimestamp(for: summary.receivedAt))
                            .font(.caption).foregroundStyle(.secondary)
                            .lineLimit(large ? 2 : 1)
                            .fixedSize(horizontal: !large, vertical: false)
                    }
                    if !summary.fromName.isEmpty {
                        Text(summary.fromAddr)
                            .font(.subheadline).foregroundStyle(.secondary)
                            .lineLimit(1).truncationMode(.middle)
                    }
                    HStack(spacing: MailTheme.Spacing.xs) {
                        Text(recipientLine(detail))
                            .lineLimit(large ? 4 : 2)
                            .minimumScaleFactor(large ? 1 : 0.9)
                            .truncationMode(.middle)
                        Image(systemName: "chevron.down").font(.caption2.weight(.semibold)).accessibilityHidden(true)
                    }
                    .font(.subheadline).foregroundStyle(.secondary)
                }
            }
            .padding(MailTheme.Spacing.md)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .background(MailTheme.Colors.surfaceSubtle, in: shape)
            .overlay(shape.strokeBorder(MailTheme.Colors.hairline))
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityHint("查看邮件详情、收件人和抄送地址")
    }

    private func recipientLine(_ detail: FfiMessageDetail) -> String {
        guard let first = detail.to.first ?? detail.cc.first else { return "邮件详情" }
        let total = detail.to.count + detail.cc.count
        let name = first.recipientLabel
        return total > 1 ? "发给 \(name) 等 \(total) 人" : "发给 \(name)"
    }

    private func readingBar(_ detail: FfiMessageDetail) -> some View {
        // Wraps instead of dropping to icons, so every control keeps its name.
        FlowLayout(horizontalSpacing: MailTheme.Spacing.sm, verticalSpacing: 0) { readingLinks(detail) }
        .font(.subheadline.weight(.medium))
        .buttonStyle(.bordered)
        .buttonBorderShape(.capsule)
    }

    private var translationButton: some View {
        Button(showTranslation ? "查看原文" : translatedBlocks == nil ? "翻译" : "查看译文",
               systemImage: "translate", action: toggleTranslation)
            .frame(minWidth: 44, minHeight: 44).disabled(actionTask != nil)
    }

    @ViewBuilder
    private func readingLinks(_ detail: FfiMessageDetail) -> some View {
        translationButton
        if !detail.attachments.isEmpty {
            Button("附件 \(detail.attachments.count)", systemImage: "paperclip") { mailbox.presentingMessagePanel = true; showingAttachments = true }
                .frame(minHeight: 44)
        }
        if detail.hasRemoteImages && !showRemoteImages {
            Menu("图片已屏蔽", systemImage: "shield") {
                Button("显示图片", systemImage: "photo") { remoteAllowed = true }
                if !detail.senderTrusted {
                    Button("始终信任此发件人", systemImage: "checkmark.shield") { trust(detail, true) }
                }
                if detail.trackerCount > 0 { Text("发现 \(detail.trackerCount) 个潜在追踪像素") }
            }
            .frame(minHeight: 44)
        } else if detail.hasRemoteImages && remoteFailed {
            Button("重试加载图片", systemImage: "arrow.clockwise") {
                remoteFailed = false
                reloadToken += 1
            }
            .frame(minHeight: 44)
        }
        if colorScheme == .dark {
            let light = lightPaper(detail)
            Button(light ? "深色显示" : "浅色纸张", systemImage: light ? "moon" : "sun.max") {
                paperOverride = (detail.summary.id, !light)
            }
            .frame(minHeight: 44)
        }
    }

    @ViewBuilder
    private func senderActions(_ detail: FfiMessageDetail) -> some View {
        let address = FfiAddress(email: detail.summary.fromAddr, name: detail.summary.fromName)
        Button("查看此发件人的邮件", systemImage: "person.crop.circle") { filterSender(address) }
        Button("复制邮箱地址", systemImage: "doc.on.doc") { UIPasteboard.general.string = address.email }
        Button("设为重点", systemImage: "tray") { setFocus(detail, true) }
        Button("设为其他", systemImage: "tray") { setFocus(detail, false) }
        if detail.senderFocusOverride != nil {
            Button("恢复自动分类", systemImage: "arrow.uturn.backward") { setFocus(detail, nil) }
        }
        if detail.senderTrusted {
            Button("取消信任图片", systemImage: "shield.slash") { trust(detail, false) }
        } else if detail.hasRemoteImages {
            Button("始终信任此发件人", systemImage: "checkmark.shield") { trust(detail, true) }
        }
        Button(detail.senderBlocked ? "取消屏蔽" : "屏蔽发件人", systemImage: "hand.raised",
               role: detail.senderBlocked ? nil : .destructive) {
            mailbox.perform {
                try engine.setSenderBlocked(email: address.email, blocked: !detail.senderBlocked)
                loaded?.senderBlocked = !detail.senderBlocked
                mailbox.reload()
            }
        }
    }

    private func headers(_ detail: FfiMessageDetail) -> some View {
        NavigationStack {
            List {
                Section {
                    VStack(alignment: .leading, spacing: MailTheme.Spacing.sm) {
                        Text(detail.summary.displaySubject)
                            .font(.title3.weight(.semibold))
                            .textSelection(.enabled)
                        Text(MailDateFormatter.detailTimestamp(for: detail.summary.receivedAt))
                            .font(.subheadline).foregroundStyle(.secondary)
                    }
                }
                Section("发件人") {
                    addressRow(FfiAddress(email: detail.summary.fromAddr, name: detail.summary.fromName))
                }
                addressSection("收件人", addresses: detail.to)
                addressSection("抄送", addresses: detail.cc)
                if let translationEngine, showTranslation { Section("翻译") { Text(translationEngine) } }
                if let feedback { Text(feedback) }
            }
            .navigationTitle("邮件详情")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("完成") { showingHeaders = false } } }
        }
    }

    @ViewBuilder
    private func addressSection(_ title: String, addresses: [FfiAddress]) -> some View {
        if !addresses.isEmpty {
            Section(title) {
                ForEach(addresses.indices, id: \.self) { index in addressRow(addresses[index]) }
            }
        }
    }

    private func addressRow(_ address: FfiAddress) -> some View {
        let copied = copiedAddress == address.email
        return HStack(spacing: MailTheme.Spacing.md) {
            if !dynamicType.isAccessibilitySize {
                SenderAvatar(name: address.name, email: address.email, size: 32)
            }
            VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                if !address.name.isEmpty { Text(address.name).font(.body.weight(.medium)) }
                Text(address.email)
                    .font(.subheadline)
                    .foregroundStyle(address.name.isEmpty ? .primary : .secondary)
                    .textSelection(.enabled)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Button {
                UIPasteboard.general.string = address.email
                copiedAddress = address.email
            } label: {
                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                    .foregroundStyle(copied ? MailTheme.Colors.success : MailTheme.Colors.accent)
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
            .accessibilityLabel("复制邮箱地址 \(address.email)")
            .accessibilityValue(copied ? "已复制" : "")
        }
    }

    private func trust(_ detail: FfiMessageDetail, _ trusted: Bool) {
        mailbox.perform {
            try engine.setSenderTrustRemoteImages(email: detail.summary.fromAddr, trusted: trusted)
            loaded?.senderTrusted = trusted
            if !trusted { remoteAllowed = false }
        }
    }

    private func setFocus(_ detail: FfiMessageDetail, _ focused: Bool?) {
        mailbox.perform {
            try engine.setSenderFocusOverride(email: detail.summary.fromAddr, focused: focused)
            loaded?.senderFocusOverride = focused
            mailbox.reload()
        }
    }

    private func refreshFlags() {
        guard detail != nil else { return }
        mailbox.perform {
            if let summary = try engine.messageSummary(messageId: message.id), loaded?.summary != summary {
                loaded?.summary = summary
            }
        }
    }

    private func readMessage() async {
        actionTask?.cancel()
        actionTask = nil
        error = nil
        feedback = nil
        remoteAllowed = false
        remoteFailed = false
        showTranslation = false
        translatedBlocks = nil
        translatedSubject = nil
        translationEngine = nil
        do {
            var detail = try await engine.loadMessageDetail(accountId: message.accountId, messageId: message.id)
            try Task.checkCancellation()
            guard isCurrent() else { return }
            detail.summary.isRead = mailbox.opened(detail)
            loaded = detail
        } catch {
            if !Task.isCancelled { self.error = phoneError(error) }
        }
    }

    private func toggleTranslation() {
        guard detail != nil, actionTask == nil else { return }
        if translatedBlocks != nil { showTranslation.toggle(); return }
        feedback = "正在翻译…"
        actionTask = Task {
            defer { if !Task.isCancelled { actionTask = nil } }
            do {
                let outcome = try await engine.translateMessage(accountId: message.accountId, messageId: message.id)
                try Task.checkCancellation()
                guard isCurrent() else { return }
                switch outcome {
                case .alreadyTargetLanguage:
                    feedback = "邮件已是目标语言"
                case let .translated(subject, blocks, label, _, _):
                    translatedSubject = subject
                    translatedBlocks = blocks
                    translationEngine = label
                    showTranslation = true
                    feedback = nil
                }
            } catch {
                if !Task.isCancelled { feedback = "翻译失败。\(phoneError(error))" }
            }
        }
    }

    private func respond(to detail: FfiMessageDetail, mode: ResponseMode) {
        guard actionTask == nil, let account = mailbox.accounts.first(where: { $0.id == message.accountId }) else { return }
        feedback = nil
        actionTask = Task {
            defer { if !Task.isCancelled { actionTask = nil } }
            do {
                let context = mode == .forward ? nil : try await engine.replyContext(accountId: account.id, messageId: detail.summary.id)
                try Task.checkCancellation()
                guard isCurrent() else { return }
                let to = context?.to ?? []
                var seen = Set((to.map(\.email) + [account.email]).map { $0.lowercased() })
                let cc = mode == .all ? (detail.to + detail.cc).filter { seen.insert($0.email.lowercased()).inserted } : []
                let signature = escapeHTML(account.signatureHtml).replacingOccurrences(of: "\n", with: "<br>")
                let body = "<div><br></div>" + (signature.isEmpty ? "" : "<div data-sm-signature=''>\(signature)</div>")
                    + "<blockquote>\(escapeHTML(detail.summary.fromAddr))<br>\(detail.html)</blockquote>"
                composeReply(FfiComposeInput(accountId: account.id, to: to, cc: cc, bcc: [],
                    subject: prefixedMailSubject(detail.summary.subject, prefix: mode == .forward ? "Fwd:" : "Re:"),
                    bodyHtml: body, importance: "normal", inReplyTo: context?.inReplyTo,
                    referencesHdr: context?.referencesHdr, attachments: []))
            } catch {
                if !Task.isCancelled { feedback = "无法准备邮件。\(phoneError(error))" }
            }
        }
    }
}
private struct PhoneAttachmentSheet: View {
    let engine: SimpleMailEngine
    let accountID: String
    let attachments: [FfiAttachment]
    @Environment(\.dismiss) private var dismiss
    @State private var files: [Int64: URL] = [:]
    @State private var downloading: Int64?
    @State private var task: Task<Void, Never>?
    @State private var preview: File?
    @State private var export: File?
    @State private var error: String?

    private struct File: Identifiable {
        let url: URL
        var id: URL { url }
    }

    var body: some View {
        NavigationStack {
            List {
                if let error { Section { Text(error).foregroundStyle(MailTheme.Colors.danger) } }
                ForEach(attachments, id: \.id) { attachment in
                    let icon = AttachmentVisual.icon(for: attachment.filename, mimeType: attachment.mimeType)
                    VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                        Label {
                            VStack(alignment: .leading, spacing: MailTheme.Spacing.xs) {
                                Text(attachment.filename).font(.body.weight(.medium))
                                Text(ByteCountFormatter.string(fromByteCount: attachment.size, countStyle: .file))
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                        } icon: {
                            Image(systemName: icon.symbol).foregroundStyle(icon.tint).accessibilityHidden(true)
                        }
                        if let file = files[attachment.id] {
                            ViewThatFits(in: .horizontal) {
                                HStack(spacing: MailTheme.Spacing.md) { fileActions(file) }.fixedSize(horizontal: true, vertical: false)
                                VStack(alignment: .leading, spacing: 0) { fileActions(file) }
                            }
                            .labelStyle(.titleAndIcon)
                            .buttonStyle(.borderless)
                        } else if downloading == attachment.id {
                            ProgressView("正在下载附件…").frame(minHeight: 44)
                        } else {
                            Button("下载附件", systemImage: "arrow.down.circle") { download(attachment) }
                                .accessibilityLabel("下载附件 \(attachment.filename)")
                                .buttonStyle(.borderless).frame(minHeight: 44)
                                .disabled(downloading != nil)
                        }
                    }
                }
            }
            .navigationTitle("附件")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("完成") { dismiss() } } }
            .sheet(item: $preview) { item in
                NavigationStack {
                    PhoneQuickLook(url: item.url)
                        .navigationTitle(item.url.lastPathComponent)
                        .navigationBarTitleDisplayMode(.inline)
                        .toolbar { ToolbarItem(placement: .confirmationAction) { Button("完成") { preview = nil } } }
                }
            }
            .sheet(item: $export) { PhoneSaveAttachment(url: $0.url) }
        }
        .onDisappear { task?.cancel() }
    }

    @ViewBuilder
    private func fileActions(_ url: URL) -> some View {
        if QLPreviewController.canPreview(url as NSURL) {
            Button("快速查看", systemImage: "eye") { preview = File(url: url) }.frame(minHeight: 44)
        }
        Button("存到文件", systemImage: "square.and.arrow.down") { export = File(url: url) }.frame(minHeight: 44)
        ShareLink(item: url) { Label("分享", systemImage: "square.and.arrow.up").frame(minHeight: 44) }
    }

    private func download(_ attachment: FfiAttachment) {
        guard downloading == nil else { return }
        error = nil
        downloading = attachment.id
        task = Task {
            defer { downloading = nil; task = nil }
            do {
                let path = try await engine.downloadAttachment(accountId: accountID, attachmentId: attachment.id)
                try Task.checkCancellation()
                files[attachment.id] = URL(fileURLWithPath: path)
            } catch {
                if !Task.isCancelled { self.error = "无法下载附件。\(phoneError(error))" }
            }
        }
    }
}

private struct PhoneSaveAttachment: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        UIDocumentPickerViewController(forExporting: [url], asCopy: true)
    }

    func updateUIViewController(_ controller: UIDocumentPickerViewController, context: Context) {}
}
private struct PhoneQuickLook: UIViewControllerRepresentable {
    let url: URL

    func makeCoordinator() -> Coordinator { Coordinator(url: url) }

    func makeUIViewController(context: Context) -> QLPreviewController {
        let controller = QLPreviewController()
        controller.dataSource = context.coordinator
        controller.delegate = context.coordinator
        return controller
    }

    func updateUIViewController(_ controller: QLPreviewController, context: Context) {}

    final class Coordinator: NSObject, QLPreviewControllerDataSource, QLPreviewControllerDelegate {
        let url: URL

        init(url: URL) { self.url = url }

        func numberOfPreviewItems(in controller: QLPreviewController) -> Int { 1 }

        func previewController(_ controller: QLPreviewController, previewItemAt index: Int) -> any QLPreviewItem {
            url as NSURL
        }

        nonisolated func previewController(_ controller: QLPreviewController, shouldOpen url: URL,
                                           for item: any QLPreviewItem) -> Bool { false }

        nonisolated func previewController(_ controller: QLPreviewController, editingModeFor item: any QLPreviewItem)
            -> QLPreviewItemEditingMode { .disabled }
    }
}
