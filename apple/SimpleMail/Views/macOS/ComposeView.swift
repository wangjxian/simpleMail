import AppKit
import SimpleMailCore
import SwiftUI

struct ComposeView: View {
    @Bindable var draft: ComposeDraftState
    var popOut: (() -> Void)?
    let finish: @MainActor @Sendable () -> Void
    @State private var showCopies = false
    @State private var confirmDiscard = false
    @State private var linkPrompt = false
    @State private var link = ""
    @State private var font = "Helvetica"
    @State private var size = "3"
    @State private var ink = Color(red: 0.06, green: 0.09, blue: 0.16)
    @State private var highlight = Color.yellow
    @State private var dropTargeted = false

    private var selectedAccount: FfiAccount? {
        draft.store.accounts.first(where: { $0.id == draft.input.accountId })
    }

    private var importanceMeta: (label: String, icon: String, color: Color) {
        switch draft.input.importance {
        case "high": ("高重要性", "exclamationmark.circle.fill", MailTheme.Colors.danger)
        case "low": ("低重要性", "arrow.down.circle", .secondary)
        default: ("重要性", "flag", .secondary)
        }
    }

    private let sizeLabels: [(value: String, label: String)] = [
        ("1", "10"), ("2", "12"), ("3", "14"), ("4", "16"), ("5", "18"), ("6", "24"), ("7", "32")
    ]

