import Foundation

public struct SessionStatus: Sendable, Codable, Equatable {
    public var pending: Int
    public var conflicted: Int
    public var failed: Int
    public var lastError: String?

    public init(
        pending: Int,
        conflicted: Int,
        failed: Int,
        lastError: String?
    ) {
        self.pending = pending
        self.conflicted = conflicted
        self.failed = failed
        self.lastError = lastError
    }

    public var isClean: Bool {
        pending == 0 && conflicted == 0 && failed == 0
    }
}

public protocol SessionControl: Sendable {
    func status() async throws -> SessionStatus
}
