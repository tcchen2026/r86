#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
export DEVKITPRO="${DEVKITPRO:-/opt/devkitpro}"
export DEVKITARM="${DEVKITARM:-$DEVKITPRO/devkitARM}"
export PATH="$DEVKITARM/bin:$DEVKITPRO/tools/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-tmp/target-intern}"

target=armv6k-nintendo-3ds
out="$CARGO_TARGET_DIR/$target/release"
format=3dsx
for option in "$@"; do
    case "$option" in
        --cxi) format=cxi ;;
        --cia) format=cia ;;
        --win16-jit) ;; # Accepted for callers predating the Win16 default.
        *) echo "Usage: $0 [--cxi|--cia]" >&2; exit 2 ;;
    esac
done
if [ "$format" != 3dsx ]; then
    makerom=${MAKEROM:-makerom}
    if ! command -v "$makerom" >/dev/null; then
        echo "Set MAKEROM or install makerom on PATH." >&2
        exit 1
    fi
fi
cargo +nightly build --release --locked -Zbuild-std=std,panic_abort --target "$target" \
    --no-default-features --features 3ds-frontend --bin r86-handheld
stage=$(mktemp -d "$out/r86-package.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
share="$stage/romfs"
ports/share.sh "$share"
icon="$stage/r86.smdh"
smdhtool --create "r86" "Handheld PC emulator" "r86" "$DEVKITPRO/libctru/default_icon.png" "$icon"
if [ "$format" = 3dsx ]; then
    3dsxtool "$out/r86-handheld.elf" "$stage/r86.3dsx" --smdh="$icon" --romfs="$share"
else
    "$makerom" -f ncch -rsf ports/3ds/r86.rsf "-DR86_ROMFS=$share" \
        -elf "$out/r86-handheld.elf" -icon "$icon" -o "$stage/r86.cxi"
    if [ "$format" = cia ]; then
        "$makerom" -f cia -content "$stage/r86.cxi:0:0" -o "$stage/r86.cia"
    fi
fi
mv "$icon" "$out/r86.smdh"
mv "$stage/r86.$format" "$out/r86.$format"
echo "$out/r86.$format"
