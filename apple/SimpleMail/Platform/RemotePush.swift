import CryptoKit
import Foundation
import SimpleMailCore
import SwiftUI
import UserNotifications
#if os(iOS)
import UIKit
#endif

struct PushEnvelope: Hashable, Sendable {
    let account: String
    let message: String
    let environment: String

    static func validKey(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    init?(_ info: [AnyHashable: Any]) {
        guard let account = info["account"] as? String, Self.validKey(account),
              let message = info["message"] as? String, Self.validKey(message),
              let environment = info["environment"] as? String, ["development", "production"].contains(environment),
              info["accountId"] == nil, info["messageId"] == nil, info["outbox"] == nil else { return nil }
        self.account = account
        self.message = message
        self.environment = environment
    }
}

struct PushConfiguration: Codable, Equatable, Sendable {
    static let storageKey = "notification:push:v1"

    static func decode(_ raw: String) -> Self? {
        try? JSONDecoder().decode(Self.self, from: Data(raw.utf8))
    }

    let localID: String
    let owner: String
    let namespace: String
    let server: String
    let credential: String
    let environment: String
    let forwarding: Bool

    var endpoint: URL? {
        guard let url = URL(string: server), url.scheme == "https", url.host != nil,
              url.user == nil, url.password == nil, url.query == nil, url.fragment == nil,
              url.path.isEmpty || url.path == "/" else { return nil }
        return url.appendingPathComponent("device")
    }

    func matches(_ push: PushEnvelope, engine: SimpleMailEngine) -> Bool {
        owner == push.account && environment == push.environment &&
            (try? engine.pushAccountKey(accountId: localID, namespace: namespace)) == owner
    }

    func resolve(_ push: PushEnvelope, engine: SimpleMailEngine, candidate: Int64? = nil) -> Int64? {
        guard matches(push, engine: engine) else { return nil }
        return try? engine.resolvePush(accountId: localID, namespace: namespace, owner: owner,
                                       message: push.message, candidate: candidate)
    }

    func deviceRequest(token: String?, revision: Int64) throws -> URLRequest {
        guard let endpoint, PushEnvelope.validKey(credential), ["development", "production"].contains(environment)
        else { throw AppError("推送配置无效") }
        var request = URLRequest(url: endpoint, timeoutInterval: 12)
        request.httpMethod = "POST"
        request.setValue("Bearer " + credential, forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: [
            "environment": environment, "revision": revision,
            "token": token as Any, "account": (token == nil ? nil : owner) as Any
        ] as [String: Any])
        return request
    }
}

@MainActor @Observable
final class RemotePush {
    static let shared = RemotePush()
    private let key = PushConfiguration.storageKey
    private(set) var config: PushConfiguration?
    private(set) var status = ""
    private(set) var stopping = false
    private(set) var missing = false
    private(set) var locked = false
    private var corruptDigest: SHA256.Digest?
    var corrupt: Bool { corruptDigest != nil }
    private var generation = UUID()
    var cleanupID: UUID? { (missing || corrupt || stopping) && !locked ? generation : nil }
    private var engine: SimpleMailEngine?
    #if os(iOS)
    private var revision: Int64 = 0
    private var registration: UUID?
    private var ready = false
    private var badgeTask: Task<Void, Never>?
    static var environment: String? {
        guard Bundle.main.object(forInfoDictionaryKey: "SMCloudSigning") as? String == "YES",
              let value = Bundle.main.object(forInfoDictionaryKey: "SMPushEnvironment") as? String,
              ["development", "production"].contains(value) else { return nil }
        return value
    }
    #endif

    func connect(_ engine: SimpleMailEngine) {
        self.engine = engine
        guard UserDefaults.standard.bool(forKey: key) else { return }
        generation = UUID()
        config = nil
        missing = false
        corruptDigest = nil
        locked = false
        #if os(iOS)
        ready = false
        #endif
        do {
            guard let raw = try KeychainStore.get(key) else {
                missing = true
                status = "本机推送配置已丢失，远端绑定可能仍有效。请先在服务端撤销授权。"
                return
            }
            guard let decoded = PushConfiguration.decode(raw) else {
                corruptDigest = SHA256.hash(data: Data(raw.utf8))
                status = "本机推送配置已损坏，远端绑定可能仍有效。请先在服务端撤销授权，再确认清理本机配置。"
                return
            }
            config = decoded
            status = ""
            stopping = UserDefaults.standard.bool(forKey: key + ".stop")
            if !stopping { accountsChanged() }
            #if os(macOS)
            if stopping { finishRemoval() }
            #endif
        } catch {
            locked = true
            status = "暂时无法读取推送配置，请解锁后重试。"
        }
    }