    var body: some View {
        VStack(spacing: 0) {
            headerFields

            Divider()
                .overlay(MailTheme.Colors.hairline)

            formatBar

            Divider()
                .overlay(MailTheme.Colors.hairline)

            RichComposeWebView(editor: draft.editor, initialHTML: draft.input.bodyHtml,
                changed: draft.bodyChanged, attach: draft.attach)
            .frame(minHeight: 180)
            .background(MailTheme.Colors.surfaceCanvas)

            if !draft.input.attachments.isEmpty {
                Divider()
                    .overlay(MailTheme.Colors.hairline)
                attachmentShelf
            }

            Divider()
                .overlay(MailTheme.Colors.hairline)

            footerStatusBar
        }
        .background(MailTheme.Colors.surfaceCanvas)
        .toolbar { composeToolbar }
        .overlay {
            if dropTargeted {
                RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
                    .strokeBorder(MailTheme.Colors.accent, style: StrokeStyle(lineWidth: 2, dash: [6, 4]))
                    .background(MailTheme.Colors.accentSoft.opacity(0.5))
                    .overlay {
                        VStack(spacing: 8) {
                            Image(systemName: "paperclip.circle.fill")
                                .font(.system(size: 32))
                                .foregroundStyle(MailTheme.Colors.accent)
                            Text("释放以添加为邮件附件")
                                .font(.system(size: 14, weight: .semibold))
                        }
                        .padding(18)
                        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .padding(10)
                    .allowsHitTesting(false)
            }
        }
        .dropDestination(for: URL.self, action: { urls, _ in
            dropTargeted = false
            let files = urls.filter(\.isFileURL)
            draft.attach(files)
            return !files.isEmpty
        }, isTargeted: { dropTargeted = $0 })
        .onChange(of: draft.input.to) { _, _ in draft.changed() }
        .onChange(of: draft.input.cc) { _, _ in draft.changed() }
        .onChange(of: draft.input.bcc) { _, _ in draft.changed() }
        .onChange(of: draft.toEntry) { _, _ in draft.changed() }
        .onChange(of: draft.ccEntry) { _, _ in draft.changed() }
        .onChange(of: draft.bccEntry) { _, _ in draft.changed() }
        .onChange(of: draft.input.subject) { _, _ in draft.changed() }
        .onChange(of: draft.input.importance) { _, _ in draft.changed() }
        .focusedSceneValue(\.sendCompose, { draft.send(finish: finish) })
        .confirmationDialog("放弃草稿？", isPresented: $confirmDiscard, titleVisibility: .visible) {
            Button("放弃草稿", role: .destructive) { draft.discard(finish: finish) }
        } message: {
            Text("草稿内容将被永久删除且无法恢复。")
        }
        .alert("插入超链接", isPresented: $linkPrompt) {
            TextField("https://example.com", text: $link)
            Button("插入") { draft.editor.command("createLink", value: link); link = "" }
            Button("取消", role: .cancel) {}
        }
    }

    // MARK: Window Toolbar Actions

    /// Inline (main window): pushed to the trailing edge so the actions sit above the
    /// compose pane. Pop-out window: leading, and no close item since the window's own
    /// close button already saves and closes the draft.
    @ToolbarContentBuilder
    private var composeToolbar: some ToolbarContent {
        if popOut != nil {
            ToolbarSpacer(.flexible, placement: .automatic)
        }

        ToolbarItem(placement: .automatic) {
            Button {
                draft.send(finish: finish)
            } label: {
                Label("发送", systemImage: "paperplane.fill")
            }
            .labelStyle(.titleAndIcon)
            .buttonStyle(.borderedProminent)
            .help("发送邮件 (⌘↩)")
            .disabled(draft.busy)
        }

        ToolbarSpacer(.fixed, placement: .automatic)

        ToolbarItemGroup(placement: .automatic) {
            Button(action: attach) {
                Label("附加文件", systemImage: "paperclip")
            }
            .help("附加文件")
            .disabled(draft.busy)

            Button {
                draft.insertSignature()
            } label: {
                Label("插入签名", systemImage: "signature")
            }
            .help("插入签名")
            .disabled(draft.busy)
        }

        ToolbarSpacer(.fixed, placement: .automatic)

        ToolbarItem(placement: .automatic) {
            Button {
                confirmDiscard = true
            } label: {
                Label("放弃草稿", systemImage: "trash")
            }
            .help("放弃草稿")
            .disabled(draft.busy)
        }

        if let popOut {
            ToolbarSpacer(.fixed, placement: .automatic)

            ToolbarItemGroup(placement: .automatic) {
                Button(action: popOut) {
                    Label("弹出独立窗口", systemImage: "arrow.up.right.square")
                }
                .help("在独立窗口中撰写")
                .disabled(draft.busy)

                Button {
                    if draft.close() { finish() }
                } label: {
                    Label("保存并关闭", systemImage: "xmark")
                }
                .help("保存草稿并关闭")
                .disabled(draft.busy)
            }
        }
    }

    // MARK: Aligned Metadata Rows

    private var headerFields: some View {
        VStack(spacing: 0) {
            // From row
            HStack(spacing: 10) {
                Text("从")
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)
                    .frame(width: 56, alignment: .leading)

                Menu {
                    ForEach(draft.store.accounts, id: \.id) { account in
                        Button {
                            draft.input.accountId = account.id
                            draft.accountChanged()
                        } label: {
                            let label = account.displayName.isEmpty ? account.email : "\(account.displayName) (\(account.email))"
                            if account.id == draft.input.accountId {
                                Label(label, systemImage: "checkmark")
                            } else {
                                Text(label)
                            }
                        }
                    }
                } label: {
                    HStack(spacing: 7) {
                        if let account = selectedAccount {
                            Circle()
                                .fill(draft.store.accountColors[account.id] ?? MailTheme.Colors.accent)
                                .frame(width: 7, height: 7)
                                .accessibilityHidden(true)
                            Text(account.displayName.isEmpty ? account.email : "\(account.displayName) (\(account.email))")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(.primary)
                                .lineLimit(1)
                        } else {
                            Text("选择发件账户")
                                .font(.system(size: 13))
                                .foregroundStyle(.secondary)
                        }
                        Image(systemName: "chevron.down")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.secondary)
                            .accessibilityHidden(true)
                    }
                    .padding(.vertical, 3)
                }
                .mailMenuStyle()

                Spacer()
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 8)

            Divider()
                .overlay(MailTheme.Colors.hairline)
                .padding(.leading, 20)

            let hasCopies = !draft.input.cc.isEmpty || !draft.input.bcc.isEmpty
                || !draft.ccEntry.isEmpty || !draft.bccEntry.isEmpty
            RecipientTokenField(title: "到", addresses: $draft.input.to, engine: draft.store.engine, entry: $draft.toEntry) {
                if !hasCopies {
                    Button {
                        showCopies.toggle()
                    } label: {
                        Text(showCopies ? "隐藏抄送" : "抄送 / 密送")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(showCopies ? MailTheme.Colors.accent : .secondary)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(
                                showCopies ? MailTheme.Colors.accentSoft : .clear,
                                in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                            )
                    }
                    .buttonStyle(.plain)
                }
            }

            if showCopies || hasCopies {
                Divider()
                    .overlay(MailTheme.Colors.hairline)
                    .padding(.leading, 20)
                RecipientTokenField(title: "抄送", addresses: $draft.input.cc, engine: draft.store.engine, entry: $draft.ccEntry)

                Divider()
                    .overlay(MailTheme.Colors.hairline)
                    .padding(.leading, 20)
                RecipientTokenField(title: "密件抄送", addresses: $draft.input.bcc, engine: draft.store.engine, entry: $draft.bccEntry)
            }

            Divider()
                .overlay(MailTheme.Colors.hairline)
                .padding(.leading, 20)

            // Subject row
            HStack(spacing: 10) {
                Text("主题")
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)
                    .frame(width: 56, alignment: .leading)

                TextField("添加邮件主题", text: $draft.input.subject)
                    .textFieldStyle(.plain)
                    .font(.system(size: 14, weight: .medium))

                Menu {
                    Button("普通重要性") { draft.input.importance = "normal" }
                    Button("高重要性") { draft.input.importance = "high" }
                    Button("低重要性") { draft.input.importance = "low" }
                } label: {
                    let meta = importanceMeta
                    HStack(spacing: 4) {
                        Image(systemName: meta.icon)
                            .font(.system(size: 11))
                            .accessibilityHidden(true)
                        Text(meta.label)
                            .font(.system(size: 12, weight: draft.input.importance == "high" ? .semibold : .regular))
                        Image(systemName: "chevron.down")
                            .font(.system(size: 8.5, weight: .semibold))
                            .opacity(0.7)
                            .accessibilityHidden(true)
                    }
                    .foregroundStyle(meta.color)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3.5)
                    .background(
                        draft.input.importance == "high" ? MailTheme.Colors.dangerSoft : MailTheme.Colors.surfaceMuted,
                        in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                    )
                }
                .mailMenuStyle()
                .help("设置邮件重要性")
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 9)
        }
    }

    // MARK: Formatting Bar

    private enum FormatDensity { case full, compact, minimal }

    /// Full bar when it fits; on narrower panes less frequent commands fold into a
    /// "more" menu (undo/redo stay on ⌘Z / ⇧⌘Z), and only as a last resort does the bar scroll.
    private var formatBar: some View {
        ViewThatFits(in: .horizontal) {
            formatRow(.full)
            formatRow(.compact)
            formatRow(.minimal)
            ScrollView(.horizontal) { formatRow(.minimal) }
                .scrollIndicators(.never)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(MailTheme.Colors.surfaceSubtle)
    }

    private func formatRow(_ density: FormatDensity) -> some View {
        HStack(spacing: 4) {
            if density != .minimal {
                format("arrow.uturn.backward", "撤销", "undo")
                format("arrow.uturn.forward", "重做", "redo")

                toolbarDivider
            }

            Menu {
                ForEach(["Helvetica", "Arial", "Georgia", "Menlo"], id: \.self) { name in
                    Button(name) {
                        font = name
                        draft.editor.command("fontName", value: name)
                    }
                }
            } label: {
                menuChip {
                    Text(font)
                        .font(.system(size: 12, weight: .medium))
                        .lineLimit(1)
                }
            }
            .mailMenuStyle()
            .help("字体")

            Menu {
                ForEach(sizeLabels, id: \.value) { item in
                    Button("\(item.label) pt") {
                        size = item.value
                        draft.editor.command("fontSize", value: item.value)
                    }
                }
            } label: {
                menuChip {
                    Text(sizeLabels.first(where: { $0.value == size })?.label ?? "14")
                        .font(.system(size: 12, weight: .medium))
                        .monospacedDigit()
                }
            }
            .mailMenuStyle()
            .help("字号")

            colorWell("paintbrush.pointed", "文字颜色", selection: $ink) { value in
                draft.editor.command("foreColor", value: cssColor(value))
            }
            colorWell("highlighter", "荧光高亮", selection: $highlight) { value in
                draft.editor.command("hiliteColor", value: cssColor(value))
            }

            toolbarDivider

            format("bold", "粗体", "bold")
            format("italic", "斜体", "italic")
            format("underline", "下划线", "underline")

            toolbarDivider

            if density != .minimal {
                format("list.bullet", "项目列表", "insertUnorderedList")
                format("list.number", "编号列表", "insertOrderedList")
            }

            if density != .full {
                Menu {
                    if density == .minimal {
                        Button("项目列表", systemImage: "list.bullet") { draft.editor.command("insertUnorderedList") }
                        Button("编号列表", systemImage: "list.number") { draft.editor.command("insertOrderedList") }
                        Divider()
                    }
                    Button("减少缩进", systemImage: "decrease.indent") { draft.editor.command("outdent") }
                    Button("增加缩进", systemImage: "increase.indent") { draft.editor.command("indent") }
                    Divider()
                    Button("左对齐", systemImage: "text.alignleft") { draft.editor.command("justifyLeft") }
                    Button("居中对齐", systemImage: "text.aligncenter") { draft.editor.command("justifyCenter") }
                    Button("右对齐", systemImage: "text.alignright") { draft.editor.command("justifyRight") }
                    Divider()
                    Button("插入链接…", systemImage: "link") { linkPrompt = true }
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(Color.primary.opacity(0.78))
                        .frame(width: 26, height: 26)
                        .contentShape(Rectangle())
                }
                .mailMenuStyle()
                .help("更多格式")
                .accessibilityLabel("更多格式")
            } else {
                format("decrease.indent", "减少缩进", "outdent")
                format("increase.indent", "增加缩进", "indent")

                toolbarDivider

                format("text.alignleft", "左对齐", "justifyLeft")
                format("text.aligncenter", "居中对齐", "justifyCenter")
                format("text.alignright", "右对齐", "justifyRight")

                toolbarDivider

                HoverIconButton(label: "插入链接", systemImage: "link", size: 26, iconSize: 13) {
                    linkPrompt = true
                }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 6)
        .fixedSize()
    }

    private func menuChip<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        HStack(spacing: 4) {
            content()
            Image(systemName: "chevron.down")
                .font(.system(size: 8.5, weight: .semibold))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
        }
        .foregroundStyle(.primary)
        .padding(.horizontal, 8)
        .frame(height: 24)
        .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75)
        )
        .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
    }

    private func colorWell(_ icon: String, _ label: String, selection: Binding<Color>, apply: @escaping (Color) -> Void) -> some View {
        HStack(spacing: 3) {
            Image(systemName: icon)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            ColorPicker(label, selection: selection, supportsOpacity: false)
                .labelsHidden()
                .controlSize(.mini)
                .onChange(of: selection.wrappedValue) { _, value in apply(value) }
        }
        .padding(.leading, 4)
        .help(label)
    }

    private var toolbarDivider: some View {
        Divider()
            .frame(height: 16)
            .padding(.horizontal, 4)
    }

    private func format(_ icon: String, _ label: String, _ command: String) -> some View {
        HoverIconButton(label: label, systemImage: icon, size: 26, iconSize: 12.5) {
            draft.editor.command(command)
        }
    }

    // MARK: Attachments & Status Footer

    private var attachmentShelf: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 8) {
                ForEach(draft.input.attachments, id: \.path) { attachment in
                    let visual = AttachmentVisual.icon(for: attachment.filename, mimeType: attachment.mimeType)
                    HStack(spacing: 7) {
                        Image(systemName: visual.symbol)
                            .font(.system(size: 12.5))
                            .foregroundStyle(visual.tint)
                            .accessibilityHidden(true)
                        Text(attachment.filename)
                            .font(.system(size: 12, weight: .medium))
                            .lineLimit(1)
                            .frame(maxWidth: 160, alignment: .leading)
                        Button {
                            draft.input.attachments.removeAll { $0.path == attachment.path }
                            draft.changed()
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.system(size: 12.5))
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("移除附件 \(attachment.filename)")
                        .disabled(draft.busy)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .strokeBorder(MailTheme.Colors.hairline, lineWidth: 0.75)
                    )
                }
            }
            .padding(.horizontal, 18)
            .padding(.vertical, 8)
        }
        .scrollIndicators(.never)
        .background(MailTheme.Colors.surfaceSubtle)
    }

    private var footerStatusBar: some View {
        let isErrorStatus = draft.statusIsError
        return HStack(spacing: 8) {
            Text("拖放文件到编辑区即可添加附件")
                .font(.system(size: 11))
                .foregroundStyle(.tertiary)
            Spacer()
            if draft.busy {
                ProgressView()
                    .controlSize(.mini)
                    .scaleEffect(0.8)
            } else if !draft.status.isEmpty {
                Image(systemName: isErrorStatus ? "exclamationmark.circle.fill" : "checkmark.circle.fill")
                    .font(.system(size: 11))
                    .foregroundStyle(isErrorStatus ? MailTheme.Colors.danger : MailTheme.Colors.success)
                    .accessibilityHidden(true)
            }
            if draft.addingAttachments {
                Text("正在添加附件…")
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            } else if !draft.status.isEmpty {
                Text(draft.status)
                    .font(.system(size: 11.5, weight: isErrorStatus ? .medium : .regular))
                    .foregroundStyle(isErrorStatus ? MailTheme.Colors.danger : .secondary)
            }
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 7)
        .background(MailTheme.Colors.surfaceSubtle)
    }

    private func cssColor(_ color: Color) -> String {
        guard let rgb = NSColor(color).usingColorSpace(.sRGB) else { return "#000000" }
        func channel(_ value: CGFloat) -> Int { Int((min(1, max(0, value)) * 255).rounded()) }
        return String(format: "#%02x%02x%02x", channel(rgb.redComponent), channel(rgb.greenComponent), channel(rgb.blueComponent))
    }

    private func attach() {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = true
        Task {
            if await panel.begin() == .OK { draft.attach(panel.urls) }
        }
    }
}
