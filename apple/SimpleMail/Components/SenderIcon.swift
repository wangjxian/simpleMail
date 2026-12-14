import CryptoKit
import Foundation
import ImageIO
import SwiftUI
import Synchronization

/// A sender brand icon, already cropped to its visible pixels.
struct SenderIcon: @unchecked Sendable {
    // CGImage is immutable once created.
    let image: CGImage
    /// Full-bleed squares and circles fill the avatar. Other logos sit on a plate.
    let fillsAvatar: Bool
    /// Mostly white logos need a dark plate to stay visible.
    let darkPlate: Bool
}

/// Loads sender brand icons from the Twenty icon service and keeps them in the app cache.
/// Only the sender's domain is sent. Personal mailbox providers are never requested,
/// so a friend writing from Gmail keeps their initials instead of the Gmail logo.
final class SenderIconStore: Sendable {
    static let shared = SenderIconStore()
    static let enabledKey = "senderBrandIcons"
    static let serviceHost = "twenty-icons.com"

    private enum Entry: Sendable {
        case icon(SenderIcon)
        case missing
    }

    private static let iconLifetime: TimeInterval = 30 * 24 * 60 * 60
    private static let missingLifetime: TimeInterval = 24 * 60 * 60
    private static let failureBackoff: TimeInterval = 10 * 60
    private static let maxBytes = 256 * 1024
    private static let pixelSize = 128

    private let memory = Mutex<[String: Entry]>([:])
    private let loads = Mutex<[String: Task<SenderIcon?, Never>]>([:])
    private let failedAt = Mutex<[String: Date]>([:])
    private let directory: URL?
    private let session: URLSession

    private init() {
        directory = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
            .appending(path: "SenderIcons", directoryHint: .isDirectory)
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpCookieStorage = nil
        configuration.httpShouldSetCookies = false
        configuration.urlCache = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = 8
        configuration.timeoutIntervalForResource = 15
        configuration.httpMaximumConnectionsPerHost = 4
        configuration.httpAdditionalHeaders = ["User-Agent": "SimpleMail sender icon", "Accept": "image/png,image/*;q=0.8"]
        session = URLSession(configuration: configuration)
    }

    // MARK: Domains

    private static let personalDomains: Set<String> = [
        "gmail.com", "googlemail.com", "outlook.com", "hotmail.com", "live.com", "msn.com", "live.cn",
        "icloud.com", "me.com", "mac.com", "yahoo.com", "ymail.com", "rocketmail.com", "aol.com",
        "proton.me", "protonmail.com", "protonmail.ch", "pm.me", "tutanota.com", "tuta.io", "tutamail.com",
        "gmx.com", "gmx.net", "gmx.de", "web.de", "mail.com", "mail.ru", "yandex.com", "yandex.ru",
        "zoho.com", "zohomail.com", "fastmail.com", "hey.com", "mailbox.org", "posteo.de", "hushmail.com",
        "qq.com", "foxmail.com", "163.com", "126.com", "yeah.net", "188.com", "sina.com", "sina.cn",
        "sohu.com", "aliyun.com", "139.com", "189.cn", "wo.cn", "21cn.com", "tom.com",
        "naver.com", "daum.net", "hanmail.net", "yahoo.co.jp", "yahoo.co.uk", "hotmail.co.uk",
        "btinternet.com", "comcast.net", "verizon.net", "att.net", "orange.fr", "free.fr", "laposte.net",
        "libero.it", "t-online.de", "seznam.cz", "rediffmail.com",
    ]

    /// Lower-case DNS host of a company sender, or nil for personal mailboxes and unusable addresses.
    static func host(for address: String) -> String? {
        guard let at = address.lastIndex(of: "@") else { return nil }
        let host = address[address.index(after: at)...]
            .trimmingCharacters(in: CharacterSet(charactersIn: " <>.\t")).lowercased()
        let labels = host.split(separator: ".", omittingEmptySubsequences: false)
        guard host.count <= 253, labels.count >= 2,
              labels.allSatisfy({ label in
                  !label.isEmpty && label.count <= 63 && !label.hasPrefix("-") && !label.hasSuffix("-")
                      && label.unicodeScalars.allSatisfy { ("a"..."z").contains($0) || ("0"..."9").contains($0) || $0 == "-" }
              }),
              labels.last?.allSatisfy(\.isNumber) == false
        else { return nil }
        if personalDomains.contains(host) || personalDomains.contains(brandDomain(host)) { return nil }
        return host
    }

