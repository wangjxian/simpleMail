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

            if store.mailbox.role == "outbox" && !store.showingSearchResults && store.senderFilter == nil {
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
                    if store.showingSearchResults {
                        ForEach(store.searchResults, id: \.id) { message in
                            messageRow(message, showsWakeTime: false)
                        }
                        SearchResultsFooter()
                    } else {
                        mailboxRows
                    }
                }
                .listStyle(.inset(alternatesRowBackgrounds: false))
                .focused($listFocused)
                .overlay {
                    if !store.showingSearchResults && store.messages.isEmpty && (store.mailbox.role != "drafts" || store.drafts.isEmpty) {
                        if store.listFilter != .all || store.senderFilter != nil {
                            MailEmptyState(
                                icon: "line.3.horizontal.decrease.circle",
                                title: "没有符合条件的邮件",
                                subtitle: "当前筛选条件下暂无邮件"
                            ) {
                                Button("清除筛选") {
                                    if store.senderFilter != nil { store.clearSenderFilter() }
                                    else { store.listFilter = .all }
                                }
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
                    guard listFocused, key.key != .upArrow, key.key != .downArrow else { return .ignored }
                    return mailKey(key, store: store)
                }
            }
        }
        .background(MailTheme.Colors.surfaceCanvas)
    }

    @ViewBuilder
    private var mailboxRows: some View {
        if store.mailbox.role == "drafts" && !store.drafts.isEmpty {
            Section {
                ForEach(store.drafts, id: \.id) { draft in
                    DraftRow(draft: draft) { store.openDraft(draft) }
                        .listRowInsets(EdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10))
                }
            } header: {
                sectionHeader("本地草稿", count: store.drafts.count)
            }
        }

        ForEach(store.dateSections, id: \.key) { section in
            Section {
                ForEach(section.messages, id: \.id) { summary in
                    messageRow(summary, showsWakeTime: store.mailbox.role == "snoozed")
                }
            } header: {
                sectionHeader(sectionTitles[section.key], count: section.messages.count)
            }
        }

        if store.olderMessagesAvailable && !store.messages.isEmpty {
            HoverPillButton(title: "加载更早邮件", systemImage: "arrow.down.circle") { store.refreshList(older: true) }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 10)
                .listRowSeparator(.hidden)
        }
    }

    private func messageRow(_ summary: FfiMessageSummary, showsWakeTime: Bool) -> some View {
        MessageRow(summary: summary, showsAccount: store.showsAccountBadges, showsWakeTime: showsWakeTime)
            .tag(summary.id)
            .draggable(drag(summary))
            .listRowInsets(EdgeInsets(top: 4, leading: 8, bottom: 4, trailing: 10))
            .contextMenu { messageContextMenu(summary) }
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
        let selected = isSelected ? store.selectedMessages : [summary]
        Button(summary.listHasUnread ? "标为已读" : "标为未读", systemImage: summary.listHasUnread ? "envelope.open" : "envelope.badge") {
            store.withListActionIDs(selected) { store.markRead($0, isRead: summary.listHasUnread) }
        }
        Button(summary.listIsStarred ? "取消星标" : "添加星标", systemImage: summary.listIsStarred ? "star.slash" : "star") {
            store.withListActionIDs(selected) { store.setStarred($0, isStarred: !summary.listIsStarred) }
        }
        if !selected.isEmpty, selected.allSatisfy({ store.supportsArchive($0.accountId) }) {
            Button("归档", systemImage: "archivebox") {
                store.withListActionIDs(selected) { store.archive(ids: $0) }
            }
        }
        Button("推迟…", systemImage: "clock") {
            store.withListActionIDs(selected) { store.snoozePickerMessageIDs = $0 }
        }
        if summary.snoozeWakeAt != nil {
            Button("提前唤醒", systemImage: "alarm") {
                store.withListActionIDs(selected) { store.unsnooze(messageIDs: $0) }
            }
        }
        if !summary.fromAddr.isEmpty {
            Button(summary.isFocused ? "移至其他" : "移至重点", systemImage: "tray") {
                store.setSenderFocusOverride(email: summary.fromAddr, focused: !summary.isFocused)
            }
        }
        Divider()
        if store.isViewingTrash {
            Button("恢复到收件箱", systemImage: "tray.and.arrow.down") { store.restoreToInbox(selected) }
                .disabled(store.isEmptyingFolders)
        } else {
            Button("删除", systemImage: "trash", role: .destructive) {
                store.withListActionIDs(selected) { store.trash(ids: $0) }
            }
        }
    }

    private func drag(_ summary: FfiMessageSummary) -> MessageDrag {
        let selected = store.selection.contains(summary.id) ? store.selectedMessages : [summary]
        guard selected.allSatisfy({ $0.accountId == summary.accountId }) else { return MessageDrag(account: "", ids: []) }
        var ids: [Int64] = []
        store.withListActionIDs(selected) { ids = $0 }
        return MessageDrag(account: summary.accountId, ids: ids)
    }
}

