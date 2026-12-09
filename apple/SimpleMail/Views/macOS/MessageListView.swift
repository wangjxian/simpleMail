import AppKit
import SimpleMailCore
import SwiftUI

struct MessageListView: View {
    @Environment(AppStore.self) private var store
    @FocusState private var listFocused: Bool

    private let sectionTitles = ["今天", "昨天", "本周", "本月", "更早"]

    var body: some View {
        VStack(spacing: 0) {
            MessageListHeader()

            Divider()
                .overlay(MailTheme.Colors.hairline)

            if store.mailbox.role == "outbox" {
                List(store.outbox, id: \.id) { item in
                    OutboxRow(item: item)
                        .listRowInsets(EdgeInsets(top: 6, leading: 10, bottom: 6, trailing: 10))
                }
                .listStyle(.plain)
                .overlay {
                    if store.outbox.isEmpty {
                        MailEmptyState(
                            icon: "tray.and.arrow.up",
                            title: "发件箱为空",
                            subtitle: "延迟发送或待重试的邮件会显示在这里"
                        )
                    }
                }
            } else {
                List(selection: Binding(get: { store.selection }, set: { if store.closeInline() { store.choose($0) } })) {
                    if store.mailbox.role == "drafts" && !store.drafts.isEmpty {
                        Section {
                            ForEach(store.drafts, id: \.id) { draft in
                                DraftRow(draft: draft) {
                                    store.openDraft(draft)
                                }
                                .listRowInsets(EdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10))
                            }
                        } header: {
                            sectionHeader("本地草稿", count: store.drafts.count)
                        }
                    }

                    ForEach(store.dateSections, id: \.key) { section in
                        Section {
                            ForEach(section.messages, id: \.id) { summary in
                                MessageRow(summary: summary)
                                .tag(summary.id)
                                .draggable(drag(summary))
                                .listRowInsets(EdgeInsets(top: 4, leading: 8, bottom: 4, trailing: 10))
                                .contextMenu { messageContextMenu(summary) }
                            }
                        } header: {
                            sectionHeader(sectionTitles[section.key], count: section.messages.count)
                        }
                    }

                    if store.olderMessagesAvailable && !store.messages.isEmpty {
                        HStack {
                            Spacer()
                            HoverPillButton(title: "加载更早邮件", systemImage: "arrow.down.circle") {
                                store.refreshList(older: true)
                            }
                            Spacer()
                        }
                        .padding(.vertical, 10)
                        .listRowSeparator(.hidden)
                    }
                }
                .listStyle(.inset(alternatesRowBackgrounds: false))
                .focused($listFocused)
                .overlay {
                    if store.messages.isEmpty && (store.mailbox.role != "drafts" || store.drafts.isEmpty) {
                        if store.filter != .all {
                            MailEmptyState(
                                icon: "line.3.horizontal.decrease.circle",
                                title: "没有符合条件的邮件",
                                subtitle: "当前筛选条件下暂无邮件"
                            ) {
                                Button("查看全部邮件") { store.filter = .all }
                                    .buttonStyle(.bordered)
                                    .controlSize(.regular)
                            }
                        } else {
                            MailEmptyState(
                                icon: Mailbox.iconName(forRole: store.mailbox.role),
                                title: "没有邮件",
                                subtitle: store.mailbox.role == "inbox" ? "收件箱干净整洁，享受专注时光" : "此文件夹暂无邮件"
                            )
                        }
                    }
                }
                .onKeyPress(phases: .down) { key in
                    guard listFocused, store.inlineCompose == nil else { return .ignored }
                    if key.key == .upArrow || key.key == .downArrow { return .ignored }
                    return mailKey(key, store: store)
                }
            }
        }
        .background(MailTheme.Colors.surfaceCanvas)
    }

    private func sectionHeader(_ title: String, count: Int) -> some View {
        HStack(spacing: 6) {
            Text(title)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(.secondary)
            Text("\(count)")
                .font(.system(size: 10.5, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(.tertiary)
            Spacer()
        }
        .padding(.vertical, 2)
    }

    @ViewBuilder
    private func messageContextMenu(_ summary: FfiMessageSummary) -> some View {
        let isSelected = store.selection.contains(summary.id)
        let targetIDs = isSelected ? Array(store.selection) : [summary.id]
        let selected = isSelected ? store.messages.filter { store.selection.contains($0.id) } : [summary]
        Button(summary.isRead ? "标为未读" : "标为已读", systemImage: summary.isRead ? "envelope.badge" : "envelope.open") {
            store.markRead(targetIDs, isRead: !summary.isRead)
        }
        Button(summary.isStarred ? "取消星标" : "添加星标", systemImage: summary.isStarred ? "star.slash" : "star") {
            store.setStarred(targetIDs, isStarred: !summary.isStarred)
        }
        if !selected.isEmpty, selected.count == targetIDs.count, selected.allSatisfy({ store.supportsArchive($0.accountId) }) {
            Button("归档", systemImage: "archivebox") {
                store.run { try store.engine?.archiveMessages(messageIds: targetIDs) }
            }
        }
        Divider()
        Button("删除", systemImage: "trash", role: .destructive) {
            store.run { try store.engine?.trashMessages(messageIds: targetIDs) }
        }
    }

    private func drag(_ summary: FfiMessageSummary) -> MessageDrag {
        let selected = store.selection.contains(summary.id) ? store.messages.filter { store.selection.contains($0.id) } : [summary]
        let account = selected.allSatisfy { $0.accountId == summary.accountId } ? summary.accountId : ""
        return MessageDrag(account: account, ids: selected.map(\.id))
    }
}

private struct MessageListHeader: View {
    @Environment(AppStore.self) private var store
    @Environment(\.accessibilityReduceMotion) private var reducedMotion

    private var mailboxTitle: String {
        if case let .folder(id, accountID, _) = store.mailbox {
            guard let folder = store.folders[accountID]?.first(where: { $0.id == id }) else { return "邮件" }
            return Mailbox.folderTitle(folder, accounts: store.accounts)
        }
        let role = store.mailbox.role
        return Mailbox.unifiedFolders.first(where: { $0.key == role })?.title ?? role ?? "邮件"
    }

    private var accountSubtitle: (name: String, color: Color)? {
        guard let accountID = store.mailbox.accountID,
              let name = store.accountNames[accountID] else { return nil }
        return (name, store.accountColors[accountID] ?? MailTheme.Colors.accent)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .center, spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(mailboxTitle)
                        .font(.system(size: 16, weight: .bold))
                        .lineLimit(1)
                    if let sub = accountSubtitle {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(sub.color)
                                .frame(width: 6, height: 6)
                                .accessibilityHidden(true)
                            Text(sub.name)
                                .font(.system(size: 11.5))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                    }
                }
                Spacer(minLength: 4)
                if !store.messages.isEmpty && store.mailbox.role != "outbox" {
                    Text("\(store.messages.count) 封")
                        .font(.system(size: 11, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2.5)
                        .background(MailTheme.Colors.surfaceMuted, in: Capsule())
                }
            }

            if store.mailbox.role != "outbox" {
                FilterSegmentBar(selection: Binding(get: { store.filter }, set: { newValue in
                    withAnimation(MailTheme.animation(reducedMotion, duration: 0.16)) {
                        store.filter = newValue
                    }
                }))
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
        .padding(.bottom, 10)
    }
}

// MARK: - Segmented Filter Pill Bar

private struct FilterSegmentBar: View {
    @Binding var selection: MessageFilter

    private let filters: [(value: MessageFilter, label: String)] = [
        (.all, "全部"),
        (.unread, "未读"),
        (.starred, "星标"),
        (.withAttachments, "带附件"),
    ]

    var body: some View {
        HStack(spacing: 3) {
            ForEach(filters, id: \.value) { item in
                let active = selection == item.value
                Button {
                    selection = item.value
                } label: {
                    Text(item.label)
                        .font(.system(size: 12, weight: active ? .semibold : .medium))
                        .foregroundStyle(active ? MailTheme.Colors.accent : .secondary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 5)
                        .background(
                            active ? MailTheme.Colors.surfaceElevated : .clear,
                            in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .strokeBorder(active ? MailTheme.Colors.hairline : .clear, lineWidth: 0.5)
                        )
                        .shadow(color: active ? .black.opacity(0.05) : .clear, radius: 2, y: 1)
                        .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(active ? .isSelected : [])
            }
        }
        .padding(3)
        .background(MailTheme.Colors.surfaceMuted, in: RoundedRectangle(cornerRadius: 8.5, style: .continuous))
    }
}

// MARK: - Draft & Outbox Rows

private struct DraftRow: View {
    let draft: FfiDraft
    let open: () -> Void
    @State private var hovered = false

    private var recipientsText: String {
        let list = draft.input.to.map { $0.name.isEmpty ? $0.email : $0.name }.joined(separator: "、")
        return list.isEmpty ? "无收件人" : list
    }

    var body: some View {
        Button(action: open) {
            HStack(alignment: .top, spacing: 10) {
                ZStack {
                    Circle()
                        .fill(MailTheme.Colors.accentSoft)
                        .frame(width: 34, height: 34)
                    Image(systemName: "doc.text.fill")
                        .font(.system(size: 14, weight: .medium))
                        .foregroundStyle(MailTheme.Colors.accent)
                        .accessibilityHidden(true)
                }

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text("草稿")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(MailTheme.Colors.accent)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(MailTheme.Colors.accentSoft, in: Capsule())
                        Text(recipientsText)
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                        Text(MailDateFormatter.listTimestamp(for: draft.updatedAt))
                            .font(.system(size: 11))
                            .monospacedDigit()
                            .foregroundStyle(.secondary)
                    }
                    Text(draft.input.subject.isEmpty ? "无主题" : draft.input.subject)
                        .font(.system(size: 12.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 7)
            .background(
                hovered ? MailTheme.Colors.hoverFill : .clear,
                in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous)
            )
            .contentShape(RoundedRectangle(cornerRadius: MailTheme.Radius.sm, style: .continuous))
        }
        .buttonStyle(.plain)
        .onHover { hovered = $0 }
    }
}

private struct OutboxRow: View {
    @Environment(AppStore.self) private var store
    let item: FfiOutboxItem

    private var statusBadge: (label: String, color: Color, fill: Color) {
        switch item.state {
        case "sending": ("正在发送", MailTheme.Colors.accent, MailTheme.Colors.accentSoft)
        case "failed": ("发送失败", MailTheme.Colors.danger, MailTheme.Colors.dangerSoft)
        default: ("等待发送", MailTheme.Colors.warning, MailTheme.Colors.warningSoft)
        }
    }

    var body: some View {
        let badge = statusBadge
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .center, spacing: 8) {
                Text(item.subject.isEmpty ? "无主题" : item.subject)
                    .font(.system(size: 13.5, weight: .semibold))
                    .lineLimit(1)
                Spacer(minLength: 4)
                HStack(spacing: 4) {
                    if item.state == "sending" {
                        ProgressView().controlSize(.mini).scaleEffect(0.7)
                    }
                    Text(badge.label)
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(badge.color)
                }
                .padding(.horizontal, 7)
                .padding(.vertical, 2.5)
                .background(badge.fill, in: Capsule())
            }

            if let error = item.lastError, !error.isEmpty {
                Text(error)
                    .font(.system(size: 12))
                    .foregroundStyle(MailTheme.Colors.danger)
                    .lineLimit(2)
            }

            HStack(spacing: 8) {
                if item.state == "waiting" {
                    Button("立即发出") { store.run { try store.engine?.sendOutboxNow(outboxId: item.id) } }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    Button("撤回编辑") { store.recall(item) }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                } else if item.state == "failed" {
                    Button("重试发送") { store.run { try store.engine?.retryOutbox(outboxId: item.id) } }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    Button("删除", role: .destructive) {
                        store.perform { try await store.engine?.deleteOutbox(outboxId: item.id) }
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
        }
        .padding(10)
        .background(MailTheme.Colors.surfaceSubtle, in: RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
                .strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75)
        )
    }
}

// MARK: - Message Row

private struct MessageRow: View {
    @Environment(AppStore.self) private var store
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @Environment(\.backgroundProminence) private var prominence
    let summary: FfiMessageSummary
    @State private var hover = false

    private var isEmphasizedSelected: Bool { prominence == .increased }

    private var sender: String {
        summary.fromName.isEmpty ? summary.fromAddr : summary.fromName
    }

    /// Which account a message belongs to, shown only in cross-account views
    /// when more than one account exists. Rendered as a labelled tag next to
    /// the time rather than a dot on the avatar, which read as an unread badge.
    private var accountTag: (name: String, color: Color)? {
        guard store.mailbox.showsAccountBadges, store.accounts.count > 1,
              let name = store.accountNames[summary.accountId] else { return nil }
        var short = name.contains("@") ? String(name.prefix { $0 != "@" }) : name
        if short.count > 12 { short = String(short.prefix(11)) + "…" }
        return (short, store.accountColors[summary.accountId] ?? MailTheme.Colors.accent)
    }

    var body: some View {
        HStack(alignment: .top, spacing: 9) {
            // Fixed-width unread indicator rail so all avatars align vertically
            Circle()
                .fill(summary.isRead ? .clear : (isEmphasizedSelected ? Color.white : MailTheme.Colors.accent))
                .frame(width: 9, height: 9)
                .padding(.top, 15.5)
                .accessibilityLabel(summary.isRead ? "" : "未读")
                .accessibilityHidden(summary.isRead)

            SenderAvatar(name: summary.fromName, email: summary.fromAddr, size: 36)
                .padding(.top, 2)

            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(sender)
                        .font(.system(size: 13.5, weight: summary.isRead ? .regular : .bold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .truncationMode(.tail)

                    Spacer(minLength: 4)

                    Group {
                        if let tag = accountTag {
                            HStack(spacing: 4) {
                                Circle()
                                    .fill(tag.color)
                                    .frame(width: 6, height: 6)
                                Text(tag.name)
                                    .font(.system(size: 11))
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                            }
                            .help(store.accountNames[summary.accountId] ?? tag.name)
                            .accessibilityElement(children: .ignore)
                            .accessibilityLabel("账户：\(tag.name)")
                        }

                        Text(MailDateFormatter.listTimestamp(for: summary.receivedAt))
                            .font(.system(size: 11.5, weight: summary.isRead ? .regular : .semibold))
                            .monospacedDigit()
                            .foregroundStyle(timestampStyle)
                            .fixedSize()
                            .layoutPriority(2)
                    }
                    .opacity(hover ? 0 : 1)
                }

                HStack(alignment: .center, spacing: 5) {
                    Text(summary.subject.isEmpty ? "无主题" : summary.subject)
                        .font(.system(size: 12.5, weight: summary.isRead ? .regular : .semibold))
                        .foregroundStyle(.primary)
                        .opacity(summary.isRead ? 0.78 : 1)
                        .lineLimit(1)
                        .truncationMode(.tail)

                    Spacer(minLength: 4)

                    if summary.hasAttachments {
                        Image(systemName: "paperclip")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .accessibilityLabel("有附件")
                    }
                    if summary.isStarred {
                        Image(systemName: "star.fill")
                            .font(.system(size: 10.5))
                            .foregroundStyle(MailTheme.Colors.star)
                            .accessibilityLabel("已加星标")
                    }
                }

                if !summary.snippet.isEmpty {
                    Text(summary.snippet)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .lineSpacing(1.5)
                        .lineLimit(2)
                        .truncationMode(.tail)
                }
            }
        }
        .padding(.vertical, 6)
        .padding(.trailing, 2)
        .overlay(alignment: .topTrailing) {
            if hover {
                HStack(spacing: 2) {
                    HoverIconButton(
                        label: summary.isRead ? "标为未读" : "标为已读",
                        systemImage: summary.isRead ? "envelope.badge" : "envelope.open",
                        size: 24,
                        iconSize: 12
                    ) {
                        store.markRead([summary.id], isRead: !summary.isRead)
                    }
                    HoverIconButton(
                        label: summary.isStarred ? "取消星标" : "星标",
                        systemImage: summary.isStarred ? "star.fill" : "star",
                        tint: summary.isStarred ? MailTheme.Colors.star : nil,
                        hoverTint: MailTheme.Colors.star,
                        size: 24,
                        iconSize: 12
                    ) {
                        store.setStarred([summary.id], isStarred: !summary.isStarred)
                    }
                    if store.supportsArchive(summary.accountId) {
                        HoverIconButton(label: "归档", systemImage: "archivebox", size: 24, iconSize: 12) {
                            store.run { try store.engine?.archiveMessages(messageIds: [summary.id]) }
                        }
                    }
                    HoverIconButton(
                        label: "删除",
                        systemImage: "trash",
                        hoverTint: MailTheme.Colors.danger,
                        size: 24,
                        iconSize: 12
                    ) {
                        store.run { try store.engine?.trashMessages(messageIds: [summary.id]) }
                    }
                }
                .padding(.horizontal, 4)
                .padding(.vertical, 3)
                .background(MailTheme.Colors.surfaceElevated, in: Capsule())
                .environment(\.backgroundProminence, .standard)
                .overlay(
                    Capsule()
                        .strokeBorder(MailTheme.Colors.border, lineWidth: 0.6)
                )
                .shadow(color: .black.opacity(0.08), radius: 6, y: 2)
                .padding(.top, 2)
                .transition(.opacity)
            }
        }
        .onHover { value in
            withAnimation(MailTheme.animation(reducedMotion, duration: 0.14)) {
                hover = value
            }
        }
    }

    private var timestampStyle: AnyShapeStyle {
        if isEmphasizedSelected {
            return AnyShapeStyle(.primary)
        }
        return summary.isRead ? AnyShapeStyle(.secondary) : AnyShapeStyle(MailTheme.Colors.accent)
    }
}

@MainActor
func mailKey(_ key: KeyPress, store: AppStore) -> KeyPress.Result {
    guard key.modifiers.intersection([.command, .option, .control]).isEmpty else { return .ignored }
    let id = Array(store.selection)
    let input = key.characters.lowercased()
    if input == "c" { store.newMail(); return .handled }
    if key.key == .downArrow || input == "j" { store.stepSelection(1); return .handled }
    if key.key == .upArrow || input == "k" { store.stepSelection(-1); return .handled }
    guard !id.isEmpty else { return .ignored }
    if key.key == .delete || key.key == .deleteForward {
        store.run { try store.engine?.trashMessages(messageIds: id) }
        return .handled
    }
    switch input {
    case "e":
        let selected = store.messages.filter { store.selection.contains($0.id) }
        guard !selected.isEmpty, selected.count == id.count,
              selected.allSatisfy({ store.supportsArchive($0.accountId) }) else { return .ignored }
        store.run { try store.engine?.archiveMessages(messageIds: id) }
    case "u": store.markRead(id, isRead: false)
    case "s":
        let star = if let detail = store.detail, store.selection == [detail.summary.id] {
            !store.detailIsStarred
        } else {
            !store.messages.filter { store.selection.contains($0.id) }.allSatisfy(\.isStarred)
        }
        store.setStarred(id, isStarred: star)
    case "r", "a", "f", "t":
        guard let detail = store.detail, store.selection == [detail.summary.id] else { return .ignored }
        switch input {
        case "r": store.respond(to: detail, mode: .reply)
        case "a": store.respond(to: detail, mode: .all)
        case "f": store.respond(to: detail, mode: .forward)
        default: store.translate(detail)
        }
    default: return .ignored
    }
    return .handled
}
