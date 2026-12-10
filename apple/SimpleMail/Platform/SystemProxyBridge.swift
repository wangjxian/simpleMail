import CFNetwork
import Foundation
import SimpleMailCore

final class SystemProxyBridge: SystemProxyResolver {
    func resolve(url: String) throws -> ProxyOptions {
        guard let url = URL(string: url), url.host != nil,
              let settings = CFNetworkCopySystemProxySettings()?.takeRetainedValue() else {
            throw MailError.Failed(message: "无法读取系统代理")
        }
        let dictionary = settings as NSDictionary
        #if os(macOS)
        let autoKeys = [kCFNetworkProxiesProxyAutoConfigEnable, kCFNetworkProxiesProxyAutoDiscoveryEnable]
        #else
        let autoKeys = [kCFNetworkProxiesProxyAutoConfigEnable]
        #endif
        guard !autoKeys.contains(where: { (dictionary[$0] as? NSNumber)?.boolValue == true }) else {
            throw MailError.Failed(message: "不支持 PAC / 自动代理发现，请改用显式代理")
        }

        let proxies = CFNetworkCopyProxiesForURL(url as CFURL, settings).takeRetainedValue() as NSArray
        guard let route = proxies.firstObject as? NSDictionary,
              let type = route[kCFProxyTypeKey] as? String else {
            throw MailError.Failed(message: "无法解析系统代理")
        }
        if type == kCFProxyTypeNone as String { return .direct }
        let scheme: String
        if type == (kCFProxyTypeSOCKS as String) {
            scheme = "socks5"
        } else if [kCFProxyTypeHTTP, kCFProxyTypeHTTPS].contains(where: { type == ($0 as String) }) {
            scheme = "http"
        } else if [kCFProxyTypeAutoConfigurationURL, kCFProxyTypeAutoConfigurationJavaScript].contains(where: { type == ($0 as String) }) {
            throw MailError.Failed(message: "不支持 PAC，请改用显式代理")
        } else {
            throw MailError.Failed(message: "系统代理类型不受支持")
        }

        guard let host = route[kCFProxyHostNameKey] as? String, !host.isEmpty,
              let port = route[kCFProxyPortNumberKey] as? NSNumber, (1...65535).contains(port.intValue) else {
            throw MailError.Failed(message: "系统代理缺少有效的主机或端口")
        }
        let address = host.contains(":") && !host.hasPrefix("[") ? "[\(host)]" : host
        return .explicit(
            url: "\(scheme)://\(address):\(port.intValue)",
            username: route[kCFProxyUsernameKey] as? String ?? "",
            password: route[kCFProxyPasswordKey] as? String ?? ""
        )
    }
}
