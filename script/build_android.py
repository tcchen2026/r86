#!/usr/bin/env python3
"""Build and sign r86.apk (arm64-v8a) with the Android command-line tools, without Gradle.

LLCast's recipe (LLStream tools/build_apk.py): pinned SDK and NDK from
script/android_sdk.py, the Rust library and android/native/r86_jni.c linked
by the NDK's clang, aapt2 for resources, javac and d8 for android/src,
zipalign and apksigner. The share/ assets are ports/share.sh's firmware,
DOS kit, tools disc and licenses; the launcher icon is the iOS app icon.

  script/build_android.py [--sdk DIR] [--ndk DIR] [--output APK]

Without R86_ANDROID_KEYSTORE (a PKCS#12 file, with R86_ANDROID_STORE_PASSWORD
and R86_ANDROID_KEY_ALIAS) a development key in tmp/android-signing signs it.
Outside a Git checkout set R86_VERSION and R86_ANDROID_VERSION_CODE.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import zipfile

from android_sdk import BUILD_TOOLS, PLATFORM, ROOT, ensure_ndk, ensure_sdk

APPLICATION_ID = "io.github.tcchen2026.r86"  # the iOS bundle ID; Java code stays in org.r86
MIN_SDK = 28
ABI, RUST_TARGET = "arm64-v8a", "aarch64-linux-android"
# The C API of the Apple apps (src/frontend/apple), interpreter only for now.
FEATURES = "apple"


def run(command, **kwargs):
    print("+ " + shlex.join(map(str, command)), flush=True)
    return subprocess.run(list(map(str, command)), check=True, **kwargs)


def version():
    name = os.environ.get("R86_VERSION") or subprocess.check_output(
        ["sh", ROOT / "script/current-tree-version.sh"], text=True).strip()
    code = os.environ.get("R86_ANDROID_VERSION_CODE")
    if code is None:
        timestamp = subprocess.check_output(["git", "log", "-1", "--format=%ct"], cwd=ROOT, text=True)
        code = int(timestamp) // 60
    code = int(code)
    if not 0 < code < 2**31:
        raise RuntimeError("Android versionCode out of range: " + str(code))
    return name.removeprefix("v"), code


def signing():
    env = dict(os.environ)
    if env.get("R86_ANDROID_KEYSTORE"):
        key = Path(env["R86_ANDROID_KEYSTORE"]).resolve()
        for name in ("R86_ANDROID_STORE_PASSWORD", "R86_ANDROID_KEY_ALIAS"):
            if not env.get(name):
                raise RuntimeError("Release signing needs " + name)
        env.setdefault("R86_ANDROID_KEY_PASSWORD", env["R86_ANDROID_STORE_PASSWORD"])
        return key, env, "release"
    directory = ROOT / "tmp/android-signing"
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    key = directory / "r86-development.p12"
    env.update(R86_ANDROID_STORE_PASSWORD="android", R86_ANDROID_KEY_PASSWORD="android",
               R86_ANDROID_KEY_ALIAS="r86-development")
    if not key.exists():
        run(["keytool", "-genkeypair", "-keystore", key, "-storetype", "PKCS12",
             "-alias", env["R86_ANDROID_KEY_ALIAS"], "-keyalg", "RSA", "-keysize", "3072",
             "-validity", "10000", "-dname", "CN=r86 Development",
             "-storepass:env", "R86_ANDROID_STORE_PASSWORD",
             "-keypass:env", "R86_ANDROID_KEY_PASSWORD"], env=env)
        key.chmod(0o600)
    return key, env, "development"


def rust_library(ndk, llvm):
    clang = llvm / ("aarch64-linux-android%d-clang" % MIN_SDK)
    env = dict(os.environ)
    triple = RUST_TARGET.replace("-", "_")
    env["CARGO_TARGET_" + triple.upper() + "_LINKER"] = str(clang)
    env["CC_" + triple] = str(clang)
    env["AR_" + triple] = str(llvm / "llvm-ar")
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target/android")).resolve()
    run(["cargo", "rustc", "--manifest-path", ROOT / "Cargo.toml", "--locked", "--lib",
         "--release", "--target", RUST_TARGET, "--no-default-features", "--features", FEATURES,
         "--crate-type", "staticlib", "--target-dir", target_dir], env=env)
    return target_dir / RUST_TARGET / "release/libr86.a"


def icon(res):
    from PIL import Image
    source = ROOT / "apple/ios/Assets.xcassets/AppIcon.appiconset/r86.png"
    out = res / "drawable-xxxhdpi/icon.png"
    out.parent.mkdir(parents=True)
    Image.open(source).convert("RGB").resize((192, 192), Image.LANCZOS).save(out)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--sdk", type=Path, help="SDK with build-tools 35.0.0 and platform 33")
    parser.add_argument("--ndk", type=Path, help="NDK r27d (27.3.13750724)")
    parser.add_argument("--output", type=Path, default=ROOT / "android/build/r86.apk")
    args = parser.parse_args(argv)
    for tool in ("cargo", "javac", "keytool", "zip"):
        if not shutil.which(tool):
            parser.error("Missing required tool: " + tool)
    if sys.platform != "linux":
        parser.error("This builder uses the Linux x86_64 SDK and NDK tools")
    sdk, ndk = ensure_sdk(args.sdk), ensure_ndk(args.ndk)
    version_name, version_code = version()
    tools = sdk / "build-tools" / BUILD_TOOLS
    platform = sdk / "platforms" / ("android-" + PLATFORM) / "android.jar"
    llvm = ndk / "toolchains/llvm/prebuilt/linux-x86_64/bin"

    build = ROOT / "android/build"
    stage = build / "stage"
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)

    library = rust_library(ndk, llvm)
    libs = stage / "lib" / ABI
    libs.mkdir(parents=True)
    shared = stage / "libr86-unstripped.so"
    run([llvm / ("aarch64-linux-android%d-clang" % MIN_SDK), "-std=c11", "-O2", "-Wall",
         "-Wextra", "-Werror", "-Wno-unused-parameter", "-fPIC", "-shared",
         "-I", ROOT / "apple/r86/Bridge", ROOT / "android/native/r86_jni.c", library,
         "-o", shared, "-Wl,--gc-sections", "-Wl,--no-undefined",
         "-Wl,-z,max-page-size=16384", "-llog", "-lm", "-ldl"])
    run([llvm / "llvm-strip", "--strip-unneeded", "-o", libs / "libr86.so", shared])
    (libs / "libr86.so").chmod(0o755)

    assets = stage / "assets"
    run(["sh", ROOT / "ports/share.sh", assets / "share"])
    res = stage / "res"
    icon(res)

    compiled = stage / "resources"
    compiled.mkdir()
    run([tools / "aapt2", "compile", "--dir", ROOT / "android/res", "-o", compiled / "app.zip"])
    run([tools / "aapt2", "compile", "--dir", res, "-o", compiled / "icon.zip"])
    generated = stage / "generated"
    generated.mkdir()
    unsigned = stage / "unsigned.apk"
    run([tools / "aapt2", "link", "-o", unsigned, "--manifest", ROOT / "android/AndroidManifest.xml",
         "--rename-manifest-package", APPLICATION_ID,
         "--version-code", str(version_code), "--version-name", version_name,
         "-I", platform, "-A", assets, "--java", generated, "--auto-add-overlay",
         compiled / "app.zip", compiled / "icon.zip"])

    classes = stage / "classes"
    classes.mkdir()
    java = sorted((ROOT / "android/src").rglob("*.java")) + sorted(generated.rglob("*.java"))
    run(["javac", "-encoding", "UTF-8", "--release", "8", "-Xlint:-options",
         "-classpath", platform, "-d", classes, *java])
    dex = stage / "dex"
    dex.mkdir()
    run([tools / "d8", "--release", "--min-api", str(MIN_SDK), "--lib", platform,
         "--output", dex, *sorted(classes.rglob("*.class"))])
    for file in dex.glob("*.dex"):
        shutil.copy2(file, stage / file.name)
    run(["zip", "-q", unsigned, *[file.name for file in dex.glob("*.dex")], "lib/%s/libr86.so" % ABI],
        cwd=stage)

    aligned = stage / "aligned.apk"
    run([tools / "zipalign", "-f", "-p", "4", unsigned, aligned])
    key, env, kind = signing()
    output = args.output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    run([tools / "apksigner", "sign", "--ks", key, "--ks-key-alias", env["R86_ANDROID_KEY_ALIAS"],
         "--ks-pass", "env:R86_ANDROID_STORE_PASSWORD", "--key-pass", "env:R86_ANDROID_KEY_PASSWORD",
         "--out", output, aligned], env=env)
    run([tools / "apksigner", "verify", output])
    with zipfile.ZipFile(output) as apk:
        native = {name for name in apk.namelist() if name.startswith("lib/")}
        if native != {"lib/%s/libr86.so" % ABI}:
            raise RuntimeError("Unexpected native libraries in the APK: %s" % sorted(native))
    digest = hashlib.sha256(output.read_bytes()).hexdigest()
    metadata = {"apk": str(output), "sha256": digest, "version_name": version_name,
                "version_code": version_code, "signing": kind, "abi": ABI,
                "features": FEATURES, "min_sdk": MIN_SDK, "target_sdk": int(PLATFORM)}
    (build / "build.json").write_text(json.dumps(metadata, indent=2) + "\n")
    print("Built", output, "SHA256", digest, flush=True)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        print("ERROR:", exc, file=sys.stderr)
        sys.exit(1)
