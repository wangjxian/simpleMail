import AuthenticationServices
import CryptoKit
import Foundation
import Security
import Synchronization

@MainActor
final class OAuthSession: NSObject, ASWebAuthenticationPresentationContextProviding {
    private let window: ASPresentationAnchor

    init(window: ASPresentationAnchor) { self.window = window }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        window
    }

    func authorize(clientID: String, redirectURI: String) async throws -> (code: String, verifier: String) {
        guard let redirect = URLComponents(string: redirectURI), let scheme = redirect.scheme else {
            throw AppError("Google 回调地址无效")
        }
        let verifier = try randomString()
        let state = try randomString()
        let challenge = base64URL(Data(SHA256.hash(data: Data(verifier.utf8))))
        var url = URLComponents()
        url.scheme = "https"
        url.host = "accounts.google.com"
        url.path = "/o/oauth2/v2/auth"
        url.queryItems = [
            URLQueryItem(name: "client_id", value: clientID),
            URLQueryItem(name: "redirect_uri", value: redirectURI),
            URLQueryItem(name: "response_type", value: "code"),
            URLQueryItem(name: "scope", value: "https://mail.google.com/"),
            URLQueryItem(name: "access_type", value: "offline"),
            URLQueryItem(name: "prompt", value: "consent"),
            URLQueryItem(name: "code_challenge", value: challenge),
            URLQueryItem(name: "code_challenge_method", value: "S256"),
            URLQueryItem(name: "state", value: state),
        ]
        guard let authorizationURL = url.url else { throw AppError("Google 授权地址无效") }

        let pending = Mutex<CheckedContinuation<URL, any Error>?>(nil)
        let finish: @Sendable (Result<URL, any Error>) -> Void = { result in
            let callback = pending.withLock { stored in
                let callback = stored
                stored = nil
                return callback
            }
            callback?.resume(with: result)
        }
        // AuthenticationServices can invoke this completion off the main actor.
        let browser = ASWebAuthenticationSession(url: authorizationURL, callback: .customScheme(scheme)) { @Sendable callback, error in
            if let callback {
                finish(.success(callback))
            } else if (error as? ASWebAuthenticationSessionError)?.code == .canceledLogin {
                finish(.failure(AppError("Google 授权已取消")))
            } else {
                finish(.failure(AppError("系统浏览器会话失败")))
            }
        }
        browser.presentationContextProvider = self
        defer {
            browser.cancel()
            // The browser keeps its presentation provider weakly.
            withExtendedLifetime(self) {}
        }
        let cancelBrowser: @MainActor @Sendable () -> Void = { browser.cancel() }
        let callback: URL = try await withTaskCancellationHandler {
            try Task.checkCancellation()
            return try await withCheckedThrowingContinuation { continuation in
                pending.withLock { $0 = continuation }
                if !browser.start() {
                    finish(.failure(AppError("无法启动系统浏览器会话")))
                }
            }
        } onCancel: {
            Task { @MainActor in
                finish(.failure(CancellationError()))
                cancelBrowser()
            }
        }
        try Task.checkCancellation()
        guard let result = URLComponents(url: callback, resolvingAgainstBaseURL: false),
              result.scheme?.caseInsensitiveCompare(scheme) == .orderedSame, result.path == redirect.path, result.host == nil,
              result.fragment == nil else {
            throw AppError("Google 回调地址不匹配")
        }
        let query = result.queryItems ?? []
        guard query.filter({ $0.name == "state" }).map(\.value) == [state] else {
            throw AppError("Google 回调 state 不匹配")
        }
        if query.contains(where: { $0.name == "error" }) { throw AppError("Google 拒绝了授权") }
        let codes = query.filter { $0.name == "code" }
        guard codes.count == 1, let code = codes[0].value, !code.isEmpty else {
            throw AppError("Google 回调缺少授权码")
        }
        return (code, verifier)
    }

    private func randomString() throws -> String {
        var bytes = [UInt8](repeating: 0, count: 32)
        let status = bytes.withUnsafeMutableBytes { buffer in
            SecRandomCopyBytes(kSecRandomDefault, buffer.count, buffer.baseAddress!)
        }
        guard status == errSecSuccess else { throw AppError("无法生成 OAuth 安全随机数") }
        return base64URL(Data(bytes))
    }

    private func base64URL(_ data: Data) -> String {
        data.base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }
}
