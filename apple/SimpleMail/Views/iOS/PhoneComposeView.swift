import SimpleMailCore
import SwiftUI
import UIKit
import UniformTypeIdentifiers

struct PhoneComposeView: View {
    let engine: SimpleMailEngine
    let accounts: [FfiAccount]
    let queued: (FfiOutboxItem) -> Void
    private let initial: FfiComposeInput
    private let title: String
    private let isResponse: Bool

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var editor = RichEditor()
    @State private var input: FfiComposeInput
    @State private var to: String
    @State private var cc: String
    @State private var bcc: String
    @State private var showsCopies: Bool
    @State private var draftID: Int64?
    @State private var savedInput: FfiComposeInput?
    @State private var saveTask: Task<Void, Never>?
    @State private var busy = false
    @State private var error: String?
    @State private var showingFiles = false
    @State private var confirmingDiscard = false
    @State private var showingLink = false
    @State private var link = ""
    @State private var foreground = Color.primary
    @State private var highlight = MailTheme.Colors.star
    @FocusState private var activeField: RecipientField?

    private enum RecipientField { case to, cc, bcc }

    init(engine: SimpleMailEngine, accounts: [FfiAccount], preferredAccountID: String?, reply: FfiComposeInput? = nil,
         draft: FfiDraft? = nil, queued: @escaping (FfiOutboxItem) -> Void) {
        self.engine = engine
        self.accounts = accounts
        self.queued = queued
        isResponse = reply != nil
        title = draft != nil ? "编辑草稿" : (reply.map { $0.inReplyTo == nil && $0.subject.hasPrefix("Fwd:") ? "转发" : "回复" } ?? "新邮件")
        let account = accounts.first { $0.id == preferredAccountID } ?? accounts.first
        let signature = Self.signature(account)
        let input = draft?.input ?? reply ?? FfiComposeInput(accountId: account?.id ?? "", to: [], cc: [], bcc: [],
            subject: "", bodyHtml: signature.isEmpty ? "" : "<div><br></div><div data-sm-signature=''>\(signature)</div>",
            importance: "normal", inReplyTo: nil, referencesHdr: nil, attachments: [])
        initial = input
        _input = State(initialValue: input)
        _to = State(initialValue: Self.addressText(input.to))
        _cc = State(initialValue: Self.addressText(input.cc))
        _bcc = State(initialValue: Self.addressText(input.bcc))
        _showsCopies = State(initialValue: !input.cc.isEmpty || !input.bcc.isEmpty)
        _draftID = State(initialValue: draft?.id)
        _savedInput = State(initialValue: reply == nil ? input : nil)
    }

    private static func signature(_ account: FfiAccount?) -> String {
        escapeHTML(account?.signatureHtml ?? "").replacingOccurrences(of: "\n", with: "<br>")
    }

    private static func addressText(_ addresses: [FfiAddress]) -> String { addresses.map(\.email).joined(separator: ", ") }

