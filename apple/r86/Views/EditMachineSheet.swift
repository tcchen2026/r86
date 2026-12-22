import SwiftUI
import UniformTypeIdentifiers
#if os(macOS)
import AppKit
#elseif os(iOS)
import WatchConnectivity
#endif

/// Hardware is fixed during a session. Folder changes go through the running core.
struct EditMachineSheet: View {
    @Environment(Library.self) private var library
    @Environment(\.dismiss) private var dismiss

    private let original: Machine
    private let sharingOnly: Bool
    @State private var os: String
    @State private var engine: ExecutionEngine
    @State private var memoryMiB: Int
    @State private var bootFromCD: Bool
    @State private var iso: String?
    @State private var newISO: URL?
    #if os(macOS)
    @State private var newDisk: URL?
    @State private var diskError: String?
    #endif
    @State private var network: Bool
    @State private var sharedFolder: Bool
    @State private var folders: [SharedFolder]
    @State private var picked: [String: URL] = [:]
    @State private var folderError: String?
    @State private var volume: Int
    @State private var notes: String
    @State private var importing = false

    init(machine: Machine, sharingOnly: Bool = false) {
        self.sharingOnly = sharingOnly
        _folders = State(initialValue: machine.sharedFolders)
        original = machine
        _os = State(initialValue: machine.os)
        _engine = State(initialValue: machine.engine)
        _memoryMiB = State(initialValue: machine.memoryMiB)
        _bootFromCD = State(initialValue: machine.bootOrder == "cdrom")
        _iso = State(initialValue: machine.iso)
        _network = State(initialValue: machine.network)
        _sharedFolder = State(initialValue: machine.sharedFolder)
        _volume = State(initialValue: machine.volume)
        _notes = State(initialValue: machine.notes)
    }

    var body: some View {
        NavigationStack {
            Form {
                if !sharingOnly {
                    if original.isLive {
                        Section {
                            LabeledContent("System", value: original.os)
                            LabeledContent("CPU engine", value: original.engine.title)
                            LabeledContent("Memory", value: original.memoryText)
                            LabeledContent("Disk", value: original.diskText)
                            LabeledContent("Network", value: network ? "User (NAT)" : "Off")
                            VolumePicker(volume: $volume)
                        } footer: {
                            Text("Turn off the machine to edit hardware and boot settings.")
                        }
                    } else {
                        hardware
                    }
                }
                SharedFolderSection(network: network, live: original.isLive, enabled: $sharedFolder,
                                    folders: $folders, picked: $picked, error: $folderError)
            }
            .formStyle(.grouped)
            .navigationTitle(sharingOnly ? "Shared Folders · \(original.name)" : "Settings · \(original.name)")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        if save() { dismiss() }
                    }
                }
            }
            .fileImporter(isPresented: $importing, allowedContentTypes: CDImage.types) { result in
                if case .success(let url) = result {
                    newISO = url
                    iso = url.path
                }
            }
        }
        #if os(macOS)
        .frame(width: 550, height: sharingOnly ? 445 : 590)
        #endif
    }

    @ViewBuilder
    private var hardware: some View {
        Section {
            Picker("System", selection: $os) {
                ForEach(R86.presets) { p in
                    Text(p.name).tag(p.name)
                }
            }
            Picker("CPU engine", selection: $engine) {
                ForEach(ExecutionEngine.allCases) { engine in
                    Text(engine.title).tag(engine)
                }
            }
            MemoryRow(memoryMiB: $memoryMiB)
        } footer: {
            VStack(alignment: .leading, spacing: 4) {
                Text("Auto uses JIT whenever available. 16-bit code always uses the interpreter.")
                #if os(iOS)
                Text("JIT also requires Fast mode and at most 512 MiB of memory.")
                #endif
                Text("The disk (\(original.diskText)) can't be resized here.")
            }
        }

        #if os(iOS)
        if WCSession.isSupported() {
            Section {
                Button("Copy to Paired Watch", systemImage: "applewatch") {
                    let saved = save()
                    if saved { dismiss() }
                    if saved, let machine = library[original.id] {
                        WatchLink.shared.send(machine)
                    }
                }
                .disabled(watchCopyUnavailableReason != nil)
            } header: {
                Text("Apple Watch")
            } footer: {
                Text(watchCopyUnavailableReason ?? "Saves these settings and copies the machine to your paired Apple Watch.")
            }
        }
        #endif

        Section("Drives") {
            #if os(macOS)
            LabeledContent("Hard disk") {
                let disk = newDisk ?? URL(filePath: original.disk, directoryHint: .notDirectory)
                HStack(spacing: 8) {
                    Text(disk.lastPathComponent)
                        .font(.callout.monospaced())
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .foregroundStyle(.secondary)
                        .help(disk.path)
                    Button("Change…") {
                        if let url = DiskImage.choose(for: original, reauthorizing: false) {
                            newDisk = url
                            diskError = nil
                        }
                    }
                }
            }
            if let diskError { Text(diskError).foregroundStyle(.red) }
            #endif
            LabeledContent("CD image") {
                HStack(spacing: 8) {
                    Text(iso.map { URL(filePath: $0).lastPathComponent } ?? "Empty")
                        .font(.callout.monospaced())
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .foregroundStyle(.secondary)
                    if iso != nil {
                        Button("Eject") {
                            iso = nil
                            newISO = nil
                        }
                    }
                    Button("Choose…") { importing = true }
                }
            }
            Picker("Start from", selection: $bootFromCD) {
                Text("Hard disk").tag(false)
                Text("CD").tag(true)
            }
        }

        Section("Devices") {
            Toggle("User-mode network (NAT)", isOn: $network)
            VolumePicker(volume: $volume)
        }

        Section("Notes") {
            TextField("Notes", text: $notes, axis: .vertical)
                .lineLimit(3...6)
                .labelsHidden()
        }
    }

    #if os(iOS)
    private var watchCopyUnavailableReason: String? {
        if (library[original.id] ?? original).isLive {
            return "Turn off this machine before copying it."
        }
        return WatchLink.shared.copyUnavailableReason
    }
    #endif

    private func save() -> Bool {
        if sharedFolder != original.sharedFolder || folders != original.sharedFolders || !picked.isEmpty {
            do {
                try library.setSharing(original.id, enabled: sharedFolder, folders: folders, picked: picked)
            } catch {
                folderError = error.localizedDescription
                return false
            }
        }
        if sharingOnly { return true }
        if original.isLive {
            if volume != original.volume { library.setVolume(original.id, volume) }
            return true
        }
        #if os(macOS)
        if let newDisk {
            do {
                try Bookmarks.updateDisk(newDisk, for: original, changePath: true)
                library.reload()
            } catch {
                diskError = error.localizedDescription
                return false
            }
        }
        #endif
        if let newISO {
            let accessing = newISO.startAccessingSecurityScopedResource()
            library.remember(newISO, for: original.id)
            if accessing { newISO.stopAccessingSecurityScopedResource() }
        }
        var changes: [(String, String)] = []
        if os != original.os { changes.append(("os", os)) }
        if engine != original.engine { changes.append(("cpu-engine", engine.rawValue)) }
        if memoryMiB != original.memoryMiB { changes.append(("memory-mib", String(memoryMiB))) }
        if iso != original.iso { changes.append(("iso", iso ?? "")) }
        let bootOrder = bootFromCD ? "cdrom" : "disk"
        if bootOrder != original.bootOrder { changes.append(("boot-order", bootOrder)) }
        if network != original.network { changes.append(("network", String(network))) }
        if volume != original.volume { changes.append(("volume", String(volume))) }
        if notes != original.notes { changes.append(("notes", notes)) }
        return changes.isEmpty || library.save(original.id, changes)
    }
}

