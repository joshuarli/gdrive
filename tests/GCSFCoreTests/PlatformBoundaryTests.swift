import Foundation
import GCSFTestSupport
import GCSFFUSE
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


    @Test func productionValidationRequiresAStoredToken() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-validate-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(
            DriveSettings(clientSecret: "{\"installed\":{\"client_id\":\"cid\",\"client_secret\":\"secret\"}}"),
            container: container
        )
        await #expect(throws: POSIXError(.ENXIO)) {
            try await LiveSession.validate(session: "primary", container: container, tokens: MissingSessionTokens())
        }
        try await LiveSession.validate(session: "primary", container: container, tokens: SessionTokens())
    }


    @Test func controlSocketReportsPendingAndSynchronizes() async throws {
        let container = URL(fileURLWithPath: "/Users/josh/d/gcsf/.work/tmp/control", isDirectory: true)
            .appending(path: UUID().uuidString, directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "primary",
            container: container,
            tokens: SessionTokens(),
            backend: backend
        )
        let server = try ControlServer(container: container, engine: engine)
        try server.start()
        defer { server.stop() }
        let initial = try ControlClient.send("status", container: container).requireStatus()
        #expect(initial.isClean)
        let file = try await engine.create(named: "pending", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: Data("abc".utf8), at: 0) == 3)
        let pending = try ControlClient.send("status", container: container).requireStatus()
        #expect(pending.pending == 1)
        #expect(pending.failed == 0)
        let synced = try ControlClient.send("sync", container: container).requireStatus()
        #expect(synced.isClean)
    }

    @Test func controlClientReportsNotMountedWithoutAServer() throws {
        let container = URL(fileURLWithPath: "/Users/josh/d/gcsf/.work/tmp/control", isDirectory: true)
            .appending(path: UUID().uuidString, directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: container) }
        try FileManager.default.createDirectory(at: container, withIntermediateDirectories: true)
        #expect(throws: ControlError.notMounted) {
            try ControlClient.send("status", container: container, timeout: 2)
        }
    }


    @Test func commandListUsesTheSuppliedStateDirectory() throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-commands-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(sessions: ["fixture"]), container: container)
        let environment = GCSFCommandEnvironment(
            container: container,
            mountVolume: { _, _ in },
            unmount: { _ in },
            status: { SessionStatus(pending: 0, committed: 0, conflicted: 0, failed: 0, lastError: nil) },
            sync: { SessionStatus(pending: 0, committed: 0, conflicted: 0, failed: 0, lastError: nil) },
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


    @Test func liveSessionLoadsExistingDriveDirectoriesWithoutDuplicatingEntries() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-list-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(readOnly: true), container: container)
        let backend = FakeDrive(rootFolderID: DriveID(rawValue: "drive-root"))
        let folder = try await backend.createFile(metadata: DriveFileCreate(
            name: "folder", mimeType: "application/vnd.google-apps.folder", parents: [DriveID(rawValue: "drive-root")]
        ))
        _ = try await backend.multipartUpload(MultipartUploadIntent(
            existingFileID: nil,
            metadata: DriveFileCreate(name: "notes", mimeType: "text/plain", parents: [folder.id]),
            mimeType: "text/plain", body: Data("remote bytes".utf8)
        ))
        let engine = try await LiveSession.make(session: "primary", container: container, tokens: SessionTokens(), backend: backend)
        let frontend: any FileSystemEngine = engine
        try await frontend.refreshDirectory(Inode(rawValue: 1))
        let first = try await frontend.lookup(named: "folder", in: Inode(rawValue: 1))
        try await engine.refreshDirectory(Inode(rawValue: 1))
        let second = try await engine.lookup(named: "folder", in: Inode(rawValue: 1))
        #expect(first.inode == second.inode)
        let root = try await engine.enumerate(directory: Inode(rawValue: 1), startingAt: .start)
        #expect(root.entries.filter { $0.name == "folder" }.count == 1)
        try await engine.refreshDirectory(first.inode)
        let file = try await engine.lookup(named: "notes", in: first.inode)
        #expect(try await engine.read(file.inode, at: 0, length: 12) == Data("remote bytes".utf8))
        await #expect(throws: EngineError.posix(EROFS)) {
            _ = try await engine.create(named: "forbidden", kind: .file, in: first.inode)
        }
    }


    @Test func directoryRefreshPagesAndPreservesPendingWrites() async throws {
        let container = FileManager.default.temporaryDirectory.appending(path: "gcsf-pages-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        for index in 0..<103 {
            _ = try await backend.createFile(metadata: DriveFileCreate(
                name: "file-\(index)", mimeType: "application/octet-stream", parents: [DriveID(rawValue: "root")]
            ))
        }
        let engine = try await LiveSession.make(session: "primary", container: container, tokens: SessionTokens(), backend: backend)
        async let first: Void = engine.refreshDirectory(Inode(rawValue: 1))
        async let second: Void = engine.refreshDirectory(Inode(rawValue: 1))
        _ = try await (first, second)
        let listing = try await engine.enumerate(directory: Inode(rawValue: 1), startingAt: .start)
        #expect(listing.entries.filter { $0.name.hasPrefix("file-") }.count == 103)
        let file = try await engine.create(named: "local", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: Data("pending".utf8), at: 0) == 7)
        try await engine.refreshDirectory(Inode(rawValue: 1))
        #expect(try await engine.read(file.inode, at: 0, length: 7) == Data("pending".utf8))
        let after = try await engine.enumerate(directory: Inode(rawValue: 1), startingAt: .start)
        #expect(after.entries.filter { $0.name == "local" }.count == 1)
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
