import Darwin
import Foundation

/// One newline-delimited request per connection. Only the current macOS user may connect.
final class AgentSocket {
    private let source: DispatchSourceRead
    typealias Handler = @MainActor @Sendable (Data) async -> Data

    init(path: String, handle: @escaping Handler) throws {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        guard path.utf8.count < MemoryLayout.size(ofValue: address.sun_path) else {
            throw AppError("本地通信路径过长")
        }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: path.utf8) }
        let lock = open(path + ".lock", O_CREAT | O_RDWR | O_CLOEXEC | O_NOFOLLOW, 0o600)
        guard lock >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        guard flock(lock, LOCK_EX | LOCK_NB) == 0 else {
            close(lock)
            throw AppError("Agent 接口正在使用中")
        }
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        unlink(path)
        let result = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard result == 0, chmod(path, 0o600) == 0, listen(fd, 8) == 0,
              fcntl(fd, F_SETFL, O_NONBLOCK) == 0 else {
            let error = POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            close(fd)
            close(lock)
            throw error
        }
        source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: .main)
        let slots = DispatchSemaphore(value: 4)
        source.setEventHandler {
            let client = accept(fd, nil, nil)
            guard client >= 0 else { return }
            guard slots.wait(timeout: .now()) == .success else { close(client); return }
            Task.detached {
                defer { close(client); slots.signal() }
                await Self.serve(client, handle)
            }
        }
        source.setCancelHandler {
            close(fd)
            unlink(path)
            close(lock)
        }
        source.resume()
    }

    deinit { source.cancel() }

    private static func serve(_ fd: Int32, _ handle: Handler) async {
        var uid: uid_t = 0, gid: gid_t = 0
        var one: Int32 = 1
        var timeout = timeval(tv_sec: 5, tv_usec: 0)
        let size = socklen_t(MemoryLayout<timeval>.size)
        guard getpeereid(fd, &uid, &gid) == 0, uid == geteuid(),
              fcntl(fd, F_SETFL, 0) == 0,
              setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, 4) == 0,
              setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, size) == 0,
              setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, size) == 0 else { return }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
        var input = Data()
        let deadline = ContinuousClock.now + .seconds(10)
        while ContinuousClock.now < deadline {
            var bytes = [UInt8](repeating: 0, count: 8192)
            let n = recv(fd, &bytes, bytes.count, 0)
            guard n > 0, input.count + n <= 1_048_577 else { return }
            input.append(contentsOf: bytes.prefix(n))
            if input.last == 10 {
                let output = await handle(input)
                try? file.write(contentsOf: output)
                return
            }
        }
    }
}
