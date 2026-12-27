fn main() {
    println!("cargo:rerun-if-changed=src/render/seh_guard.c");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" && target_arch == "x86_64" {
        cc::Build::new()
            .file("src/render/seh_guard.c")
            .compile("hurricane_dx12_seh_guard");
    }
}
