import Combine
import SwiftUI

/// Opening a machine starts it. The screen is a trackpad and the Crown sends
/// arrow keys. The floating controls sit above the trackpad in the view stack.
struct WatchScreen: View {
    @Environment(Library.self) private var library
    @Environment(\.dismiss) private var dismiss
    let id: Machine.ID

    @State private var image: CGImage?
    @State private var crown = 0.0
    @State private var crownSent = 0.0
    @State private var showControls = false
    @State private var returnToMachines = false
    /// Another machine is running; the Watch runs one at a time.
    @State private var blockedBy: String?

    var body: some View {
        let machine = library[id]
        ZStack {
            if let blockedBy {
                Text("Turn off \(blockedBy) first.")
                    .font(.footnote)
                    .multilineTextAlignment(.center)
            } else if machine?.status == .stopped {
                VStack(spacing: 8) {
                    Text("\(machine?.name ?? "") is off")
                        .font(.footnote)
                        .multilineTextAlignment(.center)
                    Button("Start", systemImage: "power") { start() }
                }
            } else if let image {
                Image(decorative: image, scale: 1)
                    .resizable()
                    .interpolation(.medium)
                    .aspectRatio(aspect(image), contentMode: .fit)
            } else {
                ProgressView()
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .overlay {
            if machine?.status == .running, !showControls, let session = library.session(id) {
                WatchTrackpad(session: session)
            }
        }
        .focusable()
        .focusEffectDisabled()
        .digitalCrownRotation($crown, from: -1_000_000, through: 1_000_000, by: 1,
                              sensitivity: .low, isContinuous: false, isHapticFeedbackEnabled: true)
        .onChange(of: crown) { _, value in crowned(value) }
        .overlay(alignment: .bottomTrailing) {
            Button { showControls = true } label: {
                Image(systemName: "ellipsis")
                    .font(.headline)
                    .frame(width: 28, height: 28)
                    .background(.regularMaterial, in: Circle())
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Controls")
            .padding(.trailing, 8)
            .padding(.bottom, 2)
        }
        .ignoresSafeArea()
        .toolbar(.hidden, for: .navigationBar)
        .sheet(isPresented: $showControls, onDismiss: {
            if returnToMachines { dismiss() }
        }) {
            WatchControls(id: id) {
                returnToMachines = true
                showControls = false
            }
        }
        .onAppear(perform: start)
        .task(id: id) {
            let ticks = Timer.publish(every: 1.0 / 60.0, on: .main, in: .common).autoconnect()
            for await _ in ticks.values {
                if let session = library.session(id) {
                    _ = session.newImage()
                    if let latest = session.image, latest !== image { image = latest }
                }
            }
        }
    }

    private func start() {
        guard library[id]?.status == .stopped else { return }
        if let other = library.sessions.keys.first(where: { $0 != id }) {
            blockedBy = library[other]?.name ?? "the running machine"
            return
        }
        blockedBy = nil
        image = nil
        library.start(id)
    }

    /// 320x200, 640x400 and 720x400 at 4:3, as on a CRT.
    private func aspect(_ image: CGImage) -> CGFloat {
        image.height == 200 || image.height == 400 ? 4.0 / 3.0 : CGFloat(image.width) / CGFloat(image.height)
    }

    private func crowned(_ value: Double) {
        let steps = Int((value - crownSent).rounded(.towardZero))
        guard steps != 0 else { return }
        crownSent += Double(steps)
        guard let session = library.session(id) else { return }
        let key = steps > 0 ? HID.down : HID.up
        for _ in 0..<min(abs(steps), 8) {
            session.hidKey(key, down: true)
            session.hidKey(key, down: false)
        }
    }
}
