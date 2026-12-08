import AppKit
import SimpleMailCore
import SwiftUI
import WebKit

struct MailWebView: NSViewRepresentable {
    let engine: SimpleMailEngine
    let detail: FfiMessageDetail
    let showRemoteImages: Bool
    let blocks: [FfiTranslatedBlock]?

    func makeCoordinator() -> Coordinator { Coordinator(engine: engine) }

    func makeNSView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.defaultWebpagePreferences.allowsContentJavaScript = false
        configuration.setURLSchemeHandler(context.coordinator, forURLScheme: "sm-cid")
        let web = WKWebView(frame: .zero, configuration: configuration)
        web.navigationDelegate = context.coordinator
        return web
    }

    func updateNSView(_ web: WKWebView, context: Context) {
        let coordinator = context.coordinator
        let summary = detail.summary
        let csp = showRemoteImages ? detail.cspAllowed : detail.cspBlocked
        coordinator.blocks = blocks
        if coordinator.message != summary.id || coordinator.csp != csp {
            coordinator.cancelLoads()
            web.stopLoading()
            let switchedMessage = coordinator.message != summary.id
            let clearWebsiteData = switchedMessage && coordinator.remoteDataMayExist
            coordinator.remoteDataMayExist = showRemoteImages || (!switchedMessage && coordinator.remoteDataMayExist)
            coordinator.message = summary.id
            coordinator.account = summary.accountId
            coordinator.csp = csp
            coordinator.ready = false
            coordinator.initial = false
            coordinator.applied = nil
            coordinator.navigation = nil
            coordinator.load("""
            <!doctype html><html><head><meta charset="utf-8">
            <meta http-equiv="Content-Security-Policy" content="\(csp)">
            <style>body{font:15px -apple-system;line-height:1.6;margin:20px;overflow-wrap:anywhere}
            img{max-width:100%;height:auto} pre{white-space:pre-wrap} table{max-width:100%}</style>
            </head><body>\(detail.html)</body></html>
            """, in: web, clearingWebsiteData: clearWebsiteData)
        } else {
            coordinator.applyTranslation(in: web)
        }
    }

    static func dismantleNSView(_ web: WKWebView, coordinator: Coordinator) {
        coordinator.cancelLoads()
        coordinator.pendingHTML = nil
        web.stopLoading()
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKURLSchemeHandler {
        let engine: SimpleMailEngine
        var account = ""
        var message: Int64?
        var csp = ""
        var remoteDataMayExist = false
        var blocks: [FfiTranslatedBlock]?
        var ready = false
        var initial = false
        var applied: [UInt32: String]?
        weak var navigation: WKNavigation?
        var pendingHTML: String?
        private var loads: [ObjectIdentifier: (WKURLSchemeTask, Task<Void, Never>)] = [:]

        init(engine: SimpleMailEngine) { self.engine = engine }

        func load(_ html: String, in web: WKWebView, clearingWebsiteData: Bool) {
            if pendingHTML != nil {
                pendingHTML = html
            } else if clearingWebsiteData {
                pendingHTML = html
                web.configuration.websiteDataStore.removeData(ofTypes: WKWebsiteDataStore.allWebsiteDataTypes(),
                                                              modifiedSince: .distantPast) { [weak self, weak web] in
                    guard let self, let web, let html = pendingHTML else { return }
                    pendingHTML = nil
                    initial = true
                    navigation = web.loadHTMLString(html, baseURL: nil)
                }
            } else {
                initial = true
                navigation = web.loadHTMLString(html, baseURL: nil)
            }
        }

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
            guard let url = action.request.url else { return .cancel }
            if initial && action.navigationType == .other && action.targetFrame?.isMainFrame == true && url.absoluteString == "about:blank" {
                initial = false
                return .allow
            }
            if action.navigationType == .linkActivated, ["http", "https", "mailto"].contains(url.scheme?.lowercased() ?? "") {
                NSWorkspace.shared.open(url)
            }
            return .cancel
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            guard self.navigation === navigation else { return }
            initial = false
            ready = true
            applyTranslation(in: webView)
        }

        func applyTranslation(in webView: WKWebView) {
            guard ready else { return }
            let data = Dictionary(uniqueKeysWithValues: (blocks ?? []).map { ($0.id, $0.html) })
            guard applied != data else { return }
            applied = data
            let values = data.map { ["id": String($0.key), "html": $0.value] }
            webView.callAsyncJavaScript("""
            window.__smOrig ??= new Map();
            window.__smOrigNodes ??= new Map();
            window.__smTranslated ??= new Set();
            const byId = new Map(blocks.map(({id, html}) => [id, html]));
            for (const id of window.__smTranslated) {
                if (byId.has(id)) continue;
                const element = document.querySelector('[data-sm-blk="' + id + '"]');
                if (element) element.replaceChildren(...window.__smOrigNodes.get(id));
            }
            for (const {id, html} of blocks) {
                if (!/^\\d+$/.test(id)) continue;
                const element = document.querySelector('[data-sm-blk="' + id + '"]');
                if (!element) continue;
                if (!window.__smOrig.has(id)) {
                    window.__smOrig.set(id, element.innerHTML);
                    window.__smOrigNodes.set(id, Array.from(element.childNodes));
                }
                element.innerHTML = html;
            }
            window.__smTranslated = new Set(byId.keys());
            """, arguments: ["blocks": values], in: nil, in: .defaultClient, completionHandler: nil)
        }

        func webView(_ webView: WKWebView, start urlSchemeTask: any WKURLSchemeTask) {
            guard let url = urlSchemeTask.request.url, let key = url.host, key.utf8.count == 64,
                  key.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }),
                  url.path.isEmpty, url.query == nil, url.fragment == nil, url.user == nil,
                  url.password == nil, url.port == nil, let message else {
                urlSchemeTask.didFailWithError(URLError(.badURL))
                return
            }
            let id = ObjectIdentifier(urlSchemeTask)
            let account = account
            let task = Task {
                do {
                    let asset = try await engine.readInlineCid(accountId: account, messageId: message, cidKey: key)
                    guard !Task.isCancelled, let (job, _) = loads.removeValue(forKey: id) else { return }
                    guard let asset else { job.didFailWithError(URLError(.fileDoesNotExist)); return }
                    job.didReceive(URLResponse(url: url, mimeType: asset.mimeType, expectedContentLength: asset.bytes.count, textEncodingName: nil))
                    job.didReceive(asset.bytes)
                    job.didFinish()
                } catch {
                    if !Task.isCancelled { loads.removeValue(forKey: id)?.0.didFailWithError(error) }
                }
            }
            loads[id] = (urlSchemeTask, task)
        }

        func webView(_ webView: WKWebView, stop urlSchemeTask: any WKURLSchemeTask) {
            loads.removeValue(forKey: ObjectIdentifier(urlSchemeTask))?.1.cancel()
        }

        func cancelLoads() {
            for (_, task) in loads.values { task.cancel() }
            loads.removeAll()
        }
    }
}