    @discardableResult
    func enable(_ value: PushConfiguration, engine: SimpleMailEngine) -> String? {
        guard !corrupt, config == nil, !stopping, !UserDefaults.standard.bool(forKey: key) else {
            return "请先核对现有推送配置。"
        }
        guard (try? engine.pushAccountKey(accountId: value.localID, namespace: value.namespace)) == value.owner else {
            return "请选择可用邮箱，并填写 64 位小写十六进制的跨设备配对密钥。"
        }
        if value.forwarding || !value.environment.isEmpty {
            guard value.endpoint != nil else { return "请填写 HTTPS 服务根地址。" }
            guard PushEnvelope.validKey(value.credential), value.credential != value.namespace else {
                return "请填写不同于配对密钥的 64 位小写十六进制独立授权码。"
            }
        }
        self.engine = engine
        do {
            try KeychainStore.set(String(decoding: JSONEncoder().encode(value), as: UTF8.self), for: key)
            try engine.setPushChannel(accountId: value.localID, receiving: !value.environment.isEmpty, forwarding: value.forwarding)
            UserDefaults.standard.set(true, forKey: key)
            generation = UUID()
            config = value
            #if os(iOS)
            resume(prompt: true)
            #else
            status = value.forwarding ? "已启用 Mac 转发。服务端接收状态需独立核验。" : "已由独立监测服务负责推送。"
            #endif
        } catch { return "无法保存推送配置。" }
        return nil
    }

    func accountsChanged() {
        guard let config, let engine, !stopping else { return }
        if (try? engine.pushAccountKey(accountId: config.localID, namespace: config.namespace)) != config.owner {
            disable()
        }
    }

    func disable() {
        guard let config else { return }
        stopping = true
        UserDefaults.standard.set(true, forKey: key + ".stop")
        generation = UUID()
        #if os(iOS)
        ready = false
        UIApplication.shared.unregisterForRemoteNotifications()
        setBadge(0)
        if UserDefaults.standard.bool(forKey: key + ".attempted") { update(config, token: nil) }
        else { finishRemoval() }
        #else
        finishRemoval()
        #endif
    }

    func confirmLocalRemoval(_ id: UUID) {
        guard cleanupID == id else { return }
        do {
            let raw = try KeychainStore.get(key)
            if let corruptDigest {
                guard let raw, SHA256.hash(data: Data(raw.utf8)) == corruptDigest else {
                    status = "推送配置已变化，请重新读取。"
                    return
                }
            } else if let raw {
                guard let decoded = PushConfiguration.decode(raw), decoded == config else {
                    status = "推送配置已变化，请重新读取。"
                    return
                }
            } else { missing = true }
        } catch { status = "暂时无法核对推送配置，请解锁后重试。"; return }
        #if os(iOS)
        if missing || corrupt {
            UIApplication.shared.unregisterForRemoteNotifications()
            setBadge(0)
        }
        #endif
        finishRemoval(localOnly: true)
    }

    private func finishRemoval(localOnly: Bool = false) {
        do {
            guard let engine else { return }
            if !missing { try KeychainStore.remove(key) }
            try engine.setPushChannel(accountId: nil, receiving: false, forwarding: false)
            generation = UUID()
            UserDefaults.standard.removeObject(forKey: key)
            UserDefaults.standard.removeObject(forKey: key + ".stop")
            UserDefaults.standard.removeObject(forKey: key + ".attempted")
            stopping = false
            missing = false
            corruptDigest = nil
            config = nil
            status = localOnly ? "已清理本机配置，未确认服务端注销。" : "已停用。"
        } catch { status = localOnly ? "本机清理未完成，请重新读取配置后重试。" : "请解锁后重试停用。" }
    }

