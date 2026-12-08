import AppKit
import SimpleMailCore
import SwiftUI

struct MessageListView: View {
    @Environment(AppStore.self) private var store
    @FocusState private var listFocused: Bool

    var body: some View {
        @Bindable var store = store
        VStack(spacing: 0) {
            HStack {
                Picker("筛选", selection: $store.filter) {
                    Text("全部").tag(MessageFilter.all)
                    Text("未读").tag(MessageFilter.unread)
                    Text("星标").tag(MessageFilter.starred)
                    Text("带附件").tag(MessageFilter.withAttachments)
                }
                .labelsHidden().fixedSize()
                Spacer()
                Button("新邮件", systemImage: "square.and.pencil") { store.newMail() }
            }
            .padding(12)
            Divider()
            if store.mailbox.role == "outbox" {
                List(store.outbox, id: \.id) { item in outboxRow(item) }
                    .overlay { if store.outbox.isEmpty { ContentUnavailableView("发件箱为空", systemImage: "tray.and.arrow.up") } }
            } else {
                List(selection: Binding(get: { store.selection }, set: { if store.closeInline() { store.choose($0) } })) {
                    if store.mailbox.role == "drafts" {
                        ForEach(store.drafts, id: \.id) { draft in
                            Button {
                                store.openDraft(draft)
                            } label: {
                                VStack(alignment: .leading) {
                                    Text(draft.input.subject.isEmpty ? "无主题" : draft.input.subject).fontWeight(.medium)
                                    Text(draft.input.to.map(\.email).joined(separator: ", ")).font(.caption).foregroundStyle(.secondary)
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(.vertical, 6)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    ForEach(store.dateSections, id: \.key) { section in
                        Section(["今天", "昨天", "本周", "本月", "更早"][section.key]) {
                            ForEach(section.messages, id: \.id) { summary in
                                MessageRow(summary: summary)
                                    .tag(summary.id)
                                    .draggable(drag(summary))
                            }
                        }
                    }
                    if store.olderMessagesAvailable && !store.messages.isEmpty {
                        Button("加载更早邮件") { store.refreshList(older: true) }
                            .frame(maxWidth: .infinity)
                    }
                }
                .listStyle(.inset(alternatesRowBackgrounds: false))
                .focused($listFocused)
                .overlay {
                    if store.messages.isEmpty && (store.mailbox.role != "drafts" || store.drafts.isEmpty) {
                        ContentUnavailableView("没有邮件", systemImage: "tray")
                    }
                }
                .onKeyPress(phases: .down) { key in
                    guard listFocused, store.inlineCompose == nil else { return .ignored }
                    if key.key == .upArrow || key.key == .downArrow { return .ignored }
                    return mailKey(key, store: store)
                }
            }
        }
    }

    private func drag(_ summary: FfiMessageSummary) -> MessageDrag {
        let selected = store.selection.contains(summary.id) ? store.messages.filter { store.selection.contains($0.id) } : [summary]
        let account = selected.allSatisfy { $0.accountId == summary.accountId } ? summary.accountId : ""
        return MessageDrag(account: account, ids: selected.map(\.id))
    }

    private func outboxRow(_ item: FfiOutboxItem) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(item.subject.isEmpty ? "无主题" : item.subject).fontWeight(.medium)
            Text(item.lastError ?? (item.state == "sending" ? "正在发送" : "等待发送"))
                .foregroundStyle(item.state == "failed" ? .red : .secondary)
                .font(.caption)
            HStack {
                if item.state == "waiting" {
                    Button("立即发出") { store.run { try store.engine?.sendOutboxNow(outboxId: item.id) } }
                    Button("撤回") { store.recall(item) }
                } else if item.state == "failed" {
                    Button("重试") { store.run { try store.engine?.retryOutbox(outboxId: item.id) } }
                    Button("删除", role: .destructive) { store.perform { try await store.engine?.deleteOutbox(outboxId: item.id) } }
                }
            }
        }
        .padding(.vertical, 4)
    }
}

private struct MessageRow: View {
    @Environment(AppStore.self) private var store
    let summary: FfiMessageSummary
    @State private var hover = false

    private var sender: String { summary.fromName.isEmpty ? summary.fromAddr : summary.fromName }

    var body: some View {
        HStack(alignment: .top, spacing: 9) {
            Text(String(sender.prefix(1)).uppercased())
                .font(.subheadline.bold()).foregroundStyle(.white)
                .frame(width: 34, height: 34)
                .background(Color(hue: Double(summary.id.magnitude % 20) / 20, saturation: 0.48, brightness: 0.70), in: Circle())
                .accessibilityHidden(true)
                .overlay(alignment: .bottomTrailing) {
                    if store.mailbox.showsAccountBadges, let color = store.accountColors[summary.accountId],
                       let name = store.accountNames[summary.accountId] {
                        Circle().fill(color)
                            .strokeBorder(Color(nsColor: .controlBackgroundColor), lineWidth: 1.5)
                            .frame(width: 9, height: 9)
                            .help(name)
                            .accessibilityElement()
                            .accessibilityLabel(name)
                    }
                }
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    if !summary.isRead { Circle().fill(.blue).frame(width: 6, height: 6).accessibilityLabel("未读") }
                    Text(sender).fontWeight(summary.isRead ? .medium : .bold).lineLimit(1)
                    Spacer(minLength: 2)
                    Text(Date(timeIntervalSince1970: Double(summary.receivedAt)), format: .dateTime.hour().minute())
                        .font(.caption).foregroundStyle(.secondary).opacity(hover ? 0 : 1)
                }
                Text(summary.subject.isEmpty ? "无主题" : summary.subject).lineLimit(1)
                    .fontWeight(summary.isRead ? .regular : .semibold)
                HStack(alignment: .top) {
                    Text(summary.snippet).lineLimit(2)
                    Spacer(minLength: 3)
                    if summary.hasAttachments { Image(systemName: "paperclip").accessibilityLabel("有附件") }
                    if summary.isStarred { Image(systemName: "star.fill").foregroundStyle(.orange).accessibilityLabel("已加星标") }
                }
                .font(.caption).foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 7)
        .overlay(alignment: .topTrailing) {
            if hover {
                HStack(spacing: 7) {
                    action(summary.isRead ? "标为未读" : "标为已读", summary.isRead ? "envelope.badge" : "envelope.open") {
                        try store.engine?.markMessagesRead(messageIds: [summary.id], isRead: !summary.isRead)
                    }
                    action("星标", summary.isStarred ? "star.fill" : "star") {
                        try store.engine?.setMessagesStarred(messageIds: [summary.id], isStarred: !summary.isStarred)
                    }
                    if store.supportsArchive(summary.accountId) {
                        action("归档", "archivebox") { try store.engine?.archiveMessages(messageIds: [summary.id]) }
                    }
                    action("删除", "trash") { try store.engine?.trashMessages(messageIds: [summary.id]) }
                }
                .padding(4).background(.regularMaterial, in: Capsule())
                .transition(.opacity)
            }
        }
        .onHover { value in withAnimation(.easeInOut(duration: 0.15)) { hover = value } }
    }

    private func action(_ label: String, _ icon: String, _ perform: @escaping () throws -> Void) -> some View {
        Button(label, systemImage: icon) { store.run(perform) }
            .buttonStyle(.borderless).labelStyle(.iconOnly).help(label)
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
        if store.messages.filter({ store.selection.contains($0.id) }).allSatisfy({ store.supportsArchive($0.accountId) }) {
            store.run { try store.engine?.archiveMessages(messageIds: id) }
        }
    case "u": store.run { try store.engine?.markMessagesRead(messageIds: id, isRead: false) }
    case "s":
        let star = !store.messages.filter { store.selection.contains($0.id) }.allSatisfy(\.isStarred)
        store.run { try store.engine?.setMessagesStarred(messageIds: id, isStarred: star) }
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
