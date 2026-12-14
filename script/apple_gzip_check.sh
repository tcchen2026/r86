#!/bin/sh
# Check transfer compression without booting a guest or opening a user's disk.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
out=$(mktemp -d "$root/tmp/apple-gzip-check.XXXXXX")
trap 'rm -rf "$out"' EXIT
python3 - "$out" <<'PY'
import gzip, pathlib, sys
p = pathlib.Path(sys.argv[1])
data = bytes((i * 31) & 255 for i in range(200_000))
(p / 'external.vhd.gz').write_bytes(gzip.compress(data))
PY
xcrun swiftc -parse-as-library apple/watch/DiskGzip.swift tests/apple/disk_gzip.swift -lz -o "$out/check"
"$out/check" "$out"
python3 - "$out" <<'PY'
import gzip, pathlib, sys
p = pathlib.Path(sys.argv[1])
assert gzip.decompress((p / 'roundtrip.vhd.gz').read_bytes()) == (p / 'roundtrip.vhd').read_bytes()
print('gzip: Python decoded Swift output')
PY
