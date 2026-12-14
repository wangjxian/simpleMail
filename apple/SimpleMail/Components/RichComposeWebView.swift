#if os(macOS)
import AppKit
private typealias RichComposeRepresentable = NSViewRepresentable
#else
import UIKit
private typealias RichComposeRepresentable = UIViewRepresentable
#endif
import SwiftUI
import WebKit

@MainActor
final class RichEditor {
    weak var web: WKWebView?

    static func isAllowedLink(_ value: String) -> Bool {
        guard let url = URL(string: value), let scheme = url.scheme?.lowercased() else { return false }
        if scheme == "mailto" { return !url.path.isEmpty }
        return ["http", "https"].contains(scheme) && url.host != nil
    }

    func command(_ name: String, value: String? = nil) {
        if name == "createLink" {
            guard let value, Self.isAllowedLink(value) else { return }
        }
#if os(macOS)
        web?.window?.makeFirstResponder(web)
#endif
        web?.callAsyncJavaScript("window.smCommand(name, value)", arguments: ["name": name, "value": value ?? ""], in: nil, in: .defaultClient, completionHandler: nil)
    }

    func signature(_ html: String) {
        web?.callAsyncJavaScript("window.smSignature(html)", arguments: ["html": html], in: nil, in: .defaultClient, completionHandler: nil)
    }

    func currentHTML() async -> String? {
        guard let web else { return nil }
        return try? await web.callAsyncJavaScript("return window.smCommand ? document.getElementById('editor').innerHTML : null",
                                                  arguments: [:], in: nil, contentWorld: .defaultClient) as? String
    }
}

struct RichComposeWebView: RichComposeRepresentable {
    let editor: RichEditor
    let initialHTML: String
    var changed: (String, Bool) -> Void
    var attach: ([URL]) -> Void = { _ in }

    func makeCoordinator() -> Coordinator { Coordinator(initialHTML: initialHTML, changed: changed) }

    #if os(macOS)
    func makeNSView(context: Context) -> WKWebView { makeWebView(coordinator: context.coordinator) }

    func updateNSView(_ web: WKWebView, context: Context) {
        context.coordinator.changed = changed
        (web as? EditorWebView)?.attach = attach
    }

    static func dismantleNSView(_ web: WKWebView, coordinator: Coordinator) { dismantle(web) }
    #else
    func makeUIView(context: Context) -> WKWebView { makeWebView(coordinator: context.coordinator) }

    func updateUIView(_ web: WKWebView, context: Context) { context.coordinator.changed = changed }

    static func dismantleUIView(_ web: WKWebView, coordinator: Coordinator) { dismantle(web) }
    #endif

    private static func dismantle(_ web: WKWebView) {
        web.configuration.userContentController.removeScriptMessageHandler(forName: "compose", contentWorld: .defaultClient)
    }

