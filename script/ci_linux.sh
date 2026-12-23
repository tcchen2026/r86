#!/bin/bash
# Cross-build both ARM64 packages on Ubuntu x64. Only the GTK link names
# and QEMU runtime come from Ubuntu. Zig supplies the glibc 2.27 target.
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C
sdk=$PWD/tmp/linux-arm64
root=$sdk/sysroot
lib=usr/lib/aarch64-linux-gnu
mkdir -p "$sdk"
work=$(mktemp -d "$sdk/build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT

if [[ ! -d $root ]]; then
    mkdir -p "$work"/{lists/partial,debs/partial,root}
    touch "$work/status"
    keyring=${UBUNTU_KEYRING:-/usr/share/keyrings/ubuntu-archive-keyring.gpg}
    for suite in jammy jammy-updates jammy-security; do
        echo "deb [arch=arm64 signed-by=$keyring] https://ports.ubuntu.com/ubuntu-ports $suite main universe"
    done > "$work/sources.list"
    # An empty package database keeps the runner's installed x64 libraries
    # out of both dependency resolution and the target filesystem.
    apt=(apt-get -q -o APT::Architecture=arm64 -o Acquire::Languages=none
        -o Acquire::Retries=3 -o APT::Update::Error-Mode=any
        -o Dir::Etc::sourcelist="$work/sources.list" -o Dir::Etc::sourceparts=-
        -o Dir::State::status="$work/status" -o Dir::State::lists="$work/lists"
        -o Dir::Cache="$work" -o Dir::Cache::archives="$work/debs")
    "${apt[@]}" update
    "${apt[@]}" -y --no-install-recommends --download-only install libgtk-3-dev
    for deb in "$work/debs/"*.deb; do
        # Keep the newer libc linker scripts out of Zig's library path.
        [[ ${deb##*/} == libc6-dev_* ]] || dpkg-deb --extract "$deb" "$work/root"
    done
    # Keep GTK's actual shared libraries and linker names. Caching the whole
    # directory would also pull in LLVM, GPU drivers, static archives and Perl.
    mkdir -p "$work/sdk/lib" "$work/sdk/$lib" "$work/sdk/usr/share"
    loader="$work/root/lib/aarch64-linux-gnu/ld-linux-aarch64.so.1"
    qemu-aarch64 -L "$work/root" "$loader" --list "$work/root/$lib/libgtk-3.so.0" |
        awk '$3 ~ "^/usr/lib/aarch64-linux-gnu/" { print $1 }' > "$work/gtk-libs"
    echo libgtk-3.so.0 >> "$work/gtk-libs"
    while read -r name; do
        cp -a "$work/root/$lib/${name%%.so.*}.so"* "$work/sdk/$lib/"
    done < "$work/gtk-libs"
    mv "$work/root/lib/aarch64-linux-gnu" "$work/sdk/lib/"
    ln -s aarch64-linux-gnu/ld-linux-aarch64.so.1 "$work/sdk/lib/ld-linux-aarch64.so.1"
    mv "$work/root/$lib/pkgconfig" "$work/sdk/$lib/"
    mv "$work/root/usr/share/pkgconfig" "$work/sdk/usr/share/"
    mv "$work/sdk" "$root"
fi

export PKG_CONFIG_SYSROOT_DIR="$root" PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_PATH=''
export PKG_CONFIG_LIBDIR="$root/$lib/pkgconfig:$root/usr/share/pkgconfig"
script/build_linux.sh both

# QEMU user mode cannot follow AppRun's exec into a second ARM64 ELF on a
# host without binfmt support. Extract the image and run the actual program.
image=$PWD/tmp/linux/r86-linux-arm64.AppImage
deb=tmp/linux/r86-linux-arm64.deb
readelf -h "$image" | grep -E 'Machine: +AArch64$'
(cd "$work" && qemu-aarch64 -L "$root" "$image" --appimage-extract)
test "$(readlink "$work/squashfs-root/AppRun")" = usr/bin/r86-gtk
test "$(dpkg-deb -f "$deb" Package)" = r86
test "$(dpkg-deb -f "$deb" Architecture)" = arm64
test -z "$(dpkg-deb -f "$deb" Depends Pre-Depends Recommends Suggests)"
dpkg-deb -x "$deb" "$work/deb"
for path in bin/r86-gtk lib/r86-gtk/libSDL2-2.0.so.0 share/r86/{bios.bin,vgabios-stdvga.bin,dos.zip,r86_tools.iso,licenses/crates.txt}; do
    cmp "$work/deb/usr/$path" "$work/squashfs-root/usr/$path"
done
desktop-file-validate "$work/deb/usr/share/applications/r86.desktop"
version=$(qemu-aarch64 -L "$root" "$work/deb/usr/bin/r86-gtk" --version)
echo "$version"
test "$version" = "r86 ${R86_VERSION:-$(script/current-tree-version.sh)}"
