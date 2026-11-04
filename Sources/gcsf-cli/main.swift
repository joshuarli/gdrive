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
                try waitForAsync {
                    do {
                        try await LiveSession.validate(session: session, container: container, tokens: tokens)
                    } catch let error as POSIXError where error.code == .ENXIO {
                        throw SessionNotReady(session: session)
                    }
                }
                let engine = LiveSession.production(session: session, container: container, tokens: tokens)
                let server = ControlServer(container: container, engine: engine)
                try server.start()
                defer { server.stop() }
                do {
                    try FUSEMount(engine: engine).run(at: mountpoint)
                } catch {
                    throw MountFailure(underlying: error)
                }
                server.stop()
                try waitForAsync {
                    try await engine.synchronize()
                }
            },
            unmount: CLIUnmount.run,
            status: {
                try ControlClient.send("status", container: container, timeout: 10).requireStatus()
            },
            sync: {
                try ControlClient.send("sync", container: container, timeout: 300).requireStatus()
            },
            openBrowser: { url in
                let process = Process()
                process.executableURL = URL(fileURLWithPath: "/usr/bin/open")
                process.arguments = [url.absoluteString]
                try? process.run()
            },
            tokenEndpoint: OAuthDrive.tokenEndpoint,
            tokens: tokens,
            legacyConfigDirectory: home.appending(path: ".config/gcsf", directoryHint: .isDirectory)
        )
    }
}

private struct SessionNotReady: LocalizedError {
    let session: String

    var errorDescription: String? {
        "session \(session) is not ready; run gcsf login \(session)"
    }
}

private struct MountFailure: LocalizedError {
    let underlying: Error

    var errorDescription: String? {
        "macFUSE mount failed: \(underlying.localizedDescription); verify macFUSE 5.5 or later is installed and its FSKit backend is enabled (run make doctor)"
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
