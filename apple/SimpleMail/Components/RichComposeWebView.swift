import AppKit
import SwiftUI
import WebKit

@MainActor
final class RichEditor {
    weak var web: WKWebView?

    func command(_ name: String, value: String? = nil) {
        if name == "createLink" {
            guard let value, let url = URL(string: value), ["http", "https", "mailto"].contains(url.scheme?.lowercased() ?? ""),
                  url.scheme?.lowercased() == "mailto" ? !url.path.isEmpty : url.host != nil else { return }
        }
        web?.window?.makeFirstResponder(web)
        web?.callAsyncJavaScript("window.smCommand(name, value)", arguments: ["name": name, "value": value ?? ""], in: nil, in: .defaultClient, completionHandler: nil)
    }

    func signature(_ html: String) {
        web?.callAsyncJavaScript("window.smSignature(html)", arguments: ["html": html], in: nil, in: .defaultClient, completionHandler: nil)
    }

    func currentHTML() async -> String? {
        guard let web else { return nil }
        return try? await web.callAsyncJavaScript("return document.getElementById('editor').innerHTML", arguments: [:], in: nil, contentWorld: .defaultClient) as? String
    }
}

struct RichComposeWebView: NSViewRepresentable {
    let editor: RichEditor
    let initialHTML: String
    var changed: (String) -> Void
    var attach: ([URL]) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(initialHTML: initialHTML, changed: changed) }

    func makeNSView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.defaultWebpagePreferences.allowsContentJavaScript = false
        configuration.userContentController.add(context.coordinator, contentWorld: .defaultClient, name: "compose")
        let web = EditorWebView(frame: .zero, configuration: configuration)
        web.attach = attach
        web.registerForDraggedTypes([.fileURL])
        web.navigationDelegate = context.coordinator
        editor.web = web
        web.loadHTMLString("""
        <!doctype html><meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src sm-cid: data:; style-src 'unsafe-inline';">
        <style>body{margin:0;font:15px -apple-system;line-height:1.5}
        #editor{box-sizing:border-box;min-height:100vh;padding:14px;outline:none;overflow-wrap:anywhere}
        img{max-width:100%;height:auto}blockquote{border-left:2px solid #888;padding-left:10px}</style>
        <div id="editor" contenteditable="true" role="textbox" aria-label="邮件正文"></div>
        """, baseURL: nil)
        return web
    }

    func updateNSView(_ web: WKWebView, context: Context) {
        context.coordinator.changed = changed
        (web as? EditorWebView)?.attach = attach
    }

    static func dismantleNSView(_ web: WKWebView, coordinator: Coordinator) {
        web.configuration.userContentController.removeScriptMessageHandler(forName: "compose", contentWorld: .defaultClient)
    }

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

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
        var changed: (String) -> Void
        let initialHTML: String
        var initial = true

        init(initialHTML: String, changed: @escaping (String) -> Void) {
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
            const send = () => window.webkit.messageHandlers.compose.postMessage(editor.innerHTML);
            let selection;
            document.addEventListener('selectionchange', () => {
                const current = window.getSelection();
                if (current.rangeCount && editor.contains(current.anchorNode)) selection = current.getRangeAt(0).cloneRange();
            });
            window.smCommand = (name, value) => {
                editor.focus();
                if (selection) {
                    const current = window.getSelection();
                    current.removeAllRanges();
                    current.addRange(selection);
                }
                document.execCommand(name, false, value);
                send();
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
                    window.smCommand('insertImage', canvas.toDataURL('image/png'));
                };
                reader.readAsDataURL(file);
            });
            editor.addEventListener('drop', event => event.preventDefault());
            """, arguments: ["html": initialHTML], in: nil, in: .defaultClient, completionHandler: nil)
        }

        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            guard message.frameInfo.isMainFrame, let html = message.body as? String else { return }
            changed(html)
        }
    }
}
