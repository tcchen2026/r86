import SwiftUI

/// Touches move the guest's PS/2 mouse relative to its current position.
struct WatchTrackpad: View {
    let session: Session
    @State private var pad = WatchPadInput()
    @GestureState private var gestureStart: TimeInterval?
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        GeometryReader { geometry in
            Color.clear
                .contentShape(Rectangle())
                .gesture(SpatialEventGesture()
                    .updating($gestureStart) { events, start, _ in
                        if start == nil { start = events.lazy.map(\.timestamp).min() }
                    }
                    .onChanged { pad.update($0, width: geometry.size.width, session: session) }
                    .onEnded { events in
                        pad.update(events, width: geometry.size.width, session: session)
                        pad.finish(session)
                    })
                .accessibilityElement()
                .accessibilityLabel("VM trackpad")
                .accessibilityAction { pad.click(1, session) }
                .accessibilityAction(named: "Right click") { pad.click(2, session) }
        }
        .onChange(of: gestureStart) { previous, current in
            // SwiftUI can deliver the first tap's reset after the second tap began.
            if current == nil, let previous, previous == pad.strokeStart { pad.cancel(session) }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active { pad.cancel(session) }
        }
        .onDisappear { pad.cancel(session) }
    }
}

@MainActor
private final class WatchPadInput {
    private enum Drag { case none, held, released }

    private struct Stroke {
        // Retain lifted contacts until the last finger lifts to recognize a two-finger tap.
        var starts: [SpatialEventCollection.Event.ID: CGPoint] = [:]
        var firstTime = TimeInterval.infinity
        var lastTime: TimeInterval = 0
        var moved = false
        var cancelled = false
        var drag = Drag.none
        var lastSent: CGPoint?
        var remainder = CGSize.zero
    }

    private var stroke = Stroke()
    private var lastTap: (time: TimeInterval, location: CGPoint)?
    private var hold: Task<Void, Never>?
    var strokeStart: TimeInterval { stroke.firstTime }

    func update(_ events: SpatialEventCollection, width: CGFloat, session: Session) {
        let newStroke = stroke.starts.isEmpty
        guard !events.isEmpty, !newStroke || events.contains(where: { $0.phase == .active }) else { return }
        for event in events {
            let origin = stroke.starts[event.id] ?? event.location
            stroke.starts[event.id] = origin
            stroke.firstTime = min(stroke.firstTime, event.timestamp)
            stroke.lastTime = max(stroke.lastTime, event.timestamp)
            if event.phase == .cancelled { stroke.cancelled = true }
            let distance = hypot(event.location.x - origin.x, event.location.y - origin.y)
            // A quick tap can slip as the finger lifts. A slow glide or a held
            // drag should already move the cursor during that same distance.
            let precise = event.phase == .active && (stroke.drag == .held || event.timestamp - stroke.firstTime >= 0.15)
            if distance > (precise ? 4 : 12) {
                stroke.moved = true
            }
            if distance > 4, let hold {
                hold.cancel()
                self.hold = nil
            }
        }
        guard !stroke.cancelled, stroke.starts.count == 1, let event = events.first,
              let start = stroke.starts[event.id] else {
            lastTap = nil
            release(session)
            return
        }
        if newStroke {
            if let tap = lastTap, event.phase == .active, event.timestamp - tap.time < 0.5,
               hypot(start.x - tap.location.x, start.y - tap.location.y) < 24 {
                hold = Task { [weak self] in
                    do { try await Task.sleep(for: .milliseconds(220)) } catch { return }
                    guard let self, !Task.isCancelled else { return }
                    self.hold = nil
                    self.stroke.drag = .held
                    session.mouse(dx: 0, dy: 0, buttons: 1)
                }
            }
            lastTap = nil
        }
        if stroke.moved, width > 0 {
            let previous = stroke.lastSent ?? start
            let scale = CGFloat(session.screenSize.0) / width
            let dx = (event.location.x - previous.x) * scale + stroke.remainder.width
            let dy = (event.location.y - previous.y) * scale + stroke.remainder.height
            let x = Int32(dx), y = Int32(dy)
            stroke.remainder = CGSize(width: dx - CGFloat(x), height: dy - CGFloat(y))
            stroke.lastSent = event.location
            if x != 0 || y != 0 { session.mouse(dx: x, dy: y, buttons: stroke.drag == .held ? 1 : 0) }
        }
        if event.phase == .ended { release(session) }
    }

    func finish(_ session: Session) {
        release(session)
        if !stroke.cancelled, !stroke.moved, stroke.drag == .none, (1...2).contains(stroke.starts.count),
           let start = stroke.starts.values.first {
            let secondary = stroke.starts.count == 2 || stroke.lastTime - stroke.firstTime >= 0.65
            click(secondary ? 2 : 1, session)
            if !secondary { lastTap = (stroke.lastTime, start) }
        }
        stroke = Stroke()
    }

    func cancel(_ session: Session) {
        release(session)
        stroke = Stroke()
        lastTap = nil
    }

    private func release(_ session: Session) {
        hold?.cancel()
        hold = nil
        if stroke.drag == .held {
            stroke.drag = .released
            session.mouse(dx: 0, dy: 0, buttons: 0)
        }
    }

    func click(_ button: UInt32, _ session: Session) {
        session.mouse(dx: 0, dy: 0, buttons: button)
        session.mouse(dx: 0, dy: 0, buttons: 0)
    }
}
