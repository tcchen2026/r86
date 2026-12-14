r86 for the Mac (Apple silicon, macOS 26), iPhone and iPad (iOS 26), Apple Watch (watchOS 26)

SwiftUI app around the Rust r86 library. One process runs multiple VMs,
each on its own r86 core thread (src/frontend/runner.rs). The C API is
src/frontend/apple/mod.rs, declared in r86/Bridge/r86.h.

Local Mac build (macOS 26, full Xcode and rustup)
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer \
    CARGO_TARGET_DIR=tmp/target-intern script/build_macos.sh
The script links the apple,jit Rust static library into the Swift app.
It produces apple/build/r86.app with an ad hoc signature and apple/build/r86.dmg.
Local and distribution builds share the Hardened Runtime and r86/r86.entitlements.

Direct distribution on GitHub (.github/workflows/apple.yml)
  In Settings > Environments create release. Under Deployment branches and
  tags select Selected branches and tags and add a branch rule for main.
  Under Environment secrets add the following five values.

  MACOS_DEVELOPER_ID_P12       Base64 of the Developer ID Application .p12
                               including the private key (base64 -i cert.p12 | pbcopy)
  MACOS_DEVELOPER_ID_PASSWORD  Password used to export the .p12
  ASC_KEY_ID                   App Store Connect team API key ID
  ASC_ISSUER_ID                Issuer ID for that team
  ASC_KEY_P8                   Complete .p8 text including both PEM delimiters

  Run Actions > Mac app > Run workflow on main. Choose dmg for a signed
  r86-macOS-arm64.dmg artifact. The build uses the pinned public assets and
  runs the Swift session check before script/package_macos.sh --release.
  The script signs the app and image with Developer ID, submits the image
  to Apple's notary service, staples the ticket and checks Gatekeeper.
  Missing credentials or a failed check stop the upload.

  Choose prerelease or release to also publish the DMG on GitHub under the
  version from script/current-tree-version.sh. Repeating a published version
  replaces its DMG and keeps its release status. The separate jit-checks mode
  runs the native checks below without signing secrets or a DMG.

Contracts:
- Data: $HOME/r86/VMs, the handheld's folder and vm.toml layout. The app is
  sandboxed, so this is inside its container. CD images outside it are
  remembered as security-scoped bookmarks in each VM's bookmarks.plist.
- Firmware: bios.bin and vgabios-stdvga.bin from firmware/seabios, in the
  app's resources, with the DOS kit dos.zip (tmp/freedos/share; CI fetches
  the pinned release) and licenses/. r86.icns is from script/build_icons.py.
- New Machine follows the handheld's wizard: a CD image, FreeDOS from the
  kit (r86_library_create_dos) or an existing disk (bookmarked like CDs),
  then OS, memory (to 3 GiB), disk size and name. Windows 3.1/9x/ME CDs
  install from FreeDOS planted on the new disk.
- Apple silicon macOS builds include the A64 JIT, using MAP_JIT and only the
  allow-jit Hardened Runtime exception. iOS and watchOS have no native JIT
  (iOS fast mode runs the Wasm JIT in a web view; see below).
  Native JIT/ABI tests and a deterministic ROM boot have passed on macOS CI;
  the workflow also gates the ReactOS complete language dialog. Hosted macOS
  runners have SIP off: signed boots and MAP_JIT allocation probes there are
  observations, not code-signing enforcement evidence. Real-Mac checks use
  script/apple_jit_check.py --require-signing-enforcement with SIP enabled.
- New VMs use cpu-engine="auto": select JIT whenever available, regardless of
  the OS preset; otherwise use the interpreter. Real-mode and V86 code
  still use the shared interpreter; the arm64 JIT also compiles 16-bit
  protected-mode code. Explicit choices are "jit" and
  "interpreter"; legacy "interp", the old automatic default, reads as "auto".
  watchOS always interprets; iOS fast mode is described below. --no-jit forces
  interpretation without saving that override. Edit machine offers Auto, JIT
  and Interpreter (slow); the choice applies at the next start and appears in
  the VM details.
  The C API exposes the saved preference as "engine" in library JSON and accepts
  the "cpu-engine" key in r86_library_set.
- Each core thread requests user-interactive QoS before constructing Machine.
  This is a scheduling request, not a guarantee of performance-core placement.
