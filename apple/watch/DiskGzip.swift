import Foundation
import zlib

/// Transfer files only: guest disks remain ordinary, writable images.
enum DiskGzip {
    private static let chunkSize = 64 * 1024

    private static func failure(_ message: String) -> NSError {
        NSError(domain: "r86.gzip", code: 1, userInfo: [NSLocalizedDescriptionKey: message])
    }

    static func compress(_ source: URL) throws -> URL {
        let destination = source.appendingPathExtension("gz")
        let temporary = source.deletingLastPathComponent().appendingPathComponent(UUID().uuidString + ".partial")
        defer { try? FileManager.default.removeItem(at: temporary) }
        let input = try FileHandle(forReadingFrom: source)
        defer { try? input.close() }
        guard let output = gzopen(temporary.path, "wb1") else { throw failure("Cannot create compressed disk.") }
        var closed = false
        defer { if !closed { gzclose(output) } }
        while let data = try input.read(upToCount: chunkSize), !data.isEmpty {
            let count = data.withUnsafeBytes { gzwrite(output, $0.baseAddress, UInt32($0.count)) }
            guard count == data.count else { throw failure("Cannot write compressed disk; check available storage.") }
        }
        let status = gzclose(output)
        closed = true
        guard status == Z_OK else { throw failure("Cannot finish compressed disk.") }
        try FileManager.default.moveItem(at: temporary, to: destination)
        return destination
    }

    /// Keep the archive on failure. Publish only a complete, checksum-checked disk;
    /// an existing disk is never replaced. Limit expansion to the supported disk size
    /// plus container overhead, without allocating the image in memory.
    static func expand(_ source: URL, limit: UInt64 = 130 * 1024 * 1024 * 1024) throws -> URL {
        guard source.pathExtension == "gz" else { return source }
        let destination = source.deletingPathExtension()
        let fm = FileManager.default
        guard !fm.fileExists(atPath: destination.path) else {
            throw failure("\(destination.lastPathComponent) already exists; it was not replaced.")
        }
        let header = try FileHandle(forReadingFrom: source)
        let magic = try header.read(upToCount: 2)
        try header.close()
        guard magic == Data([0x1f, 0x8b]) else { throw failure("\(source.lastPathComponent) is not a gzip file.") }
        guard let input = gzopen(source.path, "rb") else { throw failure("Cannot open compressed disk.") }
        defer { gzclose(input) }
        let temporary = source.deletingLastPathComponent().appendingPathComponent(UUID().uuidString + ".partial")
        defer { try? fm.removeItem(at: temporary) }
        guard fm.createFile(atPath: temporary.path, contents: nil) else { throw failure("Cannot create disk image.") }
        let output = try FileHandle(forWritingTo: temporary)
        defer { try? output.close() }
        var buffer = [UInt8](repeating: 0, count: chunkSize)
        var total: UInt64 = 0
        while true {
            let count = buffer.withUnsafeMutableBytes { gzread(input, $0.baseAddress, UInt32($0.count)) }
            var status: Int32 = Z_OK
            let message = gzerror(input, &status).map { String(cString: $0) } ?? "Invalid gzip data"
            guard count >= 0, status == Z_OK else { throw failure("Cannot decompress \(source.lastPathComponent): \(message)") }
            if count == 0 { break }
            total += UInt64(count)
            guard total <= limit else { throw failure("Decompressed disk exceeds the supported size.") }
            try output.write(contentsOf: Data(buffer.prefix(Int(count))))
        }
        try output.synchronize()
        try output.close()
        try fm.moveItem(at: temporary, to: destination)
        try fm.removeItem(at: source)
        return destination
    }
}
