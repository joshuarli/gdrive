import Darwin
import Foundation
import GCSFCore
import Synchronization

public final class ControlServer: @unchecked Sendable {
    private let path: String
    private let engine: any FileSystemEngine & SessionControl
    private let queue = DispatchQueue(label: "com.joshuarli.gcsf.control")
    private let listener = Mutex<Int32>(-1)

    public init(container: URL, engine: any FileSystemEngine & SessionControl) {
        self.path = ContainerFiles.control(container).path
        self.engine = engine
    }

    public func start() throws {
        unlink(path)
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(.EIO) }
        do {
            try ControlClient.socketAddress(path) { pointer, length in
                guard bind(fd, pointer, length) == 0 else {
                    throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
                }
            }
            chmod(path, 0o600)
            guard listen(fd, 8) == 0 else { throw POSIXError(.EIO) }
        } catch {
            close(fd)
            unlink(path)
            throw error
        }
        listener.withLock { $0 = fd }
        queue.async { [weak self] in
            self?.accept()
        }
    }

    public func stop() {
        let fd = listener.withLock { value -> Int32 in
            let current = value
            value = -1
            return current
        }
        guard fd >= 0 else { return }
        shutdown(fd, SHUT_RDWR)
        close(fd)
        unlink(path)
    }

    private func accept() {
        while true {
            let fd = listener.withLock { $0 }
            guard fd >= 0 else { return }
            let client = Darwin.accept(fd, nil, nil)
            if client < 0 {
                if errno == EINTR {
                    continue
                }
                return
            }
            handle(client)
        }
    }

    private func handle(_ client: Int32) {
        defer { close(client) }
        var limit = timeval(tv_sec: 30, tv_usec: 0)
        setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(client, SOL_SOCKET, SO_SNDTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
        var buffer = [UInt8](repeating: 0, count: 4096)
        let count = Darwin.read(client, &buffer, buffer.count)
        guard count > 0 else { return }
        let request = try? JSONDecoder().decode(ControlRequest.self, from: Data(buffer[0..<count]))
        let outcome = Mutex<ControlResponse?>(nil)
        let finished = DispatchSemaphore(value: 0)
        Task {
            let response: ControlResponse
            do {
                switch request?.command {
                case "status":
                    response = ControlResponse(ok: true, status: try await engine.status())
                case "sync":
                    try await engine.synchronize()
                    response = ControlResponse(ok: true, status: try await engine.status())
                default:
                    response = ControlResponse(ok: false, error: "unknown command")
                }
            } catch {
                response = ControlResponse(ok: false, error: String(describing: error))
            }
            outcome.withLock { $0 = response }
            finished.signal()
        }
        finished.wait()
        guard let response = outcome.withLock({ $0 }),
              let data = try? JSONEncoder().encode(response) else {
            return
        }
        data.withUnsafeBytes { bytes in
            _ = Darwin.write(client, bytes.baseAddress, bytes.count)
        }
    }
}