- macOS reserves one process-wide MAP_JIT region with 16 fixed 320 MiB slots
  (256 MiB code + 64 MiB entry tables each), 5 GiB of address space.
  Small hosts retain their smaller active code/table layout. Stopping a VM
  returns its slot for reuse; the region is never unmapped or decommitted.
  Untouched pages are demand allocated; touched backing remains until process
  exit. Sixteen active JIT VMs exhaust the pool; a seventeenth reports a startup
  error. Direct branches beyond their encoding's reach stay unchained; the
  diagnostic report counts out-of-range link attempts. Linux retains 128 MiB
  of code per VM; hosts below 1 GiB RAM retain 32 MiB.
  This follows Apple's one-region contract. CI tests pool reuse/isolation;
  code-signing enforcement and the app lifecycle still need real-Mac checks.
  Cold admission uses the shared ARM64 entry-counting policy in
  src/x86/jit/runtime.rs: HOT8, a 1 MiB packed heat table, and cold batches
  ending at every decoder block boundary. Negative entries and precise exits
  remain single-step. Linux measurements do not establish Mac speed.
- Input: physical key codes (keymap.rs), ⌘ only when the user passes it on,
  mouse captured by a click and released with ⌃⌥ (PS/2, relative).
- Display: the core thread renders RGBA at most every 16.7 ms; the window
  copies new frames on its display link into a CALayer.
- Sound: AVAudioEngine pulls 48 kHz stereo from r86 without blocking.
- Tools (toolbar, also in the Machine menu), after the handheld's in-VM
  menu: Install r86 Tools, and remote management, the web console
  (ws_frontend::Remote) on the first free port of 127.0.0.1:8086-8095. Only
  this Mac can connect; it ends when the VM turns off, and the console's
  Power off turns the VM off. Listening needs the network.server entitlement.
- Logs: fatal errors write $HOME/r86/logs/<VM folder>.log and retain Show Log.
- About r86 (app menu, AboutPanel.swift): the standard panel with the
  GitHub link and a link to Contents/Resources/licenses (ports/licenses.sh).
  Settings has General, Display and Input only.
  Every build records undefined opcodes and saves those runs on clean exit.
  Debug builds (cfg(debug_assertions)) also record native-JIT clears and write
  a summary on clean exit; normal Release builds have no added JIT logging.
  Xcode Debug uses Cargo's dev profile through apple/build-rust.sh. For an
  optimized diagnostic build, set CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true
  with --release. See design/CONFIGURATION.md, Native VM run logs.

iPhone and iPad (ios/, iOS 26; interpreter, or the Wasm JIT in fast mode)

The iOS app shares Engine/, Model/ and the New/Edit Machine sheets with the
Mac; its own UI is in ios/ (SwiftUI layout, UIKit for the screen, keys and
trackpad). One machine runs at a time.

Build (Apple silicon Mac, Xcode, rustup target aarch64-apple-ios-sim or
aarch64-apple-ios):
  script/build_ios.sh [simulator|device]   apple/build/ios-<kind>/r86.app
Device builds are signed with R86_IOS_IDENTITY and R86_IOS_PROFILE (set
R86_IOS_BUNDLE_ID to match) and packed as r86.ipa. The manual workflow
.github/workflows/ios.yml uploads a simulator build.

The build scripts bundle r86/PrivacyInfo.xcprivacy on macOS/iOS and
watch/PrivacyInfo.xcprivacy on watchOS. They declare the linked file-metadata
APIs (VM disks and media), statvfs (space checks before media uploads), and
UserDefaults on macOS/iOS (Preferences and iOS Stage). Rust Instant uses
clock_gettime in these builds, not a listed system-boot-time API. Approved
reasons: https://developer.apple.com/documentation/bundleresources/app-privacy-configuration/nsprivacyaccessedapitypes/nsprivacyaccessedapitype
These manifests do not replace App Store Connect's privacy questionnaire.

Contracts:
- Data: Documents/VMs and Documents/logs, shown in the Files app. Picked CD
  and disk images are bookmarked as on the Mac.
- Layout follows the window (RootView): an iPhone Duo folded like a laptop
  shows the guest above the fold and a deck below it; wide windows show the
  guest full screen under a floating bar; tall ones show the guest, a key
  row, a trackpad and the controls. The fold is the active horizontal
  division region of GeometryProxy.reservedRegions (iOS 27.1 SDK; the build
  defines R86_DUO only with that SDK).
- Deck: a 15-unit keyboard with an F-row; Fn gives Ins, PrtSc, Home, End,
  PgUp, PgDn and Ctrl+Alt+Del. Tap ▦ for a full trackpad, hold it for a
  trackpad while held.
