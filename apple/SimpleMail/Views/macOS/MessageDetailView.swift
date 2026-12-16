import AppKit
import SimpleMailCore
import SwiftUI
import Translation

struct MessageDetailView: View {
    @Environment(AppStore.self) private var store
    @FocusState private var paneFocused: Bool

    var body: some View {
        Group {
            if store.selection.count > 1 {
                bulk
            } else if let detail = store.detail {
                ReadingPane(detail: detail)
                    .allowsHitTesting(store.currentDetail != nil)
                    .accessibilityHidden(store.currentDetail == nil)
                    .opacity(store.detailLoading ? 0.45 : 1)
                    .overlay(alignment: .topTrailing) {
                        if store.detailLoading {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.mini)
                                Text("加载中")
                                    .font(.system(size: 11.5, weight: .medium))
                                    .foregroundStyle(.secondary)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(.regularMaterial, in: Capsule())
                            .overlay(Capsule().strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75))
                            .padding(12)
                            .accessibilityLabel("正在加载邮件")
                        }
                    }
            } else if store.detailLoading {
                VStack(spacing: 10) {
                    ProgressView()
                    Text("正在加载邮件…")
                        .font(.system(size: 13))
                        .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let error = store.detailError, let id = store.selection.first {
                MailEmptyState(
                    icon: "exclamationmark.triangle",
                    title: "无法加载邮件",
                    subtitle: error
                ) {
                    if let account = store.selectedAccountID {
                        Button("重新加载") { store.loadDetail(account: account, id: id) }
                            .buttonStyle(.borderedProminent)
                    }
                }
            } else {
                MailEmptyState(
                    icon: "envelope.open",
                    title: "选择一封邮件阅读",
                    subtitle: "点击列表中的邮件，或使用键盘快速浏览与回复"
                ) {
                    HStack(spacing: 12) {
                        shortcutHint("J / K", "切换")
                        shortcutHint("C", "新邮件")
                        shortcutHint("R", "回复")
                        shortcutHint("T", "翻译")
                    }
                    .padding(.top, 4)
                }
            }
        }
        .background(MailTheme.Colors.surfaceCanvas)
        .focusable()
        .focusEffectDisabled()
        .focused($paneFocused)
        .onKeyPress(phases: .down) { key in
            guard paneFocused else { return .ignored }
            return mailKey(key, store: store, reading: true)
        }
    }

