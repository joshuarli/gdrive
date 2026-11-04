import Foundation
import GCSFTestSupport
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
        let production = LiveSession.production(session: "primary", container: container, tokens: MissingSessionTokens())
        await #expect(throws: POSIXError(.ENXIO)) {
            _ = try await production.attributes(Inode(rawValue: 1))
        }
        let engine = try await LiveSession.make(session: "primary", container: container, tokens: SessionTokens(), backend: FakeDrive())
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


    @Test func liveSessionCreatesFilesUnderTheDriveRoot() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-root-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive(rootFolderID: DriveID(rawValue: "drive-root"))
        let engine = try await LiveSession.make(session: "primary", container: container, tokens: SessionTokens(), backend: backend)
        let created = try await engine.create(named: "created", kind: .file, in: Inode(rawValue: 1))
        #expect(created.name == "created")
        let files = try await backend.listFiles(query: "'drive-root' in parents", pageToken: nil, pageSize: nil)
        #expect(files.files.map(\.name) == ["created"])
    }


    @Test func liveSessionRejectsAStateDirectoryFromAnotherDrive() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-identity-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let first = FakeDrive(rootFolderID: DriveID(rawValue: "first-root"))
        let engine = try await LiveSession.make(session: "first", container: container, tokens: SessionTokens(), backend: first)
        _ = try await engine.create(named: "keep", kind: .file, in: Inode(rawValue: 1))
        let second = FakeDrive(rootFolderID: DriveID(rawValue: "second-root"))
        await #expect(throws: POSIXError(.ESTALE)) {
            _ = try await LiveSession.make(session: "second", container: container, tokens: SessionTokens(), backend: second)
        }
        #expect(try await engine.lookup(named: "keep", in: Inode(rawValue: 1)).name == "keep")
        #expect(try await second.listFiles(query: nil, pageToken: nil, pageSize: nil).files.isEmpty)
    }


    @Test func liveSessionReopensUnuploadedChanges() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-reopen-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let first = try await LiveSession.make(session: "primary", container: container, tokens: SessionTokens(), backend: backend)
        let file = try await first.create(named: "pending", kind: .file, in: Inode(rawValue: 1))
        #expect(try await first.write(file.inode, bytes: Data("pending bytes".utf8), at: 0) == 13)
        let reopened = try await LiveSession.make(session: "primary", container: container, tokens: SessionTokens(), backend: backend)
        let found = try await reopened.lookup(named: "pending", in: Inode(rawValue: 1))
        #expect(try await reopened.read(found.inode, at: 0, length: 13) == Data("pending bytes".utf8))
        let remote = try #require(try await backend.listFiles(query: "'root' in parents", pageToken: nil, pageSize: nil).files.first)
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes.isEmpty)
        try await reopened.synchronize()
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == Data("pending bytes".utf8))
    }

    @Test func liveSessionRejectsUnboundStateWithExistingFiles() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-unbound-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let store = try SQLiteMetadataStore(path: ContainerFiles.index(container).path)
        try await store.insert(MetadataRecord(
            inode: Inode(rawValue: 4), driveID: DriveID(rawValue: "old-file"), parent: Inode(rawValue: 1),
            name: "keep", assignedDuplicateSuffix: nil, mimeType: "application/octet-stream", size: 0,
            created: nil, modified: nil, headRevision: nil, md5: nil, sha1: nil, sha256: nil,
            owner: nil, webLink: nil, durability: .committed, trashed: false
        ))
        await #expect(throws: POSIXError(.ESTALE)) {
            _ = try await LiveSession.make(session: "primary", container: container, tokens: SessionTokens(), backend: FakeDrive())
        }
        #expect(try await store.record(inode: Inode(rawValue: 4))?.name == "keep")
        #expect(try await store.record(inode: Inode(rawValue: 1))?.driveID == nil)
    }

}

private struct SessionTokens: RefreshTokenStore {
    func load(session: String) async throws -> String? { "fixture" }
    func store(session: String, refreshToken: String) async throws {}
    func remove(session: String) async throws {}
}

private struct MissingSessionTokens: RefreshTokenStore {
    func load(session: String) async throws -> String? { nil }
    func store(session: String, refreshToken: String) async throws {}
    func remove(session: String) async throws {}
}
