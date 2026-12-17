import SwiftUI
import UniformTypeIdentifiers

/// One window per machine. Closing it leaves the machine running; reopen it
/// from the Library or the Machine menu.
struct MachineWindow: View {
    @Environment(Library.self) private var library
    @Environment(Preferences.self) private var prefs

    let machineID: Machine.ID

    @State private var confirmStop = false
    @State private var choosingCD = false
    @State private var editing: MachineEdit?

    var body: some View {
        Group {
            if let machine = library[machineID] {
                session(machine)
            } else {
                ContentUnavailableView("Machine Deleted", systemImage: "trash",
                                       description: Text("You can close this window."))
            }
        }
        .frame(minWidth: 480, minHeight: 320)
    }

    @ViewBuilder
    private func session(_ m: Machine) -> some View {
        ZStack {
            Color.black
            if m.isPoweredOn, let session = library.session(m.id) {
                GuestScreen(session: session, scaling: prefs.scaling, smooth: prefs.smoothScaling,
                            sendCommandKeys: prefs.sendCommandKeys) { captured in
                    if captured {
                        library.show("Press ⌃⌥ to release the pointer", systemImage: "cursorarrow")
                    }
                }
                .opacity(m.status == .paused ? 0.5 : 1)
            }
            PowerOverlay(machine: m)
        }
        .overlay(alignment: .topTrailing) {
            if prefs.showSpeed, m.status == .running {
                SpeedOverlay(machine: m).padding(8)
            }
        }
        .overlay(alignment: .top) { ToastOverlay() }
        .navigationTitle(m.name)
        .navigationSubtitle(subtitle(m))
        .toolbar { windowToolbar(m) }
        .focusedSceneValue(\.machineID, m.id)
        .focusedSceneValue(\.machineEdit, $editing)
        .sheet(item: $editing) { request in
            EditMachineSheet(machine: request.machine, sharingOnly: request.sharingOnly)
                .environment(library)
        }
        .confirmationDialog("Shut down \(m.name)?", isPresented: $confirmStop, titleVisibility: .visible) {
            Button("Shut Down") { library.shutDown(m.id) }
            Button("Turn Off Now", role: .destructive) { library.shutDown(m.id, force: true) }
        } message: {
            Text("Shut Down presses the power button so the guest can power off. Turn Off Now is like pulling the plug.")
        }
        .fileImporter(isPresented: $choosingCD, allowedContentTypes: CDImage.types) { result in
            if case .success(let url) = result { library.changeCD(m.id, url) }
        }
    }

    /// OS, memory and state, and the web console's address while it is on.
    private func subtitle(_ m: Machine) -> String {
        var parts = [m.os, m.memoryText, m.statusText]
        if let url = m.remoteURL, let host = url.host(), let port = url.port {
            parts.append("Web console at \(host):\(port)")
        }
        return parts.joined(separator: " · ")
    }

    @ToolbarContentBuilder
    private func windowToolbar(_ m: Machine) -> some ToolbarContent {
        ToolbarItemGroup(placement: .primaryAction) {
            if m.status == .running {
                Button("Pause", systemImage: "pause.fill") { library.pause(m.id) }
            } else {
                Button(m.status == .paused ? "Continue" : "Start", systemImage: "play.fill") {
                    library.resume(m.id)
                }
            }
            Button("Shut Down", systemImage: "power") {
                if prefs.confirmStop { confirmStop = true } else { library.shutDown(m.id) }
            }
            .disabled(!m.isPoweredOn)
            Button("Restart", systemImage: "arrow.clockwise") { library.restart(m.id) }
                .disabled(!m.isPoweredOn)
        }
        ToolbarItemGroup(placement: .primaryAction) {
            Menu("CD", systemImage: "opticaldisc") {
                Text(m.isoName ?? "Empty")
                Button("Insert CD Image…") { choosingCD = true }
                Button("Eject") { library.changeCD(m.id, nil) }
                    .disabled(m.iso == nil)
            }
            .disabled(!m.isLive)
            Menu("Sound", systemImage: m.volume == 0 ? "speaker.slash" : "speaker.wave.2") {
                Picker("Sound", selection: Binding(get: { m.volume }, set: { library.setVolume(m.id, $0) })) {
                    ForEach([100, 75, 50, 25, 0], id: \.self) { level in
                        Text(Format.volume(level)).tag(level)
                    }
                }
                .pickerStyle(.inline)
            }
            Menu("Machine", systemImage: "ellipsis.circle") {
                MachineSettingsMenu(machine: m, editing: $editing)
                Divider()
                Text("Disk · \(m.diskText)   CD · \(m.isoName ?? "Empty")")
                Button("Send Ctrl+Alt+Del") { library.ctrlAltDel(m.id) }
                    .disabled(m.status != .running)
                Button("Install r86 Tools…") { library.insertTools(m.id) }
                    .disabled(!m.isLive || Library.toolsISO == nil)
                Divider()
                Toggle("Remote Management", isOn: Binding(get: { m.remoteURL != nil },
                                                         set: { library.setRemote(m.id, $0) }))
                    .disabled(!m.isLive)
                if let url = m.remoteURL { Text(url.absoluteString) }
                Button("Open Web Console") { library.openConsole(m.id) }
                    .disabled(m.remoteURL == nil)
            }
            .help("Machine settings, shared folders and guest tools")
        }
    }
}
