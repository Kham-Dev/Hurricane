//! Embeds the multi-resolution "Flower in a Hurricane" application icon (`assets/hurricane.ico`)
//! into `Hurricane.exe` on MSVC Windows builds via Windows SDK `rc.exe`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(kits)
        .ok()?
        .flatten()
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    versions.sort();
    versions.pop()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/hurricane.rc");
    println!("cargo:rerun-if-changed=assets/hurricane.ico");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    // Raise the main-thread stack reserve from MSVC's 1 MiB default to 8 MiB
    // (commit stays 4 KiB on demand, so zero extra RAM unless touched) to prevent
    // 0xc00000fd stack overflows from deep DXGI/Win32/overlay stacks on startup.
    println!("cargo:rustc-link-arg-bin=Hurricane=/STACK:8388608");
    println!("cargo:rustc-link-arg-bin=Hurricane=/EXPORT:D3D12SDKVersion,DATA");
    println!("cargo:rustc-link-arg-bin=Hurricane=/EXPORT:D3D12SDKPath,DATA");
    // Restrict implicit DLL loads in Hurricane.exe to System32 (0x800 =
    // LOAD_LIBRARY_SEARCH_SYSTEM32) so third-party mod DLLs placed next to the
    // launcher (e.g. dinput8.dll / ReShade / xinput) cannot hijack or crash the UI
    // before main() runs, without affecting child larp-hurricane.exe processes.
    println!("cargo:rustc-link-arg-bin=Hurricane=/DEPENDENTLOADFLAG:0x800");
    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; Hurricane.exe will be built without embedded icon");
        return;
    };
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_src = manifest_dir.join("assets").join("hurricane.rc");
    let res_out = out_dir.join("hurricane.res");

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_out)
        .arg(&rc_src)
        .status()
        .expect("failed to execute rc.exe");
    assert!(status.success(), "rc.exe failed to compile {}", rc_src.display());
    println!("cargo:rustc-link-arg-bin=Hurricane={}", res_out.display());
}