private struct MessageListHeader: View {
    @Environment(AppStore.self) private var store
    @FocusState private var searchFocused: Bool

    private var mailboxTitle: String {
        if let sender = store.senderFilter {
            return "来自 \(sender.name.isEmpty ? sender.email : sender.name) 的邮件"
        }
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
        @Bindable var store = store
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .center, spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(store.showingSearchResults ? "搜索邮件" : mailboxTitle)
                        .font(.system(size: 16, weight: .bold))
                        .lineLimit(1)
                    if !store.showingSearchResults, store.senderFilter == nil, let sub = accountSubtitle {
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
                if !store.visibleMessages.isEmpty {
                    Text(store.groupedThreads ? "\(store.visibleMessages.count) 个会话" : "\(store.visibleMessages.count) 封")
                        .font(.system(size: 11, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2.5)
                        .background(MailTheme.Colors.surfaceMuted, in: Capsule())
                }
            }

            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
                TextField("搜索邮件…", text: $store.searchQuery)
                    .textFieldStyle(.plain)
                    .focused($searchFocused)
                    .onKeyPress(.escape) {
                        guard store.searchActive else { return .ignored }
                        store.endSearch()
                        return .handled
                    }
                if store.searchActive {
                    Button("退出搜索", systemImage: "xmark.circle.fill") { store.endSearch() }
                        .labelStyle(.iconOnly)
                        .buttonStyle(.plain)
                        .foregroundStyle(.secondary)
                        .help("退出搜索 (Esc)")
                }
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            .background(MailTheme.Colors.surfaceMuted, in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm))
            .overlay(RoundedRectangle(cornerRadius: MailTheme.Radius.sm)
                .strokeBorder(searchFocused ? MailTheme.Colors.accent : MailTheme.Colors.hairline, lineWidth: searchFocused ? 1 : 0.75))
            .help("搜索邮件 (⌘F 或 /)")

            if store.searchActive {
                HStack(spacing: 4) {
                    searchCapsule("含附件", icon: "paperclip", enabled: $store.searchHasAttachments)
                    searchCapsule("仅未读", icon: "envelope.badge", enabled: $store.searchUnreadOnly)
                    if store.mailbox.accountID != nil {
                        searchCapsule("当前账户", icon: "person.crop.circle", enabled: $store.searchCurrentAccountOnly)
                    }
                }
            } else if let sender = store.senderFilter {
                Button {
                    store.clearSenderFilter()
                } label: {
                    HStack(spacing: 6) {
                        Text("发件人：\(sender.name.isEmpty ? sender.email : sender.name)")
                            .lineLimit(1)
                        Image(systemName: "xmark").accessibilityHidden(true)
                    }
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.primary)
                    .padding(.horizontal, 9)
                    .padding(.vertical, 5)
                    .background(MailTheme.Colors.accentSoft, in: Capsule())
                    .overlay(Capsule().strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75))
                }
                .buttonStyle(.plain)
                .accessibilityHint("清除此发件人筛选")
            } else if store.mailbox.role != "outbox" {
                HStack(spacing: 8) {
                    if store.mailbox.role == "inbox" {
                        FocusSegmentBar(selection: $store.focusFilter)
                    } else if store.isViewingTrash {
                        HoverPillButton(title: store.checkingFolders ? "核对邮件数量…" : store.isEmptyingFolders ? "正在清空…" : "清空已删除邮件",
                                        systemImage: "trash", destructive: true) {
                            store.requestEmptyFolder(store.mailbox)
                        }
                        .disabled(!store.canEmptyFolders)
                        .help(store.listFilter == .all ? "永久清空此范围内的邮件" : "请先清除筛选再清空")
                    }
                    Spacer(minLength: 0)
                    Menu {
                        Picker("筛选邮件", selection: $store.listFilter) {
                            ForEach(Self.filters, id: \.value) { item in
                                Text(item.label).tag(item.value)
                            }
                        }
                        .pickerStyle(.inline)
                    } label: {
                        Label(Self.filters.first { $0.value == store.listFilter }?.label ?? "全部",
                              systemImage: "line.3.horizontal.decrease")
                    }
                    .fixedSize()
                    .help("筛选邮件")
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.top, 12)
        .padding(.bottom, 10)
        .onChange(of: store.searchFocusTrigger) { searchFocused = true }
        .onChange(of: store.searchActive, initial: true) { _, active in
            if !active { searchFocused = false }
            else if !searchFocused && store.searchQuery.isEmpty { searchFocused = true }
        }
    }

    private static let filters: [(value: MessageFilter, label: String)] = [
        (.all, "全部"), (.unread, "未读"), (.starred, "星标"), (.withAttachments, "带附件"),
    ]

    private func searchCapsule(_ title: String, icon: String, enabled: Binding<Bool>) -> some View {
        let active = enabled.wrappedValue
        return Button { enabled.wrappedValue.toggle() } label: {
            Label(title, systemImage: icon)
                .font(.system(size: 11.5, weight: .medium))
                .lineLimit(1)
                .fixedSize()
                .foregroundStyle(.primary)
                .padding(.horizontal, 7)
                .padding(.vertical, 5)
                .background(active ? MailTheme.Colors.accentSoft : MailTheme.Colors.surfaceSubtle, in: Capsule())
                .overlay(Capsule().strokeBorder(active ? MailTheme.Colors.accentBorder : MailTheme.Colors.hairline, lineWidth: 0.75))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

// MARK: - Segmented Filter Pill Bar

private struct FocusSegmentBar: View {
    @Environment(\.colorScheme) private var colorScheme
    @Binding var selection: FfiFocusFilter

    private let filters: [(value: FfiFocusFilter, label: String)] = [
        (.focused, "重点"), (.other, "其他"),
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
                            Capsule()
                                .fill(active ? MailTheme.Colors.surfaceElevated : .clear)
                                .shadow(color: active && colorScheme == .light ? .black.opacity(0.08) : .clear, radius: 1.5, y: 1)
                        )
                        .overlay(
                            Capsule()
                                .strokeBorder(active ? MailTheme.Colors.hairline : .clear, lineWidth: 0.5)
                        )
                        .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(active ? .isSelected : [])
            }
        }
        .padding(3)
        .background(MailTheme.Colors.surfaceMuted, in: Capsule())
    }
}