    private func shortcutHint(_ key: String, _ title: String) -> some View {
        HStack(spacing: 5) {
            Text(key)
                .font(.system(size: 11, weight: .semibold, design: .monospaced))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 6)
                .padding(.vertical, 2.5)
                .background(MailTheme.Colors.surfaceMuted, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 5, style: .continuous)
                        .strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.5)
                )
            Text(title)
                .font(.system(size: 11.5))
                .foregroundStyle(.tertiary)
        }
    }

    private var bulk: some View {
        let selected = store.selectedMessages
        let account = selected.first?.accountId
        let sameAccount = account != nil && selected.count == store.selection.count && selected.allSatisfy { $0.accountId == account }
        let canArchive = !selected.isEmpty && selected.count == store.selection.count
            && selected.allSatisfy { store.supportsArchive($0.accountId) }

        return VStack(spacing: 20) {
            ZStack {
                Circle()
                    .fill(MailTheme.Colors.accentSoft)
                    .frame(width: 64, height: 64)
                Image(systemName: "envelope.stack.fill")
                    .font(.system(size: 26))
                    .foregroundStyle(MailTheme.Colors.accent)
                    .accessibilityHidden(true)
            }

            VStack(spacing: 4) {
                Text(store.groupedThreads ? "已选择 \(store.selection.count) 个会话" : "已选择 \(store.selection.count) 封邮件")
                    .font(.system(size: 18, weight: .bold))
                Text("可对所选邮件执行批量整理操作")
                    .font(.system(size: 12.5))
                    .foregroundStyle(.secondary)
            }

            HStack(spacing: 8) {
                if canArchive {
                    Button {
                        store.withListActionIDs(selected) { store.archive(ids: $0) }
                    } label: {
                        Label("归档", systemImage: "archivebox")
                    }
                    .buttonStyle(.bordered)
                }

                Menu {
                    if sameAccount, let account {
                        ForEach(store.folders[account] ?? [], id: \.id) { folder in
                            Button(MailFolderPresentation.folderTitle(folder, accounts: store.accounts)) {
                                store.withListActionIDs(selected) { store.move(ids: $0, to: folder.id) }
                            }
                        }
                    }
                } label: {
                    Label("移动到", systemImage: "folder")
                }
                .menuStyle(.borderedButton)
                .fixedSize()
                .disabled(!sameAccount)

                Menu {
                    Button("标为已读", systemImage: "envelope.open") {
                        store.withListActionIDs(selected) { store.markRead($0, isRead: true) }
                    }
                    Button("标为未读", systemImage: "envelope.badge") {
                        store.withListActionIDs(selected) { store.markRead($0, isRead: false) }
                    }
                } label: {
                    Label("已读状态", systemImage: "envelope")
                }
                .menuStyle(.borderedButton)
                .fixedSize()

                if store.mailbox.role == "snoozed" && !store.showingSearchResults {
                    Button("提前唤醒", systemImage: "alarm") {
                        store.withListActionIDs(selected) { store.unsnooze(messageIDs: $0) }
                    }
                    .buttonStyle(.bordered)
                } else {
                    Button("推迟…", systemImage: "clock") {
                        store.withListActionIDs(selected) { store.snoozePickerMessageIDs = $0 }
                    }
                    .buttonStyle(.bordered)
                    .help("推迟所选邮件 (H)")
                }

                if store.isViewingTrash {
                    Button("恢复到收件箱", systemImage: "tray.and.arrow.down") { store.restoreToInbox(selected) }
                        .buttonStyle(.bordered)
                        .disabled(selected.isEmpty || store.isEmptyingFolders)
                } else {
                    Button(role: .destructive) {
                        store.withListActionIDs(selected) { store.trash(ids: $0) }
                    } label: {
                        Label("删除", systemImage: "trash")
                    }
                    .buttonStyle(.bordered)
                }
            }
        }
        .padding(32)
        .background(MailTheme.Colors.surfaceSubtle, in: RoundedRectangle(cornerRadius: MailTheme.Radius.lg, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: MailTheme.Radius.lg, style: .continuous)
                .strokeBorder(MailTheme.Colors.hairline, lineWidth: 1)
        )
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

}

// MARK: - Reading Pane

private struct ReadingPane: View {
    @Environment(AppStore.self) private var store
    @Environment(\.openSettings) private var openSettings
    @Environment(\.colorScheme) private var colorScheme
    let detail: FfiMessageDetail
    @State private var showSender = false
    @State private var showConversation = false
    @State private var senderHovered = false
    @State private var allRecipients = false
    /// nil uses the message's automatic preference.
    @State private var paperOverride: (messageID: Int64, light: Bool)?
    @State private var allowOnceMessageID: Int64?
    @State private var trustedOverride: (messageID: Int64, trusted: Bool)?
    @State private var remoteImagesFailed = false
    @State private var remoteImageRetry = 0
    @State private var languagePack: TranslationSession.Configuration?
    @State private var languagePackFeedback: String?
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
    /// In dark mode the automatic preference follows the colors retained by the message.
    private var lightPaper: Bool {
        let preferredPaper = paperOverride?.messageID == detail.summary.id ? paperOverride?.light : nil
        return colorScheme == .dark && (preferredPaper ?? detail.prefersLightPaper)
    }
    private var sender: String { detail.summary.fromName.isEmpty ? detail.summary.fromAddr : detail.summary.fromName }

    private var compactConversation: Bool { store.threadMessages.count > 4 }