    private var snapshot: FfiComposeInput {
        var updated = input
        updated.to = to == Self.addressText(initial.to) ? initial.to : splitAddresses(to)
        updated.cc = cc == Self.addressText(initial.cc) ? initial.cc : splitAddresses(cc)
        updated.bcc = bcc == Self.addressText(initial.bcc) ? initial.bcc : splitAddresses(bcc)
        return updated
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("发件人", selection: $input.accountId) {
                        ForEach(accounts, id: \.id) { Text($0.email).tag($0.id) }
                    }
                    .pickerStyle(.navigationLink)
                    .disabled(isResponse || draftID != nil)
                    recipientField("收件人", field: .to, text: $to)
                    DisclosureGroup("抄送／密件抄送", isExpanded: $showsCopies) {
                        recipientField("抄送", field: .cc, text: $cc)
                        recipientField("密件抄送", field: .bcc, text: $bcc)
                    }
                    TextField("主题", text: $input.subject)
                    Picker("重要性", selection: $input.importance) {
                        Text("普通").tag("normal")
                        Text("高").tag("high")
                        Text("低").tag("low")
                    }
                }
                Section("正文") {
                    formatBar
                    RichComposeWebView(editor: editor, initialHTML: initial.bodyHtml, changed: { html, _ in input.bodyHtml = html })
                    .frame(minHeight: 250)
                    .listRowInsets(EdgeInsets())
                }
                Section("附件") {
                    Button("添加附件", systemImage: "paperclip") { showingFiles = true }
                    ForEach(input.attachments, id: \.path) { attachment in
                        LabeledContent {
                            Button("移除附件", systemImage: "xmark.circle", role: .destructive) {
                                input.attachments.removeAll { $0.path == attachment.path }
                            }
                            .labelStyle(.iconOnly)
                            .frame(minWidth: 44, minHeight: 44)
                            .accessibilityLabel("移除附件 \(attachment.filename)")
                        } label: {
                            let icon = AttachmentVisual.icon(for: attachment.filename, mimeType: attachment.mimeType)
                            Label(attachment.filename, systemImage: icon.symbol)
                        }
                    }
                }
                if let error { Section { Text(error).foregroundStyle(MailTheme.Colors.danger) } }
                if draftID != nil, error == nil {
                    Label(snapshot == savedInput ? "已保存草稿" : "正在保存草稿", systemImage: "doc.text")
                        .font(.footnote).foregroundStyle(.secondary)
                }
                Button("放弃草稿", role: .destructive) { confirmingDiscard = true }
            }
            .disabled(busy)
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭", action: close).disabled(busy)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("发送", systemImage: "paperplane.fill", action: send)
                        .disabled(busy)
                        .keyboardShortcut(.return, modifiers: .command)
                }
            }
        }
        .interactiveDismissDisabled(busy || snapshot != savedInput)
        .onChange(of: snapshot, initial: true) { _, _ in scheduleSave() }
        .onChange(of: input.accountId) { _, _ in insertSignature() }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active {
                saveTask?.cancel()
                if !busy { _ = persist() }
            }
        }
        .onDisappear { saveTask?.cancel() }
        .confirmationDialog("放弃草稿？", isPresented: $confirmingDiscard, titleVisibility: .visible) {
            Button("放弃草稿", role: .destructive, action: discard)
            Button("取消", role: .cancel) {}
        }
        .alert("插入链接", isPresented: $showingLink) {
            TextField("链接地址", text: $link)
                .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
            Button("插入") {
                let url = link.trimmingCharacters(in: .whitespacesAndNewlines)
                if RichEditor.isAllowedLink(url) { editor.command("createLink", value: url) }
                else { error = "请输入有效的 http、https 或 mailto 链接。" }
            }
            Button("取消", role: .cancel) {}
        }
        .fileImporter(isPresented: $showingFiles, allowedContentTypes: [.data], allowsMultipleSelection: true) { result in
            do {
                for url in try result.get() {
                    do { input.attachments.append(try stageComposeAttachment(url)) }
                    catch { self.error = phoneError(error) }
                }
                _ = persist(clearError: false)
            } catch { self.error = phoneError(error) }
        }
    }

    @ViewBuilder
    private func recipientField(_ title: String, field: RecipientField, text: Binding<String>) -> some View {
        TextField(title, text: text)
            .keyboardType(.emailAddress).textContentType(.emailAddress)
            .textInputAutocapitalization(.never).autocorrectionDisabled()
            .focused($activeField, equals: field)
        if activeField == field {
            let raw = text.wrappedValue
            let split = raw.lastIndex(where: { ",;，；\n".contains($0) }).map { raw.index(after: $0) } ?? raw.startIndex
            let query = raw[split...].trimmingCharacters(in: .whitespacesAndNewlines)
            if query.count >= 2, let contacts = try? engine.autocompleteContacts(query: query, limit: 5) {
                ForEach(contacts.filter { $0.email.caseInsensitiveCompare(query) != .orderedSame }, id: \.email) { contact in
                    Button {
                        text.wrappedValue = (split == raw.startIndex ? "" : String(raw[..<split]) + " ") + contact.email + ", "
                    } label: {
                        Label(contact.displayName.isEmpty ? contact.email : "\(contact.displayName) · \(contact.email)",
                              systemImage: "person.crop.circle")
                    }
                }
            }
        }
    }

    private var formatBar: some View {
        ScrollView(.horizontal) {
            HStack(spacing: MailTheme.Spacing.xs) {
                format("撤销", "arrow.uturn.backward", "undo").labelStyle(.iconOnly)
                format("重做", "arrow.uturn.forward", "redo").labelStyle(.iconOnly)
                Divider().frame(height: 20)
                format("粗体", "bold", "bold").labelStyle(.iconOnly)
                format("斜体", "italic", "italic").labelStyle(.iconOnly)
                format("下划线", "underline", "underline").labelStyle(.iconOnly)
                Menu("字体和段落", systemImage: "textformat") {
                    Menu("字体") {
                        ForEach(["Helvetica", "Georgia", "Menlo"], id: \.self) { name in
                            Button(name) { editor.command("fontName", value: name) }
                        }
                    }
                    Menu("字号") {
                        ForEach(Array(["小", "普通", "大", "特大"].enumerated()), id: \.offset) { index, label in
                            Button(label) { editor.command("fontSize", value: String(index + 2)) }
                        }
                    }
                    format("项目列表", "list.bullet", "insertUnorderedList")
                    format("编号列表", "list.number", "insertOrderedList")
                    format("增加缩进", "increase.indent", "indent")
                    format("减少缩进", "decrease.indent", "outdent")
                    format("左对齐", "text.alignleft", "justifyLeft")
                    format("居中对齐", "text.aligncenter", "justifyCenter")
                    format("右对齐", "text.alignright", "justifyRight")
                }
                .labelStyle(.iconOnly).frame(minWidth: 44, minHeight: 44)
                Button("插入链接", systemImage: "link") { link = ""; showingLink = true }
                    .labelStyle(.iconOnly).frame(minWidth: 44, minHeight: 44)
                Button("插入签名", systemImage: "signature", action: insertSignature)
                    .labelStyle(.iconOnly).frame(minWidth: 44, minHeight: 44)
                ColorPicker("文字颜色", selection: $foreground, supportsOpacity: false)
                    .labelsHidden().frame(minWidth: 44, minHeight: 44).accessibilityLabel("文字颜色")
                    .onChange(of: foreground) { _, color in setColor(color, command: "foreColor") }
                ColorPicker("高亮颜色", selection: $highlight, supportsOpacity: false)
                    .labelsHidden().frame(minWidth: 44, minHeight: 44).accessibilityLabel("高亮颜色")
                    .onChange(of: highlight) { _, color in setColor(color, command: "hiliteColor") }
            }
            .buttonStyle(.borderless)
        }
    }

    private func format(_ label: String, _ icon: String, _ command: String) -> some View {
        Button { editor.command(command) } label: {
            Label(label, systemImage: icon)
                .frame(minWidth: 44, minHeight: 44)
                .contentShape(Rectangle())
        }
    }

    private func setColor(_ color: Color, command: String) {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        guard UIColor(color).getRed(&r, green: &g, blue: &b, alpha: &a) else { return }
        editor.command(command, value: String(format: "#%02X%02X%02X", Int(r * 255), Int(g * 255), Int(b * 255)))
    }

    private func insertSignature() {
        editor.signature(Self.signature(accounts.first { $0.id == input.accountId }))
    }

    private func scheduleSave() {
        saveTask?.cancel()
        guard !busy, snapshot != savedInput else { return }
        saveTask = Task {
            do { try await Task.sleep(for: .milliseconds(1500)) } catch { return }
            _ = persist()
        }
    }

    @discardableResult
    private func persist(clearError: Bool = true) -> Bool {
        let snapshot = snapshot
        guard snapshot != savedInput else { return true }
        do {
            draftID = try engine.saveDraft(draftId: draftID, input: snapshot).id
            savedInput = snapshot
            if clearError { error = nil }
            return true
        } catch {
            self.error = "草稿未保存。\(phoneError(error))"
            return false
        }
    }

    private func confirmLatestHTML(_ action: @escaping () async -> Void) {
        guard !busy else { return }
        saveTask?.cancel()
        busy = true
        Task {
            defer { busy = false }
            if let latest = await editor.currentHTML() { input.bodyHtml = latest }
            await action()
        }
    }

    private func send() {
        let recipients = snapshot.to + snapshot.cc + snapshot.bcc
        guard !recipients.isEmpty, recipients.allSatisfy({ validEmail($0.email) }) else {
            error = "请填写有效的收件人邮箱。"
            return
        }
        confirmLatestHTML {
            guard persist() else { return }
            error = nil
            do {
                let item = try await engine.sendMessage(draftId: draftID, input: snapshot)
                queued(item)
                dismiss()
            } catch { self.error = phoneError(error) }
        }
    }

    private func close() {
        confirmLatestHTML {
            guard persist() else { return }
            if let draftID {
                Task { try? await engine.flushDraft(draftId: draftID) }
            }
            dismiss()
        }
    }

    private func discard() {
        guard !busy else { return }
        saveTask?.cancel()
        guard let draftID else { dismiss(); return }
        busy = true
        Task {
            defer { busy = false }
            do {
                try await engine.discardDraft(draftId: draftID)
                dismiss()
            } catch { self.error = phoneError(error) }
        }
    }
}
