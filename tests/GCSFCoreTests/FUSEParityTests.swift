import Foundation
import GCSFTestSupport
import Testing

@testable import GCSFCore

@Suite struct FUSEParityTests {
    @Test func mountedOperationsKeepEngineSideEffects() async throws {
        let container = try parityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "parity",
            container: container,
            tokens: ParityTokens(),
            backend: backend
        )
        let root = Inode(rawValue: 1)
        let file = try await engine.create(named: "notes.txt", kind: .file, in: root)
        #expect(try await engine.write(file.inode, bytes: Data("0123456789".utf8), at: 0) == 10)
        try await engine.truncate(file.inode, to: 4)
        #expect(try await engine.read(file.inode, at: 0, length: 8) == Data("0123".utf8))
        try await engine.truncate(file.inode, to: 8)
        #expect(try await engine.read(file.inode, at: 0, length: 8) == Data("0123".utf8) + Data(count: 4))
        let renamed = try await engine.rename(
            file.inode,
            fromParent: root,
            fromName: "notes.txt",
            toParent: root,
            toName: "final.txt",
            replacing: nil
        )
        #expect(renamed.name == "final.txt")
        try await engine.synchronize()
        let files = try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        #expect(files.map(\.name) == ["final.txt"])
        let remote = try #require(files.first)
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == Data("0123".utf8) + Data(count: 4))
        try await engine.remove(renamed.inode, named: "final.txt", from: root)
        let remaining = try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        #expect(remaining.isEmpty)
    }

    @Test func xattrWritesAreRejectedAndDriveXattrsReadable() async throws {
        let container = try parityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let engine = try await LiveSession.make(
            session: "parity",
            container: container,
            tokens: ParityTokens(),
            backend: FakeDrive()
        )
        let file = try await engine.create(named: "attrs.txt", kind: .file, in: Inode(rawValue: 1))
        await #expect(throws: EngineError.posix(EPERM)) {
            try await engine.setXattr(named: "user.gcsf.id", value: Data("x".utf8), of: file.inode)
        }
        await #expect(throws: EngineError.posix(ENOTSUP)) {
            try await engine.setXattr(named: "user.test", value: Data("x".utf8), of: file.inode)
        }
        let names = try await engine.xattrNames(of: file.inode)
        #expect(names.contains("user.gcsf.id"))
        #expect(try await engine.xattr(named: "user.gcsf.id", of: file.inode) == Data("f1".utf8))
    }

    @Test func duplicateNamesReceiveStableSuffixesOnRefresh() async throws {
        let container = try parityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(renameIdenticalFiles: true), container: container)
        let backend = FakeDrive()
        for body in ["first", "second"] {
            _ = try await backend.multipartUpload(MultipartUploadIntent(
                existingFileID: nil,
                metadata: DriveFileCreate(name: "same.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
                mimeType: "text/plain",
                body: Data(body.utf8)
            ))
        }
        let engine = try await LiveSession.make(
            session: "parity",
            container: container,
            tokens: ParityTokens(),
            backend: backend
        )
        try await engine.refreshDirectory(Inode(rawValue: 1))
        let page = try await engine.enumerate(directory: Inode(rawValue: 1), startingAt: .start)
        let names = Set(page.entries.map(\.name))
        #expect(names.contains("same.txt"))
        #expect(names.contains("same.txt.1"))
        #expect(try await engine.lookup(named: "same.txt.1", in: Inode(rawValue: 1)).name == "same.txt.1")
    }

    @Test func readOnlySessionRejectsMutations() async throws {
        let container = try parityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(readOnly: true), container: container)
        let engine = try await LiveSession.make(
            session: "parity",
            container: container,
            tokens: ParityTokens(),
            backend: FakeDrive()
        )
        await #expect(throws: EngineError.posix(EROFS)) {
            _ = try await engine.create(named: "blocked", kind: .file, in: Inode(rawValue: 1))
        }
    }
}

private func parityContainer() throws -> URL {
    let url = URL(fileURLWithPath: "/Users/josh/d/gcsf/.work/tmp/fuse-parity", isDirectory: true)
        .appending(path: UUID().uuidString, directoryHint: .isDirectory)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

private struct ParityTokens: RefreshTokenStore {
    func load(session: String) async throws -> String? { "fixture" }
    func store(session: String, refreshToken: String) async throws {}
    func remove(session: String) async throws {}
}
