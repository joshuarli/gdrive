import CFuseBridge
import CFuse3
import Darwin
import Dispatch
import Foundation
import GCSFCore

private final class FUSERequest: @unchecked Sendable {
    let raw: UnsafeMutableRawPointer

    init(_ raw: UnsafeMutableRawPointer) {
        self.raw = raw
    }
}

private struct FUSECall: Sendable {
    let operation: UInt32
    let inode: UInt64
    let otherInode: UInt64
    let name: String?
    let otherName: String?
    let bytes: Data
    let size: Int
    let offset: Int64
    let flags: UInt32
    let mode: UInt32
    let uid: UInt32
    let gid: UInt32
    let newSize: Int64
    let modifiedSeconds: Int64
    let modifiedNanoseconds: Int64

    init(_ call: gcsf_call) {
        operation = call.operation.rawValue
        inode = call.inode
        otherInode = call.other_inode
        name = call.name.flatMap { String(validatingCString: $0) }
        otherName = call.other_name.flatMap { String(validatingCString: $0) }
        bytes = call.bytes.map { Data(bytes: $0, count: call.size) } ?? Data()
        size = call.size
        offset = call.offset
        flags = call.flags
        mode = call.mode
        uid = call.uid
        gid = call.gid
        newSize = call.new_size
        modifiedSeconds = call.modified_seconds
        modifiedNanoseconds = call.modified_nanoseconds
    }
}

public final class FUSEMount: @unchecked Sendable {
    private let state: FUSEState
    private let requests = DispatchGroup()

    public init(engine: any FileSystemEngine) {
        state = FUSEState(engine: engine)
    }

    public func run(at mountpoint: URL) throws {
        guard mountpoint.isFileURL else { throw POSIXError(.EINVAL) }
        var loopStatus: Int32 = 0
        let result = mountpoint.withUnsafeFileSystemRepresentation { path in
            guard let path else { return Int32(EINVAL) }
            return gcsf_fuse_run(path, Unmanaged.passUnretained(self).toOpaque(), fuseDispatch, fuseDrain, &loopStatus)
        }
        guard result == 0 else { throw POSIXError(POSIXErrorCode(rawValue: result) ?? .EIO) }
        if loopStatus != 0 {
            FileHandle.standardError.write(Data("gcsf mount loop ended with status \(loopStatus)\n".utf8))
        }
    }

    fileprivate func submit(_ request: FUSERequest, _ call: FUSECall) {
        requests.enter()
        Task {
            defer { requests.leave() }
            await state.handle(request, call)
        }
    }

    fileprivate func drain() {
        requests.wait()
    }
}

private func fuseDispatch(_ context: UnsafeMutableRawPointer?, _ input: UnsafePointer<gcsf_call>?) {
    guard let context, let input, let raw = input.pointee.request else { return }
    let mount = Unmanaged<FUSEMount>.fromOpaque(context).takeUnretainedValue()
    mount.submit(FUSERequest(raw), FUSECall(input.pointee))
}

private func fuseDrain(_ context: UnsafeMutableRawPointer?) {
    guard let context else { return }
    Unmanaged<FUSEMount>.fromOpaque(context).takeUnretainedValue().drain()
}

private actor MutationGate {
    private var active = false
    private var waiting: [CheckedContinuation<Void, Never>] = []

    func acquire() async throws {
        if !active {
            active = true
            return
        }
        guard waiting.count < 128 else { throw POSIXError(.EAGAIN) }
        await withCheckedContinuation { waiting.append($0) }
    }

    func release() {
        if waiting.isEmpty {
            active = false
        } else {
            waiting.removeFirst().resume()
        }
    }
}

