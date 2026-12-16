import SimpleMailCore
import SwiftUI
import WebKit
#if os(macOS)
import AppKit
private typealias MailWebViewRepresentable = NSViewRepresentable
#else
import UIKit
private typealias MailWebViewRepresentable = UIViewRepresentable
#endif

struct MailWebView: MailWebViewRepresentable {
    let engine: SimpleMailEngine
    let detail: FfiMessageDetail
    let showRemoteImages: Bool
    let blocks: [FfiTranslatedBlock]?
    var preferLightPaper: Bool = false
    let reloadToken: Int
    var remoteImageLoadFailed: (Bool) -> Void
    #if os(iOS)
    /// iPhone reading header. It sits in the scroll view's top inset and scrolls away with the message.
    var header: AnyView?
    #endif

    func makeCoordinator() -> Coordinator { Coordinator(engine: engine) }

    #if os(macOS)
    func makeNSView(context: Context) -> WKWebView { makeWebView(coordinator: context.coordinator) }
    func updateNSView(_ web: WKWebView, context: Context) { update(web, coordinator: context.coordinator) }
    static func dismantleNSView(_ web: WKWebView, coordinator: Coordinator) { dismantle(web, coordinator: coordinator) }
    #else
    func makeUIView(context: Context) -> WKWebView { makeWebView(coordinator: context.coordinator) }
    func updateUIView(_ web: WKWebView, context: Context) { update(web, coordinator: context.coordinator) }
    static func dismantleUIView(_ web: WKWebView, coordinator: Coordinator) { dismantle(web, coordinator: coordinator) }
    #endif

