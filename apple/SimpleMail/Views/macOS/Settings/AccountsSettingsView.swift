import SimpleMailCore
import SwiftUI

struct AccountsSettingsView: View {
    @Environment(AppStore.self) private var store
    @State private var adding = false
    @State private var editing: FfiAccount?
    @State private var removing: FfiAccount?
    @State private var syncing = false
    @State private var pending: SyncedAccount?
    @State private var backingUp = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .center, spacing: 12) {
                VStack(alignment: .leading, spacing: 3) {
                    Text("邮箱管理")
                        .font(.system(size: 18, weight: .bold))
                    Text("用授权码直连或 OAuth2 授权接入邮箱，已读、星标与归档操作自动写回服务器")
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button("iCloud 同步") { syncing = true }.disabled(store.engine == nil)
                Button("账号备份") { backingUp = true }.disabled(store.engine == nil)
                Button {
                    editing = nil
                    adding = true
                } label: {
                    Label("添加邮箱", systemImage: "plus")
                        .font(.system(size: 12.5, weight: .semibold))
                }
                .buttonStyle(.borderedProminent)
            }
            .padding(.horizontal, 22)
            .padding(.top, 20)
            .padding(.bottom, 16)

            Divider()
                .overlay(MailTheme.Colors.hairline)

            if store.accounts.isEmpty {
                MailEmptyState(
                    icon: "tray",
                    title: "尚未添加邮箱",
                    subtitle: "点击右上角「添加邮箱」接入你的第一个收件箱"
                ) {
                    Button("添加第一个邮箱") {
                        editing = nil
                        adding = true
                    }
                    .buttonStyle(.borderedProminent)
                }
            } else {
                ScrollView {
                    LazyVStack(spacing: 10) {
                        ForEach(store.accounts, id: \.id) { account in
                            accountCard(account)
                        }
                    }
                    .padding(20)
                }
            }
        }
        .background(MailTheme.Colors.surfaceCanvas)
        .sheet(isPresented: $adding) { AddAccountSheet(account: editing) }
        .sheet(isPresented: $syncing) {
            VStack {
                AccountSyncView(sync: store.accountSync) { pending = $0 }
                Button("完成") { syncing = false }.padding()
            }
            .frame(width: 530, height: 520)
            .onChange(of: store.accountSync.verified) { _, verified in if !verified { pending = nil } }
            .sheet(item: $pending) { AddAccountSheet(account: nil, suggested: $0) }
        }
        .sheet(isPresented: $backingUp) {
            if let engine = store.engine {
                AccountBackupView(engine: engine, canExport: !store.accounts.isEmpty) { store.refresh() }
            }
        }
        .confirmationDialog(
            "移除本机邮箱账户？",
            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
            titleVisibility: .visible
        ) {
            Button("移除账户", role: .destructive) {
                if let account = removing {
                    store.perform {
                        defer { store.refresh() }
                        try await store.engine?.removeAccount(accountId: account.id)
                    }
                }
            }
        } message: {
            Text("此邮箱的本机缓存、草稿及等待发送的邮件会被删除。启用配置同步后，云端配置也会移除，其他设备的本机邮件将保留。")
        }
    }

    private func accountCard(_ account: FfiAccount) -> some View {
        let color = store.accountColors[account.id] ?? MailTheme.Colors.accent
        let proxyName = store.proxies.first(where: { $0.id == account.proxyId })?.name ?? "直连"
        let info = statusMeta(account)
        let badgeID = account.transport == "gmail_api" ? "google-oauth" : account.profileId

        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 12) {
                ProviderBadge(id: badgeID, size: 36)
                    .overlay(alignment: .bottomTrailing) {
                        Circle()
                            .fill(color)
                            .strokeBorder(MailTheme.Colors.surfaceElevated, lineWidth: 1.5)
                            .frame(width: 10, height: 10)
                            .accessibilityHidden(true)
                    }

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 7) {
                        Text(account.displayName.isEmpty ? account.email : account.displayName)
                            .font(.system(size: 14, weight: .semibold))
                            .lineLimit(1)
                        Text(account.transport == "gmail_api" ? "OAuth2" : "IMAP / SMTP")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(MailTheme.Colors.surfaceMuted, in: Capsule())
                    }
                    Text(account.email)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Picker("存档", selection: Binding(get: { account.archiveMode == "disabled" ? "disabled" : "auto" }, set: {
                        store.setArchiveMode($0, accountID: account.id)
                    })) {
                        Text("自动").tag("auto")
                        Text("禁用").tag("disabled")
                    }
                    .controlSize(.small)
                    .fixedSize()
                }

                Spacer(minLength: 8)

                HStack(spacing: 8) {
                    Label(proxyName, systemImage: account.proxyId == nil ? "bolt.horizontal" : "network")
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3.5)
                        .background(MailTheme.Colors.surfaceMuted, in: Capsule())

                    HStack(spacing: 4) {
                        if store.statuses[account.id] == .syncing && !account.syncPaused {
                            ProgressView().controlSize(.mini).scaleEffect(0.68)
                        } else {
                            Circle()
                                .fill(info.color)
                                .frame(width: 6, height: 6)
                                .accessibilityHidden(true)
                        }
                        Text(info.text)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(info.color)
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3.5)
                    .background(info.color.opacity(0.11), in: Capsule())
                }

                Divider()
                    .frame(height: 18)

                HStack(spacing: 4) {
                    HoverIconButton(label: "立即同步", systemImage: "arrow.clockwise") {
                        store.perform { try await store.engine?.syncAccount(accountId: account.id) }
                    }
                    .disabled(account.syncPaused || store.statuses[account.id] == .syncing)

                    HoverIconButton(label: "编辑账户", systemImage: "pencil") {
                        editing = account
                        adding = true
                    }

                    HoverIconButton(label: "移除账户", systemImage: "trash", hoverTint: MailTheme.Colors.danger) {
                        removing = account
                    }
                }
            }

            if let pending = store.pendingSync[account.id] {
                HStack {
                    Text("\(pending.count) 项待同步" + (pending.reason.map { " · \($0)" } ?? ""))
                        .foregroundStyle(pending.reason == nil ? Color.secondary : MailTheme.Colors.warning)
                    Spacer()
                    if pending.reason != nil && !account.syncPaused {
                        Button("立即重试") { store.retryPending(account) }
                    }
                }
                .font(.caption)
            }

            if let error = store.accountErrors[account.id] {
                HStack(spacing: 7) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 11.5))
                        .foregroundStyle(MailTheme.Colors.warning)
                        .accessibilityHidden(true)
                    Text(error)
                        .font(.system(size: 12))
                        .foregroundStyle(MailTheme.Colors.warning)
                        .lineLimit(2)
                    Spacer()
                    Button("重新授权") {
                        editing = account
                        adding = true
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(MailTheme.Colors.warningSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
        }
        .padding(14)
        .background(MailTheme.Colors.surfaceElevated, in: RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: MailTheme.Radius.md, style: .continuous)
                .strokeBorder(MailTheme.Colors.hairline, lineWidth: 1)
        )
    }

    private func statusMeta(_ account: FfiAccount) -> (text: String, color: Color) {
        if account.syncPaused { return ("已暂停", .secondary) }
        switch store.statuses[account.id] {
        case .syncing: return ("同步中", MailTheme.Colors.accent)
        case .backingOff: return ("正在重试", MailTheme.Colors.warning)
        case .authRequired: return ("需要授权", MailTheme.Colors.warning)
        default:
            if let pending = store.pendingSync[account.id] {
                return pending.reason == nil ? ("待同步", .secondary) : ("写回失败", MailTheme.Colors.warning)
            }
            return ("待命", MailTheme.Colors.success)
        }
    }
}
