import Darwin
import Foundation
import Synchronization

public struct GCSFCommandResult: Equatable, Sendable {
    public var code: Int32
    public var out: String
    public var err: String

    public init(code: Int32, out: String, err: String) {
        self.code = code
        self.out = out
        self.err = err
    }
}

public struct GCSFCommandEnvironment: Sendable {
    public var container: URL
    public var mountVolume: @Sendable (String, URL) throws -> Void
    public var unmount: @Sendable (URL) throws -> Void
    public var status: @Sendable () throws -> SessionStatus
    public var sync: @Sendable () throws -> SessionStatus
    public var openBrowser: @Sendable (URL) async -> Void
    public var tokenEndpoint: URL
    public var tokens: any RefreshTokenStore
    public var legacyConfigDirectory: URL

    public init(
        container: URL,
        mountVolume: @escaping @Sendable (String, URL) throws -> Void,
        unmount: @escaping @Sendable (URL) throws -> Void,
        status: @escaping @Sendable () throws -> SessionStatus,
        sync: @escaping @Sendable () throws -> SessionStatus,
        openBrowser: @escaping @Sendable (URL) async -> Void,
        tokenEndpoint: URL,
        tokens: any RefreshTokenStore,
        legacyConfigDirectory: URL
    ) {
        self.container = container
        self.mountVolume = mountVolume
        self.unmount = unmount
        self.status = status
        self.sync = sync
        self.openBrowser = openBrowser
        self.tokenEndpoint = tokenEndpoint
        self.tokens = tokens
        self.legacyConfigDirectory = legacyConfigDirectory
    }


}

public enum GCSFCommandLine {
    public static let help = """
    usage: gcsf <command>

    commands:
      setup [client.json]
      login [session]
      logout <session>
      list
      verify <session>
      mount -s <session> <mountpoint>
      umount -s <session>
      status
      sync
    """

    public static func execute(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        if args.contains("--help") || args.contains("-h") || args == ["help"] {
            return GCSFCommandResult(code: 0, out: help + "\n", err: "")
        }
        guard let command = args.first else {
            return GCSFCommandResult(code: 2, out: "", err: help + "\n")
        }
        let rest = Array(args.dropFirst())
        switch command {
        case "setup":
            return setup(rest, environment: environment)
        case "login":
            return login(rest, environment: environment)
        case "logout":
            return logout(rest, environment: environment)
        case "list":
            return list(rest, environment: environment)
        case "verify":
            return verify(rest, environment: environment)
        case "mount":
            return mount(rest, environment: environment)
        case "umount":
            return umount(rest, environment: environment)
        case "status":
            return status(rest, environment: environment)
        case "sync":
            return sync(rest, environment: environment)
        default:
            return GCSFCommandResult(code: 2, out: "", err: help + "\n")
        }
    }

    public static let defaultSession = "default"

    private static let setupPage = URL(string: "https://console.cloud.google.com/apis/library/drive.googleapis.com")!

    private static let setupUsage = """
    usage: gcsf setup [client.json]

    """

    private static let setupGuide = """
    usage: gcsf setup [client.json]

    Google blocks the shared Drive client. Create a Desktop client in your own Cloud project.
    The browser opened \(setupPage.absoluteString).

    1. Select a project in Google Cloud, or create one at https://console.cloud.google.com/projectcreate.
       Keep that project selected for the following steps. On the page that opened, enable the Google Drive API.

    2. Open https://console.cloud.google.com/auth/overview. Click Get started when that button is shown.

    3. Branding: https://console.cloud.google.com/auth/branding
       Set the app name to gcsf. Set the user support email to your email. Save.

    4. Audience: https://console.cloud.google.com/auth/audience
       Choose External. Leave the publishing status on Testing. Under Test users, add the Google account you will sign in with. Save. Do not publish. An unverified published app is blocked again.

    5. Data Access: https://console.cloud.google.com/auth/scopes
       Add a scope and paste this value:
       https://www.googleapis.com/auth/drive
       Save. The scope list hides this scope. Paste it.

    6. Clients: https://console.cloud.google.com/auth/clients
       Create a client. Choose the application type Desktop app and give it any name, such as gcsf.
       You do not need to enter an authorized redirect URI. If Google asks for one, check that you did not select Web application.
       GCSF handles the redirect using a local 127.0.0.1 address. Create the client, then download the JSON file.

    7. Install that file, then sign in:
       gcsf setup ~/Downloads/client_secret_….json
       gcsf login

    While the app stays in Testing, Google expires the refresh token after 7 days. Run gcsf login again when verify fails.
    gcsf setup <client.json> replaces the saved client. Existing session names stay.
    gcsf login before this step uses the shared client, and Google shows "This app is blocked".

    """