    var body: some View {
        VStack(spacing: 0) {
            let messages = store.threadMessages
            let index = !compactConversation && messages.count > 1 ? messages.firstIndex { $0.id == detail.summary.id } : nil
            if let index { collapsedMessages(messages[..<index]) }
            // The active card keeps its identity as messages move above or below it.
            readingCard.id("active-message")
            if let index { collapsedMessages(messages.dropFirst(index + 1)) }
        }
        .background(MailTheme.Colors.surfaceCanvas)
        .toolbar { readingToolbar }
        .translationTask(languagePack) { @Sendable [detail] session in
            do {
                try await session.prepareTranslation()
                let feedback = await session.isReady ? nil : "语言包仍在下载，完成后可重试"
                await finishLanguagePack(for: detail, feedback: feedback)
            } catch {
                await finishLanguagePack(for: detail, feedback: "语言包下载未完成，请重试")
            }
        }
        .onChange(of: detail.summary.id) { resetMessageScopedState() }
        .onChange(of: store.selection) { resetSelectionScopedState() }
        .onChange(of: remoteImages) { remoteImagesFailed = false }
        .onDisappear { resetMessageScopedState() }
    }

    private var readingCard: some View {
        VStack(alignment: .leading, spacing: 0) {
            header

            banners

            Divider()
                .overlay(MailTheme.Colors.hairline)

            if let engine = store.engine {
                MailWebView(
                    engine: engine,
                    detail: detail,
                    showRemoteImages: remoteImages,
                    blocks: translated?.blocks,
                    preferLightPaper: lightPaper,
                    reloadToken: remoteImageRetry,
                    remoteImageLoadFailed: { remoteImagesFailed = $0 }
                )
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }

            if !detail.attachments.isEmpty {
                Divider()
                    .overlay(MailTheme.Colors.hairline)
                attachments
            }
        }
        .background(MailTheme.Colors.surfaceCanvas)
    }

