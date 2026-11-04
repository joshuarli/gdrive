import Foundation
import Security
import Testing

@testable import GCSFCore

@Suite struct PlatformBoundaryTests {
    @Test func ordinaryKeychainKeepsSessionsSeparateAndUpdatesTokens() async throws {
        let service = "com.joshuarli.gcsf.test.\(UUID().uuidString)"
        let store = UserKeychainRefreshTokenStore(service: service)
        defer {
            SecItemDelete([
                kSecClass as String: kSecClassGenericPassword,
                kSecAttrService as String: service,
            ] as CFDictionary)
        }
        #expect(try await store.load(session: "first") == nil)
        try await store.store(session: "first", refreshToken: "original")
        try await store.store(session: "second", refreshToken: "other")
        try await store.store(session: "first", refreshToken: "replacement")
        #expect(try await store.load(session: "first") == "replacement")
        #expect(try await store.load(session: "second") == "other")
        try await store.remove(session: "first")
        #expect(try await store.load(session: "first") == nil)
        #expect(try await store.load(session: "second") == "other")
    }
}
