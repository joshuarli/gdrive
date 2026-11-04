import Darwin
import Foundation

public struct ControlRequest: Codable, Sendable {
    public var command: String

    public init(command: String) {
        self.command = command
    }
}

public struct ControlResponse: Codable, Sendable {
    public var ok: Bool
    public var status: SessionStatus?
    public var error: String?

    public init(ok: Bool, status: SessionStatus? = nil, error: String? = nil) {
        self.ok = ok
        self.status = status
        self.error = error
    }

    public func requireStatus() throws -> SessionStatus {
        guard ok, let status else {
            throw ControlError.failed(error ?? "control request failed")
        }
        return status
    }
}

public enum ControlError: Error, Equatable, LocalizedError, Sendable {
    case failed(String)
    case notMounted

    public var errorDescription: String? {
        switch self {
        case .failed(let message): message
        case .notMounted: "not mounted"
        }
    }
}

public enum ControlClient {
    public static func send(
        _ command: String,
        container: URL,
        timeout: TimeInterval = 30
    ) throws -> ControlResponse {
        let path = ContainerFiles.control(container).path
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(.EIO) }
        defer { close(fd) }
        var limit = timeval(tv_sec: Int(timeout), tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
        try socketAddress(path) { pointer, length in
            guard connect(fd, pointer, length) == 0 else {
                let code = POSIXErrorCode(rawValue: errno) ?? .EIO
                if code == .ENOENT || code == .ECONNREFUSED {
                    throw ControlError.notMounted
                }
                throw POSIXError(code)
            }
        }
        let request = try JSONEncoder().encode(ControlRequest(command: command))
        let written = request.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, $0.count) }
        guard written == request.count else { throw POSIXError(.EIO) }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while true {
            let count = Darwin.read(fd, &buffer, buffer.count)
            if count == 0 {
                break
            }
            guard count > 0 else {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }
            data.append(buffer, count: count)
        }
        return try JSONDecoder().decode(ControlResponse.self, from: data)
    }

    public static func socketAddress<T>(
        _ path: String,
        _ body: (UnsafePointer<sockaddr>, socklen_t) throws -> T
    ) throws -> T {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        let capacity = MemoryLayout.size(ofValue: address.sun_path)
        guard bytes.count < capacity else { throw POSIXError(.ENAMETOOLONG) }
        withUnsafeMutableBytes(of: &address.sun_path) { destination in
            destination.copyBytes(from: bytes)
            destination[bytes.count] = 0
        }
        return try withUnsafePointer(to: &address) { pointer in
            try pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { socket in
                try body(socket, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
    }
}
