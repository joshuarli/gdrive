import Foundation
import Security

public struct UserKeychainRefreshTokenStore: RefreshTokenStore {
    private let service: String

    public init() {
        self.service = "com.joshuarli.gcsf.user"
    }

    init(service: String) {
        self.service = service
    }

    public func load(session: String) async throws -> String? {
        var query = attributes(session: session)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        switch status {
        case errSecSuccess:
            guard let data = result as? Data, let token = String(data: data, encoding: .utf8), !token.isEmpty else {
                throw KeychainStoreError.unreadable
            }
            return token
        case errSecItemNotFound:
            return nil
        default:
            throw KeychainStoreError.status(status)
        }
    }

    public func store(session: String, refreshToken: String) async throws {
        guard let data = refreshToken.data(using: .utf8), !refreshToken.isEmpty else {
            throw KeychainStoreError.unreadable
        }
        let query = attributes(session: session)
        let value = [kSecValueData as String: data] as CFDictionary
        let updated = SecItemUpdate(query as CFDictionary, value)
        if updated == errSecSuccess { return }
        guard updated == errSecItemNotFound else { throw KeychainStoreError.status(updated) }
        var item = query
        item[kSecValueData as String] = data
        let added = SecItemAdd(item as CFDictionary, nil)
        if added == errSecDuplicateItem {
            let retried = SecItemUpdate(query as CFDictionary, value)
            guard retried == errSecSuccess else { throw KeychainStoreError.status(retried) }
        } else if added != errSecSuccess {
            throw KeychainStoreError.status(added)
        }
    }

    public func remove(session: String) async throws {
        let status = SecItemDelete(attributes(session: session) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw KeychainStoreError.status(status)
        }
    }

    private func attributes(session: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: session,
        ]
    }
}
