import AppKit
import Foundation
import GCSFCore
import GCSFFUSE
import Synchronization

@main
struct GCSFCLI {
    static func main() {
        let result = GCSFCommandLine.execute(
            Array(CommandLine.arguments.dropFirst()),
            environment: .live()
        )
        if result.out.isEmpty == false {
            FileHandle.standardOutput.write(Data(result.out.utf8))
        }
        if result.err.isEmpty == false {
            FileHandle.standardError.write(Data(result.err.utf8))
        }
        exit(result.code)
    }
}

extension GCSFCommandEnvironment {
    static func live() -> GCSFCommandEnvironment {
        let home = FileManager.default.homeDirectoryForCurrentUser
        let container = RuntimeBoundary.groupContainerURL(home: home)
        let tokens = UserKeychainRefreshTokenStore()
        return GCSFCommandEnvironment(
            container: container,
            mountVolume: { session, mountpoint in
                let engine = LiveSession.production(session: session, container: container, tokens: tokens)
                try FUSEMount(engine: engine).run(at: mountpoint)
                try waitForAsync {
                    try await engine.synchronize()
                }
            },
            unmount: CLIUnmount.run,
            openBrowser: { url in
                await MainActor.run {
                    _ = NSWorkspace.shared.open(url)
                }
            },
            tokenEndpoint: OAuthDrive.tokenEndpoint,
            tokens: tokens,
            legacyConfigDirectory: home.appending(path: ".config/gcsf", directoryHint: .isDirectory)
        )
    }
}

private func waitForAsync(_ body: @escaping @Sendable () async throws -> Void) throws {
    let outcome = Mutex<Result<Void, Error>?>(nil)
    Task {
        let result: Result<Void, Error>
        do {
            try await body()
            result = .success(())
        } catch {
            result = .failure(error)
        }
        outcome.withLock { $0 = result }
    }
    while outcome.withLock({ $0 == nil }) {
        RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
    }
    try outcome.withLock { $0 }?.get()
}

enum CLIUnmount {
    static func run(_ url: URL) throws {
        guard url.isFileURL else { throw POSIXError(.EINVAL) }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/sbin/umount")
        process.arguments = ["--", url.path]
        let errorPipe = Pipe()
        process.standardError = errorPipe
        process.standardOutput = Pipe()
        try process.run()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            let data = errorPipe.fileHandleForReading.readDataToEndOfFile()
            let message = String(decoding: data, as: UTF8.self)
            throw NSError(
                domain: NSPOSIXErrorDomain,
                code: Int(process.terminationStatus),
                userInfo: [NSLocalizedDescriptionKey: message.isEmpty ? "umount failed" : message]
            )
        }
    }
}
