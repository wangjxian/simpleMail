import SimpleMailCore
import SwiftUI

struct PhoneComposeView: View {
    let engine: SimpleMailEngine
    let accounts: [FfiAccount]
    let queued: (FfiOutboxItem) -> Void
    private let initial: FfiComposeInput
    private let title: String
    private let isReply: Bool

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var accountID: String
    @State private var recipient: String
    @State private var subject: String
    @State private var text: String
    @State private var draftID: Int64?
    @State private var savedInput: FfiComposeInput?
    @State private var saveTask: Task<Void, Never>?
    @State private var busy = false
    @State private var error: String?
    @State private var confirmingDiscard = false

    init(engine: SimpleMailEngine, accounts: [FfiAccount], preferredAccountID: String?, reply: FfiComposeInput? = nil,
         draft: FfiDraft? = nil, queued: @escaping (FfiOutboxItem) -> Void) {
        self.engine = engine
        self.accounts = accounts
        self.queued = queued
        isReply = reply != nil
        title = draft != nil ? "编辑草稿" : (reply != nil ? "回复" : "新邮件")
        let account = accounts.first { $0.id == preferredAccountID } ?? accounts.first
        let input = draft?.input ?? reply ?? FfiComposeInput(accountId: account?.id ?? "", to: [], cc: [], bcc: [],
            subject: "", bodyHtml: "", importance: "normal", inReplyTo: nil, referencesHdr: nil, attachments: [])
        initial = input
        _accountID = State(initialValue: input.accountId)
        _recipient = State(initialValue: input.to.map(\.email).joined(separator: ", "))
        _subject = State(initialValue: input.subject)
        _text = State(initialValue: phoneDraftText(input.bodyHtml))
        _draftID = State(initialValue: draft?.id)
        _savedInput = State(initialValue: reply == nil ? input : nil)
    }

    private var snapshot: FfiComposeInput {
        var input = initial
        input.accountId = accountID
        if recipient != initial.to.map(\.email).joined(separator: ", ") {
            input.to = splitAddresses(recipient)
        }
        input.subject = subject
        if text != phoneDraftText(initial.bodyHtml) { input.bodyHtml = phoneBodyHTML(text) }
        return input
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("发件人", selection: $accountID) {
                        ForEach(accounts, id: \.id) { Text($0.email).tag($0.id) }
                    }
                    .disabled(isReply || draftID != nil)
                    TextField("收件人邮箱", text: $recipient)
                        .keyboardType(.emailAddress).textContentType(.emailAddress)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                    Button("发给自己") { recipient = accounts.first { $0.id == accountID }?.email ?? "" }
                    if !initial.cc.isEmpty { LabeledContent("抄送", value: initial.cc.map(\.email).joined(separator: ", ")) }
                    if !initial.bcc.isEmpty { LabeledContent("密送", value: initial.bcc.map(\.email).joined(separator: ", ")) }
                    TextField("主题", text: $subject)
                }
                .disabled(busy)
                Section("正文") {
                    TextEditor(text: $text).frame(minHeight: 160).accessibilityLabel("正文").disabled(busy)
                }
                if let error { Section("草稿与发送") { Text(error).font(.callout) } }
                if busy { ProgressView("正在加入发件箱…") }
                if draftID != nil || snapshot != savedInput {
                    Section {
                        if draftID != nil && snapshot == savedInput { Text("已保存草稿").foregroundStyle(.secondary) }
                        Button("放弃草稿", role: .destructive) { confirmingDiscard = true }.disabled(busy)
                    }
                }
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭", action: close).disabled(busy)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("发送", action: send).disabled(busy)
                }
            }
        }
        .interactiveDismissDisabled(busy || snapshot != savedInput)
        .onChange(of: snapshot, initial: true) { _, _ in scheduleSave() }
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
    private func persist() -> Bool {
        let input = snapshot
        guard input != savedInput else { return true }
        if draftID == nil && input.to.isEmpty && input.subject.isEmpty && input.bodyHtml.isEmpty {
            savedInput = input
            return true
        }
        do {
            draftID = try engine.saveDraft(draftId: draftID, input: input).id
            savedInput = input
            error = nil
            return true
        } catch {
            self.error = "草稿未保存。\(phoneError(error))"
            return false
        }
    }

    private func send() {
        guard !busy else { return }
        let input = snapshot
        guard !input.to.isEmpty, (input.to + input.cc + input.bcc).allSatisfy({ validEmail($0.email) }) else {
            error = "请填写有效的收件人邮箱。"
            return
        }
        saveTask?.cancel()
        guard persist() else { return }
        busy = true
        error = nil
        Task {
            defer { busy = false }
            do {
                let item = try await engine.sendMessage(draftId: draftID, input: input)
                queued(item)
                dismiss()
            } catch { self.error = phoneError(error) }
        }
    }

    private func close() {
        saveTask?.cancel()
        if !busy, persist() { dismiss() }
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

func phoneBodyHTML(_ text: String) -> String {
    escapeHTML(text).replacingOccurrences(of: "\n", with: "<br>")
}

private func phoneDraftText(_ html: String) -> String {
    html.replacingOccurrences(of: "<br>", with: "\n")
        .replacingOccurrences(of: "&quot;", with: "\"")
        .replacingOccurrences(of: "&gt;", with: ">")
        .replacingOccurrences(of: "&lt;", with: "<")
        .replacingOccurrences(of: "&amp;", with: "&")
}
