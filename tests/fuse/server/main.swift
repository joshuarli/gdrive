import Darwin
import Foundation
import GCSFCore
import GCSFFUSE
import GCSFTestSupport

private struct FixtureTokens: RefreshTokenStore {
    func load(session: String) async throws -> String? { "fixture" }
    func store(session: String, refreshToken: String) async throws {}
    func remove(session: String) async throws {}
}

private struct FixtureEngine: FileSystemEngine {
    let base: GCSFEngine
    let failWrite: URL

    func refreshDirectory(_ inode: Inode) async throws { try await base.refreshDirectory(inode) }
    func lookup(named name: String, in parent: Inode) async throws -> EngineItem { try await base.lookup(named: name, in: parent) }
    func attributes(_ inode: Inode) async throws -> EngineAttributes { try await base.attributes(inode) }
    func xattr(named name: String, of inode: Inode) async throws -> Data { try await base.xattr(named: name, of: inode) }
    func setXattr(named name: String, value: Data?, of inode: Inode) async throws { try await base.setXattr(named: name, value: value, of: inode) }
    func xattrNames(of inode: Inode) async throws -> [String] { try await base.xattrNames(of: inode) }
    func enumerate(directory: Inode, startingAt cookie: EngineDirectoryCookie) async throws -> EngineEnumeration {
        try await base.enumerate(directory: directory, startingAt: cookie)
    }
    func create(named name: String, kind: EngineItemKind, in parent: Inode) async throws -> EngineItem {
        try await base.create(named: name, kind: kind, in: parent)
    }
    func rename(_ inode: Inode, fromParent: Inode, fromName: String, toParent: Inode, toName: String, replacing: Inode?) async throws -> EngineItem {
        try await base.rename(inode, fromParent: fromParent, fromName: fromName, toParent: toParent, toName: toName, replacing: replacing)
    }
    func remove(_ inode: Inode, named name: String, from parent: Inode) async throws {
        try await base.remove(inode, named: name, from: parent)
    }
    func rmdir(_ inode: Inode, named name: String, from parent: Inode) async throws {
        try await base.rmdir(inode, named: name, from: parent)
    }
    func readlink(_ inode: Inode) async throws -> String { try await base.readlink(inode) }
    func read(_ inode: Inode, at offset: Int64, length: Int) async throws -> Data {
        try await base.read(inode, at: offset, length: length)
    }
    func write(_ inode: Inode, bytes: Data, at offset: Int64) async throws -> Int {
        if FileManager.default.fileExists(atPath: failWrite.path) { throw POSIXError(.EIO) }
        return try await base.write(inode, bytes: bytes, at: offset)
    }
    func truncate(_ inode: Inode, to length: Int64) async throws { try await base.truncate(inode, to: length) }
    func setModified(_ inode: Inode, to date: Date) async throws { try await base.setModified(inode, to: date) }
    func synchronize() async throws { try await base.synchronize() }
}

