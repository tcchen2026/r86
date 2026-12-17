import AppKit
import SwiftUI

struct MachineIDKey: FocusedValueKey {
    typealias Value = String
}

struct MachineEdit: Identifiable {
    let machine: Machine
    var sharingOnly = false
    var id: String { machine.id }
}

struct MachineEditKey: FocusedValueKey {
    typealias Value = Binding<MachineEdit?>
}

extension FocusedValues {
    var machineEdit: Binding<MachineEdit?>? {
        get { self[MachineEditKey.self] }
        set { self[MachineEditKey.self] = newValue }
    }

    /// The machine in the front window: a machine window, or the Library's selection.
    var machineID: String? {
        get { self[MachineIDKey.self] }
        set { self[MachineIDKey.self] = newValue }
    }
}

/// r86 › About, File › New Machine, a Machine menu that acts on the front
/// window, and View options.
struct MachineCommands: Commands {
    let library: Library
    @Bindable var prefs: Preferences

    @FocusedValue(\.machineID) private var focusedID
    @FocusedValue(\.machineEdit) private var editing
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(replacing: .appInfo) {
            Button("About r86") { AboutPanel.show() }
        }

        CommandGroup(replacing: .newItem) {
            Button("New Machine…") {
                openWindow(id: "library")
                library.requestNewMachine = true
            }
            .keyboardShortcut("n")
        }

        CommandMenu("Machine") {
            let machine = library[focusedID]
            let live = machine?.isLive ?? false
            let powered = machine?.isPoweredOn ?? false

            if let machine, let editing {
                MachineSettingsMenu(machine: machine, editing: editing)
                Divider()
            }

            Button("Start") {
                guard let id = focusedID else { return }
                library.start(id)
                if library.session(id) != nil { openWindow(id: "machine", value: id) }
            }
            .keyboardShortcut("r")
            .disabled(machine == nil || powered)

            Button(machine?.status == .paused ? "Continue" : "Pause") {
                guard let m = machine else { return }
                if m.status == .paused { library.resume(m.id) } else { library.pause(m.id) }
            }
            .keyboardShortcut(".")
            .disabled(!powered)

            Button("Shut Down") {
                if let id = focusedID { library.shutDown(id) }
            }
            .disabled(!powered)

            Button("Turn Off Now") {
                if let id = focusedID { library.shutDown(id, force: true) }
            }
            .keyboardShortcut(".", modifiers: [.command, .option])
            .disabled(!powered)

            Button("Restart") {
                if let id = focusedID { library.restart(id) }
            }
            .disabled(!powered)

            Divider()

            Button("Send Ctrl+Alt+Del") {
                if let id = focusedID { library.ctrlAltDel(id) }
            }
            .disabled(machine?.status != .running)

            Button("Install r86 Tools…") {
                if let id = focusedID { library.insertTools(id) }
            }
            .disabled(!live || Library.toolsISO == nil)

            Divider()

            Toggle("Remote Management", isOn: Binding(get: { machine?.remoteURL != nil },
                                                     set: { on in if let id = focusedID { library.setRemote(id, on) } }))
            .disabled(!live)

            Button("Open Web Console") {
                if let id = focusedID { library.openConsole(id) }
            }
            .disabled(machine?.remoteURL == nil)

            Divider()

            Button("Show Window") {
                if let id = focusedID { openWindow(id: "machine", value: id) }
            }
            .disabled(!live)
        }

        CommandGroup(after: .toolbar) {
            Picker("Scaling", selection: $prefs.scaling) {
                ForEach(DisplayScaling.allCases) { s in
                    Text(s.title).tag(s)
                }
            }
            .pickerStyle(.inline)
            Toggle("Smooth Scaling", isOn: $prefs.smoothScaling)
            Toggle("Speed Overlay", isOn: $prefs.showSpeed)
            Divider()
        }
    }
}

/// Shared by the menu bar and each VM window's Machine menu.
struct MachineSettingsMenu: View {
    let machine: Machine
    @Binding var editing: MachineEdit?

    var body: some View {
        let m = machine
        Section {
            Text("\(m.name) · \(m.statusText)")
            Text("\(m.os) · \(m.memoryText) · CPU \(m.engine.title)")
            if m.displayWidth > 0 {
                Text("\(m.displayWidth) × \(m.displayHeight) · \(Format.speed(m.instructionsPerSecond))")
            }
            Button("Settings…", systemImage: "slider.horizontal.3") {
                editing = MachineEdit(machine: m)
            }
            .keyboardShortcut("i")
            Button("Show in Finder", systemImage: "folder") {
                NSWorkspace.shared.activateFileViewerSelecting([URL(filePath: m.directory)])
            }
        }
        Section {
            Button("Shared Folders…", systemImage: "folder.badge.gearshape") {
                editing = MachineEdit(machine: m, sharingOnly: true)
            }
            Text("\(m.network ? "NAT" : "Offline") · \(m.sharingText)")
            if m.network && m.sharedFolder {
                ForEach(m.sharedFolders) { folder in
                    Text("Z:\\\(folder.name) · \(folder.readOnly ? "Read only" : "Read/write")")
                }
                Button("Copy Network Path", systemImage: "doc.on.doc") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(#"\\10.0.2.4\Share"#, forType: .string)
                }
            }
        }
    }
}