- Recommended guest mode for a fresh r86 tools install (magic command 5):
  936x666 on iPhone (VBE 1A1h, half the Duo laptop half's 1878x1335 pixels),
  1024x768 on iPad.
- Keys are USB HID usages (UIKeyboardHIDUsage) for the hardware keyboard,
  the deck and the key row. On-screen modifiers latch for one key; a double
  tap locks them. Held keys repeat after 0.45 s at 30 per second. The key row
  rides on the system keyboard.
- Pointing defaults to Trackpad on iPhone and Touch on iPad. An explicit
  choice in Settings takes precedence. In Trackpad, drag to move the guest
  cursor, tap to left-click, and tap with two fingers to right-click.
  With the guest's r86 tools helper, direct touches, an iPad pointer and
  the wheel are absolute; without it, the trackpad sends relative PS/2. A
  tap within 0.5 s and 24 points of the last one clicks the same spot, so
  Windows sees a double-click.
- Background pauses the running machine; returning resumes it. If iOS ends
  the app meanwhile, the machine is off.
- Remote management (More menu) serves the web console on 0.0.0.0, the
  first free port of 8086-8095, for computers on the local network, while
  r86 is in the foreground. Each start makes a new 6-digit access code; the
  WebSocket needs it (?code=), the page asks for it, and the menu shows the
  address and code. Turning it on also shows the Local Network alert (a
  Bonjour browse for _r86._tcp): accepting connections needs no permission
  (TN3179), but guests on the user-mode network reaching LAN devices do.
- Fast mode (Settings › Speed, off by default; plan and open checks in
  PLAN_WEBJIT.md): a machine whose engine is auto or jit, with at most
  512 MiB, runs in a WKWebView, where WebKit compiles r86's x86-to-Wasm JIT.
  r86_vm_start_web serves the page
  (<app>/web/: vm.html, the Worker, r86-jit.wasm) and the disks from
  127.0.0.1 behind a random token (src/frontend/web_host.rs); the page runs
  CPU, memory and devices and draws the screen on a canvas. Input, pause
  and power use the same C calls, forwarded to the page. GuestUIView shows
  the web view under its touches (ios/Platform/WebEngine.swift). When the
  page's check fails (Lockdown Mode, no Wasm compiler, no page within 20 s)
  the machine starts again in the interpreter and an alert says why, once
  per launch. No sound, network, CD change or Library thumbnail yet. The
  Swift side has not been compiled or run on a device.
- Apple Watch: Edit machine › Copy to Paired Watch saves the edited settings
  and copies the turned-off machine to the Watch. More and swipe shortcuts
  remain available; the Machines list's Apple Watch section copies the Watch's
  machines back (watch/WatchLink.swift). Copying requires real paired devices;
  Simulator file transfers are unsupported and the edit page explains this.

Apple Watch (watch/, watchOS 26 arm64: Series 9 and later, interpreter only)

Embedded in the iOS app as r86.app/Watch/r86.app and built with it
(script/build_ios.sh; Rust targets aarch64-apple-watchos and -sim). It shares
Engine/, Model/ and ios/Input/HID.swift; its UI is in watch/. One machine
runs at a time; there is no sound and no machine creation.

Contracts:
- Transfer (WatchLink, WatchConnectivity): one file transfer per machine, a
  gzip-compressed clone of its disk image with its portable vm.toml in the metadata
  (r86_library_export: relative disk; no CD, BIOS or VGA BIOS paths). The
  receiver decompresses it and adopts it into a new folder (r86_library_import); nothing is
  overwritten. Running machines are not copied. The Watch publishes its
  machines' names in the application context; the iPhone asks for one by
  name, as a message or as user info delivered when r86 next runs on the
  Watch. The system continues transfers while the apps are suspended.
  Both directions send gzip; receivers also accept older uncompressed transfers.
  Update both apps before sending gzip to a previously installed version.
- Data: Documents/VMs and Documents/logs in the Watch app's container.
  For Xcode copies, close r86, copy vm.toml and <disk>.vhd.gz (or .img.gz)
  into Documents/VMs/<name>, then open r86. Keep vm.toml's disk path set to
  the uncompressed filename. On opening/foregrounding, the Watch expands
  missing disks using 64 KiB buffers, checks gzip integrity, then publishes
  the disk and removes the archive. Existing disks are never overwritten;
  failed archives remain for correction. Expansion is capped at 130 GiB
  (128 GiB disk limit plus container overhead). Check with
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer sh script/apple_gzip_check.sh.
- Screen: full-screen guest with a floating corner ⋯ button, 60 display checks
  a second; 320x200,
  640x400 and 720x400 at 4:3. Recommended mode for a fresh r86 tools
  install: 640x480.
- The screen is a relative PS/2 trackpad. Slide to move the cursor and tap
  anywhere on the pad to left-click at the cursor. Two quick taps double-click.
  To drag, tap, then touch again in the same place, hold briefly and slide.
  Lift to release. Sliding immediately after a tap moves the cursor freely.
  A two-finger tap or a stationary press of at least 0.65 s and release right-clicks.
  The Digital Crown sends Up/Down.
- Keys: ⋯ opens typing (system keyboard, Scribble or dictation; US layout),
  Return, Esc, Tab, Delete, Ctrl+Alt+Del and power. Machines returns to the list.
- Background (the watch face) pauses the running machine; returning
  resumes it.
