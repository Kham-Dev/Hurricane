//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.

fn emit_pipeline_sources_digest() {
    use std::path::{Path, PathBuf};

    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut files: Vec<(String, PathBuf)> = Vec::new();

    // Watch the pipeline directory and every individual file that can affect
    // translated host PSO descriptions or blob naming.
    println!("cargo:rerun-if-changed=src/pipeline");
    for rel in [
        "Cargo.toml",
        "src/resource.rs",
        "src/sampler.rs",
        "src/shader_cache.rs",
        "src/shader_replace.rs",
    ] {
        println!("cargo:rerun-if-changed={rel}");
        files.push((rel.to_owned(), root.join(rel)));
    }

    fn collect_rs(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let rel = format!("{prefix}/{name}");
            if path.is_dir() {
                println!("cargo:rerun-if-changed={rel}");
                collect_rs(&path, &rel, out);
            } else if name.ends_with(".rs") && rel != "src/pipeline/manifest.rs" {
                println!("cargo:rerun-if-changed={rel}");
                out.push((rel, path));
            }
        }
    }
    collect_rs(&root.join("src/pipeline"), "src/pipeline", &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"larp-gpu-pipeline-sources-v1\0");
    for (rel, path) in files {
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("failed reading {rel}: {e}"));
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        hasher.update(b"\0");
    }
    println!("cargo:rustc-env=LARP_GPU_PIPELINE_SOURCES_DIGEST={}", hasher.finalize().to_hex());
}

fn main() {
    emit_pipeline_sources_digest();
    println!("cargo:rerun-if-changed=d3d12ma");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        // Avoid MSVC 17.10+ constexpr std::mutex ABI break (0xc0000005 in MSVCP140.dll!_Mtx_lock
        // on machines with Visual C++ Redistributable < 14.40).
        .define("_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR", None)
        .include("d3d12ma")
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .warnings(false);
    // The shim catches what its counts throw (`d3d12ma/shim.cpp`); without
    // `/EHsc` MSVC catches it but runs no destructor on the way, so a lock
    // taken by a guard stays taken. GCC and Clang unwind by default.
    // (upstream PR #5691.)
    if build.get_compiler().is_like_msvc() {
        build.flag("/EHsc");
    }
    build.compile("larp_d3d12ma");
    // Keep MSVC's SEH in plain C, separate from the C++ shim's /EHsc.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        cc::Build::new().file("d3d12ma/seh_guard.c").compile("larp_seh_guard");
    }
    // MinGW needs libuuid.a for D3D12MA's IID_IUnknown (PR #356).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!("cargo:rustc-link-lib=uuid");
    }
}