    private static let loginUsage = """
    usage: gcsf login [session]

    """

    private static let logoutUsage = """
    usage: gcsf logout <session>

    """

    private static let listUsage = """
    usage: gcsf list

    """

    private static let verifyUsage = """
    usage: gcsf verify <session>

    """

    private static let mountUsage = """
    usage: gcsf mount -s <session> <mountpoint>
    the mountpoint must be an existing directory
    the command stays in the foreground until the volume is unmounted

    """

    private static let umountUsage = """
    usage: gcsf umount -s <session>

    """

    private static let statusUsage = """
    usage: gcsf status

    """

    private static let syncUsage = """
    usage: gcsf sync

    """

    private static func setup(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        if args.isEmpty {
            let box = Mutex<Bool>(false)
            let once = OnceReply<Bool>()
            Task {
                await environment.openBrowser(setupPage)
                once.send(true) { opened in
                    box.withLock { $0 = opened }
                }
            }
            while box.withLock({ $0 == false }) {
                RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
            }
            return GCSFCommandResult(code: 0, out: setupGuide, err: "")
        }
        guard args.count == 1, let path = args.first, path.isEmpty == false, path.hasPrefix("-") == false else {
            return GCSFCommandResult(code: 2, out: "", err: setupUsage)
        }
        return installClient(path: path, environment: environment)
    }

