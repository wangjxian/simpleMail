import CloudKit
import CryptoKit
import Foundation
import Security

enum CloudFailure: Error {
    case unavailable, switched, conflict, invalid, missingPassword, duplicatePassword, keychain, locked, untagged
}

func accountDigest(_ value: String) -> String {
    SHA256.hash(data: Data(value.utf8)).map { String(format: "%02x", $0) }.joined()
}

@MainActor protocol ConfigSyncProvider {
    func identity() async throws -> String
    func read(owner: String, initial: Bool) async throws -> Data?
    func save(_ data: Data, owner: String) async throws
}

@MainActor final class CloudAccounts: ConfigSyncProvider {
    static let containerID = "iCloud.dev.wangjx.SimpleMail"

    static func configured() -> CloudAccounts? {
        guard Bundle.main.object(forInfoDictionaryKey: "SMCloudSigning") as? String == "YES",
              Bundle.main.object(forInfoDictionaryKey: "SMCloudContainer") as? String == containerID else { return nil }
        #if os(macOS)
        guard let task = SecTaskCreateFromSelf(nil),
              let ids = SecTaskCopyValueForEntitlement(task, "com.apple.developer.icloud-container-identifiers" as CFString, nil) as? [String],
              ids == [containerID],
              let services = SecTaskCopyValueForEntitlement(task, "com.apple.developer.icloud-services" as CFString, nil) as? [String],
              services.contains("CloudKit") else { return nil }
        #endif
        return CloudAccounts()
    }

    private lazy var container = CKContainer(identifier: Self.containerID)
    private var record: CKRecord?

    func identity() async throws -> String {
        switch try await container.accountStatus() {
        case .available: return accountDigest(try await container.userRecordID().recordName)
        case .noAccount: throw CloudFailure.switched
        default: throw CloudFailure.unavailable
        }
    }

    // A write can only succeed in the private zone created for the pinned user.
    func read(owner: String, initial: Bool) async throws -> Data? {
        record = nil
        let db = container.privateCloudDatabase
        let zone = CKRecordZone(zoneName: "Accounts-" + owner)
        let id = CKRecord.ID(recordName: "v1", zoneID: zone.zoneID)
        do {
            let fetched = try await db.record(for: id)
            guard fetched.recordType == "MailAccounts",
                  let data = fetched.encryptedValues["configuration"] as? Data else { throw CloudFailure.invalid }
            record = fetched
            return data
        } catch let error as CKError where initial && (error.code == .unknownItem || error.code == .zoneNotFound) {
            guard error.userInfo[CKErrorUserDidResetEncryptedDataKey] == nil else { throw CloudFailure.invalid }
            if error.code == .zoneNotFound {
                guard try await identity() == owner else { throw CloudFailure.switched }
                try Task.checkCancellation()
                _ = try await db.save(zone)
            }
            record = CKRecord(recordType: "MailAccounts", recordID: id)
            return nil
        }
    }

    func save(_ data: Data, owner: String) async throws {
        guard let record, record.recordID.zoneID.zoneName == "Accounts-" + owner else { throw CloudFailure.switched }
        record.encryptedValues["configuration"] = data as NSData
        do {
            let result = try await container.privateCloudDatabase.modifyRecords(
                saving: [record], deleting: [], savePolicy: .ifServerRecordUnchanged, atomically: true)
            guard let saved = result.saveResults[record.recordID] else { throw CloudFailure.unavailable }
            _ = try saved.get()
        } catch let error as CKError {
            if error.code == .serverRecordChanged ||
                (error.partialErrorsByItemID?[record.recordID] as? CKError)?.code == .serverRecordChanged {
                throw CloudFailure.conflict
            }
            throw error
        }
    }
}

protocol SharedPasswords: Sendable {
    func read(_ key: String) throws -> String?
    func add(_ password: String, key: String, tag: Data) throws
    func tag(_ key: String) throws -> Data?
    func remove(_ key: String, matching tag: Data) throws -> Bool
}

struct CloudPasswords: SharedPasswords {
    private func query(_ key: String) throws -> [String: Any] {
        guard let group = Bundle.main.object(forInfoDictionaryKey: "SMCloudKeychainGroup") as? String,
              group.range(of: #"^[A-Z0-9]{10}\.dev\.wangjx\.SimpleMail\.shared$"#, options: .regularExpression) != nil
        else { throw CloudFailure.keychain }
        return [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "dev.wangjx.SimpleMail.shared-password.v1",
            kSecAttrAccount as String: key,
            kSecAttrAccessGroup as String: group,
            kSecAttrSynchronizable as String: true,
            kSecUseDataProtectionKeychain as String: true,
        ]
    }

    func read(_ key: String) throws -> String? {
        var item = try query(key)
        item[kSecReturnData as String] = true
        item[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(item as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data,
              let password = String(data: data, encoding: .utf8), !password.isEmpty else { throw CloudFailure.keychain }
        return password
    }

    func tag(_ key: String) throws -> Data? {
        var item = try query(key)
        item[kSecReturnAttributes as String] = true
        item[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(item as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        if status == errSecInteractionNotAllowed { throw CloudFailure.locked }
        guard status == errSecSuccess, let attributes = result as? [String: Any] else { throw CloudFailure.keychain }
        guard let tag = attributes[kSecAttrGeneric as String] as? Data, !tag.isEmpty else { throw CloudFailure.untagged }
        return tag
    }

    func add(_ password: String, key: String, tag: Data) throws {
        var item = try query(key)
        item[kSecAttrGeneric as String] = tag
        item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlocked
        item[kSecValueData as String] = Data(password.utf8)
        let status = SecItemAdd(item as CFDictionary, nil)
        if status == errSecDuplicateItem { throw CloudFailure.duplicatePassword }
        guard status == errSecSuccess else { throw CloudFailure.keychain }
    }

    func remove(_ key: String, matching tag: Data) throws -> Bool {
        var item = try query(key)
        item[kSecAttrGeneric as String] = tag
        let status = SecItemDelete(item as CFDictionary)
        if status == errSecItemNotFound { return false }
        if status == errSecInteractionNotAllowed { throw CloudFailure.locked }
        guard status == errSecSuccess else { throw CloudFailure.keychain }
        return true
    }
}
