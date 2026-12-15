import SwiftUI

struct AccountSyncView: View {
    let sync: AccountSync
    let authorize: (SyncedAccount) -> Void
    @State private var removal: AccountSync.Action?

    @ViewBuilder private func removePassword(_ item: SharedItem, _ label: String) -> some View {
        if let notice = sync.revocationNotice(item) {
            Text(notice).foregroundStyle(.orange)
        }
        Button(label, role: .destructive) { removal = .forget(item) }
    }

    var body: some View {
        Form {
            Section {
                Toggle("同步邮箱账号配置", isOn: Binding(get: { sync.enabled }, set: sync.setEnabled))
                    .disabled(!sync.available)
                Text(sync.status).foregroundStyle(.secondary)
                if sync.hasRevocations {
                    Text("仍有共享授权码尚未撤销。请使用原 iCloud 账号，开启同步和钥匙串后重试。")
                        .foregroundStyle(.orange)
                }
                if sync.enabled {
                    Button("立即同步 / 重试") { sync.request() }.disabled(sync.busy)
                    Toggle("允许使用 iCloud 钥匙串", isOn: Binding(get: { sync.sharing }, set: sync.setSharing))
                        .disabled(!sync.sharing && (sync.busy || !sync.verified))
                }
            } footer: {
                Text("在同一 iCloud 账号的设备间合并地址、服务商、服务器、名称和颜色。删除同步配置会保留其他设备上的本机邮箱。授权码需逐个共享，关闭开关会保留已有副本。Google 登录和自定义服务器请在本机授权。")
            }
            ForEach(sync.isolated) { value in
                Section(value.email) {
                    Text("服务器设置无效，该账号暂停配置同步。请在邮箱设置中修正服务器或移除该邮箱。")
                    if sync.remote(value.id) != nil {
                        Button("删除同步配置", role: .destructive) { removal = .delete(value.id) }
                    }
                }.disabled(sync.busy)
            }
            ForEach(sync.pending) { value in
                Section(value.email) {
                    Text("等待本机授权")
                    Text(value.connectionDescription(sync.profiles))
                    Button("在本机授权") { authorize(value) }
                    if value.shareable && sync.sharing {
                        Button("用共享授权码添加（初始暂停）") { sync.request(.retrieve(value.id)) }
                        if let item = sync.sharedItem(value.id) {
                            removePassword(item, "移除共享授权码")
                        }
                    }
                    Button("删除同步配置", role: .destructive) { removal = .delete(value.id) }
                }.disabled(sync.busy)
            }
            ForEach(sync.linked) { local in
                Section(local.email) {
                    if let other = sync.remote(local.id) {
                        if !local.matchesConnection(other) {
                            Text("连接不同，已保留本机连接和凭据。")
                            Text("本机").bold()
                            Text(local.connectionDescription(sync.profiles))
                            Text("iCloud").bold()
                            Text(other.connectionDescription(sync.profiles))
                            if local.profile == "custom" && other.profile == "custom" {
                                Text("如需修改本机服务器，请先核实来源，再到邮箱设置手动编辑端口和加密方式。")
                            } else {
                                Text("编辑已有邮箱无法更换服务商或登录方式。可继续使用本机连接。")
                            }
                            Text("如需以本机为准，请先删除同步配置，再选择“重新共享配置”。其他设备的本机连接不会改变。")
                        } else if local.shareable && sync.sharing {
                            if sync.unverifiedPresets.contains(local.id) {
                                Text(local.connectionDescription(sync.profiles))
                                Text(presetVerificationNotice).foregroundStyle(.orange)
                            } else {
                                Button("共享此邮箱授权码") { sync.request(.share(local.id)) }
                            }
                        }
                        if let item = sync.sharedItem(local.id) {
                            removePassword(item, "移除云端连接的共享授权码")
                        }
                        Button("删除同步配置", role: .destructive) { removal = .delete(local.id) }
                    } else {
                        Text("云端配置已删除，邮箱仅保留在本机。")
                        Button("重新共享配置") { sync.request(.publish(local.id)) }
                    }
                }.disabled(sync.busy)
            }
            if !sync.retired.isEmpty {
                Section("已删除或变更的连接") {
                    ForEach(sync.retired, id: \.self) { item in
                        removePassword(item, "移除旧共享副本 · \(item.email) · \(item.profile) · 第 \(item.generation / 2 + 1) 版")
                    }
                }.disabled(sync.busy)
            }
        }
        .formStyle(.grouped)
        .confirmationDialog("确认从所有设备移除此共享项？本机邮箱及本机凭据将保留。", isPresented: Binding(
            get: { removal != nil }, set: { if !$0 { removal = nil } }
        ), titleVisibility: .visible, presenting: removal) { action in
            Button("确认移除", role: .destructive) { sync.request(action) }
        }
    }
}
