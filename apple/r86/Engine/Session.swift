import AVFoundation
import CoreGraphics
import Foundation
import Observation

/// A running VM: the r86 handle, its latest frame and its sound output.
/// The Rust core thread runs the machine; this object only talks to it.
@MainActor
@Observable
final class Session {
    enum Command: UInt32 {
        case pause = 0, resume, reset, powerButton, ctrlAltDel, releaseInput, powerOn
    }

    /// SwiftUI can retain this session until its stopped screen is dismantled.
    @ObservationIgnored private var vm: OpaquePointer?
    /// Small copy of the screen for the Library, refreshed twice a second.
    private(set) var thumbnail: CGImage?
    @ObservationIgnored private(set) var image: CGImage?
    @ObservationIgnored private var serial: UInt64 = 0
    @ObservationIgnored private var pixels = Data()
    @ObservationIgnored private var audio: AudioOutput?
    /// Security-scoped files (CD and disk images) open while the VM runs.
    @ObservationIgnored private var scoped: [URL] = []
    @ObservationIgnored private var folderScopes: [URL] = []
    private let directory: String
    #if os(iOS)
    /// Fast mode: the page that runs this machine. It draws the screen
    /// itself, so there are no frames and no thumbnail.
    @ObservationIgnored private(set) var web: WebEngine?
    #endif

    /// `fast` asks for fast mode (iOS); r86 still starts machines it does not
    /// suit in the compatible engine.
    init(machine: Machine, fast: Bool = false) throws {
        var scoped: [URL] = []
        for path in [machine.iso, machine.disk].compactMap({ $0 }) {
            if let url = Bookmarks.access(path, in: machine.directory) { scoped.append(url) }
        }
        let folders = machine.network && machine.sharedFolder ? machine.sharedFolders : []
        let scopes = Bookmarks.accessFolders(folders, in: machine.directory)
        var error: UnsafeMutablePointer<CChar>?
        var diskAccessDenied = false
        let mode = R86.recommendedMode
        var started: OpaquePointer?
        #if os(iOS)
        if fast {
            // NULL without an error: this machine does not use fast mode.
            started = r86_vm_start_web(machine.directory, R86.firmware, R86.logs.path,
                                       mode.width, mode.height, &error)
        }
        #endif
        if started == nil && error == nil {
            started = r86_vm_start(machine.directory, R86.firmware, R86.logs.path,
                                   mode.width, mode.height, &error, &diskAccessDenied)
        }
        guard let vm = started else {
            scoped.forEach { $0.stopAccessingSecurityScopedResource() }
            scopes.forEach { $0.stopAccessingSecurityScopedResource() }
            throw R86Error(message: R86.take(error) ?? "Cannot start \(machine.name)",
                           diskAccessDenied: diskAccessDenied)
        }
        self.vm = vm
        self.directory = machine.directory
        self.scoped = scoped
        self.folderScopes = scopes
        #if os(iOS)
        if let url = R86.take(r86_vm_web_url(vm)).flatMap({ URL(string: $0) }) {
            // No sound in fast mode yet.
            self.web = WebEngine(url: url)
            return
        }
        #endif
        // The Watch plays no sound: its two cores stay with the guest and the screen.
        #if !os(watchOS)
        self.audio = AudioOutput(vm: vm)
        #endif
    }

    func send(_ command: Command) {
        guard let vm else { return }
        r86_vm_command(vm, command.rawValue)
    }

    func status() -> R86Status {
        guard let vm else { return R86Status(state: 2, cd_at_boot: false, instructions_per_second: 0) }
        var status = R86Status()
        r86_vm_status(vm, &status)
        return status
    }

    func takeMessages() -> [String] {
        guard let vm else { return [] }
        var messages: [String] = []
        while let message = R86.take(r86_vm_take_message(vm)) {
            messages.append(message)
        }
        return messages
    }

    /// Copy the newest frame if it changed; returns it only when new.
    func newImage() -> CGImage? {
        guard let vm else { return nil }
        #if os(iOS)
        if web != nil { return nil }
        #endif
        var frame = R86Frame()
        let capacity = pixels.count
        let copied = pixels.withUnsafeMutableBytes { buffer in
            r86_vm_frame(vm, serial, buffer.baseAddress?.assumingMemoryBound(to: UInt8.self), capacity, &frame)
        }
        let needed = Int(frame.width) * Int(frame.height) * 4
        if !copied {
            // Grow once for a larger mode, then take the frame next time.
            if frame.serial != serial && needed > capacity { pixels = Data(count: needed) }
            return nil
        }
        serial = frame.serial
        guard needed > 0, let provider = CGDataProvider(data: pixels.prefix(needed) as CFData),
              let image = CGImage(width: Int(frame.width), height: Int(frame.height),
                                  bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: Int(frame.width) * 4,
                                  space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(),
                                  bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                                  provider: provider, decode: nil, shouldInterpolate: false,
                                  intent: .defaultIntent) else { return nil }
        self.image = image
        return image
    }

    #if os(iOS)
    /// 0 waiting for the page, 1 the page runs the machine, 2 this device
    /// cannot run fast mode.
    var webState: UInt32 {
        guard let vm else { return 0 }
        return r86_vm_web_state(vm)
    }

    /// The guest's screen size in fast mode, zero until the page reports it.
    func webSize() -> CGSize {
        guard let vm else { return .zero }
        var frame = R86Frame()
        _ = r86_vm_frame(vm, 0, nil, 0, &frame)
        return CGSize(width: Int(frame.width), height: Int(frame.height))
    }
    #endif