    #if os(iOS)
    func resume(prompt: Bool = false) {
        guard let engine else { return }
        if config == nil { connect(engine) }
        guard let config else { return }
        if stopping || config.environment != Self.environment { disable(); return }
        guard valid(config, generation) else { return }
        generation = UUID()
        let current = generation
        ready = false
        Task {
            guard valid(config, current) else { return }
            if prompt { _ = try? await NotificationBridge.authorize() }
            let settings = await UNUserNotificationCenter.current().notificationSettings()
            guard valid(config, current) else { return }
            guard [.authorized, .provisional].contains(settings.authorizationStatus) else {
                disable()
                status = "通知权限未开启。"
                return
            }
            ready = true
            requestRegistration()
            refreshBadge()
        }
    }

    private func valid(_ value: PushConfiguration, _ operation: UUID) -> Bool {
        guard generation == operation, !stopping, config == value, value.environment == Self.environment else { return false }
        accountsChanged()
        return generation == operation && !stopping && config == value
    }

    private func requestRegistration() {
        guard ready, let config, valid(config, generation) else { return }
        // UIKit callbacks carry no request ID. Drain the old request before starting a new one.
        guard registration == nil else { status = "等待上次注册返回，若长时间无响应请重新启动应用。"; return }
        registration = generation
        status = "正在注册设备…"
        UIApplication.shared.registerForRemoteNotifications()
    }

    func registered(_ token: Data) {
        let operation = registration
        registration = nil
        guard operation == generation else { requestRegistration(); return }
        guard ready, let config, !token.isEmpty, valid(config, generation) else { return }
        update(config, token: token.map { String(format: "%02x", $0) }.joined())
    }

    func registrationFailed() {
        let operation = registration
        registration = nil
        guard let operation else { return }
        guard operation == generation else { requestRegistration(); return }
        guard !stopping, config != nil else { return }
        status = "无法注册设备，回到前台时重试。"
    }

    private func update(_ value: PushConfiguration, token: String?) {
        let operation = generation
        let counter = key + ".revision"
        revision = max(Int64(Date().timeIntervalSince1970 * 1000), Int64(UserDefaults.standard.integer(forKey: counter)) + 1)
        UserDefaults.standard.set(revision, forKey: counter)
        let sequence = revision
        guard let request = try? value.deviceRequest(token: token, revision: sequence) else { status = "推送配置无效。"; return }
        let attempted = key + ".attempted"
        Task {
            guard operation == generation, revision == sequence, config == value, stopping == (token == nil) else { return }
            if token != nil { guard ready, valid(value, operation) else { return } }
            UserDefaults.standard.set(true, forKey: attempted)
            let session = URLSession(configuration: .ephemeral, delegate: NoPushRedirect(), delegateQueue: nil)
            defer { session.invalidateAndCancel() }
            let response = try? await session.data(for: request).1 as? HTTPURLResponse
            guard operation == generation, revision == sequence, config == value else { return }
            if token != nil { guard valid(value, operation) else { return } }
            guard response?.statusCode == 204 else {
                status = stopping ? "本机已停用，服务端注销待重试。" : "绑定未确认，请检查服务端授权并重试。"
                return
            }
            if stopping { finishRemoval() }
            else { status = "设备绑定已确认。" }
        }
    }

    func active(_ push: PushEnvelope) -> PushConfiguration? {
        guard !stopping, let config, let engine, config.environment == Self.environment,
              config.matches(push, engine: engine) else { return nil }
        return config
    }

    func verifies(_ push: PushEnvelope, account: String, message: Int64) -> Bool {
        guard let engine, let config = active(push), config.localID == account else { return false }
        return config.resolve(push, engine: engine, candidate: message) == message
    }

    func refreshBadge() {
        guard !stopping, ready, let config, let engine, let count = try? engine.pushUnread(accountId: config.localID) else { return }
        setBadge(Int(count))
    }

    private func setBadge(_ value: Int) {
        let previous = badgeTask
        badgeTask = Task {
            await previous?.value
            try? await UNUserNotificationCenter.current().setBadgeCount(value)
        }
    }
    #endif
}

#if os(iOS)
private final class NoPushRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

final class PushDelegate: NSObject, UIApplicationDelegate {
    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        RemotePush.shared.registered(deviceToken)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        RemotePush.shared.registrationFailed()
    }
}
#endif

