import Network
import SimpleMailCore
import Synchronization

final class NetworkMonitor {
    private let monitor = NWPathMonitor()

    init(engine: SimpleMailEngine, sync: AccountSync) {
        let lastRoute = Mutex<[String]?>(nil)
        monitor.pathUpdateHandler = { path in
            // Wi-Fi/cellular handoffs and VPN reconnects keep the path satisfied but strand open
            // connections, so any change of interfaces wakes the sync loops just like reconnecting.
            let route = path.status == .satisfied ? path.availableInterfaces.map(\.name) : nil
            let changed = lastRoute.withLock { previous in
                defer { previous = route }
                return route != nil && route != previous
            }
            if changed {
                try? engine.onNetworkOnline()
                Task { @MainActor in sync.request() }
            }
        }
        monitor.start(queue: DispatchQueue(label: "dev.wangjx.SimpleMail.network"))
    }

    deinit { monitor.cancel() }
}