    private func makeWebView(coordinator: Coordinator) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.defaultWebpagePreferences.allowsContentJavaScript = false
        configuration.setURLSchemeHandler(coordinator, forURLScheme: "sm-cid")
        #if os(macOS)
        let web = WKWebView(frame: .zero, configuration: configuration)
        web.setValue(false, forKey: "drawsBackground")
        web.useUnobscuredViewport()
        #else
        // Page scripts stay disabled. This script runs in the app's own content world.
        configuration.userContentController.addUserScript(WKUserScript(
            source: Self.fitToWidthScript, injectionTime: .atDocumentEnd, forMainFrameOnly: true, in: .defaultClient))
        let web = MailReaderWebView(frame: .zero, configuration: configuration)
        web.isOpaque = false
        web.backgroundColor = .clear
        web.scrollView.backgroundColor = .clear
        web.scrollView.keyboardDismissMode = .onDrag
        #endif
        web.navigationDelegate = coordinator
        return web
    }

    private func update(_ web: WKWebView, coordinator: Coordinator) {
        let summary = detail.summary
        let csp = showRemoteImages ? detail.cspAllowed : detail.cspBlocked
        coordinator.blocks = blocks
        coordinator.preferLightPaper = preferLightPaper
        coordinator.remoteImageLoadFailed = showRemoteImages && detail.hasRemoteImages ? remoteImageLoadFailed : nil
        #if os(iOS)
        let reader = web as? MailReaderWebView
        reader?.setHeader(header)
        if coordinator.message != summary.id { reader?.scrollToTop() }
        #endif
        if coordinator.message != summary.id || coordinator.csp != csp || coordinator.reloadToken != reloadToken {
            coordinator.cancelLoads()
            web.stopLoading()
            let switchedMessage = coordinator.message != summary.id
            let clearWebsiteData = switchedMessage && coordinator.remoteDataMayExist
            coordinator.remoteDataMayExist = showRemoteImages || (!switchedMessage && coordinator.remoteDataMayExist)
            coordinator.message = summary.id
            coordinator.account = summary.accountId
            coordinator.csp = csp
            coordinator.reloadToken = reloadToken
            coordinator.ready = false
            coordinator.initial = false
            coordinator.applied = nil
            coordinator.appliedLightPaper = nil
            coordinator.navigation = nil
            let htmlClass = preferLightPaper ? "sm-light-paper" : ""
            #if os(iOS)
            let viewport = #"<meta name="viewport" content="width=device-width, initial-scale=1">"#
            // The phone shows light paper edge to edge: a narrow card left dark stripes beside wide messages.
            let platformStyle = """
            html { -webkit-text-size-adjust: 100%; }
            body { font: -apple-system-body; line-height: 1.55; padding: 16px 16px 28px; }
            html.sm-light-paper { background: #FFFFFF; }
            html.sm-light-paper body { margin: 0; border-radius: 0; min-height: 0; }
            """
            #else
            let viewport = ""
            let platformStyle = ""
            #endif
            coordinator.load("""
            <!doctype html><html class="\(htmlClass)"><head><meta charset="utf-8">
            <meta http-equiv="Content-Security-Policy" content="\(csp)">
            \(viewport)
            <style>
            :root { color-scheme: light dark; }
            html, body {
                margin: 0;
                padding: 0;
                background: transparent;
                color: #0F172A;
                font: 14.5px/1.68 -apple-system, BlinkMacSystemFont, "PingFang SC", "Hiragino Sans GB", "Helvetica Neue", sans-serif;
                -webkit-font-smoothing: antialiased;
                overflow-wrap: anywhere;
            }
            body { padding: 20px 26px 36px; }
            a { color: #2563EB; text-decoration-thickness: 1px; text-underline-offset: 2px; }
            img { max-width: 100%; height: auto; }
            pre { white-space: pre-wrap; padding: 12px 14px; border-radius: 8px; background: rgba(15, 23, 42, 0.05); font: 13px/1.55 ui-monospace, SFMono-Regular, Menlo, monospace; }
            code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.92em; }
            blockquote { margin: 12px 0; padding: 2px 0 2px 14px; border-left: 3px solid rgba(37, 99, 235, 0.35); color: rgba(15, 23, 42, 0.72); }
            hr { border: none; border-top: 1px solid rgba(15, 23, 42, 0.1); margin: 18px 0; }
            table { max-width: 100%; }
            /* Opaque root (= MailTheme surfaceCanvas, dark) so the body's white stays a card
               instead of propagating to the whole canvas. Light paper only exists in dark mode. */
            html.sm-light-paper { color-scheme: light; background: #1C1E22; }
            html.sm-light-paper body {
                background: #FFFFFF;
                color: #0F172A;
                margin: 4px 14px 14px;
                border-radius: 10px;
                box-sizing: border-box;
                min-height: calc(100vh - 18px);
            }
            @media (prefers-color-scheme: dark) {
                html:not(.sm-light-paper), html:not(.sm-light-paper) body {
                    color: #E5E7EB;
                    background: transparent;
                }
                html:not(.sm-light-paper) a { color: #60A5FA; }
                html:not(.sm-light-paper) pre { background: rgba(255, 255, 255, 0.07); }
                html:not(.sm-light-paper) blockquote { border-left-color: rgba(96, 165, 250, 0.45); color: rgba(229, 231, 235, 0.72); }
                html:not(.sm-light-paper) hr { border-top-color: rgba(255, 255, 255, 0.12); }
            }
            \(platformStyle)
            </style>
            </head><body>\(detail.html)</body></html>
            """, in: web, clearingWebsiteData: clearWebsiteData)
        } else {
            coordinator.applyTranslation(in: web)
            coordinator.applyPaperMode(in: web)
        }
    }

    private static func dismantle(_ web: WKWebView, coordinator: Coordinator) {
        coordinator.cancelLoads()
        coordinator.pendingHTML = nil
        coordinator.navigation = nil
        web.stopLoading()
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKURLSchemeHandler {
        let engine: SimpleMailEngine
        var account = ""
        var message: Int64?
        var csp = ""
        var reloadToken = 0
        var remoteDataMayExist = false
        var blocks: [FfiTranslatedBlock]?
        var preferLightPaper = false
        var ready = false
        var initial = false
        var applied: [UInt32: String]?
        var appliedLightPaper: Bool?
        var remoteImageLoadFailed: ((Bool) -> Void)?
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
                #if os(macOS)
                NSWorkspace.shared.open(url)
                #else
                await UIApplication.shared.open(url)
                #endif
            }
            return .cancel
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            guard let navigation, self.navigation === navigation else { return }
            initial = false
            ready = true
            applyPaperMode(in: webView)
            linkifyOriginalBody(in: webView)
            applyTranslation(in: webView)
            #if os(iOS)
            webView.callAsyncJavaScript("window.__smFit?.();", arguments: [:], in: nil, in: .defaultClient, completionHandler: nil)
            #endif
            if let report = remoteImageLoadFailed {
                webView.callAsyncJavaScript("""
                return Array.from(document.images).some(image =>
                    image.src.startsWith('https:') && image.complete && image.naturalWidth === 0
                        && image.getClientRects().length > 0 && getComputedStyle(image).visibility === 'visible');
                """, arguments: [:], in: nil, in: .defaultClient) { [weak self] result in
                    guard self?.navigation === navigation, let failed = try? result.get() as? Bool else { return }
                    report(failed)
                }
            }
        }

        // Only the original message may introduce clickable destinations.
        private func linkifyOriginalBody(in webView: WKWebView) {
            webView.callAsyncJavaScript(#"""
            const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
            const nodes = [];
            while (walker.nextNode()) {
                const node = walker.currentNode;
                if (/https?:\/\//i.test(node.data) && !node.parentElement.closest('a, style, script, textarea')) {
                    nodes.push(node);
                }
            }
            for (const node of nodes) {
                const matches = node.data.matchAll(/\bhttps?:\/\/[^\s<>"'“”‘’。，、！？；：（）【】]+/gi);
                for (const match of Array.from(matches).reverse()) {
                    let url = match[0].replace(/[.,!?;:]+$/, '');
                    if (url.endsWith(')') && !url.includes('(')) url = url.slice(0, -1);
                    if (!URL.canParse(url)) continue;
                    const link = document.createElement('a');
                    link.href = url;
                    link.textContent = url;
                    const tail = node.splitText(match.index);
                    tail.splitText(url.length);
                    tail.replaceWith(link);
                }
            }
            """#, arguments: [:], in: nil, in: .defaultClient, completionHandler: nil)
        }

        func applyPaperMode(in webView: WKWebView) {
            guard ready, appliedLightPaper != preferLightPaper else { return }
            appliedLightPaper = preferLightPaper
            webView.callAsyncJavaScript(
                "document.documentElement.classList.toggle('sm-light-paper', light);",
                arguments: ["light": preferLightPaper],
                in: nil,
                in: .defaultClient,
                completionHandler: nil
            )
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
            window.__smFit?.();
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

#if os(iOS)
extension MailWebView {
    /// Shrinks messages laid out wider than the phone (fixed 600–700 px newsletters) until they fit.
    /// CSS zoom keeps the layout the sender designed; pinch zoom still enlarges it.
    /// Runs again when images arrive, the phone rotates or a translation replaces text.
    static let fitToWidthScript = """
    (() => {
        const root = document.documentElement;
        const fit = () => {
            const body = document.body;
            if (!body) return;
            body.style.removeProperty('zoom');
            const viewport = root.clientWidth;
            const overflow = Math.max(root.scrollWidth, body.scrollWidth);
            if (viewport > 0 && overflow > viewport + 1) {
                // Overflow stops at the content edge; keep the right padding to match the left.
                const width = overflow + (parseFloat(getComputedStyle(body).paddingRight) || 0);
                body.style.setProperty('zoom', String(Math.max(viewport / width, 0.25)));
            }
        };
        window.__smFit = fit;
        fit();
        window.addEventListener('load', fit);
        window.addEventListener('resize', fit);
        document.addEventListener('load', event => {
            if (event.target instanceof HTMLImageElement) fit();
        }, true);
    })();
    """
}

/// Reading web view for iPhone. The SwiftUI header lives inside the scroll view's top inset,
/// so it scrolls with the message and a drag that starts on it scrolls the page.
final class MailReaderWebView: WKWebView {
    private var host: UIHostingController<AnyView>?
    private var headerHeight: CGFloat = 0
    private var pendingScrollToTop = false
    private var offsetObservation: NSKeyValueObservation?

    func setHeader(_ header: AnyView?) {
        if let header {
            if let host {
                host.rootView = header
                host.view.isHidden = false
            } else {
                let host = UIHostingController(rootView: header)
                host.safeAreaRegions = []
                host.view.backgroundColor = .clear
                scrollView.addSubview(host.view)
                self.host = host
                // Keep the header in view horizontally while a zoomed message is panned sideways.
                offsetObservation = scrollView.observe(\.contentOffset) { [weak self] _, _ in
                    MainActor.assumeIsolated { self?.pinHeader() }
                }
            }
        } else {
            host?.view.isHidden = true
        }
        setNeedsLayout()
    }

    func scrollToTop() {
        pendingScrollToTop = true
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let width = scrollView.bounds.width
        guard width > 0 else { return }
        var height: CGFloat = 0
        if let host, !host.view.isHidden {
            host.view.setNeedsLayout()
            height = ceil(host.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height)
        }
        if height != headerHeight {
            let atTop = scrollView.contentOffset.y <= -scrollView.adjustedContentInset.top + 1
            headerHeight = height
            scrollView.contentInset.top = height
            if atTop { pendingScrollToTop = true }
        }
        if pendingScrollToTop {
            pendingScrollToTop = false
            scrollView.contentOffset = CGPoint(x: 0, y: -scrollView.adjustedContentInset.top)
        }
        host?.view.frame = CGRect(x: scrollView.contentOffset.x, y: -height, width: width, height: height)
    }

    private func pinHeader() {
        guard let view = host?.view, view.frame.origin.x != scrollView.contentOffset.x else { return }
        view.frame.origin.x = scrollView.contentOffset.x
    }
}
#endif

#if os(macOS)
@MainActor
extension WKWebView {
    func useUnobscuredViewport() {
        // The pane is below the title bar. Changing the default zero inset opts out of WebKit's synchronous title-bar layout.
        obscuredContentInsets = NSEdgeInsets(top: 1, left: 0, bottom: 0, right: 0)
        obscuredContentInsets = NSEdgeInsets()
    }
}
#endif
