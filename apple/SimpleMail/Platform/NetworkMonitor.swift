import Network
import SimpleMailCore
import Synchronization

final class NetworkMonitor {
    private let monitor = NWPathMonitor()

    init(engine: SimpleMailEngine) {
        let wasOnline = Mutex(false)
        monitor.pathUpdateHandler = { path in
            let online = path.status == .satisfied
            let recovered = wasOnline.withLock { previous in
                defer { previous = online }
                return online && !previous
            }
            if recovered { try? engine.onNetworkOnline() }
        }
        monitor.start(queue: DispatchQueue(label: "dev.wangjx.SimpleMail.network"))
    }

    deinit { monitor.cancel() }
}