private actor FUSEState {
    private let engine: any FileSystemEngine
    private let mutations = MutationGate()
    private var stagingFailed = false
    private var loaded: Set<Inode> = []
    private var parents: [Inode: Inode] = [Inode(rawValue: 1): Inode(rawValue: 1)]

    init(engine: any FileSystemEngine) {
        self.engine = engine
    }

    func handle(_ request: FUSERequest, _ call: FUSECall) async {
        var acquired = false
        do {
            if isMutation(call.operation) {
                try await mutations.acquire()
                acquired = true
                if stagingFailed { throw POSIXError(.EIO) }
            }
            try await perform(request, call)
        } catch let error as EngineError {
            switch error {
            case .posix(let code): gcsf_reply_error(request.raw, code)
            case .unknownXattr: gcsf_reply_error(request.raw, ENOATTR)
            }
        } catch let error as POSIXError {
            gcsf_reply_error(request.raw, error.code.rawValue)
        } catch is CancellationError {
            gcsf_reply_error(request.raw, EINTR)
        } catch {
            FileHandle.standardError.write(Data("gcsf request error: \(error)\n".utf8))
            gcsf_reply_error(request.raw, EIO)
        }
        if acquired { await mutations.release() }
    }

    private func isMutation(_ operation: UInt32) -> Bool {
        switch operation {
        case GCSF_WRITE.rawValue, GCSF_CREATE.rawValue, GCSF_MKDIR.rawValue,
             GCSF_UNLINK.rawValue, GCSF_RMDIR.rawValue, GCSF_RENAME.rawValue,
             GCSF_SETATTR.rawValue, GCSF_SETXATTR.rawValue, GCSF_REMOVEXATTR.rawValue:
            true
        default:
            false
        }
    }

    private func ensureLoaded(_ inode: Inode) async throws {
        guard !loaded.contains(inode) else { return }
        try await engine.refreshDirectory(inode)
        loaded.insert(inode)
    }

    private func perform(_ request: FUSERequest, _ call: FUSECall) async throws {
        let inode = Inode(rawValue: call.inode)
        switch call.operation {
        case GCSF_LOOKUP.rawValue:
            guard let name = call.name else { throw POSIXError(.EILSEQ) }
            try await ensureLoaded(inode)
            let item = try await engine.lookup(named: name, in: inode)
            parents[item.inode] = inode
            var attributes = try await attributes(item.inode)
            gcsf_reply_entry(request.raw, &attributes)
        case GCSF_GETATTR.rawValue:
            var attributes = try await attributes(inode)
            gcsf_reply_attributes(request.raw, &attributes)
        case GCSF_READDIR.rawValue:
            try await readDirectory(request, inode: inode, size: call.size, offset: call.offset)
        case GCSF_OPEN.rawValue:
            let item = try await engine.attributes(inode)
            guard item.kind == .file else { throw POSIXError(.EISDIR) }
            gcsf_reply_open(request.raw, call.flags)
        case GCSF_READ.rawValue:
            let data = try await engine.read(inode, at: call.offset, length: call.size)
            data.withUnsafeBytes { bytes in
                gcsf_reply_bytes(request.raw, bytes.baseAddress, bytes.count)
            }
        case GCSF_WRITE.rawValue:
            do {
                let written = try await engine.write(inode, bytes: call.bytes, at: call.offset)
                gcsf_reply_written(request.raw, written)
            } catch {
                stagingFailed = true
                throw error
            }
        case GCSF_CREATE.rawValue, GCSF_MKDIR.rawValue:
            guard let name = call.name else { throw POSIXError(.EILSEQ) }
            try await ensureLoaded(inode)
            let kind: EngineItemKind = call.operation == GCSF_MKDIR.rawValue ? .directory : .file
            let item = try await engine.create(named: name, kind: kind, in: inode)
            parents[item.inode] = inode
            var attributes = try await attributes(item.inode)
            if kind == .directory { gcsf_reply_entry(request.raw, &attributes) }
            else { gcsf_reply_create(request.raw, &attributes, call.flags) }
        case GCSF_UNLINK.rawValue, GCSF_RMDIR.rawValue:
            guard let name = call.name else { throw POSIXError(.EILSEQ) }
            try await ensureLoaded(inode)
            let item = try await engine.lookup(named: name, in: inode)
            if call.operation == GCSF_RMDIR.rawValue {
                try await engine.rmdir(item.inode, named: name, from: inode)
            } else {
                try await engine.remove(item.inode, named: name, from: inode)
            }
            gcsf_reply_error(request.raw, 0)
        case GCSF_RENAME.rawValue:
            let noReplace = gcsf_rename_noreplace()
            guard call.flags & ~noReplace == 0 else { throw POSIXError(.ENOTSUP) }
            guard let name = call.name, let otherName = call.otherName else { throw POSIXError(.EILSEQ) }
            let destination = Inode(rawValue: call.otherInode)
            try await ensureLoaded(inode)
            try await ensureLoaded(destination)
            let item = try await engine.lookup(named: name, in: inode)
            let replacement: Inode?
            do {
                replacement = try await engine.lookup(named: otherName, in: destination).inode
            } catch EngineError.posix(ENOENT) {
                replacement = nil
            } catch let error as POSIXError where error.code == .ENOENT {
                replacement = nil
            }
            if call.flags & noReplace != 0, replacement != nil { throw POSIXError(.EEXIST) }
            let renamed = try await engine.rename(item.inode, fromParent: inode, fromName: name, toParent: destination, toName: otherName, replacing: replacement)
            parents[renamed.inode] = destination
            gcsf_reply_error(request.raw, 0)
        case GCSF_GETXATTR.rawValue:
            guard let name = call.name else { throw POSIXError(.EILSEQ) }
            let data = try await engine.xattr(named: name, of: inode)
            try replyXattr(request, data: data, capacity: call.size)
        case GCSF_LISTXATTR.rawValue:
            let names = try await engine.xattrNames(of: inode)
            let data = Data(names.flatMap { Array($0.utf8) + [0] })
            try replyXattr(request, data: data, capacity: call.size)
        case GCSF_SETXATTR.rawValue, GCSF_REMOVEXATTR.rawValue:
            guard let name = call.name else { throw POSIXError(.EILSEQ) }
            if name.hasPrefix("com.apple.") { throw POSIXError(.EPERM) }
            let value: Data? = call.operation == GCSF_REMOVEXATTR.rawValue ? nil : call.bytes
            do {
                try await engine.setXattr(named: name, value: value, of: inode)
            } catch EngineError.posix(ENOTSUP) {
                // The macFUSE FSKit backend reports an ENOTSUP xattr reply as success.
                throw POSIXError(.EPERM)
            }
            gcsf_reply_error(request.raw, 0)
        case GCSF_SETATTR.rawValue:
            let mtime = gcsf_setattr_mtime()
            let mtimeNow = gcsf_setattr_mtime_now()
            let supported = UInt32(FUSE_SET_ATTR_UID | FUSE_SET_ATTR_GID | FUSE_SET_ATTR_SIZE) | gcsf_setattr_timestamps()
            guard call.flags & ~supported == 0 else { throw POSIXError(.ENOTSUP) }
            if call.flags & UInt32(FUSE_SET_ATTR_UID) != 0, call.uid != getuid() { throw POSIXError(.EPERM) }
            if call.flags & UInt32(FUSE_SET_ATTR_GID) != 0, call.gid != getgid() { throw POSIXError(.EPERM) }
            if call.flags & UInt32(FUSE_SET_ATTR_SIZE) != 0 {
                do { try await engine.truncate(inode, to: call.newSize) }
                catch { stagingFailed = true; throw error }
            }
            if call.flags & mtimeNow != 0 {
                try await engine.setModified(inode, to: Date())
            } else if call.flags & mtime != 0 {
                let seconds = Double(call.modifiedSeconds) + Double(call.modifiedNanoseconds) / 1_000_000_000
                try await engine.setModified(inode, to: Date(timeIntervalSince1970: seconds))
            }
            var attributes = try await attributes(inode)
            gcsf_reply_attributes(request.raw, &attributes)
        case GCSF_FLUSH.rawValue, GCSF_FSYNC.rawValue, GCSF_RELEASE.rawValue:
            gcsf_reply_error(request.raw, 0)
        default:
            throw POSIXError(.ENOTSUP)
        }
    }

    private func replyXattr(_ request: FUSERequest, data: Data, capacity: Int) throws {
        if capacity == 0 {
            gcsf_reply_xattr_size(request.raw, data.count)
        } else {
            guard data.count <= capacity else { throw POSIXError(.ERANGE) }
            data.withUnsafeBytes { bytes in
                gcsf_reply_bytes(request.raw, bytes.baseAddress, bytes.count)
            }
        }
    }

    private func attributes(_ inode: Inode) async throws -> gcsf_attributes {
        let value = try await engine.attributes(inode)
        let seconds = value.modified?.timeIntervalSince1970 ?? 0
        let whole = floor(seconds)
        return gcsf_attributes(
            inode: value.inode.rawValue,
            size: value.size,
            mode: mode(value.kind),
            links: UInt32(clamping: value.linkCount),
            modified_seconds: Int64(whole),
            modified_nanoseconds: Int64((seconds - whole) * 1_000_000_000)
        )
    }

    private func mode(_ kind: EngineItemKind) -> UInt32 {
        switch kind {
        case .directory: UInt32(S_IFDIR | 0o755)
        case .file: UInt32(S_IFREG | 0o644)
        case .symlink: UInt32(S_IFLNK | 0o777)
        }
    }

    private func readDirectory(_ request: FUSERequest, inode: Inode, size: Int, offset: Int64) async throws {
        guard offset >= 0, let index = Int(exactly: offset) else { throw POSIXError(.EINVAL) }
        try await ensureLoaded(inode)
        let page = try await engine.enumerate(directory: inode, startingAt: .start)
        var entries: [(String, Inode, EngineItemKind)] = [
            (".", inode, .directory),
            ("..", parents[inode] ?? Inode(rawValue: 1), .directory),
        ]
        entries.append(contentsOf: page.entries.map { ($0.name, $0.item.inode, $0.item.kind) })
        guard let buffer = gcsf_directory_create(request.raw, size) else { throw POSIXError(.ENOMEM) }
        defer { gcsf_directory_destroy(buffer) }
        if index < entries.count {
            for position in index..<entries.count {
                let entry = entries[position]
                if position >= 2 { parents[entry.1] = inode }
                let entryMode = mode(entry.2)
                let added = entry.0.withCString { name in
                    gcsf_directory_add(buffer, name, entry.1.rawValue, entryMode, Int64(position + 1))
                }
                if added == 0 { break }
            }
        }
        gcsf_directory_reply(buffer)
    }
}
