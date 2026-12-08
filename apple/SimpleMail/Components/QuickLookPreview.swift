import AppKit
import Quartz
import SwiftUI

@MainActor
final class QuickLookPreview: NSObject, @preconcurrency QLPreviewPanelDataSource, QLPreviewPanelDelegate {
    private var urls: [URL] = []
    fileprivate weak var responder: QuickLookAnchor.PreviewResponder?

    func show(_ urls: [URL]) {
        guard !urls.isEmpty, let panel = QLPreviewPanel.shared() else { return }
        self.urls = urls
        if let responder { responder.window?.makeFirstResponder(responder) }
        panel.updateController()
        if let responder, panel.currentController == nil || (panel.currentController as? QuickLookAnchor.PreviewResponder) === responder {
            panel.dataSource = self
            panel.delegate = self
        }
        panel.reloadData()
        panel.makeKeyAndOrderFront(nil)
    }

    func dismiss() {
        urls = []
        guard QLPreviewPanel.sharedPreviewPanelExists(), let panel = QLPreviewPanel.shared(), panel.dataSource === self else { return }
        panel.dataSource = nil
        panel.delegate = nil
        panel.orderOut(nil)
        if panel.isVisible { panel.order(.out, relativeTo: 0) }
    }

    func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int { urls.count }

    func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> (any QLPreviewItem)! {
        urls[index] as NSURL
    }
}

struct QuickLookAnchor: NSViewRepresentable {
    let preview: QuickLookPreview

    func makeNSView(context: Context) -> PreviewResponder {
        let view = PreviewResponder()
        view.preview = preview
        preview.responder = view
        return view
    }

    func updateNSView(_ view: PreviewResponder, context: Context) {}

    final class PreviewResponder: NSView {
        var preview: QuickLookPreview?
        override var acceptsFirstResponder: Bool { true }

        override func viewWillMove(toWindow newWindow: NSWindow?) {
            if newWindow == nil { preview?.dismiss() }
            super.viewWillMove(toWindow: newWindow)
        }

        override func acceptsPreviewPanelControl(_ panel: QLPreviewPanel!) -> Bool {
            MainActor.assumeIsolated { preview != nil }
        }

        override func beginPreviewPanelControl(_ panel: QLPreviewPanel!) {
            MainActor.assumeIsolated {
                panel.dataSource = preview
                panel.delegate = preview
            }
        }

        override func endPreviewPanelControl(_ panel: QLPreviewPanel!) {
            MainActor.assumeIsolated {
                panel.dataSource = nil
                panel.delegate = nil
            }
        }
    }
}
