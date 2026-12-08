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
    @State private var ink = Color.black
    @State private var highlight = Color.yellow

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Button("发送", systemImage: "paperplane.fill") { draft.send(finish: finish) }
                    .buttonStyle(.borderedProminent)
                Button("放弃", systemImage: "trash") { confirmDiscard = true }
                Button("附加", systemImage: "paperclip", action: attach)
                Button("签名", systemImage: "signature") { draft.insertSignature() }
                Spacer()
                if let popOut {
                    Button("弹出窗口", systemImage: "arrow.up.right.square", action: popOut)
                        .labelStyle(.iconOnly)
                }
                Button("保存并关闭", systemImage: "xmark") {
                    if draft.close() { finish() }
                }
                .labelStyle(.iconOnly)
            }
            .padding(12)
            .disabled(draft.busy)
            Divider()
            Grid(alignment: .leading, horizontalSpacing: 10, verticalSpacing: 8) {
                GridRow {
                    LabeledContent("从") {
                        Picker("发件账户", selection: $draft.input.accountId) {
                            ForEach(draft.store.accounts, id: \.id) { Text($0.email).tag($0.id) }
                        }
                        .labelsHidden()
                        .onChange(of: draft.input.accountId) { _, _ in draft.accountChanged() }
                    }
                }
                GridRow {
                    RecipientTokenField(title: "到", addresses: $draft.input.to, engine: draft.store.engine, entry: $draft.toEntry)
                    Button("抄送 / 密送") { showCopies.toggle() }.buttonStyle(.link)
                }
                if showCopies || !draft.input.cc.isEmpty || !draft.input.bcc.isEmpty {
                    GridRow { RecipientTokenField(title: "抄送", addresses: $draft.input.cc, engine: draft.store.engine, entry: $draft.ccEntry) }
                    GridRow { RecipientTokenField(title: "密件抄送", addresses: $draft.input.bcc, engine: draft.store.engine, entry: $draft.bccEntry) }
                }
                GridRow {
                    LabeledContent("主题") { TextField("邮件主题", text: $draft.input.subject).textFieldStyle(.plain) }
                    Picker("重要性", selection: $draft.input.importance) {
                        Text("普通").tag("normal")
                        Text("高").tag("high")
                        Text("低").tag("low")
                    }
                    .fixedSize()
                }
            }
            .padding(12)
            Divider()
            formatBar
            Divider()
            RichComposeWebView(editor: draft.editor, initialHTML: draft.input.bodyHtml, changed: { html in
                if html != draft.input.bodyHtml { draft.input.bodyHtml = html; draft.changed() }
            }, attach: draft.attach)
            .frame(minHeight: 160)
            if !draft.input.attachments.isEmpty {
                ScrollView(.horizontal) {
                    HStack {
                        ForEach(draft.input.attachments, id: \.path) { attachment in
                            HStack {
                                Label(attachment.filename, systemImage: "paperclip")
                                Button {
                                    draft.input.attachments.removeAll { $0.path == attachment.path }
                                    draft.changed()
                                } label: { Image(systemName: "xmark") }
                                    .buttonStyle(.plain).accessibilityLabel("移除附件")
                            }
                            .padding(6).background(.quaternary, in: Capsule())
                        }
                    }
                    .padding(8)
                }
            }
            HStack {
                Spacer()
                if draft.busy { ProgressView().controlSize(.small) }
                Text(draft.status).font(.caption).foregroundStyle(.secondary)
            }
            .padding(8)
        }
        .dropDestination(for: URL.self, action: { urls, _ in
            let files = urls.filter(\.isFileURL)
            draft.attach(files)
            return !files.isEmpty
        }, isTargeted: { _ in })
        .onChange(of: draft.input.to) { _, _ in draft.changed() }
        .onChange(of: draft.input.cc) { _, _ in draft.changed() }
        .onChange(of: draft.input.bcc) { _, _ in draft.changed() }
        .onChange(of: draft.toEntry) { _, _ in draft.changed() }
        .onChange(of: draft.ccEntry) { _, _ in draft.changed() }
        .onChange(of: draft.bccEntry) { _, _ in draft.changed() }
        .onChange(of: draft.input.subject) { _, _ in draft.changed() }
        .onChange(of: draft.input.importance) { _, _ in draft.changed() }
        .focusedSceneValue(\.sendCompose, { draft.send(finish: finish) })
        .confirmationDialog("放弃草稿？", isPresented: $confirmDiscard) {
            Button("放弃草稿", role: .destructive) { draft.discard(finish: finish) }
        }
        .alert("插入链接", isPresented: $linkPrompt) {
            TextField("https://", text: $link)
            Button("插入") { draft.editor.command("createLink", value: link); link = "" }
            Button("取消", role: .cancel) {}
        }
    }

    private var formatBar: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 8) {
                format("arrow.uturn.backward", "撤销", "undo")
                format("arrow.uturn.forward", "重做", "redo")
                Divider()
                Picker("字体", selection: $font) {
                    ForEach(["Helvetica", "Arial", "Georgia", "Menlo"], id: \.self) { Text($0) }
                }
                .labelsHidden().fixedSize()
                .onChange(of: font) { _, value in draft.editor.command("fontName", value: value) }
                Picker("字号", selection: $size) {
                    ForEach(["1", "2", "3", "4", "5", "6", "7"], id: \.self) { Text($0) }
                }
                .labelsHidden().fixedSize()
                .onChange(of: size) { _, value in draft.editor.command("fontSize", value: value) }
                ColorPicker("文字颜色", selection: $ink, supportsOpacity: false).labelsHidden()
                    .onChange(of: ink) { _, value in draft.editor.command("foreColor", value: cssColor(value)) }
                ColorPicker("荧光高亮", selection: $highlight, supportsOpacity: false).labelsHidden()
                    .onChange(of: highlight) { _, value in draft.editor.command("hiliteColor", value: cssColor(value)) }
                Divider()
                format("bold", "粗体", "bold")
                format("italic", "斜体", "italic")
                format("underline", "下划线", "underline")
                format("list.bullet", "项目列表", "insertUnorderedList")
                format("list.number", "编号列表", "insertOrderedList")
                format("decrease.indent", "减少缩进", "outdent")
                format("increase.indent", "增加缩进", "indent")
                format("text.alignleft", "左对齐", "justifyLeft")
                format("text.aligncenter", "居中", "justifyCenter")
                format("text.alignright", "右对齐", "justifyRight")
                Button("插入链接", systemImage: "link") { linkPrompt = true }.labelStyle(.iconOnly)
            }
            .buttonStyle(.borderless)
            .padding(9)
            .fixedSize(horizontal: true, vertical: false)
        }
    }

    private func format(_ icon: String, _ label: String, _ command: String) -> some View {
        Button(label, systemImage: icon) { draft.editor.command(command) }.labelStyle(.iconOnly).help(label)
    }

    private func cssColor(_ color: Color) -> String {
        guard let rgb = NSColor(color).usingColorSpace(.sRGB) else { return "#000000" }
        return String(format: "#%02x%02x%02x", Int(rgb.redComponent * 255), Int(rgb.greenComponent * 255), Int(rgb.blueComponent * 255))
    }

    private func attach() {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = true
        if panel.runModal() == .OK { draft.attach(panel.urls) }
    }
}
