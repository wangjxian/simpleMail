import SwiftUI

@main
struct SimpleMailApp: App {
    var body: some Scene {
        Window("SimpleMail M1", id: "debug") {
            DebugView()
        }
        .defaultSize(width: 780, height: 760)
    }
}