    private func makeWebView(coordinator: Coordinator) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.defaultWebpagePreferences.allowsContentJavaScript = false
        configuration.userContentController.add(coordinator, contentWorld: .defaultClient, name: "compose")
        #if os(macOS)
        let web = EditorWebView(frame: .zero, configuration: configuration)
        web.setValue(false, forKey: "drawsBackground")
        web.useUnobscuredViewport()
        web.attach = attach
        web.registerForDraggedTypes([.fileURL])
        let viewport = ""
        let phoneStyle = ""
        #else
        let web = WKWebView(frame: .zero, configuration: configuration)
        web.isOpaque = false
        web.backgroundColor = .clear
        let viewport = #"<meta name="viewport" content="width=device-width, initial-scale=1">"#
        let phoneStyle = "html, body { font: -apple-system-body; line-height: 1.55; }"
        #endif
        web.navigationDelegate = coordinator
        editor.web = web
        web.loadHTMLString("""
        <!doctype html><meta charset="utf-8">
        \(viewport)
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src sm-cid: data:; style-src 'unsafe-inline';">
        <style>
        :root { color-scheme: light dark; }
        html, body {
            margin: 0;
            padding: 0;
            background: transparent;
            color: #0F172A;
            font: 14.5px/1.65 -apple-system, BlinkMacSystemFont, "PingFang SC", "Helvetica Neue", sans-serif;
            -webkit-font-smoothing: antialiased;
        }
        \(phoneStyle)
        #editor {
            box-sizing: border-box;
            min-height: 100vh;
            padding: 20px 24px 36px;
            outline: none;
            overflow-wrap: anywhere;
            caret-color: #2563EB;
        }
        #editor.is-empty::before {
            content: attr(data-placeholder);
            color: rgba(100, 116, 139, 0.65);
            pointer-events: none;
        }
        img { max-width: 100%; height: auto; border-radius: 4px; }
        a { color: #2563EB; }
        blockquote {
            margin: 12px 0;
            padding: 2px 0 2px 14px;
            border-left: 3px solid rgba(37, 99, 235, 0.35);
            color: rgba(15, 23, 42, 0.68);
        }
        @media (prefers-color-scheme: dark) {
            html, body { color: #E5E7EB; }
            #editor { caret-color: #60A5FA; }
            #editor.is-empty::before { color: rgba(148, 163, 184, 0.55); }
            a { color: #60A5FA; }
            blockquote { border-left-color: rgba(96, 165, 250, 0.45); color: rgba(229, 231, 235, 0.68); }
        }
        </style>
        <div id="editor" contenteditable="true" role="textbox" aria-label="邮件正文" data-placeholder="输入邮件正文…"></div>
        """, baseURL: nil)
        return web
    }

    #if os(macOS)
    final class EditorWebView: WKWebView {
        var attach: (([URL]) -> Void)?

        override func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation {
            sender.draggingPasteboard.availableType(from: [.fileURL]) == nil ? super.draggingEntered(sender) : .copy
        }

        override func draggingUpdated(_ sender: any NSDraggingInfo) -> NSDragOperation {
            sender.draggingPasteboard.availableType(from: [.fileURL]) == nil ? super.draggingUpdated(sender) : .copy
        }

        override func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
            guard let urls = sender.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
                  !urls.isEmpty else { return super.performDragOperation(sender) }
            attach?(urls)
            return true
        }
    }

    #endif

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
        var changed: (String, Bool) -> Void
        let initialHTML: String
        var initial = true

        init(initialHTML: String, changed: @escaping (String, Bool) -> Void) {
            self.initialHTML = initialHTML
            self.changed = changed
        }

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
            guard initial, action.navigationType == .other, action.targetFrame?.isMainFrame == true,
                  action.request.url?.absoluteString == "about:blank" else { return .cancel }
            initial = false
            return .allow
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            webView.callAsyncJavaScript("""
            const editor = document.getElementById('editor');
            editor.innerHTML = html;
            const updatePlaceholder = () =>
                editor.classList.toggle('is-empty', editor.textContent.trim() === '' && !editor.querySelector('img'));
            updatePlaceholder();
            const send = (inlineImage) => {
                updatePlaceholder();
                window.webkit.messageHandlers.compose.postMessage({ html: editor.innerHTML, inlineImage: inlineImage === true });
            };
            let selection;
            document.addEventListener('selectionchange', () => {
                const current = window.getSelection();
                if (current.rangeCount && editor.contains(current.anchorNode)) selection = current.getRangeAt(0).cloneRange();
            });
            window.smCommand = (name, value, inlineImage) => {
                editor.focus();
                if (selection) {
                    const current = window.getSelection();
                    current.removeAllRanges();
                    current.addRange(selection);
                }
                document.execCommand(name, false, value);
                send(inlineImage);
            };
            window.smSignature = (html) => {
                let signature = editor.querySelector('[data-sm-signature]');
                if (!signature) {
                    signature = document.createElement('div');
                    signature.dataset.smSignature = '';
                    editor.append(signature);
                }
                signature.innerHTML = html;
                send();
            };
            editor.addEventListener('input', send);
            editor.addEventListener('paste', event => {
                event.preventDefault();
                const file = Array.from(event.clipboardData.items).find(item => item.type.startsWith('image/'))?.getAsFile();
                if (!file || file.size > 10 * 1024 * 1024) {
                    document.execCommand('insertText', false, event.clipboardData.getData('text/plain'));
                    return;
                }
                const reader = new FileReader();
                reader.onload = async () => {
                    const image = new Image();
                    image.src = reader.result;
                    try { await image.decode(); } catch { return; }
                    if (image.width * image.height > 16_000_000) return;
                    const canvas = document.createElement('canvas');
                    canvas.width = image.width;
                    canvas.height = image.height;
                    canvas.getContext('2d').drawImage(image, 0, 0);
                    window.smCommand('insertImage', canvas.toDataURL('image/png'), true);
                };
                reader.readAsDataURL(file);
            });
            editor.addEventListener('drop', event => event.preventDefault());
            """, arguments: ["html": initialHTML], in: nil, in: .defaultClient, completionHandler: nil)
        }

        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            guard message.frameInfo.isMainFrame, let body = message.body as? [String: Any],
                  let html = body["html"] as? String else { return }
            changed(html, body["inlineImage"] as? Bool == true)
        }
    }
}
