import SimpleMailCore
import SwiftUI

struct AccountsSettingsView: View {
    @Environment(AppStore.self) private var store
    @State private var adding = false
    @State private var editing: FfiAccount?
    @State private var removing: FfiAccount?

    var body: some View {
        VStack(alignment: .leading) {
            HStack {
                Text("邮箱账户").font(.headline)
                Spacer()
                Button("添加邮箱", systemImage: "plus") { editing = nil; adding = true }
            }
            .padding([.horizontal, .top], 14)
            List(store.accounts, id: \.id) { account in
                HStack {
                    VStack(alignment: .leading) {
                        HStack(spacing: 6) {
                            Circle().fill(store.accountColors[account.id] ?? .secondary).frame(width: 8, height: 8)
                                .accessibilityHidden(true)
                            Text(account.displayName.isEmpty ? account.email : account.displayName).fontWeight(.semibold)
                        }
                        Text("\(account.email) · \(account.transport == "gmail_api" ? "OAuth2" : "IMAP / SMTP")")
                            .font(.caption).foregroundStyle(.secondary)
                        if let error = store.accountErrors[account.id] { Text(error).foregroundStyle(.orange).font(.caption) }
                    }
                    Spacer()
                    Text(store.proxies.first(where: { $0.id == account.proxyId })?.name ?? "直连").foregroundStyle(.secondary)
                    Text(status(account)).font(.caption).foregroundStyle(.secondary)
                    Button("编辑") { editing = account; adding = true }
                    Button("同步") { store.perform { try await store.engine?.syncAccount(accountId: account.id) } }.disabled(account.syncPaused)
                    Button("移除", role: .destructive) { removing = account }
                }
                .buttonStyle(.borderless).padding(.vertical, 4)
            }
            .overlay { if store.accounts.isEmpty { ContentUnavailableView("尚未添加邮箱", systemImage: "tray") } }
        }
        .sheet(isPresented: $adding) { AddAccountSheet(account: editing) }
        .confirmationDialog("移除本机邮箱账户？", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }), titleVisibility: .visible) {
            Button("移除账户", role: .destructive) {
                if let account = removing {
                    store.perform {
                        defer { store.refresh() }
                        try await store.engine?.removeAccount(accountId: account.id)
                    }
                }
            }
        } message: { Text("此邮箱的本机缓存、草稿及等待发送的邮件会被删除。") }
    }

    private func status(_ account: FfiAccount) -> String {
        if account.syncPaused { return "已暂停" }
        switch store.statuses[account.id] {
        case .syncing: return "同步中"
        case .backingOff: return "正在重试"
        case .authRequired: return "需要授权"
        default: return "待命"
        }
    }
}
