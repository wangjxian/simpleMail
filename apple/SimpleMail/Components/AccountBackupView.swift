import SimpleMailCore
import SwiftUI
import UniformTypeIdentifiers

struct AccountBackupView: View {
    private static let backupType = UTType(exportedAs: "dev.wangjx.SimpleMail.account-backup")

    let engine: SimpleMailEngine
    let canExport: Bool
    let restored: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var picker = PickerKind.backup
    @State private var picking = false
    @State private var exportKey: String?
    @State private var savedRecoveryKey = false
    @State private var backupURL: URL?
    @State private var restoreKey = ""
    @State private var busy = false
    @State private var result: String?

    private enum PickerKind { case folder, backup }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text(canExport ? "账号备份" : "恢复邮箱账号").font(.headline)
                Spacer()
                Button("关闭") { dismiss() }.disabled(busy)
            }
            .padding()
            Divider()
            Form {
                if canExport {
                    Section {
                        if let exportKey {
                            Text(exportKey).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                            Toggle("我已单独保存恢复密钥", isOn: $savedRecoveryKey)
                            Button("选择保存目录") { select(.folder) }
                                .disabled(!savedRecoveryKey)
                        } else {
                            Button("显示恢复密钥", action: showKey)
                        }
                    } header: {
                        Text("加密导出")
                    } footer: {
                        Text("可在系统选择器中选择 iCloud Drive。恢复时需要备份文件和恢复密钥，请分开保存。")
                    }
                }
                Section {
                    Button("选择备份文件") { select(.backup) }
                    if let backupURL {
                        Text(backupURL.lastPathComponent).font(.footnote)
                        SecureField("输入恢复密钥", text: $restoreKey)
                            #if os(iOS)
                            .textInputAutocapitalization(.never)
                            #endif
                            .autocorrectionDisabled()
                        Button("恢复账号", action: importBackup)
                            .disabled(restoreKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                } header: {
                    Text("从备份恢复")
                } footer: {
                    Text("已存在的邮箱保持原有配置。恢复后会尝试同步，可在邮箱设置中查看授权状态并重新授权。")
                }
                if busy { ProgressView("正在处理账号备份…") }
                if let result { Text(result).font(.callout).textSelection(.enabled) }
            }
            .formStyle(.grouped)
            .disabled(busy)
        }
        #if os(macOS)
        .frame(width: 530, height: 460)
        #endif
        .interactiveDismissDisabled(busy)
        .fileImporter(isPresented: $picking, allowedContentTypes: picker == .folder ? [.folder] : [Self.backupType, .data],
                      allowsMultipleSelection: false) { selection in
            switch selection {
            case .success(let urls):
                guard let url = urls.first else { return }
                if picker == .folder { export(to: url) }
                else { backupURL = url; restoreKey = ""; result = nil }
            case .failure(let error):
                if (error as? CocoaError)?.code != .userCancelled { result = "无法打开文件选择器，请重试。" }
            }
        }
    }

    private func select(_ kind: PickerKind) {
        picker = kind
        picking = true
    }

    private func showKey() {
        do {
            exportKey = try AccountBackup.localRecoveryKey()
            savedRecoveryKey = false
            result = nil
        } catch { result = feedback(error) }
    }

    private func export(to directory: URL) {
        guard !busy, savedRecoveryKey, let key = exportKey else { return }
        busy = true
        result = nil
        Task {
            defer { busy = false }
            do {
                let payload = try await engine.exportAccountBackup()
                let name = try await Task.detached(priority: .userInitiated) {
                    try AccountBackupFiles.write(AccountBackup.seal(payload, recoveryKey: key), in: directory)
                }.value
                result = "本机已写入 \(name)。另一台设备可在文件出现后恢复。"
                exportKey = nil
                savedRecoveryKey = false
            } catch { result = feedback(error) }
        }
    }

    private func importBackup() {
        guard !busy, let url = backupURL else { return }
        let key = restoreKey
        restoreKey = ""
        busy = true
        result = nil
        Task {
            defer { busy = false }
            do {
                let payload = try await Task.detached(priority: .userInitiated) {
                    try AccountBackup.open(AccountBackupFiles.read(url), recoveryKey: key)
                }.value
                let outcome = try await engine.restoreAccountBackup(payload: payload)
                result = "已恢复 \(outcome.restored) 个账号，保留 \(outcome.skipped) 个已有账号。"
                if outcome.restored > 0 {
                    result? += "请在邮箱设置中查看后续同步和授权状态。"
                    if outcome.restartRequired > 0 {
                        result? += "其中 \(outcome.restartRequired) 个账号需重启应用以启动同步。"
                    }
                }
                restored()
            } catch { result = feedback(error) }
        }
    }

    private func feedback(_ error: Error) -> String {
        if let appError = error as? AppError { return appError.localizedDescription }
        if case let MailError.Failed(message) = error {
            switch message {
            case "An account credential is unavailable in Keychain": return "钥匙串中的账号凭据不可用，请解锁钥匙串或重新授权邮箱后再导出。"
            case "Cleanup of the previous restore is pending. Unlock Keychain and retry.": return "上一次恢复的钥匙串清理尚未完成，请解锁钥匙串后重试。"
            case "Could not save backup credentials in Keychain": return "无法写入钥匙串，恢复未保存。请解锁后重试。"
            case "Could not save restored accounts in the local database": return "无法写入本机账号数据库，恢复未保存。"
            case "Account backup contains an invalid server or OAuth configuration": return "备份中的服务器设置或 Google OAuth 客户端 ID 无效。"
            case "Invalid mail server host or port", "Invalid preset mail server configuration":
                return "无法导出，请先在邮箱设置中修正服务商、IMAP 和 SMTP 服务器地址及端口。"
            case "Account backup is too large": return "备份文件超过 4 MiB 限制。"
            default: return "无法处理账号备份，请检查文件与本机账号设置。"
            }
        }
        return "无法处理账号备份，请重试。"
    }
}
