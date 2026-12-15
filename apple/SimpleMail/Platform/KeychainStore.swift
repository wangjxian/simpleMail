import Foundation
import Security
import SimpleMailCore

enum KeychainStore {
    static func get(_ key: String) throws -> String? {
        var query = item(key)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        try check(status)
        guard let data = result as? Data, let value = String(data: data, encoding: .utf8) else {
            throw AppError("钥匙串条目格式无效")
        }
        return value
    }

    static func contains(_ key: String) throws -> Bool {
        let status = SecItemCopyMatching(item(key) as CFDictionary, nil)
        if status == errSecItemNotFound { return false }
        try check(status)
        return true
    }

    static func set(_ value: String, for key: String) throws {
        let query = item(key)
        let attributes = [kSecValueData as String: Data(value.utf8)]
        let status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            var newItem = query
            newItem.merge(attributes) { _, new in new }
            #if os(iOS)
            newItem[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
            #endif
            try check(SecItemAdd(newItem as CFDictionary, nil))
        } else {
            try check(status)
        }
    }

    static func remove(_ key: String) throws {
        let status = SecItemDelete(item(key) as CFDictionary)
        if status != errSecItemNotFound { try check(status) }
    }

    private static func item(_ key: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Bundle.main.bundleIdentifier!,
            kSecAttrAccount as String: key,
        ]
    }

    private static func check(_ status: OSStatus) throws {
        guard status == errSecSuccess else {
            let detail = SecCopyErrorMessageString(status, nil) as String? ?? "OSStatus \(status)"
            throw AppError("钥匙串操作失败（\(detail)）")
        }
    }
}

final class KeychainSecretStore: SecretStore {
    func getSecret(key: String) throws -> String? {
        do {
            let value = try KeychainStore.get(key)
            // The Rust relay reads only a subset of the stored configuration.
            if key == PushConfiguration.storageKey, let value, PushConfiguration.decode(value) == nil { return nil }
            return value
        }
        catch { throw MailError.Failed(message: error.localizedDescription) }
    }

    func setSecret(key: String, value: String) throws {
        do { try KeychainStore.set(value, for: key) }
        catch { throw MailError.Failed(message: error.localizedDescription) }
    }

    func deleteSecret(key: String) throws {
        do { try KeychainStore.remove(key) }
        catch { throw MailError.Failed(message: error.localizedDescription) }
    }
}

struct AppError: LocalizedError {
    var errorDescription: String?
    init(_ message: String) { errorDescription = message }
}