    private static func installClient(path: String, environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        let file = URL(fileURLWithPath: path)
        let document: String
        do {
            document = try String(contentsOf: file, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "setup: cannot read \(path)\n")
        }
        let client: OAuthClient
        do {
            client = try OAuthClient(document: document)
        } catch {
            return GCSFCommandResult(
                code: 1,
                out: "",
                err: "setup: \(path) is not a Desktop client JSON file. In Clients, the application type is Desktop app.\n"
            )
        }
        if let shipped = try? OAuthClient(document: OAuthDrive.shippedClientDocument), client.id == shipped.id {
            return GCSFCommandResult(
                code: 1,
                out: "",
                err: "setup: Google blocks this shared client. Create a Desktop client in your own project.\n"
            )
        }
        let container = environment.container
        var settings: DriveSettings
        do {
            settings = try DriveSettingsStore.load(container: container)
        } catch DriveSettingsError.missing {
            settings = DriveSettings(authPort: 0)
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "setup: \(publicMessage(error))\n")
        }
        settings.clientSecret = document
        do {
            try DriveSettingsStore.save(settings, container: container)
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "setup: failed to save the client\n")
        }
        return GCSFCommandResult(
            code: 0,
            out: "saved Desktop client \(client.id)\nrun gcsf login\n",
            err: ""
        )
    }

    private static func login(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard let session = loginSession(args) else {
            return GCSFCommandResult(code: 2, out: "", err: loginUsage)
        }
        return run("login") {
            try await performLogin(session: session, environment: environment)
        }
    }

    private static func logout(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard let session = sessionArgument(args) else {
            return GCSFCommandResult(code: 2, out: "", err: logoutUsage)
        }
        return run("logout") {
            let container = environment.container
            var settings: DriveSettings
            do {
                settings = try DriveSettingsStore.load(container: container)
            } catch let error as DriveSettingsError where error == .missing {
                throw SessionCommandError.missingSession
            }
            guard let index = settings.sessions.firstIndex(of: session) else {
                throw SessionCommandError.missingSession
            }
            try await environment.tokens.remove(session: session)
            settings.sessions.remove(at: index)
            try DriveSettingsStore.save(settings, container: container)
        }
    }

    private static func list(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard args.isEmpty else {
            return GCSFCommandResult(code: 2, out: "", err: listUsage)
        }
        let container = environment.container
        let settings: DriveSettings
        do {
            settings = try DriveSettingsStore.load(container: container)
        } catch let error as DriveSettingsError where error == .missing {
            return GCSFCommandResult(code: 0, out: "", err: "")
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "list: \(publicMessage(error))\n")
        }
        let out = settings.sessions.sorted().map { $0 + "\n" }.joined()
        return GCSFCommandResult(code: 0, out: out, err: "")
    }

    private static func verify(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard let session = sessionArgument(args) else {
            return GCSFCommandResult(code: 2, out: "", err: verifyUsage)
        }
        return run("verify") {
            let container = environment.container
            let settings: DriveSettings
            do {
                settings = try DriveSettingsStore.load(container: container)
            } catch let error as DriveSettingsError where error == .missing {
                throw SessionCommandError.missingSession
            }
            guard settings.sessions.contains(session) else {
                throw SessionCommandError.missingSession
            }
            guard let document = settings.clientSecret, document.isEmpty == false else {
                throw OAuthError.invalidClientDocument
            }
            let client = try OAuthClient(document: document)
            let stored = try await environment.tokens.load(session: session)
            guard let stored, stored.isEmpty == false else {
                throw OAuthError.missingRefreshToken
            }
            let manager = TokenManager(
                client: client,
                tokenEndpoint: environment.tokenEndpoint,
                tokens: environment.tokens
            )
            _ = try await manager.refresh(session: session)
        }
    }

    private static func performLogin(session: String, environment: GCSFCommandEnvironment) async throws {
        let container = environment.container
        var settings: DriveSettings
        do {
            settings = try await loadSettings(environment: environment)
        } catch DriveSettingsError.missing {
            settings = DriveSettings(authPort: 0)
        }
        if settings.clientSecret?.isEmpty != false {
            settings.clientSecret = OAuthDrive.shippedClientDocument
            try DriveSettingsStore.save(settings, container: container)
        }
        guard let document = settings.clientSecret, document.isEmpty == false else {
            throw OAuthError.invalidClientDocument
        }
        let client = try OAuthClient(document: document)
        _ = try await OAuthAuthorization.login(
            client: client,
            session: session,
            port: settings.authPort,
            tokenEndpoint: environment.tokenEndpoint,
            tokens: environment.tokens,
            openBrowser: environment.openBrowser
        )
        if settings.sessions.contains(session) == false {
            settings.sessions.append(session)
        }
        settings.sessions.sort()
        try DriveSettingsStore.save(settings, container: container)
    }

    private static func loadSettings(environment: GCSFCommandEnvironment) async throws -> DriveSettings {
        let container = environment.container
        do {
            return try DriveSettingsStore.load(container: container)
        } catch let error as DriveSettingsError {
            guard error == .missing else { throw error }
        }
        let legacy = environment.legacyConfigDirectory
        let toml = legacy.appending(path: "gcsf.toml", directoryHint: .notDirectory)
        guard FileManager.default.fileExists(atPath: toml.path) else {
            throw DriveSettingsError.missing
        }
        return try await LegacyMigration.migrate(
            legacyDirectory: legacy,
            container: container,
            tokens: environment.tokens
        )
    }

    private static func mount(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard let (session, mountpoint) = parsedMount(args) else {
            return GCSFCommandResult(code: 2, out: "", err: mountUsage)
        }
        var isDirectory: ObjCBool = false
        guard FileManager.default.fileExists(atPath: mountpoint.path, isDirectory: &isDirectory),
              isDirectory.boolValue else {
            return GCSFCommandResult(code: 1, out: "", err: "mount: mountpoint must be an existing directory\n")
        }
        let ledger = SessionMountLedger(container: environment.container)
        do {
            try ledger.store(mountpoint, for: session)
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "mount: failed to store \(mountpoint.path): \(error)\n")
        }
        do {
            try environment.mountVolume(session, mountpoint)
        } catch {
            try? ledger.remove(session)
            return GCSFCommandResult(code: 1, out: "", err: "mount: \(publicMessage(error))\n")
        }
        try? ledger.remove(session)
        return GCSFCommandResult(code: 0, out: "", err: "")
    }

    private static func umount(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard let session = parsedSession(args) else {
            return GCSFCommandResult(code: 2, out: "", err: umountUsage)
        }
        let ledger = SessionMountLedger(container: environment.container)
        let stored: URL?
        do {
            stored = try ledger.url(for: session)
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "umount: \(error)\n")
        }
        guard let stored else {
            return GCSFCommandResult(code: 1, out: "", err: "umount: no stored URL for \(session)\n")
        }
        do {
            try environment.unmount(stored)
            try ledger.remove(session)
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "umount: \(error)\n")
        }
        return GCSFCommandResult(code: 0, out: "", err: "")
    }

    private static func status(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard args.isEmpty else {
            return GCSFCommandResult(code: 2, out: "", err: statusUsage)
        }
        do {
            let status = try environment.status()
            var out = "pending: \(status.pending)\ncommitted: \(status.committed)\nconflicted: \(status.conflicted)\nfailed: \(status.failed)\n"
            if let error = status.lastError {
                out += "last error: \(error)\n"
            }
            out += status.isClean ? "state: clean\n" : "state: pending\n"
            return GCSFCommandResult(code: 0, out: out, err: "")
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "status: \(publicMessage(error))\n")
        }
    }

    private static func sync(_ args: [String], environment: GCSFCommandEnvironment) -> GCSFCommandResult {
        guard args.isEmpty else {
            return GCSFCommandResult(code: 2, out: "", err: syncUsage)
        }
        do {
            let status = try environment.sync()
            guard status.conflicted == 0, status.failed == 0 else {
                var err = "sync: \(status.conflicted) conflicted, \(status.failed) failed\n"
                if let lastError = status.lastError {
                    err += "last error: \(lastError)\n"
                }
                return GCSFCommandResult(code: 1, out: "", err: err)
            }
            return GCSFCommandResult(code: 0, out: "synchronized\n", err: "")
        } catch {
            return GCSFCommandResult(code: 1, out: "", err: "sync: \(publicMessage(error))\n")
        }
    }

    private static func parsedMount(_ args: [String]) -> (String, URL)? {        var session: String?
        var positionals: [String] = []
        var index = 0
        while index < args.count {
            let arg = args[index]
            if arg == "-s" {
                guard index + 1 < args.count, session == nil else { return nil }
                index += 1
                let value = args[index]
                if value.isEmpty { return nil }
                session = value
            } else if arg.hasPrefix("-") {
                return nil
            } else {
                positionals.append(arg)
            }
            index += 1
        }
        guard let session, positionals.count == 1, positionals[0].isEmpty == false else { return nil }
        return (session, URL(fileURLWithPath: positionals[0], isDirectory: true))
    }

    private static func parsedSession(_ args: [String]) -> String? {
        var session: String?
        var positionals: [String] = []
        var index = 0
        while index < args.count {
            let arg = args[index]
            if arg == "-s" {
                guard index + 1 < args.count, session == nil else { return nil }
                index += 1
                let value = args[index]
                if value.isEmpty { return nil }
                session = value
            } else if arg.hasPrefix("-") {
                return nil
            } else {
                positionals.append(arg)
            }
            index += 1
        }
        guard let session, positionals.isEmpty else { return nil }
        return session
    }

    private static func loginSession(_ args: [String]) -> String? {
        if args.isEmpty {
            return defaultSession
        }
        return sessionArgument(args)
    }

    private static func sessionArgument(_ args: [String]) -> String? {
        guard args.count == 1 else { return nil }
        let session = args[0]
        guard session.isEmpty == false, session.hasPrefix("-") == false else { return nil }
        return session
    }

    private static func run(
        _ command: String,
        _ body: @escaping @Sendable () async throws -> Void
    ) -> GCSFCommandResult {
        let box = Mutex<WaitResult?>(nil)
        let once = OnceReply<WaitResult>()
        Task {
            let result: WaitResult
            do {
                try await body()
                result = .success
            } catch {
                result = .failure(publicMessage(error))
            }
            once.send(result) { value in
                box.withLock { $0 = value }
            }
        }
        while box.withLock({ $0 == nil }) {
            RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
        }
        switch box.withLock({ $0 }) {
        case .success:
            return GCSFCommandResult(code: 0, out: "", err: "")
        case .failure(let message):
            return GCSFCommandResult(code: 1, out: "", err: "\(command): \(message)\n")
        case nil:
            return GCSFCommandResult(code: 1, out: "", err: "\(command): failed\n")
        }
    }

    private static func publicMessage(_ error: Error) -> String {
        if let error = error as? EngineError, case .posix(let code) = error {
            return String(cString: strerror(code))
        }
        if let error = error as? POSIXError {
            return String(cString: strerror(error.code.rawValue))
        }
        if let error = error as? DriveSettingsError {
            switch error {
            case .missing:
                return "missing config"
            case .malformed:
                return "malformed config"
            }
        }
        if let error = error as? OAuthError {
            switch error {
            case .invalidClientDocument:
                return "invalid client document"
            case .stateMismatch:
                return "state mismatch"
            case .missingCode:
                return "missing code"
            case .providerRejected:
                return "provider rejected the login"
            case .missingRefreshToken:
                return "missing refresh token"
            case .notStored:
                return "refresh token was not stored"
            case .tokenRejected(let status):
                return "token request failed (\(status))"
            case .malformedTokenResponse:
                return "malformed token response"
            case .timedOut:
                return "timed out"
            case .loopbackFailed:
                return "loopback failed"
            }
        }
        if let error = error as? LegacyMigrationError {
            switch error {
            case .missingRefreshToken(let session):
                return "missing refresh token for \(session)"
            case .notVerified(let session):
                return "refresh token was not stored for \(session)"
            }
        }
        if error is LegacyConfigError {
            return "invalid legacy config"
        }
        if error is SessionCommandError {
            return "missing session"
        }
        if let error = error as? LocalizedError, let description = error.errorDescription {
            return description
        }
        return "failed"
    }
}

private enum WaitResult: Sendable {
    case success
    case failure(String)
}

private enum SessionCommandError: Error {
    case missingSession
}
