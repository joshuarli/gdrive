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

    @Test func productionSessionUsesTheSuppliedStateDirectory() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-session-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(
            DriveSettings(clientSecret: "{\"installed\":{\"client_id\":\"cid\",\"client_secret\":\"secret\"}}"),
            container: container
        )
        let config = try Data(contentsOf: DriveSettingsStore.fileURL(container: container))
        let engine = LiveSession.production(session: "primary", container: container, tokens: SessionTokens())
        let root = try await engine.attributes(Inode(rawValue: 1))
        #expect(root.kind == .directory)
        #expect(FileManager.default.fileExists(atPath: ContainerFiles.index(container).path))
        #expect(FileManager.default.fileExists(atPath: ContainerFiles.journal(container).path))
        #expect(try Data(contentsOf: DriveSettingsStore.fileURL(container: container)) == config)
    }


    @Test func commandListUsesTheSuppliedStateDirectory() throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-commands-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(sessions: ["fixture"]), container: container)
        let environment = GCSFCommandEnvironment(
            container: container,
            mountSingleVolume: { _, _, _, _ in },
            unmount: { _ in },
            openBrowser: { _ in },
            tokenEndpoint: URL(string: "http://127.0.0.1:9/token")!,
            tokens: SessionTokens(),
            legacyConfigDirectory: container.appending(path: "legacy")
        )
        let result = GCSFCommandLine.execute(["list"], environment: environment)
        #expect(result.code == 0)
        #expect(result.out == "fixture\n")
    }

}

private struct SessionTokens: RefreshTokenStore {
    func load(session: String) async throws -> String? { "fixture" }
    func store(session: String, refreshToken: String) async throws {}
    func remove(session: String) async throws {}
}
