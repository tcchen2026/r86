import UniformTypeIdentifiers
#if os(macOS)
import AppKit
#endif

/// What the file pickers offer for CD and disk images.
enum CDImage {
    static let types: [UTType] = [UTType(filenameExtension: "iso") ?? .diskImage, .diskImage]
}

enum DiskImage {
    static let types: [UTType] = ["vhd", "img", "raw"].compactMap { UTType(filenameExtension: $0) } + [.diskImage]

    #if os(macOS)
    @MainActor
    static func choose(for machine: Machine, reauthorizing: Bool) -> URL? {
        let disk = URL(filePath: machine.disk, directoryHint: .notDirectory)
        let panel = NSOpenPanel()
        panel.allowedContentTypes = types
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.directoryURL = disk.deletingLastPathComponent()
        if reauthorizing {
            panel.title = "Reauthorize Disk Access"
            panel.message = "r86 needs your permission to access “\(disk.lastPathComponent)” again. Select the original disk to start “\(machine.name)”.\n\n\(machine.disk)"
            panel.prompt = "Allow Access"
        } else {
            panel.title = "Change Hard Disk"
            panel.message = "Choose an existing disk for “\(machine.name)”. The current disk file will stay in place."
            panel.prompt = "Choose"
        }
        guard panel.runModal() == .OK, let url = panel.url else { return nil }
        if reauthorizing && url.standardizedFileURL.path != disk.standardizedFileURL.path {
            let alert = NSAlert()
            alert.alertStyle = .warning
            alert.messageText = "You selected a different disk."
            alert.informativeText = "“\(machine.name)” still uses the disk at \(machine.disk).\n\nTo use another disk, open the machine’s Settings and choose Drives → Hard disk → Change…"
            alert.runModal()
            return nil
        }
        return url
    }
    #endif
}