struct PushSettings: View {
    let engine: SimpleMailEngine
    let accounts: [FfiAccount]
    private let push = RemotePush.shared
    struct Draft: Equatable {
        var account = ""
        var server = ""
        var forwarding = true
        var inputError: String?
    }
    #if os(macOS)
    @Binding var draft: Draft
    #else
    @State private var draft = Draft()
    #endif
    @State private var credential = ""
    @State private var namespace = ""
    @State private var confirming: UUID?

    var body: some View {
        Section("APNs 新邮件通知") {
            if let config = push.config {
                Text(accounts.first(where: { $0.id == config.localID })?.email ?? "原邮箱已移除")
                Text("服务端授权标识").font(.caption)
                Text(config.owner).font(.caption.monospaced()).textSelection(.enabled)
                #if os(iOS)
                if !push.stopping { Button("重新注册") { push.resume() } }
                Button(push.stopping ? "重试注销" : "停用并解除绑定") { push.disable() }
                #else
                Text(config.forwarding ? "由本机转发" : "由独立服务监测")
                Button("恢复本机通知设置") { push.disable() }
                #endif
            } else if push.missing || push.corrupt || push.locked {
                Button("重新读取推送配置") {
                    push.connect(engine)
                    #if os(iOS)
                    if push.config != nil { push.resume() }
                    #endif
                }
            } else {
                #if os(iOS)
                if let environment = RemotePush.environment {
                    Text(environment == "production" ? "生产环境" : "开发环境")
                    inputs
                } else { Text("此版本未配置 APNs 签名。") }
                #else
                Toggle("从本机转发", isOn: $draft.forwarding)
                inputs
                #endif
            }
            if let inputError = draft.inputError {
                Text(inputError).font(.caption).foregroundStyle(.red)
            } else if !push.status.isEmpty { Text(push.status).font(.caption) }
            if let id = push.cleanupID {
                Button("已在服务端撤权，清理本机配置", role: .destructive) { confirming = id }
            }
        }
        .onChange(of: draft.account) { draft.inputError = nil }
        .onChange(of: draft.server) { draft.inputError = nil }
        .onChange(of: draft.forwarding) { draft.inputError = nil }
        .onChange(of: credential) { draft.inputError = nil }
        .onChange(of: namespace) { draft.inputError = nil }
        .confirmationDialog("确认已撤销此设备的服务端授权？", isPresented: Binding(
            get: { confirming != nil }, set: { if !$0 { confirming = nil } }
        ), titleVisibility: .visible, presenting: confirming) { id in
            Button("确认已撤权，仅清理本机", role: .destructive) { push.confirmLocalRemoval(id) }
        } message: { _ in
            Text("远端绑定可能仍有效。清理后将恢复原有本机通知设置。请先确认服务端已撤权。")
        }
    }

    @ViewBuilder private var inputs: some View {
        Picker("推送邮箱", selection: $draft.account) {
            Text("选择邮箱").tag("")
            ForEach(accounts.filter { !$0.syncPaused }, id: \.id) { item in Text(item.email).tag(item.id) }
        }
        if draft.forwarding {
            TextField("HTTPS 服务根地址", text: $draft.server)
            #if os(iOS)
            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
            #endif
            SecureField("此客户端的独立授权码", text: $credential)
        }
        SecureField("跨设备配对密钥", text: $namespace)
        Text("仅对所选邮箱生效。iPhone 启用远程推送后暂停该邮箱的本地新邮件提醒，Mac 本机通知不受影响。")
            .font(.caption)
        #if os(iOS)
        Button("启用并注册") { save(RemotePush.environment, false) }
        #else
        Button(draft.forwarding ? "启用转发" : "改由独立服务监测") { save("", draft.forwarding) }
        #endif
    }

    private func save(_ environment: String?, _ send: Bool) {
        guard let environment else { return }
        let owner = try? engine.pushAccountKey(accountId: draft.account, namespace: namespace)
        let value = PushConfiguration(localID: draft.account, owner: owner ?? "", namespace: namespace,
                                      server: draft.forwarding ? draft.server : "", credential: draft.forwarding ? credential : "",
                                      environment: environment, forwarding: send)
        draft.inputError = push.enable(value, engine: engine)
        if push.config != nil { credential = ""; namespace = "" }
    }
}