@main
struct FixtureServer {
    static func main() async throws {
        guard CommandLine.arguments.count == 4 else { throw POSIXError(.EINVAL) }
        let mountpoint = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        let container = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
        let mode = CommandLine.arguments[3]
        let drive = FakeDrive()
        _ = try await drive.multipartUpload(MultipartUploadIntent(
            existingFileID: nil,
            metadata: DriveFileCreate(name: "existing.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
            mimeType: "text/plain",
            body: Data("hello remote".utf8)
        ))
        if mode == "parity" {
            let folder = try await drive.createFile(metadata: DriveFileCreate(
                name: "many",
                mimeType: "application/vnd.google-apps.folder",
                parents: [DriveID(rawValue: "root")]
            ))
            for index in 0..<120 {
                _ = try await drive.createFile(metadata: DriveFileCreate(
                    name: "item-\(index).txt",
                    mimeType: "text/plain",
                    parents: [folder.id]
                ))
            }
            for body in ["first", "second"] {
                _ = try await drive.multipartUpload(MultipartUploadIntent(
                    existingFileID: nil,
                    metadata: DriveFileCreate(name: "same.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
                    mimeType: "text/plain",
                    body: Data(body.utf8)
                ))
            }
        }
        try DriveSettingsStore.save(DriveSettings(renameIdenticalFiles: mode == "parity"), container: container)
        let engine = try await LiveSession.make(session: "fixture", container: container, tokens: FixtureTokens(), backend: drive)
        if mode == "journal-failure" {
            let file = try await engine.create(named: "journal", kind: .file, in: Inode(rawValue: 1))
            guard try await engine.write(file.inode, bytes: Data("accepted".utf8), at: 0) == 8 else { throw POSIXError(.EIO) }
            var limit = rlimit()
            guard getrlimit(RLIMIT_FSIZE, &limit) == 0 else { throw POSIXError(.EIO) }
            limit.rlim_cur = 8
            signal(SIGXFSZ, SIG_IGN)
            guard setrlimit(RLIMIT_FSIZE, &limit) == 0 else { throw POSIXError(.EIO) }
            var rejected = false
            do {
                _ = try await engine.write(file.inode, bytes: Data("bad-data".utf8), at: 4)
            } catch {
                rejected = true
            }
            guard rejected else { throw POSIXError(.EIO) }
            let recovered = try await engine.read(file.inode, at: 0, length: 8)
            let staged = try FileManager.default.contentsOfDirectory(atPath: ContainerFiles.staged(container).path)
            guard !staged.contains(where: { $0.hasPrefix(".staging-") }) else { throw POSIXError(.EIO) }
            guard recovered == Data("accepted".utf8) else {
                FileHandle.standardError.write(Data("failed write changed accepted staged bytes: \(String(decoding: recovered, as: UTF8.self))\n".utf8))
                throw POSIXError(.EIO)
            }
            return
        }
        let fixture = FixtureEngine(base: engine, failWrite: container.appending(path: "fail-write"))
        try FUSEMount(engine: fixture).run(at: mountpoint)
        func check(_ condition: Bool, _ label: String) throws {
            guard condition else {
                FileHandle.standardError.write(Data("durability check failed: \(label)\n".utf8))
                throw POSIXError(.EIO)
            }
        }
        if mode == "durability" {
            let pending = try await drive.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
            guard let durable = pending.first(where: { $0.name == "durable.txt" }) else { throw POSIXError(.ENOENT) }
            try check(try await drive.downloadContent(id: durable.id, range: nil).bytes.isEmpty, "fsync and close left durable.txt pending")
            guard let draft = pending.first(where: { $0.name == "draft.txt" }) else { throw POSIXError(.ENOENT) }
            try check(try await drive.downloadContent(id: draft.id, range: nil).bytes.isEmpty, "fsync and close left the renamed draft pending")
            _ = try await drive.multipartUpload(MultipartUploadIntent(
                existingFileID: durable.id,
                metadata: DriveFileCreate(name: "durable.txt", mimeType: "text/plain", parents: durable.parents),
                mimeType: "text/plain",
                body: Data("remote changed".utf8)
            ))
        }
        try await engine.synchronize()
        switch mode {
        case "failure":
            let files = try await drive.listFiles(query: "'root' in parents", pageToken: nil, pageSize: nil).files
            guard let original = files.first(where: { $0.name == "existing.txt" }) else { throw POSIXError(.ENOENT) }
            guard try await drive.downloadContent(id: original.id, range: nil).bytes == Data("hello remote".utf8) else {
                throw POSIXError(.EIO)
            }
        case "parity":
            let files = try await drive.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
            guard files.filter({ $0.name == "same.txt" }).count == 2,
                  files.filter({ $0.name == "same.txt.1" }).isEmpty else {
                throw POSIXError(.EEXIST)
            }
            guard let many = files.first(where: { $0.name == "many" }) else { throw POSIXError(.ENOENT) }
            let children = try await drive.listFiles(query: "'\(many.id.rawValue)' in parents", pageToken: nil, pageSize: nil)
            guard children.files.count == 120 else { throw POSIXError(.EIO) }
            guard let truncated = files.first(where: { $0.name == "truncate.txt" }) else { throw POSIXError(.ENOENT) }
            let truncatedBytes = try await drive.downloadContent(id: truncated.id, range: nil).bytes
            guard truncatedBytes == Data([0x30, 0x31, 0x32, 0x33, 0, 0, 0, 0]) else { throw POSIXError(.EIO) }
            for index in 0..<8 {
                guard let file = files.first(where: { $0.name == "parallel-\(index).txt" }) else { throw POSIXError(.ENOENT) }
                guard try await drive.downloadContent(id: file.id, range: nil).bytes == Data("parallel-\(index)".utf8) else {
                    throw POSIXError(.EIO)
                }
            }
        case "durability":
            let files = try await drive.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
            guard let durable = files.first(where: { $0.name == "durable.txt" }) else { throw POSIXError(.ENOENT) }
            try check(try await drive.downloadContent(id: durable.id, range: nil).bytes == Data("remote changed".utf8), "durable remote bytes")
            let conflictName = "durable.txt.gcsf-conflict-\(durable.id.rawValue)"
            guard let conflict = files.first(where: { $0.name == conflictName }) else { throw POSIXError(.ENOENT) }
            try check(try await drive.downloadContent(id: conflict.id, range: nil).bytes == Data("ONETWOdurable bytes".utf8), "conflict copy bytes")
            guard let draft = files.first(where: { $0.name == "draft.txt" }) else { throw POSIXError(.ENOENT) }
            try check(try await drive.downloadContent(id: draft.id, range: nil).bytes == Data("second draft".utf8), "draft rename bytes \(draft.id.rawValue)")
            try check(files.contains(where: { $0.name == "draft.txt.tmp" }) == false, "temp name removed")
            let stampedFile = files.first(where: { $0.name == "stamped.txt" })
            try check(stampedFile?.modified.map { abs($0.timeIntervalSince1970 - 1_767_225_661) < 1 } == true, "stamped mtime \(stampedFile?.modified?.timeIntervalSince1970 ?? -1)")
            for index in 0..<4 {
                guard let file = files.first(where: { $0.name == "concurrent-\(index).txt" }) else { throw POSIXError(.ENOENT) }
                try check(try await drive.downloadContent(id: file.id, range: nil).bytes == Data("concurrent-\(index)".utf8), "concurrent \(index)")
            }
        default:
            let files = try await drive.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
            guard Set(files.map(\.name)) == Set(["existing.txt", "created.txt"]) else {
                throw POSIXError(.EIO)
            }
            guard let created = files.first(where: { $0.name == "created.txt" }) else { throw POSIXError(.ENOENT) }
            let bytes = try await drive.downloadContent(id: created.id, range: nil).bytes
            guard bytes == Data("hello local".utf8) else { throw POSIXError(.EIO) }
        }
    }
}
