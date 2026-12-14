import Foundation

@main
enum DiskGzipCheck {
    static func check(_ condition: Bool) { precondition(condition) }

    static func main() throws {
        let root = URL(filePath: CommandLine.arguments[1])
        let fm = FileManager.default
        let bytes = Data((0..<200_000).map { UInt8(truncatingIfNeeded: $0 * 31) })
        let disk = root.appendingPathComponent("roundtrip.vhd")
        try bytes.write(to: disk)
        let archive = try DiskGzip.compress(disk)
        let packed = try Data(contentsOf: archive)
        // Existing disks must survive even when a stale archive is present.
        do {
            _ = try DiskGzip.expand(archive)
            fatalError("Replaced existing disk")
        } catch {}
        check(try Data(contentsOf: disk) == bytes)
        try fm.removeItem(at: disk)
        _ = try DiskGzip.expand(archive)
        check(try Data(contentsOf: disk) == bytes)
        precondition(!fm.fileExists(atPath: archive.path))

        var corrupt = packed
        corrupt[corrupt.count - 8] ^= 0xff
        for (name, data, limit) in [
            ("truncated", Data(packed.dropLast(4)), UInt64.max),
            ("checksum", corrupt, UInt64.max),
            ("plaintext", bytes, UInt64.max),
            ("limited", packed, UInt64(100))
        ] {
            let source = root.appendingPathComponent(name + ".vhd.gz")
            try data.write(to: source)
            do {
                _ = try DiskGzip.expand(source, limit: limit)
                fatalError("Accepted \(name)")
            } catch {}
            precondition(fm.fileExists(atPath: source.path))
            precondition(!fm.fileExists(atPath: source.deletingPathExtension().path))
        }
        // A standard gzip fixture generated outside the Swift implementation.
        let external = try DiskGzip.expand(root.appendingPathComponent("external.vhd.gz"))
        check(try Data(contentsOf: external) == bytes)
        check(try fm.contentsOfDirectory(atPath: root.path).allSatisfy { !$0.hasSuffix(".partial") })
        // Leave a compressed output for an independent decoder to check.
        _ = try DiskGzip.compress(disk)
        print("gzip: round trip, standard gzip, corruption, truncation, size limit and no-overwrite passed")
    }
}