    /// The guest's screen size in pixels, zero before the first frame.
    var screenSize: (Int, Int) {
        #if os(iOS)
        if web != nil {
            let size = webSize()
            return (Int(size.width), Int(size.height))
        }
        #endif
        return image.map { ($0.width, $0.height) } ?? (0, 0)
    }

    func refreshThumbnail() {
        _ = newImage()
        if thumbnail !== image { thumbnail = image }
    }

    func key(_ code: UInt16, down: Bool) {
        guard let vm else { return }
        r86_vm_key(vm, code, down)
    }

    #if !os(macOS)
    /// A USB HID keyboard usage (page 7, as UIKeyboardHIDUsage) pressed or
    /// released: the hardware keyboard and the on-screen keys.
    func hidKey(_ usage: UInt16, down: Bool) {
        guard let vm else { return }
        r86_vm_hid_key(vm, usage, down)
    }
    #endif

    func mouse(dx: Int32, dy: Int32, buttons: UInt32) {
        guard let vm else { return }
        r86_vm_mouse(vm, dx, dy, buttons)
    }

    /// The guest's r86 tools helper follows the Mac pointer: no capture.
    var pointerActive: Bool {
        guard let vm else { return false }
        return r86_vm_pointer_active(vm)
    }

    /// Absolute position, 0...65535 across the guest screen.
    func pointer(x: UInt16, y: UInt16, buttons: UInt32, wheel: Int16) {
        guard let vm else { return }
        r86_vm_pointer(vm, x, y, buttons, wheel)
    }

    /// Only user-selected images need a persistent sandbox bookmark.
    func changeCD(_ url: URL?, remember: Bool = true) {
        guard let vm else { return }
        if remember, let url {
            let accessing = url.startAccessingSecurityScopedResource()
            Bookmarks.remember(url, in: directory)
            if accessing { scoped.append(url) }
        }
        withOptionalCString(url?.path) { r86_vm_change_cd(vm, $0) }
    }

    func setVolume(_ percent: Int) {
        guard let vm else { return }
        r86_vm_set_volume(vm, UInt32(percent))
    }

    /// Web shutdown leaves the console available for offline disk access.
    /// Stopping management while off releases the session.
    func setRemote(_ on: Bool) {
        guard let vm else { return }
        r86_vm_set_remote(vm, on)
    }

    /// The web console's address while remote management is on.
    func remoteURL() -> URL? {
        guard let vm else { return nil }
        return R86.take(r86_vm_remote_url(vm)).flatMap { URL(string: $0) }
    }

    /// The report of the fatal error that ended the run, once written.
    func log() -> URL? {
        guard let vm else { return nil }
        return R86.take(r86_vm_log(vm)).map { URL(filePath: $0) }
    }

    func setSharing(enabled: Bool, folders: [SharedFolder], scopes: [URL]) throws {
        guard let vm else { throw R86Error(message: "The machine has stopped.") }
        try R86.setSharing(vm, in: directory, enabled: enabled, folders: folders)
        folderScopes.forEach { $0.stopAccessingSecurityScopedResource() }
        folderScopes = scopes
    }

    /// Turn off now: no guest shutdown. Disks are flushed.
    func close() {
        guard let vm else { return }
        self.vm = nil
        audio?.stop()
        audio = nil
        #if os(iOS)
        web?.close()
        web = nil
        #endif
        r86_vm_free(vm)
        scoped.forEach { $0.stopAccessingSecurityScopedResource() }
        scoped = []
        folderScopes.forEach { $0.stopAccessingSecurityScopedResource() }
        folderScopes = []
    }
}

/// Plays the VM's 48 kHz stereo stream. The render callback only pulls
/// samples from r86; an empty queue plays silence.
final class AudioOutput {
    private static let maxFrames = 4096
    private let engine = AVAudioEngine()
    private let scratch = UnsafeMutablePointer<Int16>.allocate(capacity: maxFrames * 2)

    init?(vm: OpaquePointer) {
        // A failed init still runs deinit, which frees `scratch`.
        guard let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2) else {
            return nil
        }
        let scratch = scratch
        let source = AVAudioSourceNode(format: format) { _, _, frameCount, audioBufferList -> OSStatus in
            let wanted = Int(frameCount)
            let got = r86_vm_audio_read(vm, scratch, min(wanted, AudioOutput.maxFrames))
            let buffers = UnsafeMutableAudioBufferListPointer(audioBufferList)
            guard buffers.count >= 2,
                  let left = buffers[0].mData?.assumingMemoryBound(to: Float.self),
                  let right = buffers[1].mData?.assumingMemoryBound(to: Float.self) else { return noErr }
            for i in 0..<wanted {
                if i < got {
                    left[i] = Float(scratch[2 * i]) / 32768
                    right[i] = Float(scratch[2 * i + 1]) / 32768
                } else {
                    left[i] = 0
                    right[i] = 0
                }
            }
            return noErr
        }
        engine.attach(source)
        engine.connect(source, to: engine.mainMixerNode, format: format)
        do {
            #if os(iOS)
            // Mixes with other apps' sound and follows the silent switch.
            try AVAudioSession.sharedInstance().setCategory(.ambient)
            try AVAudioSession.sharedInstance().setActive(true)
            #endif
            try engine.start()
        } catch {
            return nil
        }
    }

    func stop() {
        engine.stop()
    }

    deinit {
        engine.stop()
        scratch.deallocate()
    }
}