    /// The registrable part of a host, so `email.apple.com` asks for `apple.com` first.
    /// Common country second-level suffixes such as `com.cn` and `co.uk` keep one more label.
    static func brandDomain(_ host: String) -> String {
        let labels = host.split(separator: ".")
        guard labels.count > 2 else { return host }
        let secondLevel = ["ac", "co", "com", "edu", "gov", "net", "org"].contains(String(labels[labels.count - 2]))
            && labels[labels.count - 1].count == 2
        return labels.suffix(secondLevel ? 3 : 2).joined(separator: ".")
    }

    // MARK: Lookup

    /// Icon already in memory. `.some(nil)` means the domain is known to have no icon.
    func cachedIcon(for host: String) -> SenderIcon?? {
        switch memory.withLock({ $0[host] }) {
        case let .icon(icon): .some(icon)
        case .missing: .some(nil)
        case nil: nil
        }
    }

    func icon(for host: String) async -> SenderIcon? {
        if let cached = cachedIcon(for: host) { return cached }
        let task = loads.withLock { loads in
            if let task = loads[host] { return task }
            let task = Task.detached(priority: .utility) { [self] in await load(host) }
            loads[host] = task
            return task
        }
        let icon = await task.value
        loads.withLock { _ = $0.removeValue(forKey: host) }
        return icon
    }

    private func load(_ host: String) async -> SenderIcon? {
        let files = cacheFiles(host)
        if let files, let data = Self.freshData(files.icon, lifetime: Self.iconLifetime), let icon = Self.decode(data) {
            remember(host, .icon(icon))
            return icon
        }
        if let files, Self.freshData(files.missing, lifetime: Self.missingLifetime) != nil {
            remember(host, .missing)
            return nil
        }
        if let failed = failedAt.withLock({ $0[host] }), Date.now.timeIntervalSince(failed) < Self.failureBackoff {
            return nil
        }

        let brand = Self.brandDomain(host)
        var failed = false
        for candidate in brand == host ? [host] : [brand, host] {
            switch await fetch(candidate) {
            case let .found(data, icon):
                if let files { Self.write(data, to: files.icon, removing: files.missing) }
                remember(host, .icon(icon))
                return icon
            case .notFound:
                continue
            case .failed:
                failed = true
            }
        }
        if failed {
            failedAt.withLock { $0[host] = .now }
        } else {
            if let files { Self.write(Data(), to: files.missing, removing: files.icon) }
            remember(host, .missing)
        }
        return nil
    }

    private func remember(_ host: String, _ entry: Entry) {
        memory.withLock { cache in
            if cache.count > 512 { cache.removeAll(keepingCapacity: true) }
            cache[host] = entry
        }
    }

    private enum FetchResult {
        case found(Data, SenderIcon)
        case notFound
        case failed
    }

    private func fetch(_ domain: String) async -> FetchResult {
        guard let url = URL(string: "https://\(Self.serviceHost)/\(domain)/\(Self.pixelSize)") else { return .failed }
        do {
            let (data, response) = try await session.data(from: url, delegate: ServiceRedirects.shared)
            guard let http = response as? HTTPURLResponse else { return .failed }
            if http.statusCode == 404 || http.statusCode == 410 { return .notFound }
            guard http.statusCode == 200, data.count <= Self.maxBytes,
                  http.mimeType?.lowercased().hasPrefix("image/") == true else { return .failed }
            guard let icon = Self.decode(data) else { return .notFound }
            return .found(data, icon)
        } catch {
            return .failed
        }
    }

    // MARK: Disk cache

