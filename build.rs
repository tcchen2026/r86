use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // Packaging scripts set R86_VERSION (script/current-tree-version.sh,
    // v2026.11.18-b0dd54); other builds report Cargo's version.
    println!("cargo::rerun-if-env-changed=R86_VERSION");
    let version = env::var("R86_VERSION")
        .unwrap_or_else(|_| format!("v{}-dev", env::var("CARGO_PKG_VERSION").unwrap()));
    println!("cargo::rustc-env=R86_VERSION={version}");
    if env::var_os("CARGO_FEATURE_GTK_FRONTEND").is_some()
        && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
    {
        // Both Linux packages keep SDL audio private, alongside the system GTK search path.
        println!("cargo::rustc-link-arg-bin=r86-gtk=-Wl,-rpath,$ORIGIN/../lib/r86-gtk");
    }
    if env::var_os("CARGO_FEATURE_WIN32_FRONTEND").is_some()
        && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    {
        windows_resources(&version);
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("horizon")
        && env::var_os("CARGO_FEATURE_3DS_FRONTEND").is_some()
    {
        ctr_platform();
    }
    println!("cargo::rustc-check-cfg=cfg(whp)");
    if env::var_os("CARGO_FEATURE_WHP").is_some()
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
        && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
    {
        println!("cargo::rustc-cfg=whp");
    }
    // The chip and MCU emit different RV32 instruction sets. Both use the
    // shared interpreter's cold batches, segment hints and write aliases.
    println!("cargo::rustc-check-cfg=cfg(chip_jit)");
    println!("cargo::rustc-check-cfg=cfg(chip_decode)");
    // r86chip refills from the shared TLB or a fresh walk. It never
    // retains page-table words for native revalidation.
    println!("cargo::rustc-check-cfg=cfg(jit_rechecks)");
    if env::var_os("CARGO_FEATURE_R86CHIP").is_some()
        && env::var_os("CARGO_FEATURE_MACHINE").is_some()
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("riscv32")
    {
        println!("cargo::rustc-cfg=chip_jit");
        // Keep the machine,r86chip comparison build on software decode.
        if env::var_os("CARGO_FEATURE_R86CHIP_FLAGS").is_some()
            && env::var_os("CARGO_FEATURE_R86CHIP_NATIVE").is_none()
        {
            println!("cargo::rustc-cfg=chip_decode");
        }
    } else if env::var_os("CARGO_FEATURE_JIT").is_some() {
        println!("cargo::rustc-cfg=jit_rechecks");
    }
    // The RV32 backend is built as `jit::runtime`.
    println!("cargo::rustc-check-cfg=cfg(rv32_jit)");
    if env::var_os("CARGO_FEATURE_JIT_RV32").is_some()
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("riscv32")
    {
        println!("cargo::rustc-cfg=rv32_jit");
    }
    println!("cargo::rustc-check-cfg=cfg(a64_jit)");
    println!("cargo::rustc-check-cfg=cfg(arm32_pm16)");
    if env::var_os("CARGO_FEATURE_JIT_ARM32_PM16").is_some()
        && env::var_os("CARGO_FEATURE_JIT_T32").is_none()
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("arm")
    {
        println!("cargo::rustc-cfg=arm32_pm16");
    }
    if env::var_os("CARGO_FEATURE_HOST").is_some()
        && env::var_os("CARGO_FEATURE_JIT").is_some()
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64")
        && matches!(
            env::var("CARGO_CFG_TARGET_OS").as_deref(),
            Ok("linux" | "macos" | "windows")
        )
    {
        println!("cargo::rustc-cfg=a64_jit");
    }
}

fn ctr_platform() {
    println!("cargo::rerun-if-env-changed=DEVKITPRO");
    println!("cargo::rerun-if-env-changed=DEVKITARM");
    let devkit = PathBuf::from(env::var_os("DEVKITPRO").unwrap_or_else(|| "/opt/devkitpro".into()));
    let arm = env::var_os("DEVKITARM")
        .map(PathBuf::from)
        .unwrap_or_else(|| devkit.join("devkitARM"));
    let sdk = devkit.join("libctru");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo::rustc-link-arg-bin=r86-handheld=-Wl,--wrap=__system_allocateHeaps");
    let arch = [
        "-march=armv6k",
        "-mtune=mpcore",
        "-mfloat-abi=hard",
        "-mfpu=vfp",
        "-mtp=soft",
    ];
    for name in ["platform", "tls"] {
        let source = format!("src/frontend/ctr/{name}.c");
        let object = out.join(format!("ctr-{name}.o"));
        println!("cargo::rerun-if-changed={source}");
        let status = Command::new(arm.join("bin/arm-none-eabi-gcc"))
            .args(arch)
            .args(["-std=gnu11", "-O2", "-Wall", "-Wextra", "-D__3DS__", "-I"])
            .arg(sdk.join("include"))
            .arg("-c")
            .arg(&source)
            .arg("-o")
            .arg(&object)
            .status()
            .expect("run devkitARM compiler");
        assert!(status.success(), "compile {source}");
        println!(
            "cargo::rustc-link-arg-bin=r86-handheld={}",
            object.display()
        );
    }
    println!(
        "cargo::rustc-link-arg-bin=r86-handheld=-Wl,--wrap=pthread_create,--wrap=pthread_exit,--wrap=gfxFlushBuffers"
    );
    for flag in arch {
        println!("cargo::rustc-link-arg-bin=r86-handheld={flag}");
    }
    println!(
        "cargo::rustc-link-arg-bin=r86-handheld=-L{}",
        sdk.join("lib").display()
    );
    for lib in ["ctru", "m"] {
        println!("cargo::rustc-link-arg-bin=r86-handheld=-l{lib}");
    }
}

/// Compiles r86-win.exe's icon, manifest, dialogs and version
/// (src/frontend/win32/r86-win.rc) with the target's MinGW windres, or $WINDRES.
fn windows_resources(version: &str) {
    let dir = PathBuf::from("src/frontend/win32");
    for file in ["r86-win.rc", "r86-win.manifest", "r86.ico"] {
        println!("cargo::rerun-if-changed={}", dir.join(file).display());
    }
    println!("cargo::rerun-if-env-changed=WINDRES");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let windres = env::var("WINDRES").unwrap_or_else(|_| format!("{arch}-w64-mingw32-windres"));
    // FILEVERSION takes the date: v2026.11.08-... is 2026,11,8,0 (a leading
    // zero would make the resource compiler read octal).
    let numbers: Vec<String> = version
        .trim_start_matches('v')
        .split(['.', '-'])
        .take(3)
        .map(|n| {
            n.parse::<u16>()
                .expect("R86_VERSION starts with three numbers")
                .to_string()
        })
        .collect();
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("r86-win-res.o");
    let status = Command::new(&windres)
        .current_dir(&dir)
        .arg(format!("-DR86_FILEVERSION={},0", numbers.join(",")))
        .arg(format!("-DR86_VERSION=\\\"{version}\\\""))
        .args(["-O", "coff", "-i", "r86-win.rc", "-o"])
        .arg(&out)
        .status()
        .unwrap_or_else(|err| panic!("{windres} (MinGW resource compiler): {err}"));
    assert!(status.success(), "{windres} failed on r86-win.rc");
    println!("cargo::rustc-link-arg-bin=r86-win={}", out.display());
}