private struct SearchResultsFooter: View {
    @Environment(AppStore.self) private var store

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if store.searchLocalLoading {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("搜索本地邮件…")
                }
            } else if store.searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                Text("输入关键词以搜索邮件")
            } else if store.searchResults.isEmpty {
                Text("没有找到符合条件的邮件")
            }

            if store.searchHasMoreLocal && !store.searchLocalLoading {
                HoverPillButton(title: "加载更多本地结果", systemImage: "arrow.down.circle") { store.loadLocalSearch() }
            }

            ForEach(store.remoteSearchWarnings, id: \.accountId) { warning in
                let account = store.accountNames[warning.accountId] ?? warning.accountId
                Label("\(account)：\(warningText(warning.kind))", systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.primary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(MailTheme.Colors.warningSoft, in: RoundedRectangle(cornerRadius: MailTheme.Radius.sm))
            }

            if !store.searchQuery.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                if store.remoteSearching {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("正在服务器中搜索…")
                    }
                } else if store.remoteSearchFinished {
                    Text("没有更多服务器结果")
                } else {
                    HoverPillButton(title: store.remoteSearchHasMore ? "继续搜索下一批更早邮件" : "在服务器中继续搜索更早邮件",
                                    systemImage: "cloud.magnifyingglass") { store.loadRemoteSearch() }
                        .disabled(store.searchLocalLoading)
                }
            }
        }
        .font(.system(size: 12))
        .foregroundStyle(.secondary)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 10)
        .listRowSeparator(.hidden)
    }

    private func warningText(_ kind: FfiRemoteSearchWarningKind) -> String {
        switch kind {
        case .unsupportedCharset: "服务器不支持中文搜索，可以尝试英文关键词。"
        case .authRequired: "账户授权已失效，请在设置中重新授权。"
        case .networkOrTimeout: "连接失败或搜索超时，请重试。"
        case .other: "服务器搜索失败，请稍后重试。"
        }
    }
}