private struct SharedFolderSection: View {
    let network: Bool
    let live: Bool
    @Binding var enabled: Bool
    @Binding var folders: [SharedFolder]
    @Binding var picked: [String: URL]
    @Binding var error: String?
    #if os(iOS)
    @State private var choosing = false
    @State private var replacing: String?
    #endif

    var body: some View {
        Section {
            Toggle("Map shared folders as Z:", isOn: $enabled)
            ForEach($folders) { $folder in
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text("Z:\\").foregroundStyle(.secondary).fixedSize()
                        TextField("Windows folder name", text: $folder.name)
                            #if os(macOS)
                            .labelsHidden()
                            .textFieldStyle(.roundedBorder)
                            #endif
                        Toggle("Read only", isOn: $folder.readOnly)
                            #if os(macOS)
                            .toggleStyle(.checkbox)
                            #endif
                            .fixedSize()
                    }
                    HStack {
                        Text(folder.path).lineLimit(1).truncationMode(.middle)
                            .font(.caption).foregroundStyle(.secondary)
                            .help(folder.path)
                        Spacer()
                        Button("Change…") { chooseFolder(replacing: folder.path) }
                        Button("Remove", role: .destructive) {
                            let path = folder.path
                            folders.removeAll { $0.path == path }
                            picked[path] = nil
                            error = nil
                        }
                    }
                    .buttonStyle(.borderless)
                }
                .padding(.vertical, 4)
            }
            Button("Add Folder…", systemImage: "folder.badge.plus") {
                chooseFolder()
            }
            if let error { Text(error).foregroundStyle(.red) }
        } header: {
            Text("Shared Folders")
        } footer: {
            VStack(alignment: .leading, spacing: 3) {
                if !network { Text("Enable the user-mode network to use drive Z:.") }
                if folders.isEmpty { Text("An empty Z: contains only README.TXT.") }
                if live { Text("Save closes open shared files. Refresh Explorer to see changes.") }
                Text("Install r86 Tools in Windows for automatic mapping. You can also open \\\\10.0.2.4\\Share.")
                Text("Writable folders allow Windows to change and delete host files.")
            }
        }
        #if os(iOS)
        .fileImporter(isPresented: $choosing, allowedContentTypes: [.folder]) { result in
            switch result {
            case .success(let url): useFolder(url, replacing: replacing)
            case .failure(let failure): error = failure.localizedDescription
            }
        }
        #endif
    }

    private func chooseFolder(replacing path: String? = nil) {
        #if os(macOS)
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        panel.prompt = "Choose"
        let finish: (NSApplication.ModalResponse) -> Void = { response in
            guard response == .OK, let url = panel.url else { return }
            useFolder(url, replacing: path)
        }
        if let window = NSApp.currentEvent?.window ?? NSApp.keyWindow {
            panel.beginSheetModal(for: window, completionHandler: finish)
        } else {
            panel.begin(completionHandler: finish)
        }
        #else
        replacing = path
        choosing = true
        #endif
    }

    private func useFolder(_ url: URL, replacing: String?) {
        guard !folders.contains(where: { $0.path == url.path && $0.path != replacing }) else {
            error = "This folder is already shared."
            return
        }
        if let replacing, let i = folders.firstIndex(where: { $0.path == replacing }) {
            if url.path != replacing { folders[i].readOnly = true }
            folders[i].path = url.path
            picked[replacing] = nil
        } else {
            folders.append(SharedFolder(name: url.lastPathComponent, path: url.path, readOnly: true))
        }
        picked[url.path] = url
        error = nil
    }
}
