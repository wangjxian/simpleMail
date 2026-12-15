import SwiftUI
import UniformTypeIdentifiers

#if os(iOS)
import UIKit
typealias ShareBase = UIViewController
#else
import AppKit
typealias ShareBase = NSViewController
#endif

final class ShareController: ShareBase {
    private let request = ShareRequest()

    override func loadView() {
        let content = SharePanel(request: request) { [weak self] in self?.extensionContext }
        #if os(iOS)
        let host = UIHostingController(rootView: content)
        addChild(host)
        view = UIView()
        host.view.frame = view.bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(host.view)
        host.didMove(toParent: self)
        #else
        view = NSHostingView(rootView: content)
        preferredContentSize = NSSize(width: 400, height: 220)
        #endif
    }
}

private struct SharePanel: View {
    let request: ShareRequest
    let context: () -> NSExtensionContext?

    var body: some View {
        VStack(spacing: 16) {
            Label("交给 SimpleMail", systemImage: "envelope").font(.headline)
            Text(request.message)
            HStack {
                Button("取消", role: .cancel) { request.cancel(context()) }
                Button("保存待导入内容") { request.save(context()) }
                    .buttonStyle(.borderedProminent).disabled(request.busy)
            }
        }
        .padding()
    }
}

@MainActor @Observable
private final class ShareRequest {
    var message = "支持文本、照片、PDF、TXT 和 CSV，最多 8 项，文件合计 8 MiB。保存后请打开 SimpleMail 选择发件邮箱。"
    var busy = false
    private var finished = false
    private let id = UUID()

    func cancel(_ context: NSExtensionContext?) {
        guard !finished else { return }
        finished = true
        context?.cancelRequest(withError: CocoaError(.userCancelled))
    }

    func save(_ context: NSExtensionContext?) {
        guard let context, !busy, !finished else { return }
        busy = true
        message = "正在读取分享内容…"
        Task {
            do {
                guard let root = MailShare.container, let items = context.inputItems as? [NSExtensionItem],
                      (1...8).contains(items.count) else { throw ShareError.invalid }
                var value = MailShare()
                var count = 0
                for item in items {
                    count += item.attachments?.count ?? 0
                    guard count <= 8 else { throw ShareError.invalid }
                    guard !finished else { return }
                    try await value.append(item)
                }
                guard !finished else { return }
                try value.publish(in: root, id: id)
                finished = true
                context.completeRequest(returningItems: nil)
            } catch {
                busy = false
                message = "未保存。请检查文件类型、大小及共享权限，再重试或取消。"
            }
        }
    }
}

extension MailShare {
    @MainActor
    mutating func append(_ item: NSExtensionItem) async throws {
        var parts: [String] = []
        for provider in item.attachments ?? [] {
            if let body = try await loadProvider(provider) { parts.append(body) }
        }
        // The host may expose the same item both as attributed content and as a provider.
        if let body = item.attributedContentText?.string, !body.isEmpty, !parts.contains(body) {
            parts.insert(body, at: 0)
        }
        for body in parts {
            let separator = text.isEmpty ? "" : "\n"
            guard text.utf8.count + separator.utf8.count + body.utf8.count <= Self.textLimit else { throw ShareError.invalid }
            text += separator + body
        }
    }

    @MainActor
    private mutating func loadProvider(_ provider: NSItemProvider) async throws -> String? {
        let remaining = Self.limit - files.reduce(0) { $0 + $1.data.count }
        let types = provider.registeredTypeIdentifiers.compactMap { UTType($0) }
        if let type = types.first(where: {
            $0.conforms(to: .image) || $0 == .pdf || $0 == .commaSeparatedText ||
                (types.contains(.fileURL) && $0.conforms(to: .plainText))
        }) {
            let suggested = provider.suggestedName
            let file: File = try await withCheckedThrowingContinuation { continuation in
                provider.loadFileRepresentation(forTypeIdentifier: type.identifier) { url, _ in
                    continuation.resume(with: Result {
                        guard let url else { throw ShareError.invalid }
                        var name = suggested ?? url.lastPathComponent
                        if (name as NSString).pathExtension.isEmpty, let ext = type.preferredFilenameExtension {
                            name += "." + ext
                        }
                        let file = File(name: name, data: try Self.read(url, limit: remaining))
                        guard file.type?.conforms(to: type) == true else { throw ShareError.invalid }
                        return file
                    })
                }
            }
            try file.validate()
            files.append(file)
        } else if types.contains(.fileURL) {
            let file: File = try await withCheckedThrowingContinuation { continuation in
                provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier) { item, _ in
                    continuation.resume(with: Result {
                        guard let url = item as? URL, url.isFileURL, url.startAccessingSecurityScopedResource()
                        else { throw ShareError.invalid }
                        defer { url.stopAccessingSecurityScopedResource() }
                        return File(name: url.lastPathComponent, data: try Self.read(url, limit: remaining))
                    })
                }
            }
            try file.validate()
            files.append(file)
        } else if provider.hasItemConformingToTypeIdentifier(UTType.plainText.identifier) {
            let body: String = try await withCheckedThrowingContinuation { continuation in
                provider.loadItem(forTypeIdentifier: UTType.plainText.identifier) { item, _ in
                    if let text = item as? String, text.utf8.count <= Self.textLimit {
                        continuation.resume(returning: text)
                    } else if let data = item as? Data, data.count <= Self.textLimit, let text = String(data: data, encoding: .utf8) {
                        continuation.resume(returning: text)
                    } else { continuation.resume(throwing: ShareError.invalid) }
                }
            }
            return body
        } else { throw ShareError.invalid }
        return nil
    }
}