struct SnoozePickerView: View {
    @Environment(AppStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    let messageIDs: [Int64]
    @State private var custom = false
    @State private var minimumDate = Date.now.addingTimeInterval(60)
    @State private var wakeDate = Date.now.addingTimeInterval(3600)

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("推迟邮件")
                .font(.headline)
            ForEach(Self.presets(after: .now, calendar: .current), id: \.title) { preset in
                Button { schedule(preset.date) } label: {
                    HStack(spacing: 10) {
                        Text(preset.title)
                        Spacer()
                        Text(MailDateFormatter.wakeTimestamp(for: Int64(preset.date.timeIntervalSince1970)))
                            .foregroundStyle(.secondary)
                    }
                }
                .buttonStyle(.bordered)
            }
            Divider().overlay(MailTheme.Colors.hairline)
            Button("自定义时间", systemImage: "calendar") { custom.toggle() }
                .accessibilityValue(custom ? "已展开" : "已折叠")
            if custom {
                DatePicker("唤醒时间", selection: $wakeDate, in: minimumDate...)
            }
            HStack {
                Spacer()
                Button("取消") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                if custom {
                    Button("确认推迟") {
                        let minimum = Date.now.addingTimeInterval(60)
                        if wakeDate < minimum {
                            wakeDate = minimum
                            minimumDate = minimum
                        } else {
                            schedule(wakeDate)
                        }
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
        }
        .padding(14)
        .frame(width: 300)
    }

    static func presets(after now: Date, calendar: Calendar) -> [(title: String, date: Date)] {
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: calendar.startOfDay(for: now))
        let dates = [
            ("今天晚些时候 (+3h)", Optional(now.addingTimeInterval(3 * 3600))),
            ("明天上午 (09:00)", tomorrow.flatMap { calendar.date(bySettingHour: 9, minute: 0, second: 0, of: $0) }),
            ("本周末 (周六 09:00)", calendar.nextDate(after: now, matching: DateComponents(hour: 9, minute: 0, second: 0, weekday: 7), matchingPolicy: .nextTime)),
            ("下周一 (09:00)", tomorrow.flatMap { calendar.nextDate(after: $0, matching: DateComponents(hour: 9, minute: 0, second: 0, weekday: 2), matchingPolicy: .nextTime) }),
        ]
        return dates.compactMap { label, date in date.map { (label, $0) } }
    }

    private func schedule(_ date: Date) {
        store.snooze(messageIDs: messageIDs, wakeAt: Int64(date.timeIntervalSince1970.rounded(.up)))
        dismiss()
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

private extension FfiMessageSummary {
    var listHasUnread: Bool { threadCount > 1 ? threadUnread : !isRead }
    var listIsStarred: Bool { threadCount > 1 ? threadStarred : isStarred }
}

private struct MessageRow: View {
    @Environment(AppStore.self) private var store
    @Environment(\.accessibilityReduceMotion) private var reducedMotion
    @Environment(\.backgroundProminence) private var prominence
    let summary: FfiMessageSummary
    let showsAccount: Bool
    let showsWakeTime: Bool
    @State private var hover = false

    private var isEmphasizedSelected: Bool { prominence == .increased }
    private var hasUnread: Bool { summary.listHasUnread }

    private var sender: String {
        summary.fromName.isEmpty ? summary.fromAddr : summary.fromName
    }

    /// Which account a message belongs to, shown only in cross-account views
    /// when more than one account exists. Rendered as a labelled tag next to
    /// the time rather than a dot on the avatar, which read as an unread badge.
    private var accountTag: (name: String, color: Color)? {
        guard showsAccount, store.accounts.count > 1,
              let name = store.accountNames[summary.accountId] else { return nil }
        var short = name.contains("@") ? String(name.prefix { $0 != "@" }) : name
        if short.count > 12 { short = String(short.prefix(11)) + "…" }
        return (short, store.accountColors[summary.accountId] ?? MailTheme.Colors.accent)
    }

    var body: some View {
        HStack(alignment: .top, spacing: 9) {
            // Fixed-width unread indicator rail so all avatars align vertically
            Circle()
                .fill(hasUnread ? (isEmphasizedSelected ? Color.white : MailTheme.Colors.accent) : .clear)
                .frame(width: 9, height: 9)
                .padding(.top, 15.5)
                .accessibilityLabel("有未读邮件")
                .accessibilityHidden(!hasUnread)

            SenderAvatar(name: summary.fromName, email: summary.fromAddr, size: 36)
                .padding(.top, 2)

            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(sender)
                        .font(.system(size: 13.5, weight: hasUnread ? .bold : .regular))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .truncationMode(.tail)

                    Spacer(minLength: 4)

                    Group {
                        if summary.threadCount > 1 {
                            Text(summary.threadCount.formatted())
                                .font(.system(size: 10.5, weight: .medium))
                                .monospacedDigit()
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background {
                                    if !isEmphasizedSelected { Capsule().fill(MailTheme.Colors.surfaceMuted) }
                                }
                                .fixedSize()
                                .accessibilityLabel("会话共 \(summary.threadCount) 封邮件")
                        }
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

                        if showsWakeTime, let wakeAt = summary.snoozeWakeAt {
                            let wake = MailDateFormatter.wakeTimestamp(for: wakeAt)
                            Text(wake)
                                .font(.system(size: 10.5, weight: .medium))
                                .monospacedDigit()
                                .foregroundStyle(.primary)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background {
                                    if !isEmphasizedSelected { Capsule().fill(MailTheme.Colors.accentSoft) }
                                }
                                .fixedSize()
                                .layoutPriority(2)
                                .accessibilityLabel("唤醒时间：\(wake)")
                        } else {
                            Text(MailDateFormatter.listTimestamp(for: summary.receivedAt))
                                .font(.system(size: 11.5, weight: hasUnread ? .semibold : .regular))
                                .monospacedDigit()
                                .foregroundStyle(timestampStyle)
                                .fixedSize()
                                .layoutPriority(2)
                        }
                    }
                    .opacity(hover ? 0 : 1)
                }

                HStack(alignment: .center, spacing: 5) {
                    Text(summary.subject.isEmpty ? "无主题" : summary.subject)
                        .font(.system(size: 12.5, weight: hasUnread ? .semibold : .regular))
                        .foregroundStyle(.primary)
                        .opacity(hasUnread ? 1 : 0.78)
                        .lineLimit(1)
                        .truncationMode(.tail)

                    Spacer(minLength: 4)

                    if summary.hasAttachments || summary.threadHasAttachments {
                        Image(systemName: "paperclip")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .accessibilityLabel("有附件")
                    }
                    if summary.listIsStarred {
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
                        label: hasUnread ? "标为已读" : "标为未读",
                        systemImage: hasUnread ? "envelope.open" : "envelope.badge",
                        size: 24,
                        iconSize: 12
                    ) {
                        store.withListActionIDs([summary]) { store.markRead($0, isRead: hasUnread) }
                    }
                    HoverIconButton(
                        label: summary.listIsStarred ? "取消星标" : "添加星标",
                        systemImage: summary.listIsStarred ? "star.fill" : "star",
                        tint: summary.listIsStarred ? MailTheme.Colors.star : nil,
                        hoverTint: MailTheme.Colors.star,
                        size: 24,
                        iconSize: 12
                    ) {
                        store.withListActionIDs([summary]) { store.setStarred($0, isStarred: !summary.listIsStarred) }
                    }
                    if showsWakeTime && summary.snoozeWakeAt != nil {
                        HoverIconButton(label: "提前唤醒", systemImage: "alarm", size: 24, iconSize: 12) {
                            store.withListActionIDs([summary]) { store.unsnooze(messageIDs: $0) }
                        }
                    } else if store.supportsArchive(summary.accountId) {
                        HoverIconButton(label: "归档", systemImage: "archivebox", size: 24, iconSize: 12) {
                            store.withListActionIDs([summary]) { store.archive(ids: $0) }
                        }
                    }
                    if store.isViewingTrash {
                        HoverIconButton(label: "恢复到收件箱", systemImage: "tray.and.arrow.down", size: 24, iconSize: 12) {
                            store.restoreToInbox([summary])
                        }
                        .disabled(store.isEmptyingFolders)
                    } else {
                        HoverIconButton(
                            label: "删除",
                            systemImage: "trash",
                            hoverTint: MailTheme.Colors.danger,
                            size: 24,
                            iconSize: 12
                        ) {
                            store.withListActionIDs([summary]) { store.trash(ids: $0) }
                        }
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
        return hasUnread ? AnyShapeStyle(MailTheme.Colors.accent) : AnyShapeStyle(.secondary)
    }
}

@MainActor
func mailKey(_ key: KeyPress, store: AppStore, reading: Bool = false) -> KeyPress.Result {
    guard key.modifiers.intersection([.command, .option, .control]).isEmpty,
          store.inlineCompose == nil, store.snoozePickerMessageIDs.isEmpty,
          !(NSApp.keyWindow?.firstResponder is NSText) else { return .ignored }
    let input = key.characters.lowercased()
    if input == "/" { store.focusSearch(); return .handled }
    if input == "c" { store.newMail(); return .handled }
    if key.key == .downArrow || input == "j" { store.stepSelection(1); return .handled }
    if key.key == .upArrow || input == "k" { store.stepSelection(-1); return .handled }
    if reading && store.detailLoading { return .ignored }
    let detail = store.currentDetail
    let selected = if reading, let detail { [detail.summary] } else { store.selectedMessages }
    guard !selected.isEmpty else { return .ignored }
    func apply(_ action: ([Int64]) -> Void) {
        if reading, let detail { action([detail.summary.id]) }
        else { store.withListActionIDs(selected, action) }
    }
    if key.key == .delete || key.key == .deleteForward {
        if !store.isViewingTrash { apply { store.trash(ids: $0) } }
        return .handled
    }
    switch input {
    case "e":
        guard selected.allSatisfy({ store.supportsArchive($0.accountId) }) else { return .ignored }
        apply { store.archive(ids: $0) }
    case "h": apply { store.snoozePickerMessageIDs = $0 }
    case "u": apply { store.markRead($0, isRead: false) }
    case "s":
        let star = if reading, detail != nil {
            !store.detailIsStarred
        } else {
            !selected.allSatisfy(\.listIsStarred)
        }
        apply { store.setStarred($0, isStarred: star) }
    case "r", "a", "f", "t":
        guard let detail else { return .ignored }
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
