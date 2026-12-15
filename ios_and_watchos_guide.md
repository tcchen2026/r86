# r86 on iOS and watchOS

**Send your AI assistant the guide link for your device and ask it to build r86 for you.**

Use Bash from the repository root on an Apple silicon Mac with full Xcode,
rustup and Python 3. Targets are iOS 26 and watchOS 26 (Series 9 or later).
Prepare the [build inputs](assets/README.md#build-inputs), including the FreeDOS kit.
Try building any missing BIOS images or the r86 tools ISO from source.
If the required tools are unavailable, use the latest prebuilt versions
from GitHub Releases, including prereleases.

## Build both apps

```bash
set -euo pipefail
export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
export CARGO_TARGET_DIR=tmp/target-intern RUSTUP_TOOLCHAIN=stable
rustup toolchain install stable --profile minimal --component rust-src \
  --target aarch64-apple-ios,aarch64-apple-ios-sim,wasm32-unknown-unknown
```

The [build script](script/build_ios.sh) builds Wasm and the Watch standard
library. For simulators, `script/build_ios.sh simulator` produces
`apple/build/ios-simulator/r86.app` with the Watch app inside.

For devices, export `R86_IOS_IDENTITY` (Apple Development identity),
`R86_IOS_PROFILE` and `R86_WATCH_PROFILE` (paths to matching provisioning
profiles). Override `R86_IOS_BUNDLE_ID` if needed. Signing without the Watch
profile omits the Watch app. A signed build also produces `r86.ipa`.

```bash
script/build_ios.sh device
app=apple/build/ios-device/r86.app
test -f "$app/Watch/r86.app/embedded.mobileprovision"
codesign --verify --deep --strict "$app"
xcrun devicectl list devices
```

Set `PHONE_ID` and `WATCH_ID` from the list. Install on the requested
devices with Developer Mode enabled and the devices unlocked.

```bash
xcrun devicectl device install app --device "$PHONE_ID" "$app"
xcrun devicectl device install app --device "$WATCH_ID" "$app/Watch/r86.app"
```

## Transfer a VHD

Shut down the source VM. On a paired iPhone, **Edit → Copy to Paired Watch**
transfers the disk and portable config automatically.

For a direct Mac transfer, open r86 once on the destination, then close it.
Use a fresh folder. For iPhone, use `$PHONE_ID` and remove the
`.watchkitapp` suffix to send the raw VHD.

```bash
src='/path/to/Windows 98'
disk='Windows 98.vhd'
dest='Documents/VMs/Win98-copy'
stage=$(mktemp -d)
cp "$src/vm.toml" "$stage/vm.toml"
bundle=${R86_IOS_BUNDLE_ID:-io.github.tcchen2026.r86}.watchkitapp
target=(--device "$WATCH_ID" --domain-type appDataContainer --domain-identifier "$bundle")
xcrun devicectl device info files "${target[@]}" --subdirectory Documents/VMs --no-recurse
```

Confirm the destination is unused. In the staged `vm.toml`, set
`disk = "Windows 98.vhd"` and `boot-order = "disk"`. Remove `iso`, `bios`
and `vga-bios` paths. Allow space for both the archive and expanded disk.

```bash
image="$src/$disk"
if [[ $bundle == *.watchkitapp ]]; then
  gzip -1c "$image" > "$stage/$disk.gz"
  image="$stage/$disk.gz"
  gzip -t "$image"
fi
for file in "$image" "$stage/vm.toml"; do
  xcrun devicectl device copy to "${target[@]}" --timeout 7200 \
    --source "$file" --destination "$dest/${file##*/}"
done
xcrun devicectl device info files "${target[@]}" --subdirectory "$dest"
```

Open r86 and repeat the last command. Expect `vm.toml` and
`Windows 98.vhd`. The [Watch importer](apple/watch/Views/MachineList.swift)
removes the archive after successful expansion and skips existing disks.
