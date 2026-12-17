#!/bin/bash
# Build ARM64 packages with the host's GTK 3.22+ and glibc 2.27+.
# script/build_linux.sh [both|appimage|deb]
# Requires pkg-config, GTK 3 development files, cargo-zigbuild, Zig,
# binutils, desktop-file-utils, curl, unzip, dpkg-deb and squashfs-tools.
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C
format=${1:-both}
case "$format" in
    both|appimage|deb) ;;
    *) echo "usage: $0 [both|appimage|deb]" >&2; exit 2 ;;
esac
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-tmp/target-intern}"
export R86_VERSION="${R86_VERSION:-$(script/current-tree-version.sh)}"
target=aarch64-unknown-linux-gnu
out=$PWD/tmp/linux
cache=$out/downloads
mkdir -p "$cache"
work=$(mktemp -d "$out/build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
app=$work/AppDir
share=$app/usr/share/r86

fetch() {
    local file=$cache/$1 digest=$2 url=$3
    if ! echo "$digest  $file" | sha256sum --check --status 2>/dev/null; then
        curl -fsSL --retry 3 -o "$work/$1" "$url"
        echo "$digest  $work/$1" | sha256sum --check
        mv "$work/$1" "$file"
    fi
}

# Only SDL's audio queue is used. Extract the ARM64 shared object and its
# notice without installing Python code.
fetch sdl2.whl 248b1c6c6ba1f43e964f2f9bc723ee4ce39892aca840aee6de25da90c46f685d \
    https://files.pythonhosted.org/packages/65/fc/8e35a36010e9dce25247991762ba3fc058c2626d323848c5e293447dcb35/pysdl2_dll-2.32.10-py2.py3-none-manylinux_2_28_aarch64.whl

pkg-config --atleast-version=3.22 gtk+-3.0
# Give Zig the GTK link names without adding the build host's newer libc.
if [[ $(uname -m) == aarch64 ]]; then
    mkdir "$work/libs"
    for flag in $(pkg-config --libs-only-l gtk+-3.0); do
        name="lib${flag#-l}.so"
        path=$(cc -print-file-name="$name")
        test -f "$path"
        ln -s "$path" "$work/libs/$name"
    done
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-Lnative=$work/libs"
fi
CARGO_PROFILE_RELEASE_STRIP=symbols cargo zigbuild --locked --release \
    --target "$target.2.27" --no-default-features --features gtk-frontend,jit --bin r86-gtk
install -Dm755 "$CARGO_TARGET_DIR/$target/release/r86-gtk" "$app/usr/bin/r86-gtk"
ports/share.sh "$share"
cmp assets/r86_tools.iso "$share/r86_tools.iso"
cmp tmp/freedos/share/dos.zip "$share/dos.zip"
(cd "$share" && sha256sum --check "$OLDPWD/firmware/seabios/SHA256SUMS")
desktop-file-validate ports/linux/r86.desktop
install -Dm644 ports/linux/r86.desktop "$app/usr/share/applications/r86.desktop"
install -Dm644 ports/cardputerzero/packaging/icon.svg "$app/usr/share/icons/hicolor/scalable/apps/r86.svg"
install -m644 web/r86.png "$share/"
mkdir -p "$app/usr/lib/r86-gtk"
sdl=$app/usr/lib/r86-gtk/libSDL2-2.0.so.0
unzip -p "$cache/sdl2.whl" sdl2dll/dll/libSDL2-2.0.so > "$sdl"
unzip -p "$cache/sdl2.whl" '*/licenses/libs/SDL2/README-SDL.txt' > "$share/licenses/README-SDL.txt"

# Check actual symbol requirements, including those of the bundled library.
for elf in "$app/usr/bin/r86-gtk" "$sdl"; do
    readelf -h "$elf" | grep -E 'Machine: +AArch64$'
    glibc=$(readelf -V "$elf" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1)
    echo "$(basename "$elf") requires $glibc"
    printf '%s\n' "$glibc" GLIBC_2.27 | sort -Vc
done
readelf -d "$app/usr/bin/r86-gtk" | grep -F '[libgtk-3.so.0]'
readelf -d "$app/usr/bin/r86-gtk" | grep -F '$ORIGIN/../lib/r86-gtk'

if [[ "$format" != appimage ]]; then
    # Standalone desktop download. Keep distribution-specific dependency
    # names out of the control file.
    deb=$work/deb
    mkdir -p "$deb/DEBIAN"
    cp -al "$app/usr" "$deb/usr"
    install -Dm644 LICENSE "$deb/usr/share/doc/r86/copyright"
    version=${R86_VERSION#v}
    cat > "$deb/DEBIAN/control" <<EOF
Package: r86
Version: ${version/-/+git}
Architecture: arm64
Section: otherosfs
Priority: optional
Maintainer: tcchen2026 <264924385+tcchen2026@users.noreply.github.com>
Homepage: https://github.com/tcchen2026/r86
Installed-Size: $(du -sk "$deb/usr" | cut -f1)
Description: x86 PC emulator with a GTK desktop frontend
 Includes the ARM64 JIT, SeaBIOS, FreeDOS and r86 Tools.
 Requires system GTK 3 (3.22 or newer) and glibc 2.27 or newer.
EOF
    # Older dpkg versions do not understand zstd-compressed packages.
    dpkg-deb --root-owner-group -Zxz --build "$deb" "$work/r86-linux-arm64.deb"
    mv "$work/r86-linux-arm64.deb" "$out/"
    sha256sum "$out/r86-linux-arm64.deb"
fi

if [[ "$format" != deb ]]; then
    fetch runtime-aarch64 00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 \
        https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-aarch64
    ln -s usr/bin/r86-gtk "$app/AppRun"
    ln -s usr/share/applications/r86.desktop "$app/r86.desktop"
    ln -s usr/share/r86/r86.png "$app/r86.png"
    ln -s usr/share/r86/r86.png "$app/.DirIcon"
    install -m644 ports/linux/runtime-licenses.txt "$share/licenses/"
    mksquashfs "$app" "$work/app.squashfs" -all-root -noappend -comp zstd -quiet -no-progress
    cat "$cache/runtime-aarch64" "$work/app.squashfs" > "$work/r86-linux-arm64.AppImage"
    chmod 755 "$work/r86-linux-arm64.AppImage"
    mv "$work/r86-linux-arm64.AppImage" "$out/"
    sha256sum "$out/r86-linux-arm64.AppImage"
fi
