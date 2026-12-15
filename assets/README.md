# Local assets

## Build inputs

Use the ROMs in this checkout and keep current local builds. For missing
inputs, try building the [BIOS images](../script/build_seabios.py) and
[r86 tools ISO](../r86-tools/README.md) from source.

If the required tools are unavailable, search GitHub Releases for
`tcchen2026/r86`, **including prereleases**. Desktop packages bundle both
the BIOS images and the tools ISO. A prerelease may have a newer ISO.
Use the latest available copy of each and verify the published SHA-256.

| File | Build path | Source |
| --- | --- | --- |
| `bios.bin`, `vgabios-stdvga.bin` | `firmware/seabios/` | Already in Git |
| `dos.zip` | `tmp/freedos/share/dos.zip` | FreeDOS kit prerelease |
| `r86_tools.iso` | `assets/r86_tools.iso` | Public tools disc prerelease |

To rebuild the FreeDOS kit, run `python3 script/build_freedos_image.py`.
Keep the release pins unchanged.

## Tools discs

The public tools disc's sources are tracked in
`r86-tools/` (see its README); `script/build_tools_iso.py` writes the
images here (the full one only where `r86_tools_full.json` exists):

- `r86_tools.iso`: the public tools CD. `tools-disc.sha256` pins the copy
  published as a GitHub Release asset (tag `tools-disc-<first 8 hex>`), which
  the Mac workflow bundles; update the pin when uploading a new disc. The
  build is not byte-reproducible (the ISO records build times), so a local
  build always differs from the pin.
- `r86_tools_full.iso`: internal only, the public contents plus the original
  VBEMP and user-supplied Super PI packages listed in `r86_tools_full.json`,
  with `r86_tools_full.txt` as its README.TXT. **Never publish or distribute
  the full ISO.** VBEMP's license restricts bundling; Super PI also stays
  internal. Preserve their original licenses.

Source READMEs and checksums in each local asset directory record provenance.
The build fails on a missing source instead of silently removing a tool. Add
public tools under `r86-tools/disc/`; add private extras only to the full
manifest. r86-tool finds a user-provided VBEMP package on a CD or accepts its
extracted directory; the public ISO does not include VBEMP. The standalone
local VBEMP ISO is retained for driver tests.
