import Foundation
import GCSFTestSupport
import Testing

@testable import GCSFCore

@Suite struct FUSEDurabilityTests {
    @Test func acknowledgedWriteSurvivesReopenAndUploadsOnSync() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let first = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let file = try await first.create(named: "durable.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await first.write(file.inode, bytes: Data("durable bytes".utf8), at: 0) == 13)
        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        #expect(try await reopened.read(file.inode, at: 0, length: 13) == Data("durable bytes".utf8))
        try await reopened.synchronize()
        let files = try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        let remote = try #require(files.first { $0.name == "durable.txt" })
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == Data("durable bytes".utf8))
        #expect(try await reopened.status().isClean)
    }

    @Test func failedUploadKeepsStagedBytesAndStatus() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let first = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let file = try await first.create(named: "pending.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await first.write(file.inode, bytes: Data("staged".utf8), at: 0) == 6)
        await backend.arm(.serverError)
        await #expect(throws: EngineError.posix(EIO)) {
            try await first.synchronize()
        }
        let failed = try await first.status()
        #expect(failed.pending == 1)
        #expect(failed.failed == 1)
        #expect(failed.lastError != nil)
        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        #expect(try await reopened.read(file.inode, at: 0, length: 6) == Data("staged".utf8))
        try await reopened.synchronize()
        #expect(try await reopened.status().isClean)
        let files = try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        let remote = try #require(files.first { $0.name == "pending.txt" })
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == Data("staged".utf8))
    }

    @Test func changedRemoteRevisionUploadsAConflictCopy() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let file = try await engine.create(named: "report.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: Data("local one".utf8), at: 0) == 9)
        try await engine.synchronize()
        let files = try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        let remote = try #require(files.first { $0.name == "report.txt" })
        _ = try await backend.multipartUpload(MultipartUploadIntent(
            existingFileID: remote.id,
            metadata: DriveFileCreate(name: "report.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
            mimeType: "text/plain",
            body: Data("remote two".utf8)
        ))
        #expect(try await engine.write(file.inode, bytes: Data("local three".utf8), at: 0) == 11)
        try await engine.synchronize()
        let status = try await engine.status()
        #expect(status.conflicted == 1)
        let after = try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        let original = try #require(after.first { $0.id == remote.id })
        #expect(try await backend.downloadContent(id: original.id, range: nil).bytes == Data("remote two".utf8))
        let copy = try #require(after.first { $0.name == "report.txt.gcsf-conflict-\(remote.id.rawValue)" })
        #expect(try await backend.downloadContent(id: copy.id, range: nil).bytes == Data("local three".utf8))
    }

    @Test func staleMetadataSizeRecoversFromStagedBytes() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let file = try await engine.create(named: "recover.txt", kind: .file, in: Inode(rawValue: 1))
        let bytes = Data("staged bytes".utf8)
        #expect(try await engine.write(file.inode, bytes: bytes, at: 0) == bytes.count)
        let store = try SQLiteMetadataStore(path: ContainerFiles.index(container).path)
        var stale = try #require(try await store.record(inode: file.inode))
        stale.size = 0
        try await store.update(stale)
        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        #expect(try await reopened.attributes(file.inode).size == Int64(bytes.count))
        #expect(try await reopened.read(file.inode, at: 0, length: bytes.count) == bytes)
        try await reopened.synchronize()
        #expect(try await reopened.attributes(file.inode).size == Int64(bytes.count))
        let files = try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        let remote = try #require(files.first { $0.name == "recover.txt" })
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == bytes)
    }

    @Test func interruptedUploadSessionResumesStagedBytes() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let bytes = Data("resumed bytes".utf8)
        let file = try await engine.create(named: "resume.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: bytes, at: 0) == bytes.count)
        let journal = try openDurabilityJournal(container: container, backend: backend)
        let id = JournalID(rawValue: String(file.inode.rawValue))
        let interrupted = try #require(try await journal.record(id: id))
        let driveID = try #require(interrupted.driveID)
        let session = try await backend.startResumableUpload(ResumableUploadIntent(
            existingFileID: driveID,
            metadata: DriveFileCreate(name: "resume.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
            mimeType: "text/plain",
            totalSize: Int64(bytes.count)
        ))
        try await journal.remove(id: id)
        var resumed = interrupted
        resumed.uploadSessionURI = session.uri
        try await journal.insert(resumed)

        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        #expect(try await reopened.status().pending == 1)
        try await reopened.synchronize()
        let done = try await reopened.status()
        #expect(done.isClean)
        #expect(done.committed == 1)
        let files = try await durabilityFiles(backend)
        #expect(files.count == 1)
        let remote = try #require(files.first)
        #expect(remote.name == "resume.txt")
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == bytes)
    }

    @Test func stagedJournalPromotesAndUploads() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let bytes = Data("promoted".utf8)
        let file = try await engine.create(named: "promoted.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: bytes, at: 0) == bytes.count)
        let journal = try openDurabilityJournal(container: container, backend: backend)
        try await journal.setState(id: JournalID(rawValue: String(file.inode.rawValue)), state: .staged)

        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        #expect(try await reopened.status().pending == 1)
        try await reopened.synchronize()
        let files = try await durabilityFiles(backend)
        let remote = try #require(files.first)
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == bytes)
    }

    @Test func committedJournalRestoresDriveIDAndRejectsADuplicate() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let bytes = Data("acknowledged bytes".utf8)
        let file = try await engine.create(named: "ack.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: bytes, at: 0) == bytes.count)
        let acknowledged = try await backend.multipartUpload(MultipartUploadIntent(
            existingFileID: try #require(try await SQLiteMetadataStore(path: ContainerFiles.index(container).path).record(inode: file.inode)?.driveID),
            metadata: DriveFileCreate(name: "ack.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
            mimeType: "text/plain",
            body: bytes
        ))
        let journal = try openDurabilityJournal(container: container, backend: backend)
        let id = JournalID(rawValue: String(file.inode.rawValue))
        let interrupted = try #require(try await journal.record(id: id))
        try await journal.remove(id: id)
        var committed = interrupted
        committed.state = .committed
        committed.driveID = acknowledged.id
        committed.headRevision = acknowledged.headRevision
        committed.uploadSessionURI = nil
        try await journal.insert(committed)

        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        try await reopened.synchronize()
        let row = try #require(try await SQLiteMetadataStore(path: ContainerFiles.index(container).path).record(inode: file.inode))
        #expect(row.durability == .committed)
        #expect(row.driveID == acknowledged.id)
        #expect(row.size == Int64(bytes.count))
        #expect(try await reopened.status().isClean)
        #expect(try await durabilityFiles(backend).count == 1)
        #expect(try await reopened.write(file.inode, bytes: Data("later".utf8), at: 0) == 5)
        try await reopened.truncate(file.inode, to: 5)
        try await reopened.synchronize()
        let files = try await durabilityFiles(backend)
        #expect(files.count == 1)
        let remote = try #require(files.first)
        #expect(remote.id == acknowledged.id)
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == Data("later".utf8))
    }

    @Test func conflictedJournalResumesItsCopy() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let file = try await engine.create(named: "report.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: Data("local one".utf8), at: 0) == 9)
        try await engine.synchronize()
        let original = try #require(try await durabilityFiles(backend).first { $0.name == "report.txt" })
        _ = try await backend.multipartUpload(MultipartUploadIntent(
            existingFileID: original.id,
            metadata: DriveFileCreate(name: "report.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
            mimeType: "text/plain",
            body: Data("remote two".utf8)
        ))
        let local = Data("local three".utf8)
        #expect(try await engine.write(file.inode, bytes: local, at: 0) == local.count)
        let journal = try openDurabilityJournal(container: container, backend: backend)
        let id = JournalID(rawValue: String(file.inode.rawValue))
        let interrupted = try #require(try await journal.record(id: id))
        let copyName = "report.txt.gcsf-conflict-\(original.id.rawValue)"
        let session = try await backend.startResumableUpload(ResumableUploadIntent(
            existingFileID: nil,
            metadata: DriveFileCreate(name: copyName, mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
            mimeType: "text/plain",
            totalSize: Int64(local.count)
        ))
        try await journal.remove(id: id)
        var conflicted = interrupted
        conflicted.state = .conflicted
        conflicted.uploadSessionURI = session.uri
        try await journal.insert(conflicted)

        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        try await reopened.synchronize()
        #expect(try await reopened.status().conflicted == 1)
        let files = try await durabilityFiles(backend)
        #expect(files.filter { $0.name == copyName }.count == 1)
        let copy = try #require(files.first { $0.name == copyName })
        #expect(try await backend.downloadContent(id: copy.id, range: nil).bytes == local)
        let unchanged = try #require(files.first { $0.id == original.id })
        #expect(try await backend.downloadContent(id: unchanged.id, range: nil).bytes == Data("remote two".utf8))
        let row = try #require(try await SQLiteMetadataStore(path: ContainerFiles.index(container).path).record(inode: file.inode))
        #expect(row.durability == .conflicted)
    }

    @Test func partialWriteToCommittedFileSurvivesReopen() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let file = try await engine.create(named: "edit.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: Data("abcdef".utf8), at: 0) == 6)
        try await engine.synchronize()
        #expect(try await engine.write(file.inode, bytes: Data("XY".utf8), at: 2) == 2)
        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        #expect(try await reopened.read(file.inode, at: 0, length: 6) == Data("abXYef".utf8))
        let date = Date(timeIntervalSince1970: 1_767_225_661)
        try await reopened.setModified(file.inode, to: date)
        try await reopened.synchronize()
        let remote = try #require(try await durabilityFiles(backend).first)
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == Data("abXYef".utf8))
        #expect(abs((remote.modified ?? .distantPast).timeIntervalSince(date)) < 0.001)
    }

    @Test func pendingRenameUploadsUnderTheNewName() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let bytes = Data("moved bytes".utf8)
        let file = try await engine.create(named: "before.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: bytes, at: 0) == bytes.count)
        _ = try await engine.rename(
            file.inode,
            fromParent: Inode(rawValue: 1),
            fromName: "before.txt",
            toParent: Inode(rawValue: 1),
            toName: "after.txt",
            replacing: nil
        )
        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        try await reopened.synchronize()
        let files = try await durabilityFiles(backend)
        #expect(files.map(\.name) == ["after.txt"])
        let remote = try #require(files.first)
        #expect(try await backend.downloadContent(id: remote.id, range: nil).bytes == bytes)
    }

    @Test func replacementRenameKeepsTheRemoteTimestamp() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let source = try await engine.create(named: "note.txt", kind: .file, in: Inode(rawValue: 1))
        let bytes = Data("replacement bytes".utf8)
        #expect(try await engine.write(source.inode, bytes: bytes, at: 0) == bytes.count)
        try await engine.synchronize()
        let date = Date(timeIntervalSince1970: 1_767_225_661)
        try await engine.setModified(source.inode, to: date)
        let target = try await engine.create(named: "victim.txt", kind: .file, in: Inode(rawValue: 1))
        _ = try await engine.rename(
            source.inode,
            fromParent: Inode(rawValue: 1),
            fromName: "note.txt",
            toParent: Inode(rawValue: 1),
            toName: "victim.txt",
            replacing: target.inode
        )
        try await engine.synchronize()
        let files = try await durabilityFiles(backend)
        let victim = try #require(files.first { $0.name == "victim.txt" })
        #expect(try await backend.downloadContent(id: victim.id, range: nil).bytes == bytes)
        #expect(abs((victim.modified ?? .distantPast).timeIntervalSince(date)) < 0.001)
    }

    @Test func renameKeepsTheRemoteTimestamp() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let backend = FakeDrive()
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: backend
        )
        let file = try await engine.create(named: "named.txt", kind: .file, in: Inode(rawValue: 1))
        #expect(try await engine.write(file.inode, bytes: Data("named".utf8), at: 0) == 5)
        try await engine.synchronize()
        let date = Date(timeIntervalSince1970: 1_767_225_661)
        try await engine.setModified(file.inode, to: date)
        _ = try await engine.rename(
            file.inode,
            fromParent: Inode(rawValue: 1),
            fromName: "named.txt",
            toParent: Inode(rawValue: 1),
            toName: "renamed.txt",
            replacing: nil
        )
        let remote = try #require(try await durabilityFiles(backend).first { $0.name == "renamed.txt" })
        #expect(abs((remote.modified ?? .distantPast).timeIntervalSince(date)) < 0.001)
    }

    @Test func timestampSurvivesReopen() async throws {
        let container = try durabilityContainer()
        defer { try? FileManager.default.removeItem(at: container) }
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let engine = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: FakeDrive()
        )
        let file = try await engine.create(named: "stamped.txt", kind: .file, in: Inode(rawValue: 1))
        let date = Date(timeIntervalSince1970: 1_700_000_000.25)
        try await engine.setModified(file.inode, to: date)
        let reopened = try await LiveSession.make(
            session: "durable",
            container: container,
            tokens: DurabilityTokens(),
            backend: FakeDrive()
        )
        let attributes = try await reopened.attributes(file.inode)
        #expect(abs((attributes.modified ?? .distantPast).timeIntervalSince(date)) < 0.001)
    }
}

private func durabilityFiles(_ backend: FakeDrive) async throws -> [DriveFile] {
    try await backend.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
}

private func openDurabilityJournal(container: URL, backend: any DriveBackend) throws -> SQLiteWritebackJournal {
    let store = try SQLiteMetadataStore(path: ContainerFiles.index(container).path)
    return try SQLiteWritebackJournal(
        path: ContainerFiles.journal(container).path,
        stagingDirectory: ContainerFiles.staged(container),
        metadata: store,
        backend: backend
    )
}

private func durabilityContainer() throws -> URL {
    let url = URL(fileURLWithPath: "/Users/josh/d/gcsf/.work/tmp/fuse-durable", isDirectory: true)
        .appending(path: UUID().uuidString, directoryHint: .isDirectory)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

private struct DurabilityTokens: RefreshTokenStore {
    func load(session: String) async throws -> String? { "fixture" }
    func store(session: String, refreshToken: String) async throws {}
    func remove(session: String) async throws {}
}
