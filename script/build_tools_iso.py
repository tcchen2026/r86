#!/usr/bin/env python3
"""Build the public tools ISO and the internal full ISO in one run.

Requires pycdlib and MinGW (i686 GCC and windres). The public disc is
r86-tools/disc/ plus the installer and the Windows 7 drive mapper in R86TOOL,
and R86TOOL/LICENSE.TXT (the repository LICENSE); see r86-tools/README.md.
assets/r86_tools_full.json, local and not in Git, adds VBEMP and Super PI
directories for r86_tools_full.iso (see assets/README.md), which must never
be published; without it only the public image is built. Images are written
to assets/. A missing source fails the build instead of silently
dropping a tool. PATCHES changes disc copies only; the sources stay original.
"""
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tempfile

import pycdlib

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ROOT / 'r86-tools'
ASSETS = ROOT / 'assets'

# Windows opens the installer window when the disc is inserted (Joliet names).
AUTORUN = b'[autorun]\r\nopen=R86TOOL\\R86-TOOL.EXE\r\nlabel=r86 tools\r\n'

# Plain C without the C runtime; runs on Windows 95 and NT 4 and later.
CC = ['i686-w64-mingw32-gcc', '-Os', '-s', '-nostdlib', '-ffreestanding',
      '-fno-asynchronous-unwind-tables', '-Wall', '-Wextra', '-e', '_start',
      '-Wl,--subsystem,windows:4.0', '-Wl,--major-os-version,4',
      '-Wl,--minor-os-version,0', '-Wl,--no-insert-timestamp']
LIBS = ['-lkernel32', '-luser32', '-lgdi32', '-ladvapi32']

# VMDisp9x 1.2025.0.119 disc path -> [(offset, original, replacement)].
PATCHES = {
    'VMDISP9X/qemumini.drv': [
        # Win98 DCIMAN resolves the driver's GDT video selector through the
        # LDT, so OpenGL can write to unrelated memory. In DCICOMMAND, keep
        # DD_VERSION (0200h) and redirect the low-word mismatch to the -1
        # return at 1:1d28. DCI 1.0 callers can then use GDI.
        (0x217d, b'\x5c', b'\x78'),
        # FixModeInfo compares es:[bx] and es:[bx+2] with the minimum size.
        (0x2a31, (640).to_bytes(2, 'little'), (320).to_bytes(2, 'little')),
        (0x2a39, (480).to_bytes(2, 'little'), (170).to_bytes(2, 'little')),
    ],
}


def tree(source, prefix=''):
    """Disc path -> file for every file under `source`."""
    if not source.is_dir():
        raise SystemExit(f'Missing tool directory: {source}')
    return {prefix + path.relative_to(source).as_posix(): path
            for path in sorted(source.rglob('*')) if path.is_file()}


def guest_exe(name, *sources):
    with tempfile.TemporaryDirectory() as scratch:
        exe = Path(scratch) / (name + '.exe')
        resource = Path(scratch) / 'manifest.o'
        subprocess.run(['i686-w64-mingw32-windres', '-J', 'rc', '-O', 'coff', '-o', str(resource)],
                       input=f'1 24 "{name}.manifest"\n'.encode(), cwd=TOOLS, check=True)
        subprocess.run(CC + ['-o', str(exe), *sources, 'share.c', str(resource)] + LIBS,
                       cwd=TOOLS, check=True)
        return exe.read_bytes()


def prepare_drivers(files):
    """Check the original packages before changing the VMDisp9x disc copy."""
    for manifest in ('vmdisp9x.sha256', 'netkvm.sha256'):
        for line in (TOOLS / manifest).read_text().splitlines():
            digest, path = line.split('  ', 1)
            destination = path.removeprefix('disc/')
            if destination not in files:
                raise SystemExit(f'Missing driver file: {path}')
            data = files[destination].read_bytes()
            if hashlib.sha256(data).hexdigest() != digest:
                raise SystemExit(f'{path}: SHA256 does not match {manifest}')
            files[destination] = data
    for destination, patches in PATCHES.items():
        data = files[destination]
        for offset, original, replacement in patches:
            if data[offset:offset + len(original)] != original:
                raise SystemExit(f'{destination}: unexpected bytes at {offset:#x}')
            data = data[:offset] + replacement + data[offset + len(original):]
        files[destination] = data


def build(files, image_name):
    """Writes assets/IMAGE_NAME.iso; `files` maps disc paths to a Path or bytes."""
    directories = {'/'.join(path.split('/')[:i])
                   for path in files for i in range(1, path.count('/') + 1)}

    iso = pycdlib.PyCdlib()
    iso.new(interchange_level=3, joliet=3, vol_ident=image_name.upper())
    for directory in sorted(directories):
        iso.add_directory(iso_path='/' + directory.upper().replace('-', '_'),
                          joliet_path='/' + directory)
    iso.add_fp(io.BytesIO(AUTORUN), len(AUTORUN), iso_path='/AUTORUN.INF;1',
               joliet_path='/autorun.inf')
    for destination, source in sorted(files.items()):
        data = source if isinstance(source, bytes) else source.read_bytes()
        # ISO 9660 excludes hyphens; Joliet retains names such as r86-tool.exe.
        iso.add_fp(io.BytesIO(data), len(data), iso_path='/' + destination.upper().replace('-', '_') + ';1',
                   joliet_path='/' + destination)
    output = ASSETS / (image_name + '.iso')
    temporary = output.with_suffix('.iso.part')
    iso.write(str(temporary))
    iso.close()
    temporary.replace(output)
    digest = hashlib.sha256(output.read_bytes()).hexdigest()
    output.with_suffix('.sha256').write_text(f'{digest}  {output.name}\n')
    print(f'{output}: {len(files) + 1} files, {output.stat().st_size} bytes, SHA256 {digest}')


def main():
    public = tree(TOOLS / 'disc')
    prepare_drivers(public)
    public['R86TOOL/r86-tool.exe'] = guest_exe('r86-tool', 'r86-tool.c', 'win7.c')
    public['R86TOOL/R86MAP.EXE'] = guest_exe('r86-map', '-DR86_MAP_EXE')
    public['R86TOOL/LICENSE.TXT'] = ROOT / 'LICENSE'
    manifest = ASSETS / 'r86_tools_full.json'
    full = dict(public, **{'README.TXT': ASSETS / 'r86_tools_full.txt'})
    internal = json.loads(manifest.read_text()) if manifest.exists() else {}
    for name, source in internal.items():
        assert name and '/' not in name and name not in ('.', '..'), name
        if any(path.split('/')[0] == name for path in public):
            raise SystemExit(f'Internal root {name} must not replace a public tool')
        full.update(tree(ASSETS / source, name + '/'))
    build(public, 'r86_tools')
    if manifest.exists():
        build(full, 'r86_tools_full')


if __name__ == '__main__':
    main()