    private func cacheFiles(_ host: String) -> (icon: URL, missing: URL)? {
        guard let directory else { return nil }
        let key = SHA256.hash(data: Data(host.utf8)).map { String(format: "%02x", $0) }.joined()
        return (directory.appending(path: "\(key).icon"), directory.appending(path: "\(key).missing"))
    }

    private static func freshData(_ url: URL, lifetime: TimeInterval) -> Data? {
        guard let values = try? url.resourceValues(forKeys: [.contentModificationDateKey, .fileSizeKey]),
              let modified = values.contentModificationDate, Date.now.timeIntervalSince(modified) < lifetime,
              (values.fileSize ?? 0) <= maxBytes else { return nil }
        return try? Data(contentsOf: url)
    }

    private static func write(_ data: Data, to url: URL, removing stale: URL) {
        let manager = FileManager.default
        try? manager.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try? data.write(to: url, options: .atomic)
        try? manager.removeItem(at: stale)
    }

    // MARK: Decoding

    /// Decodes at most 128 px, then crops to the visible logo and picks how the avatar shows it.
    static func decode(_ data: Data) -> SenderIcon? {
        guard data.count <= maxBytes,
              let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary),
              CGImageSourceGetCount(source) > 0,
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                  kCGImageSourceCreateThumbnailFromImageAlways: true,
                  kCGImageSourceCreateThumbnailWithTransform: true,
                  kCGImageSourceThumbnailMaxPixelSize: pixelSize,
              ] as CFDictionary)
        else { return nil }
        let width = image.width, height = image.height
        guard width >= 8, height >= 8, let space = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width * 4, space: space,
                                          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        guard drawn else { return nil }
        // Row 0 of the bitmap is the top row, the same origin `CGImage.cropping(to:)` uses.
        func alpha(_ x: Int, _ y: Int) -> UInt8 { pixels[(y * width + x) * 4 + 3] }

        var minX = width, minY = height, maxX = -1, maxY = -1
        var weight = 0.0, light = 0.0
        for y in 0..<height {
            for x in 0..<width {
                let index = (y * width + x) * 4
                let a = pixels[index + 3]
                guard a > 24 else { continue }
                minX = min(minX, x); maxX = max(maxX, x)
                minY = min(minY, y); maxY = max(maxY, y)
                let opacity = Double(a) / 255
                // Premultiplied channels: divide by alpha to read the real colour.
                let luminance = (0.2126 * Double(pixels[index]) + 0.7152 * Double(pixels[index + 1])
                    + 0.0722 * Double(pixels[index + 2])) / (255 * opacity)
                weight += opacity
                light += opacity * luminance
            }
        }
        guard maxX >= minX, maxY >= minY else { return nil }
        let bounds = CGRect(x: minX, y: minY, width: maxX - minX + 1, height: maxY - minY + 1)
        let edge = 2
        let midX = (minX + maxX) / 2, midY = (minY + maxY) / 2
        // A shape that touches the middle of all four edges of its bounds is a full-bleed circle or square.
        let fills = bounds.width >= CGFloat(width) * 0.9 && bounds.height >= CGFloat(height) * 0.9
            && [(midX, minY + edge), (midX, maxY - edge), (minX + edge, midY), (maxX - edge, midY)]
                .allSatisfy { alpha($0.0, $0.1) > 200 }
        let darkPlate = !fills && weight > 0 && light / weight > 0.9
        guard let cropped = image.cropping(to: bounds) else { return nil }
        return SenderIcon(image: cropped, fillsAvatar: fills, darkPlate: darkPlate)
    }
}

/// Follows redirects only within the icon service over HTTPS.
private final class ServiceRedirects: NSObject, URLSessionTaskDelegate, Sendable {
    static let shared = ServiceRedirects()

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest) async -> URLRequest? {
        guard let url = request.url, url.scheme == "https", let host = url.host()?.lowercased(),
              host == SenderIconStore.serviceHost || host.hasSuffix("." + SenderIconStore.serviceHost) else { return nil }
        return request
    }
}
