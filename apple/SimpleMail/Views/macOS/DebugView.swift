import SimpleMailCore
import SwiftUI

struct DebugView: View {
    @State private var session = DebugSession()
    @State private var confirmRemove = false

    var body: some View {
        @Bindable var session = session
        Form {
            Section("账户") {
                Picker("连接方式", selection: $session.mode) {
                    ForEach(DebugMode.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                if session.mode == .direct {
                    directFields
                } else {
                    googleFields
                }
            }
            .disabled(session.busy)

            Section("代理") {
                if session.mode == .direct {
                    proxyFields($session.directProxy)
                } else {
                    proxyFields($session.googleProxy)
                }
            }
            .disabled(session.busy)

            Section("邮件操作") {
                HStack {
                    Button("测试连接") { session.run { try await session.testConnections() } }
                    Button("列出文件夹") { session.run { try await session.listFolders() } }
                    Button("拉取最近 50 封") { session.run { try await session.readHeaders() } }
                    Button("给自己发测试邮件") { session.run { try await session.sendTest() } }
                }
                .disabled(session.busy || (session.mode == .google && !session.googleLinked))
                if session.folders.isEmpty {
                    LabeledContent("文件夹", value: "INBOX")
                } else {
                    Picker("文件夹", selection: $session.folderID) {
                        ForEach(session.folders, id: \.id) { folder in
                            Text(folder.name).tag(folder.id)
                        }
                    }
                    .disabled(session.busy)
                }
                if !session.status.isEmpty {
                    Text(session.status)
                        .font(.callout)
                        .textSelection(.enabled)
                        .accessibilityIdentifier("debugStatus")
                }
            }

            if !session.headers.isEmpty {
                Section("邮件头") {
                    ForEach(session.headers, id: \.id) { header in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(header.subject.isEmpty ? "（无主题）" : header.subject)
                            Text([header.from, header.date].filter { !$0.isEmpty }.joined(separator: "  ·  "))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        .textSelection(.enabled)
                    }
                }
            }
        }
        .formStyle(.grouped)
        .frame(minWidth: 660, minHeight: 520)
        .task { await session.loadProfiles() }
        .onChange(of: session.mode) { session.resetResults() }
        .onChange(of: session.providerID) { session.resetResults() }
        .onChange(of: session.email) {
            session.password = ""
            session.resetResults()
        }
        .onChange(of: session.folderID) { session.headers = [] }
        .confirmationDialog("移除此邮箱保存在钥匙串的授权码？", isPresented: $confirmRemove) {
            Button("移除授权码", role: .destructive) { session.run { try session.removeDirectPassword() } }
        }
    }

    private var directFields: some View {
        @Bindable var session = session
        return Group {
            Picker("服务商", selection: $session.providerID) {
                if session.profiles.isEmpty { Text("正在读取服务商…").tag("qq") }
                ForEach(session.profiles, id: \.id) { profile in Text(profile.name).tag(profile.id) }
                Text("其他 IMAP").tag("custom")
            }
            if let profile = session.profiles.first(where: { $0.id == session.providerID }) {
                Text(profile.credentialHint).font(.callout).foregroundStyle(.secondary)
            }
            TextField("邮箱地址", text: $session.email)
                .accessibilityIdentifier("directEmail")
            HStack {
                if session.showPassword {
                    TextField("授权码", text: $session.password)
                        .accessibilityIdentifier("directPassword")
                } else {
                    SecureField("授权码", text: $session.password)
                        .accessibilityIdentifier("directPassword")
                }
                Toggle("显示", isOn: $session.showPassword)
            }
            TextField("显示名称", text: $session.displayName)
            TextField("发件人名称", text: $session.senderName)
            if session.providerID == "custom" {
                endpointFields("IMAP", $session.imap)
                endpointFields("SMTP", $session.smtp)
            }
            HStack {
                Button("存入钥匙串") { session.run { try session.saveDirectPassword() } }
                Button("验证钥匙串读取") { session.run { try session.readDirectPassword() } }
                Button("移除钥匙串授权码") { confirmRemove = true }
            }
        }
    }

    private var googleFields: some View {
        @Bindable var session = session
        return Group {
            LabeledContent("Google Cloud 配置") {
                Text(session.clientID.isEmpty ? "未配置" : "已配置")
                    .foregroundStyle(session.clientID.isEmpty ? Color.orange : Color.green)
            }
            TextField("iOS OAuth Client ID", text: $session.draftClientID)
            LabeledContent("回调地址") {
                Text(session.redirectURI.isEmpty ? "—" : session.redirectURI)
                    .textSelection(.enabled)
            }
            HStack {
                Button("保存配置") { session.run { try session.saveGoogleClient() } }
                    .disabled(session.redirectURI.isEmpty || session.draftClientID.trimmed == session.clientID)
                Button("登录并授权") { session.run { try await session.authorizeGoogle() } }
                    .disabled(session.clientID.isEmpty || session.draftClientID.trimmed != session.clientID)
                Button("验证 refresh token") { session.run { try await session.refreshGoogle() } }
                    .disabled(!session.googleLinked)
            }
            if session.googleLinked {
                LabeledContent("已授权邮箱", value: session.googleEmail)
                timestamp("授权时间", session.authorizedAt)
                timestamp("最近一次刷新成功的时间", session.refreshedAt)
            }
        }
    }

    private func timestamp(_ title: String, _ date: Date?) -> some View {
        LabeledContent(title, value: date?.formatted(date: .abbreviated, time: .standard) ?? "—")
    }

    private func endpointFields(_ title: String, _ endpoint: Binding<Endpoint>) -> some View {
        LabeledContent(title) {
            TextField("服务器", text: endpoint.host)
            TextField("端口", value: endpoint.port, format: .number.grouping(.never))
                .frame(width: 70)
            Picker("加密方式", selection: endpoint.starttls) {
                Text("SSL/TLS").tag(false)
                Text("STARTTLS").tag(true)
            }
            .labelsHidden()
        }
    }

    @ViewBuilder
    private func proxyFields(_ proxy: Binding<DebugProxy>) -> some View {
        Picker("路由", selection: proxy.kind) {
            ForEach(ProxyKind.allCases) { Text($0.rawValue).tag($0) }
        }
        if proxy.wrappedValue.kind == .socks5 || proxy.wrappedValue.kind == .connect {
            TextField("主机:端口", text: proxy.address)
            TextField("代理用户名（可选）", text: proxy.username)
            SecureField("代理密码（可选）", text: proxy.password)
        }
    }
}
