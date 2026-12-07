#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
export DEVKITPRO="${DEVKITPRO:-/opt/devkitpro}"
export DEVKITARM="${DEVKITARM:-$DEVKITPRO/devkitARM}"
export PATH="$DEVKITARM/bin:$DEVKITPRO/tools/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-tmp/target-intern}"

target=armv6k-nintendo-3ds
format=3dsx
feature=3ds-frontend
name=r86
title=r86
description="Handheld PC emulator"
ncch_title=r86
product=CTR-P-R086
unique_id=0xF8686
for option in "$@"; do
    case "$option" in
        --cxi) format=cxi ;;
        --cia) format=cia ;;
        --w2k-clock-test)
            feature=3ds-w2k-clock-test
            name=r86-w2k-clock
            title="r86 W2K clock test"
            description="Frozen boot, 32 MiB JIT, instruction clock"
            ncch_title=r86c32
            product=CTR-P-R032
            unique_id=0xF8687
            ;;
        --win16-jit) ;; # Accepted for callers predating the Win16 default.
        *) echo "Usage: $0 [--cxi|--cia] [--w2k-clock-test]" >&2; exit 2 ;;
    esac
done
if [ "$feature" = 3ds-w2k-clock-test ]; then
    CARGO_TARGET_DIR="$CARGO_TARGET_DIR/w2k-clock-test"
fi
out="$CARGO_TARGET_DIR/$target/release"
if [ "$format" != 3dsx ]; then
    makerom=${MAKEROM:-makerom}
    if ! command -v "$makerom" >/dev/null; then
        echo "Set MAKEROM or install makerom on PATH." >&2
        exit 1
    fi
fi
cargo +nightly build --release --locked -Zbuild-std=std,panic_abort --target "$target" \
    --no-default-features --features "$feature" --bin r86-handheld
stage=$(mktemp -d "$out/r86-package.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
share="$stage/romfs"
ports/share.sh "$share"
icon="$stage/r86.smdh"
smdhtool --create "$title" "$description" "r86" "$DEVKITPRO/libctru/default_icon.png" "$icon"
if [ "$format" = 3dsx ]; then
    3dsxtool "$out/r86-handheld.elf" "$stage/r86.3dsx" --smdh="$icon" --romfs="$share"
else
    "$makerom" -f ncch -rsf ports/3ds/r86.rsf "-DR86_ROMFS=$share" \
        "-DR86_TITLE=$ncch_title" "-DR86_PRODUCT=$product" "-DR86_UNIQUE_ID=$unique_id" \
        -elf "$out/r86-handheld.elf" -icon "$icon" -o "$stage/r86.cxi"
    if [ "$format" = cia ]; then
        "$makerom" -f cia -content "$stage/r86.cxi:0:0" -o "$stage/r86.cia"
    fi
fi
mv "$icon" "$out/$name.smdh"
mv "$stage/r86.$format" "$out/$name.$format"
echo "$out/$name.$format"
