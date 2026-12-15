# r86 on TrimUI

**Send your AI assistant the guide link for your device and ask it to build r86 for you.**

Build on Linux for ARM64 TrimUI firmware with MainUI and SDL2. Install
Rust via rustup, Zig and Python 3. From the repository root, prepare the
[build inputs](assets/README.md#build-inputs), including the FreeDOS kit.
Try building any missing BIOS images or the r86 tools ISO from source.
If the required tools are unavailable, use the latest prebuilt versions
from GitHub Releases, including prereleases.

The [packaging script](ports/trimui/packaging/build.sh) rebuilds FreeDOS
and expects Cargo output in `target/`. The steps below reuse the prebuilt
kit and keep Cargo output in `tmp/target-intern`.

```sh
set -eu
rustup target add aarch64-unknown-linux-gnu
command -v cargo-zigbuild >/dev/null || cargo install --locked cargo-zigbuild
export CARGO_TARGET_DIR=tmp/target-intern
R86_VERSION=$(script/current-tree-version.sh) cargo zigbuild --locked --release \
  --target aarch64-unknown-linux-gnu.2.27 --features handheld-frontend --bin r86-handheld

app=tmp/trimui/Apps/r86
install -D -m 0755 "$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/r86-handheld" "$app/r86-handheld"
install -m 0755 ports/trimui/packaging/launch.sh "$app/"
install -m 0644 ports/trimui/packaging/config.json "$app/"
install -m 0644 ports/cardputerzero/packaging/icon.png "$app/icon.png"
ports/share.sh "$app"
```

Copy the complete `tmp/trimui/Apps/r86/` folder to `/Apps/r86/` on the SD
card. Launch **Apps → r86**. Keep the separate `/r86/` data folder when
updating. It holds `VMs/`, `vhd/`, `iso/` and the startup log `r86.log`.

**Start** opens the VM menu. **Select** opens the keyboard. On models with
sticks, use the right stick for the mouse, R1 or R3 for left click and
R2 or L3 for right click.
