import SwiftUI

struct AgentRequest: Decodable {
    var session: UUID?
    let command: String
    let account, query, cursor, body, subject: String?
    let id, folder, attachment: Int64?
    let unread, remote: Bool?
    let limit: UInt32?
    let to: [String]?
}

@MainActor @Observable
final class AgentAccess {
    private var socket: AgentSocket?
    private var session = UUID()
    private(set) var error: String?
    var enabled: Bool { socket != nil }
    var accounts: Set<String> = []
    var attachments = false
    var drafts = false
    var organize = false
    var trash = false

    func start(_ store: AppStore) {
        guard !enabled else { return }
        error = nil
        let session = self.session
        do {
            socket = try AgentSocket(path: NSHomeDirectory() + "/agent.sock") { [weak self, weak store] data in
                guard let self, self.session == session, let store else { return Data() }
                return await self.respond(data, store: store)
            }
        } catch {
            self.error = error.localizedDescription
        }
    }

    func stop() {
        session = UUID()
        socket = nil
        accounts.removeAll()
        attachments = false
        drafts = false
        organize = false
        trash = false
    }

    func authorize(_ r: AgentRequest) throws {
        guard enabled, r.session == session, let account = r.account, accounts.contains(account) else {
            throw AppError("请在 SimpleMail 设置中授权此邮箱")
        }
        let allowed = switch r.command {
        case "folders", "list", "search", "thread", "read": true
        case "attachment": attachments
        case "draft-list", "draft-get", "outbox": true
        case "draft-create", "draft-send", "reply": drafts
        case "mark-read", "mark-unread", "star", "unstar", "move", "archive": organize
        case "trash": trash
        default: false
        }
        guard allowed else { throw AppError("未授权此操作") }
    }

    private func respond(_ data: Data, store: AppStore) async -> Data {
        do {
            guard enabled, store.engine != nil else { throw AppError("Agent 服务未就绪") }
            var request = try JSONDecoder().decode(AgentRequest.self, from: data)
            request.session = session
            let result: [String: Any]
            if request.command == "accounts" {
                result = ["items": store.accounts.filter { accounts.contains($0.id) }.map {
                    ["id": $0.id, "email": $0.email, "name": $0.displayName]
                }]
            } else {
                try authorize(request)
                guard let account = store.accounts.first(where: { $0.id == request.account }) else {
                    throw AppError("邮箱不可用")
                }
                result = try await store.agentAction(request, account: account)
                try authorize(request)
            }
            return try JSONSerialization.data(withJSONObject: result, options: .withoutEscapingSlashes)
        } catch {
            let reason = (error as? AppError)?.errorDescription ?? "请求无效或邮件操作失败，请检查 SimpleMail"
            return (try? JSONSerialization.data(withJSONObject: ["error": reason])) ?? Data()
        }
    }
}

struct AgentSettingsView: View {
    @Environment(AppStore.self) private var store

    var body: some View {
        @Bindable var access = store.agentAccess
        Form {
            Section {
                Toggle("允许本机 CLI 访问 SimpleMail", isOn: Binding(
                    get: { access.enabled },
                    set: { if $0 { access.start(store) } else { access.stop() } }
                ))
                if let error = access.error { Text(error).foregroundStyle(.red) }
            } footer: {
                Text("包括 Codex 在内，当前 macOS 用户下的本地程序均可使用此接口。仅授权可信环境，关闭接口或退出 SimpleMail 会清除授权。")
            }
            if access.enabled {
                Section("允许读取的邮箱（包括草稿和发件箱）") {
                    if store.accounts.isEmpty { Text("请先添加邮箱").foregroundStyle(.secondary) }
                    ForEach(store.accounts, id: \.id) { account in
                        Toggle(account.email, isOn: Binding(
                            get: { access.accounts.contains(account.id) },
                            set: { if $0 { access.accounts.insert(account.id) } else { access.accounts.remove(account.id) } }
                        ))
                    }
                }
                Section {
                    Toggle("下载附件", isOn: $access.attachments)
                    Toggle("创建草稿和回复，打开草稿待确认", isOn: $access.drafts)
                    Toggle("标记已读或未读、星标、归档和移动", isOn: $access.organize)
                    Toggle("移到废纸篓", isOn: $access.trash)
                } header: {
                    Text("额外权限 · 适用于以上邮箱")
                } footer: {
                    Text("草稿可同步至邮件服务器。发送前请在撰写窗口核对发件账号、收件人和正文，再手动发送。")
                }
            }
        }
        .formStyle(.grouped)
    }
}