    private var conversationPicker: some View {
        let messages = store.threadMessages
        return Button { showConversation.toggle() } label: {
            HStack(spacing: 5) {
                Image(systemName: "bubble.left.and.bubble.right")
                Text("会话 · \(messages.count) 封")
                Image(systemName: "chevron.down").font(.caption2)
            }
        }
        .controlSize(.small)
        .fixedSize()
        .help("查看会话中的全部邮件")
        .popover(isPresented: $showConversation, arrowEdge: .bottom) {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 0) { collapsedMessages(messages[...]) }
                        .padding(.vertical, 8)
                }
                .frame(width: 480, height: min(368, CGFloat(messages.count) * 44 + 16))
                .onAppear { proxy.scrollTo(detail.summary.id, anchor: .center) }
            }
        }
    }

    private func collapsedMessages(_ messages: ArraySlice<FfiMessageSummary>) -> some View {
        ForEach(messages, id: \.id) { summary in
            let current = summary.id == detail.summary.id
            Button {
                showConversation = false
                store.expandThreadMessage(summary)
            } label: {
                HStack(spacing: 8) {
                    SenderAvatar(name: summary.fromName, email: summary.fromAddr, size: 24)
                    Text(summary.fromName.isEmpty ? summary.fromAddr : summary.fromName)
                        .fontWeight(summary.isRead ? .medium : .semibold)
                        .lineLimit(1)
                        .frame(maxWidth: 135, alignment: .leading)
                    if !summary.isRead {
                        Circle().fill(MailTheme.Colors.accent)
                            .frame(width: 6, height: 6)
                            .accessibilityLabel("未读")
                    }
                    Text(summary.snippet.isEmpty ? (summary.subject.isEmpty ? "无主题" : summary.subject) : summary.snippet)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer(minLength: 4)
                    if summary.hasAttachments {
                        Image(systemName: "paperclip")
                            .foregroundStyle(.secondary)
                            .accessibilityLabel("有附件")
                    }
                    Text(MailDateFormatter.listTimestamp(for: summary.receivedAt))
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                        .fixedSize()
                    Image(systemName: current ? "checkmark" : "chevron.down")
                        .foregroundStyle(current ? MailTheme.Colors.accent : Color.secondary)
                        .accessibilityHidden(true)
                }
                .font(.system(size: 12))
                .padding(.horizontal, 14)
                .padding(.vertical, 7)
                .background(current ? MailTheme.Colors.accentSoft : MailTheme.Colors.surfaceSubtle, in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm))
                .overlay(RoundedRectangle(cornerRadius: MailTheme.Radius.sm).strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75))
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 14)
            .padding(.vertical, 3)
            .accessibilityAddTraits(current ? .isSelected : [])
            .accessibilityHint(current ? "当前邮件" : "展开邮件")
        }
    }

    private func resetMessageScopedState() {
        allowOnceMessageID = nil
        trustedOverride = nil
        remoteImagesFailed = false
        paperOverride = nil
        resetSelectionScopedState()
    }

    private func resetSelectionScopedState() {
        languagePack = nil
        languagePackFeedback = nil
        showSender = false
        showConversation = false
        allRecipients = false
        downloads = [:]
        downloading = []
        selectedAttachments = []
        attachmentSession = UUID()
        preview.dismiss()
    }

    private func finishLanguagePack(for detail: FfiMessageDetail, feedback: String?) {
        guard !Task.isCancelled, languagePack != nil, store.currentDetail?.summary.id == detail.summary.id else { return }
        languagePack = nil
        languagePackFeedback = feedback
        if feedback == nil, case .languagePackMissing = store.translations[detail.summary.id] {
            store.translate(detail)
        }
    }

    // MARK: Window Toolbar Actions

    /// Reading actions live in the window toolbar above the detail column (as in Mail),
    /// grouped by intent. Disabled while another message is loading so a click can never
    /// act on the dimmed, outgoing message.
    @ToolbarContentBuilder
    private var readingToolbar: some ToolbarContent {
        let summary = detail.summary
        let isRead = store.detailIsRead
        let isStarred = store.detailIsStarred
        let interactive = store.currentDetail?.summary.id == summary.id

        ToolbarSpacer(.flexible, placement: .automatic)

        ToolbarItemGroup(placement: .automatic) {
            Button {
                store.markRead([summary.id], isRead: !isRead)
            } label: {
                Label(isRead ? "标为未读" : "标为已读", systemImage: isRead ? "envelope.badge" : "envelope.open")
            }
            .help(isRead ? "标为未读 (U)" : "标为已读")
            .disabled(!interactive)

            Button {
                store.setStarred([summary.id], isStarred: !isStarred)
            } label: {
                Label {
                    Text(isStarred ? "取消星标" : "添加星标")
                } icon: {
                    Image(systemName: isStarred ? "star.fill" : "star")
                        .foregroundStyle(isStarred ? AnyShapeStyle(MailTheme.Colors.star) : AnyShapeStyle(.primary))
                }
            }
            .help(isStarred ? "取消星标 (S)" : "添加星标 (S)")
            .disabled(!interactive)
        }

        ToolbarSpacer(.fixed, placement: .automatic)

        ToolbarItemGroup(placement: .automatic) {
            if store.supportsArchive(summary.accountId) {
                Button {
                    store.archive(ids: [summary.id])
                } label: {
                    Label("归档", systemImage: "archivebox")
                }
                .help("归档 (E)")
                .disabled(!interactive)
            }

            if summary.snoozeWakeAt != nil {
                Button("提前唤醒", systemImage: "alarm") { store.unsnooze(messageIDs: [summary.id]) }
                    .help("提前唤醒")
                    .disabled(!interactive)
            } else {
                Button("推迟…", systemImage: "clock") { store.snoozePickerMessageIDs = [summary.id] }
                    .help("推迟邮件 (H)")
                    .disabled(!interactive)
            }

            if store.isViewingTrash {
                Button("恢复到收件箱", systemImage: "tray.and.arrow.down") {
                    store.restoreToInbox(store.selectedMessages)
                }
                .help("恢复此会话中已删除的邮件到收件箱")
                .disabled(!interactive || store.selectedMessages.isEmpty || store.isEmptyingFolders)
            } else {
                Button {
                    store.trash(ids: [summary.id])
                } label: {
                    Label("删除", systemImage: "trash")
                }
                .help("删除 (⌫)")
                .disabled(!interactive)
            }
        }

        ToolbarSpacer(.fixed, placement: .automatic)

        ToolbarItem(placement: .automatic) {
            translationControl
                .disabled(!interactive)
        }

        ToolbarSpacer(.fixed, placement: .automatic)

        ToolbarItemGroup(placement: .automatic) {
            Button {
                store.respond(to: detail, mode: .reply)
            } label: {
                Label("回复", systemImage: "arrowshape.turn.up.left")
            }
            .help("回复 (R)")
            .disabled(!interactive)

            Button {
                store.respond(to: detail, mode: .all)
            } label: {
                Label("全部回复", systemImage: "arrowshape.turn.up.left.2")
            }
            .help("全部回复 (A)")
            .disabled(!interactive)

            Button {
                store.respond(to: detail, mode: .forward)
            } label: {
                Label("转发", systemImage: "arrowshape.turn.up.right")
            }
            .help("转发 (F)")
            .disabled(!interactive)
        }

        if colorScheme == .dark {
            ToolbarSpacer(.fixed, placement: .automatic)

            ToolbarItem(placement: .automatic) {
                Menu("更多", systemImage: "ellipsis.circle") {
                    Button(lightPaper ? "以深色查看邮件" : "以浅色纸张查看", systemImage: lightPaper ? "moon" : "sun.max") {
                        paperOverride = (detail.summary.id, !lightPaper)
                    }
                }
                .help("邮件显示选项")
                .disabled(!interactive)
            }
        }
    }

    @ViewBuilder
    private var translationControl: some View {
        switch translation {
        case .translating:
            Button {} label: {
                Label {
                    Text("翻译中…")
                } icon: {
                    ProgressView().controlSize(.small)
                }
            }
            .labelStyle(.titleAndIcon)
            .disabled(true)
            .help("正在翻译邮件")
        case .sameLanguage:
            Button {} label: {
                Label("已是目标语言", systemImage: "checkmark.circle")
            }
            .labelStyle(.titleAndIcon)
            .disabled(true)
            .help("邮件已是目标语言，无需翻译")
        default:
            Button {
                store.translate(detail)
            } label: {
                Label {
                    Text(translated == nil ? "翻译" : "查看原文")
                } icon: {
                    Image(systemName: "globe")
                        .foregroundStyle(translated == nil ? AnyShapeStyle(.primary) : AnyShapeStyle(MailTheme.Colors.accent))
                }
            }
            .labelStyle(.titleAndIcon)
            .help("翻译 / 查看原文 (T)")
            .disabled(languagePack != nil)
        }
    }

    // MARK: Editorial Email Header

    private var header: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .firstTextBaseline, spacing: 12) {
                    Text(verbatim: translated?.subject ?? (detail.summary.subject.isEmpty ? "无主题" : detail.summary.subject))
                        .font(.system(size: 19, weight: .bold))
                        .lineSpacing(2)
                        .textSelection(.enabled)
                    if compactConversation {
                        Spacer(minLength: 0)
                        conversationPicker
                    }
                }

                if let translated {
                    HStack(spacing: 5) {
                        Image(systemName: "globe")
                            .font(.system(size: 10.5, weight: .medium))
                            .accessibilityHidden(true)
                        Text("已译为\(languageName(translated.target)) · \(translated.engine)")
                            .font(.system(size: 11.5, weight: .medium))
                    }
                    .foregroundStyle(MailTheme.Colors.accent)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(MailTheme.Colors.accentSoft, in: Capsule())
                }
            }

            HStack(alignment: .top, spacing: 12) {
                SenderAvatar(name: detail.summary.fromName, email: detail.summary.fromAddr, size: 38)

                VStack(alignment: .leading, spacing: 4) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Button {
                            showSender.toggle()
                        } label: {
                            HStack(spacing: 5) {
                                Text(sender)
                                    .font(.system(size: 14, weight: .semibold))
                                    .foregroundStyle(.primary)
                                if !detail.summary.fromName.isEmpty {
                                    Text(detail.summary.fromAddr)
                                        .font(.system(size: 12))
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                }
                            }
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(
                                senderHovered ? MailTheme.Colors.hoverFill : .clear,
                                in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                            )
                            .padding(.leading, -6)
                        }
                        .buttonStyle(.plain)
                        .onHover { senderHovered = $0 }
                        .popover(isPresented: $showSender, arrowEdge: .bottom) { senderCard }

                        Spacer(minLength: 8)

                        Text(MailDateFormatter.detailTimestamp(for: detail.summary.receivedAt))
                            .font(.system(size: 12))
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                    }

                    HStack(alignment: .top, spacing: 8) {
                        let recipients = detail.to + detail.cc
                        if !recipients.isEmpty {
                            let displayed = (allRecipients ? recipients : Array(recipients.prefix(2)))
                                .map(\.recipientLabel)
                                .joined(separator: "、")
                            Text("收件人：\(displayed)")
                                .font(.system(size: 12))
                                .foregroundStyle(.secondary)
                                .lineLimit(allRecipients ? nil : 1)
                                .help(recipients.map(\.email).joined(separator: "、"))
                            if recipients.count > 2 {
                                Button(allRecipients ? "收起" : "等 \(recipients.count) 人") {
                                    allRecipients.toggle()
                                }
                                .buttonStyle(.plain)
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(MailTheme.Colors.accent)
                            }
                        }

                        if let accountName = store.accountNames[detail.summary.accountId] {
                            HStack(spacing: 4) {
                                Circle()
                                    .fill(store.accountColors[detail.summary.accountId] ?? .secondary)
                                    .frame(width: 6, height: 6)
                                    .accessibilityHidden(true)
                                Text(accountName)
                                    .font(.system(size: 11))
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(MailTheme.Colors.surfaceMuted, in: Capsule())
                            .help(accountName)
                        }
                        Spacer(minLength: 0)
                    }
                }
            }
        }
        .padding(.horizontal, 24)
        .padding(.top, 16)
        .padding(.bottom, 14)
    }

    // MARK: Contextual Banners

    @ViewBuilder
    private var banners: some View {
        let showRemoteBanner = detail.hasRemoteImages && !remoteImages
        let showRemoteFailure = detail.hasRemoteImages && remoteImages && remoteImagesFailed
        let showLangPackBanner: Bool = {
            if case .languagePackMissing = translation { return true }
            return false
        }()
        let showTranslationError: Bool = {
            if case .failed = translation { return true }
            return false
        }()

        if showRemoteBanner || showRemoteFailure || showLangPackBanner || showTranslationError {
            VStack(spacing: 8) {
                if showRemoteBanner {
                    let msg = detail.trackerCount > 0
                        ? "已拦截远程图片与 \(detail.trackerCount) 个追踪像素"
                        : "已拦截远程图片与追踪像素"
                    MailBanner(icon: "shield.lefthalf.filled", message: msg, tone: .neutral) {
                        Button("显示图片") { allowOnceMessageID = detail.summary.id }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        Button("始终信任此发件人", action: trust)
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                    }
                } else if showRemoteFailure {
                    MailBanner(icon: "photo", message: "有远程图片加载失败", tone: .warning) {
                        Button("重试") {
                            remoteImagesFailed = false
                            remoteImageRetry += 1
                        }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                    }
                }
                if case let .languagePackMissing(source, target) = translation {
                    MailBanner(
                        icon: "arrow.down.circle.fill",
                        message: languagePackFeedback ?? "需要下载系统语言包（\(languageName(source)) → \(languageName(target))）",
                        tone: .warning
                    ) {
                        Button(languagePack == nil ? "下载语言包" : "正在准备…") {
                            languagePackFeedback = nil
                            languagePack = TranslationSession.Configuration(
                                source: Locale.Language(identifier: source),
                                target: Locale.Language(identifier: target)
                            )
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        .disabled(languagePack != nil)
                    }
                } else if case let .failed(error) = translation {
                    MailBanner(icon: "exclamationmark.triangle.fill", message: error, tone: .warning) {
                        Button("重试") { store.translate(detail) }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                        Button("去设置") { store.settingsTab = .translation; openSettings() }
                            .buttonStyle(.bordered)
                            .controlSize(.small)
                    }
                }
            }
            .padding(.horizontal, 22)
            .padding(.bottom, 12)
        }
    }

    // MARK: Sender Popover Card

    private var senderCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                SenderAvatar(name: detail.summary.fromName, email: detail.summary.fromAddr, size: 36)
                VStack(alignment: .leading, spacing: 2) {
                    if !detail.summary.fromName.isEmpty {
                        Text(detail.summary.fromName)
                            .font(.system(size: 13.5, weight: .semibold))
                    }
                    Text(detail.summary.fromAddr)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                }
            }

            Divider()
                .overlay(MailTheme.Colors.hairline)

            VStack(alignment: .leading, spacing: 4) {
                popoverAction("复制邮箱", systemImage: "doc.on.doc") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(detail.summary.fromAddr, forType: .string)
                    store.showToast("已复制邮箱地址")
                    showSender = false
                }
                popoverAction("筛选此人所有邮件", systemImage: "line.3.horizontal.decrease") {
                    store.filterBySender(email: detail.summary.fromAddr, name: detail.summary.fromName)
                    showSender = false
                }
                let focused = detail.senderFocusOverride ?? detail.summary.isFocused
                popoverAction(focused ? "移至其他" : "加入重点白名单", systemImage: "tray") {
                    store.setSenderFocusOverride(email: detail.summary.fromAddr, focused: !focused)
                    showSender = false
                }
                Divider()
                    .overlay(MailTheme.Colors.hairline)
                    .padding(.vertical, 2)
                popoverAction(detail.senderBlocked ? "取消阻止" : "阻止此发件人", systemImage: "hand.raised", destructive: !detail.senderBlocked) {
                    store.setSenderBlocked(email: detail.summary.fromAddr, blocked: !detail.senderBlocked)
                    showSender = false
                }
            }
        }
        .padding(14)
        .frame(minWidth: 250)
    }

    private func popoverAction(_ title: String, systemImage: String, destructive: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: systemImage)
                    .font(.system(size: 12.5))
                    .frame(width: 16)
                    .accessibilityHidden(true)
                Text(title)
                    .font(.system(size: 12.5, weight: .medium))
                Spacer()
            }
            .foregroundStyle(destructive ? MailTheme.Colors.danger : .primary)
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
        .buttonStyle(.plain)
    }

    private func trust() {
        store.run {
            try store.engine?.setSenderTrustRemoteImages(email: detail.summary.fromAddr, trusted: true)
            trustedOverride = (detail.summary.id, true)
        }
    }

    // MARK: Attachments Dock

    private var attachments: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label("附件 (\(detail.attachments.count))", systemImage: "paperclip")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.secondary)
                Spacer()
                Text("点击预览 · 可另存到指定位置")
                    .font(.system(size: 11))
                    .foregroundStyle(.tertiary)
            }
            .padding(.horizontal, 18)
            .padding(.top, 10)

            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    ForEach(detail.attachments, id: \.id) { attachment in
                        if let url = downloads[attachment.id] {
                            attachmentCard(attachment).draggable(url)
                        } else {
                            attachmentCard(attachment)
                        }
                    }
                }
                .padding(.horizontal, 18)
                .padding(.bottom, 12)
            }
            .scrollIndicators(.never)
        }
        .background(MailTheme.Colors.surfaceSubtle)
        .background(QuickLookAnchor(preview: preview).frame(width: 0, height: 0))
        .focusable()
        .focusEffectDisabled()
        .focused($attachmentFocused)
        .onKeyPress(.space) {
            let selected = detail.attachments.filter { selectedAttachments.contains($0.id) }
            guard !selected.isEmpty else { return .ignored }
            previewFiles(selected)
            return .handled
        }
    }

    private func attachmentCard(_ attachment: FfiAttachment) -> some View {
        let visual = AttachmentVisual.icon(for: attachment.filename, mimeType: attachment.mimeType)
        let selected = selectedAttachments.contains(attachment.id)
        let isDownloading = downloading.contains(attachment.id)
        let cachedURL = downloads[attachment.id]
        let fileType = (attachment.filename as NSString).pathExtension.uppercased()
        let size = ByteCountFormatter.string(fromByteCount: attachment.size, countStyle: .file)

        let previewButton = Button {
            if NSEvent.modifierFlags.contains(.command) {
                if selectedAttachments.remove(attachment.id) == nil { selectedAttachments.insert(attachment.id) }
                attachmentFocused = true
            } else {
                selectedAttachments = [attachment.id]
                attachmentFocused = true
                previewFiles([attachment])
            }
        } label: {
            HStack(spacing: 9) {
                ZStack {
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .fill(visual.tint.opacity(0.13))
                        .frame(width: 30, height: 30)
                    if isDownloading {
                        ProgressView().controlSize(.mini)
                    } else {
                        Image(systemName: visual.symbol)
                            .font(.system(size: 13.5, weight: .medium))
                            .foregroundStyle(visual.tint)
                            .accessibilityHidden(true)
                    }
                }

                VStack(alignment: .leading, spacing: 1.5) {
                    Text(attachment.filename)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .frame(maxWidth: 160, alignment: .leading)
                    HStack(spacing: 4) {
                        Text(fileType.isEmpty ? size : "\(fileType) · \(size)")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                        if cachedURL != nil {
                            Image(systemName: "checkmark.circle.fill")
                                .font(.system(size: 9.5))
                                .foregroundStyle(MailTheme.Colors.success)
                                .accessibilityLabel("已缓存")
                        }
                    }
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("预览 \(attachment.filename)")
        .accessibilityLabel("预览 \(attachment.filename)")

        return HStack(spacing: 4) {
            previewButton
            HoverIconButton(label: "另存为…", systemImage: "square.and.arrow.down", size: 24, iconSize: 12) {
                saveAttachment(attachment)
            }
            .accessibilityLabel("另存 \(attachment.filename)")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(
            selected ? MailTheme.Colors.accentSoft : MailTheme.Colors.surfaceElevated,
            in: RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
                .strokeBorder(selected ? MailTheme.Colors.accent : MailTheme.Colors.hairline, lineWidth: selected ? 1.25 : 0.75)
        )
        .contentShape(RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous))
        .disabled(isDownloading)
        .contextMenu {
            Button("快速查看", systemImage: "eye") { previewFiles([attachment]) }
            Button("另存为…", systemImage: "square.and.arrow.down") { saveAttachment(attachment) }
            if let cachedURL, FileManager.default.fileExists(atPath: cachedURL.path) {
                Button("在访达中显示缓存", systemImage: "folder") {
                    NSWorkspace.shared.activateFileViewerSelecting([cachedURL])
                }
            }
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
            && store.currentDetail?.summary.id == detail.summary.id
    }

    private func download(_ attachment: FfiAttachment, session: UUID) async throws -> URL? {
        guard isCurrentAttachmentSession(session) else { return nil }
        guard let engine = store.engine else { throw AppError("邮件资料库尚未打开") }
        guard downloading.insert(attachment.id).inserted else { return nil }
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

    private func saveAttachment(_ attachment: FfiAttachment) {
        let session = attachmentSession
        store.perform {
            guard let url = try await download(attachment, session: session) else { return }
            let files = FileManager.default
            let panel = NSSavePanel()
            panel.directoryURL = files.urls(for: .downloadsDirectory, in: .userDomainMask).first
            panel.nameFieldStringValue = attachment.filename
            guard await panel.begin() == .OK, let output = panel.url else { return }
            try await Task.detached(priority: .userInitiated) {
                let files = FileManager.default
                let scoped = output.startAccessingSecurityScopedResource()
                defer { if scoped { output.stopAccessingSecurityScopedResource() } }
                if files.fileExists(atPath: output.path) {
                    let temporary = try files.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: output, create: true)
                    defer { try? files.removeItem(at: temporary) }
                    let copy = temporary.appendingPathComponent(url.lastPathComponent)
                    try files.copyItem(at: url, to: copy)
                    _ = try files.replaceItemAt(output, withItemAt: copy)
                } else {
                    try files.copyItem(at: url, to: output)
                }
                try QuarantineHelper.apply(to: output)
            }.value
            store.showToast("附件已保存至「\(output.deletingLastPathComponent().lastPathComponent)」")
        }
    }
}
