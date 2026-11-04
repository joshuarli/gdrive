import Foundation
import GCSFCore
import GCSFFUSE
import GCSFTestSupport

private struct FixtureTokens: RefreshTokenStore {
    func load(session: String) async throws -> String? { "fixture" }
    func store(session: String, refreshToken: String) async throws {}
    func remove(session: String) async throws {}
}

@main
struct FixtureServer {
    static func main() async throws {
        guard CommandLine.arguments.count == 3 else { throw POSIXError(.EINVAL) }
        let mountpoint = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
        let container = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
        let drive = FakeDrive()
        _ = try await drive.multipartUpload(MultipartUploadIntent(
            existingFileID: nil,
            metadata: DriveFileCreate(name: "existing.txt", mimeType: "text/plain", parents: [DriveID(rawValue: "root")]),
            mimeType: "text/plain",
            body: Data("hello remote".utf8)
        ))
        try DriveSettingsStore.save(DriveSettings(), container: container)
        let engine = try await LiveSession.make(session: "fixture", container: container, tokens: FixtureTokens(), backend: drive)
        try FUSEMount(engine: engine).run(at: mountpoint)
        try await engine.synchronize()
        let files = try await drive.listFiles(query: "trashed = false and 'root' in parents", pageToken: nil, pageSize: nil).files
        guard Set(files.map(\.name)) == Set(["existing.txt", "created.txt"]) else {
            throw POSIXError(.EIO)
        }
        guard let created = files.first(where: { $0.name == "created.txt" }) else { throw POSIXError(.ENOENT) }
        let bytes = try await drive.downloadContent(id: created.id, range: nil).bytes
        guard bytes == Data("hello local".utf8) else { throw POSIXError(.EIO) }
    }
}
