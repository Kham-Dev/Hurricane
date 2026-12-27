//! Hardware detection (DXGI GPU + CPU cores + system RAM) and universal rig
//! tuning profiles for Hurricane (8 GB laptops through 24 GB RTX 4090/5090s).

use std::path::Path;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

impl GpuVendor {
    pub fn label(self) -> &'static str {
        match self {
            GpuVendor::Nvidia => "NVIDIA",
            GpuVendor::Amd => "AMD",
            GpuVendor::Intel => "Intel",
            GpuVendor::Other => "GPU",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NativeDx12Caps {
    pub supported: bool,
    pub rebar_supported: bool,
    /// Plain-English reason why Native DX12 Core is unavailable on this GPU, if any.
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HardwareInfo {
    pub gpu_name: String,
    pub vendor: GpuVendor,
    pub device_id: u32,
    pub vram_mb: u64,
    pub shared_vram_mb: u64,
    pub cpu_threads: u32,
    pub ram_gb: u32,
    pub commit_gb: u32,
    pub monitor_w: u32,
    pub monitor_h: u32,
    pub native_dx12: NativeDx12Caps,
}

impl HardwareInfo {
    pub fn vram_gb(&self) -> f32 {
        self.vram_mb as f32 / 1024.0
    }

    pub fn monitor_res_str(&self) -> String {
        format!("{}x{}", self.monitor_w.max(640), self.monitor_h.max(480))
    }

    pub fn commit_ok(&self) -> bool {
        self.commit_gb >= 48
    }

    /// Whether the GPU is an AMD Strix Halo APU iGPU (PCI `0x1002:0x1586`, RDNA 3.5:
    /// Radeon 8065S / 8060S / 8050S / 8040S Graphics).
    pub fn is_amd_strix_halo(&self) -> bool {
        if self.vendor != GpuVendor::Amd {
            return false;
        }
        if self.device_id == 0x1586 {
            return true;
        }
        let n = self.gpu_name.to_ascii_lowercase();
        n.contains("8065s") || n.contains("8060s") || n.contains("8050s") || n.contains("8040s")
    }

    pub fn recommended_profile(&self) -> RigTier {
        let effective_vram_mb = if self.is_amd_strix_halo() {
            self.vram_mb.max(self.shared_vram_mb)
        } else {
            self.vram_mb
        };
        if effective_vram_mb >= 18_000 {
            RigTier::Enthusiast
        } else if effective_vram_mb >= 11_000 {
            RigTier::Balanced
        } else {
            RigTier::LowVram
        }
    }

    pub fn compact_chip(&self) -> String {
        let short_gpu = shorten_gpu(&self.gpu_name);
        format!("{}  ·  {:.0} GB  ·  {}×{}", short_gpu, self.vram_gb().round(), self.monitor_w, self.monitor_h)
    }

    pub fn summary_chip(&self) -> String {
        let short_gpu = shorten_gpu(&self.gpu_name);
        if self.is_amd_strix_halo() {
            let vram_gb = self.vram_gb().round() as u32;
            if self.vram_mb < 2_048 {
                return format!(
                    "{}  ·  UMA  ·  {}x{}  ·  {}T  ·  {} GB Unified",
                    short_gpu,
                    self.monitor_w,
                    self.monitor_h,
                    self.cpu_threads,
                    self.ram_gb.saturating_add(vram_gb)
                );
            }
            return format!(
                "{}  ·  {} GB VRAM  ·  {}x{}  ·  {}T  ·  {} GB RAM ({} GB UMA)",
                short_gpu,
                vram_gb,
                self.monitor_w,
                self.monitor_h,
                self.cpu_threads,
                self.ram_gb,
                vram_gb.saturating_add(self.ram_gb)
            );
        }
        format!(
            "{}  ·  {:.0} GB  ·  {}x{}  ·  {}T  ·  {} GB RAM",
            short_gpu,
            self.vram_gb().round(),
            self.monitor_w,
            self.monitor_h,
            self.cpu_threads,
            self.ram_gb
        )
    }
}

fn shorten_gpu(name: &str) -> String {
    let s = name
        .replace("(TM)", "")
        .replace("NVIDIA GeForce ", "")
        .replace("AMD Radeon ", "")
        .replace("Intel(R) ", "")
        .trim()
        .to_owned();
    if s.chars().count() > 26 {
        let cut: String = s.chars().take(25).collect();
        format!("{cut}…")
    } else if s.is_empty() {
        "Unknown GPU".to_owned()
    } else {
        s
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RigTier {
    Enthusiast,
    Balanced,
    LowVram,
}

impl RigTier {
    pub fn name(self) -> &'static str {
        match self {
            RigTier::Enthusiast => "Enthusiast (20+ GB)",
            RigTier::Balanced => "Balanced (12–16 GB)",
            RigTier::LowVram => "Low-VRAM (8–10 GB)",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProfileChoice {
    Auto,
    Enthusiast,
    Balanced,
    LowVram,
}

impl ProfileChoice {
    pub const ALL: [ProfileChoice; 4] = [
        ProfileChoice::Auto,
        ProfileChoice::Enthusiast,
        ProfileChoice::Balanced,
        ProfileChoice::LowVram,
    ];

    pub fn as_ini(self) -> &'static str {
        match self {
            ProfileChoice::Auto => "auto",
            ProfileChoice::Enthusiast => "enthusiast",
            ProfileChoice::Balanced => "balanced",
            ProfileChoice::LowVram => "low-vram",
        }
    }

    pub fn from_ini(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "enthusiast" => ProfileChoice::Enthusiast,
            "balanced" => ProfileChoice::Balanced,
            "low-vram" | "low_vram" | "low" => ProfileChoice::LowVram,
            _ => ProfileChoice::Auto,
        }
    }

    pub fn label(self, hw: &HardwareInfo) -> String {
        match self {
            ProfileChoice::Auto => format!("Auto ({})", hw.recommended_profile().name()),
            ProfileChoice::Enthusiast => RigTier::Enthusiast.name().to_owned(),
            ProfileChoice::Balanced => RigTier::Balanced.name().to_owned(),
            ProfileChoice::LowVram => RigTier::LowVram.name().to_owned(),
        }
    }

    pub fn resolved(self, hw: &HardwareInfo) -> RigTier {
        match self {
            ProfileChoice::Auto => hw.recommended_profile(),
            ProfileChoice::Enthusiast => RigTier::Enthusiast,
            ProfileChoice::Balanced => RigTier::Balanced,
            ProfileChoice::LowVram => RigTier::LowVram,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TuningPlan {
    pub kept_mips_mb: u32,
    pub defer_threads: u32,
    pub dstorage_staging_mb: u32,
    pub descriptor_stripes: u32,
    pub w32_barrier_opt: bool,
    pub stream_budget_hint_mb: Option<u32>,
}

pub fn compute_tuning(tier: RigTier, hw: &HardwareInfo) -> TuningPlan {
    // Cap larp-list workers at 8 (thin.rs empirically measured 8 as optimal;
    // >8 increases translation lock contention and spills onto E-cores on 8P+4E CPUs).
    let defer_threads = match hw.cpu_threads {
        0..=8 => 4,
        9..=12 => 6,
        _ => 8,
    };
    let w32_barrier_opt = matches!(hw.vendor, GpuVendor::Nvidia | GpuVendor::Amd);
    match tier {
        RigTier::Enthusiast => TuningPlan {
            kept_mips_mb: if hw.vram_mb >= 48_000 { 4096 } else { 1536 },
            defer_threads,
            dstorage_staging_mb: 128,
            descriptor_stripes: 2,
            w32_barrier_opt,
            stream_budget_hint_mb: None,
        },
        RigTier::Balanced => TuningPlan {
            kept_mips_mb: 512,
            defer_threads,
            dstorage_staging_mb: 96,
            descriptor_stripes: 2,
            w32_barrier_opt,
            stream_budget_hint_mb: None,
        },
        RigTier::LowVram => TuningPlan {
            kept_mips_mb: 256,
            defer_threads: defer_threads.min(6),
            dstorage_staging_mb: 64,
            descriptor_stripes: 1,
            w32_barrier_opt,
            stream_budget_hint_mb: Some(3000),
        },
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeapStatus {
    Checking,
    NotNvidia,
    Ok(u32),
    Low(u32),
    Unknown,
}

impl HeapStatus {
    pub fn pill_text(self, vendor: GpuVendor) -> String {
        match self {
            HeapStatus::Checking => "NV HEAP: CHECKING…".to_owned(),
            HeapStatus::NotNvidia => match vendor {
                GpuVendor::Amd => "AMD FSR + ANTI-LAG 2".to_owned(),
                GpuVendor::Intel => "INTEL / FSR 3.1 READY".to_owned(),
                _ => "UNIVERSAL READY".to_owned(),
            },
            HeapStatus::Ok(mb) => format!("NV HEAP: {mb} MiB OK"),
            HeapStatus::Low(mb) => format!("NVIDIA Heap: {mb} MiB · Click to Fix"),
            HeapStatus::Unknown => "NV HEAP: DEFAULT".to_owned(),
        }
    }
}

pub fn detect_hardware() -> HardwareInfo {
    let cpu_threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(8);
    let (ram_gb, commit_gb) = query_memory_gb();
    let (gpu_name, vendor, device_id, vram_mb, shared_vram_mb, native_dx12) = query_dxgi_gpu();
    let (monitor_w, monitor_h) = query_monitor_size();
    HardwareInfo {
        gpu_name,
        vendor,
        device_id,
        vram_mb,
        shared_vram_mb,
        cpu_threads,
        ram_gb,
        commit_gb,
        monitor_w,
        monitor_h,
        native_dx12,
    }
}

/// Pure predicate for AMD Zen 5+ (`AuthenticAMD`, family >= 0x1A, full OS-enabled
/// AVX-512 + BF16 + AVX-VNNI ISA matching LLVM `-C target-cpu=znver5`).
pub(crate) fn is_amd_zen5_cpuid(vendor: &[u8; 12], family: u32, os_isa_ok: bool) -> bool {
    vendor == b"AuthenticAMD" && family >= 0x1A && os_isa_ok
}

/// Returns `true` only when the host CPU is AMD Zen 5+ (Family `0x1A`+) AND
/// Windows/BIOS have enabled the full AVX-512 / BF16 / AVX-VNNI instruction set
/// required to run `target-cpu=znver5` binaries without illegal instructions.
pub fn host_is_znver5() -> bool {
    static CACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{__cpuid, __cpuid_count};
            let leaf0 = __cpuid(0);
            let mut vendor = [0u8; 12];
            vendor[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
            vendor[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
            vendor[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
            if leaf0.eax < 7 {
                return false;
            }
            let leaf1 = __cpuid(1);
            let base_family = (leaf1.eax >> 8) & 0xF;
            let ext_family = (leaf1.eax >> 20) & 0xFF;
            let family = if base_family == 0xF { base_family + ext_family } else { base_family };

            // `is_x86_feature_detected!` checks both CPUID and OS XCR0 state.
            let std_isa_ok = std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
                && std::arch::is_x86_feature_detected!("bmi1")
                && std::arch::is_x86_feature_detected!("bmi2")
                && std::arch::is_x86_feature_detected!("avx512f")
                && std::arch::is_x86_feature_detected!("avx512dq")
                && std::arch::is_x86_feature_detected!("avx512bw")
                && std::arch::is_x86_feature_detected!("avx512vl")
                && std::arch::is_x86_feature_detected!("avx512cd")
                && std::arch::is_x86_feature_detected!("avx512vnni")
                && std::arch::is_x86_feature_detected!("avx512vbmi")
                && std::arch::is_x86_feature_detected!("avx512vbmi2")
                && std::arch::is_x86_feature_detected!("avx512bitalg")
                && std::arch::is_x86_feature_detected!("avx512vpopcntdq")
                && std::arch::is_x86_feature_detected!("avx512ifma")
                && std::arch::is_x86_feature_detected!("gfni")
                && std::arch::is_x86_feature_detected!("vaes")
                && std::arch::is_x86_feature_detected!("vpclmulqdq");

            // Leaf 7 subleaf 0 EAX reports max subleaf; check subleaf 1 for AVX-VNNI (bit 4)
            // and AVX512_BF16 (bit 5) which LLVM's znver5 target enables.
            let leaf7_0 = __cpuid_count(7, 0);
            let ext_isa_ok = if leaf7_0.eax >= 1 {
                let leaf7_1 = __cpuid_count(7, 1);
                let avx_vnni = (leaf7_1.eax & (1 << 4)) != 0;
                let avx512_bf16 = (leaf7_1.eax & (1 << 5)) != 0;
                avx_vnni && avx512_bf16
            } else {
                false
            };

            is_amd_zen5_cpuid(&vendor, family, std_isa_ok && ext_isa_ok)
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    })
}

pub fn cpu_arch_label() -> &'static str {
    if host_is_znver5() { "AMD Zen 5 (znver5)" } else { "Universal (x86-64-v3)" }
}

fn query_monitor_size() -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    // SAFETY: read-only primary display dimensions (Per-Monitor V2 DPI aware in main()).
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if w >= 640 && h >= 480 {
        (w as u32, h as u32)
    } else {
        (1920, 1080)
    }
}

fn query_memory_gb() -> (u32, u32) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    // SAFETY: properly sized MEMORYSTATUSEX struct.
    let ok = unsafe { GlobalMemoryStatusEx(&mut mem) };
    if ok != 0 && mem.ullTotalPhys > 0 {
        let gib = 1024.0 * 1024.0 * 1024.0;
        let ram = ((mem.ullTotalPhys as f64) / gib).round() as u32;
        let commit = ((mem.ullTotalPageFile as f64) / gib).round() as u32;
        (ram, commit.max(ram))
    } else {
        (16, 32)
    }
}

fn windows_build_number() -> Option<u32> {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    crate::setup::reg_read_string(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )?
    .trim()
    .parse()
    .ok()
}

fn probe_native_dx12_on_adapter(adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1) -> NativeDx12Caps {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;

    // SAFETY: read-only D3D12 device probe on a live hardware DXGI adapter.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        if D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
            return NativeDx12Caps {
                supported: false,
                rebar_supported: false,
                reason: Some("GPU does not support D3D12 Feature Level 12.0".to_owned()),
            };
        }
        let Some(device) = device else {
            return NativeDx12Caps {
                supported: false,
                rebar_supported: false,
                reason: Some("Could not create D3D12 probe device".to_owned()),
            };
        };
        let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
            HighestShaderModel: D3D_SHADER_MODEL_6_6,
        };
        let sm_ok = device
            .CheckFeatureSupport(
                D3D12_FEATURE_SHADER_MODEL,
                (&raw mut sm).cast(),
                size_of_val(&sm) as u32,
            )
            .is_ok()
            && sm.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;

        let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        let _ = device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut opts).cast(),
            size_of_val(&opts) as u32,
        );
        let binding_ok = opts.ResourceBindingTier.0 >= D3D12_RESOURCE_BINDING_TIER_3.0;
        let tiled_ok = opts.TiledResourcesTier.0 >= D3D12_TILED_RESOURCES_TIER_2.0;

        let mut opts5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        let _ = device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut opts5).cast(),
            size_of_val(&opts5) as u32,
        );
        let dxr_ok = opts5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0;

        let mut opts7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        let _ = device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS7,
            (&raw mut opts7).cast(),
            size_of_val(&opts7) as u32,
        );
        let mesh_ok = opts7.MeshShaderTier.0 >= D3D12_MESH_SHADER_TIER_1.0;

        let mut opts12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let opts12_res = device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS12,
            (&raw mut opts12).cast(),
            size_of_val(&opts12) as u32,
        );
        // If Agility SDK is not active yet in the launcher process on older Windows builds,
        // `CheckFeatureSupport(OPTIONS12/16)` returns E_INVALIDARG; only fail when the query
        // actually succeeded and explicitly reported FALSE.
        let barriers_ok = opts12_res.is_err() || opts12.EnhancedBarriersSupported.as_bool();

        let mut opts16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        let opts16_res = device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS16,
            (&raw mut opts16).cast(),
            size_of_val(&opts16) as u32,
        );
        let rebar_ok = opts16_res.is_err() || opts16.GPUUploadHeapSupported.as_bool();

        let mut missing = Vec::new();
        if !rebar_ok {
            if windows_build_number().is_some_and(|b| b < 22_000) {
                missing.push("Windows 11 + Resizable BAR / SAM (Windows 10 lacks DX12 GPU Upload Heaps)");
            } else {
                missing.push("Resizable BAR / SAM (enable in BIOS, update GPU driver)");
            }
        }
        if !dxr_ok {
            missing.push("DXR 1.1");
        }
        if !mesh_ok {
            missing.push("Mesh Shaders");
        }
        if !sm_ok {
            missing.push("Shader Model 6.6");
        }
        if !binding_ok {
            missing.push("Resource Binding Tier 3");
        }
        if !tiled_ok {
            missing.push("Tiled Resources Tier 2");
        }
        if !barriers_ok {
            missing.push("Enhanced Barriers (update GPU driver / Windows)");
        }

        if missing.is_empty() {
            NativeDx12Caps {
                supported: true,
                rebar_supported: true,
                reason: None,
            }
        } else {
            NativeDx12Caps {
                supported: false,
                rebar_supported: rebar_ok,
                reason: Some(format!("Missing {}", missing.join(", "))),
            }
        }
    }
}

fn query_dxgi_gpu() -> (String, GpuVendor, u32, u64, u64, NativeDx12Caps) {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1};
    // SAFETY: standard read-only DXGI adapter enumeration.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return ("Unknown GPU".to_owned(), GpuVendor::Other, 0, 8192, 0, NativeDx12Caps::default());
        };
        let mut best: Option<(String, GpuVendor, u32, u64, u64, IDXGIAdapter1)> = None;
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            let nul = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..nul]).trim().to_owned();
            let vendor = match desc.VendorId {
                0x10DE => GpuVendor::Nvidia,
                0x1002 => GpuVendor::Amd,
                0x8086 => GpuVendor::Intel,
                _ => GpuVendor::Other,
            };
            let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
            let shared_vram_mb = (desc.SharedSystemMemory as u64) / (1024 * 1024);
            let replace = match &best {
                None => true,
                Some((_, _, _, prev_mb, _, _)) => vram_mb > *prev_mb,
            };
            if replace {
                best = Some((name, vendor, desc.DeviceId, vram_mb, shared_vram_mb, adapter));
            }
        }
        match best {
            Some((name, vendor, device_id, vram_mb, shared_vram_mb, adapter)) => {
                let caps = probe_native_dx12_on_adapter(&adapter);
                (name, vendor, device_id, vram_mb, shared_vram_mb, caps)
            }
            None => ("Unknown GPU".to_owned(), GpuVendor::Other, 0, 8192, 0, NativeDx12Caps::default()),
        }
    }
}

/// Inspects NVIDIA shader heap by invoking `bin\larp-hurricane.exe nv-profile` without showing a console.
pub fn probe_nvidia_heap(larp_exe: &Path, vendor: GpuVendor) -> HeapStatus {
    if vendor != GpuVendor::Nvidia {
        return HeapStatus::NotNvidia;
    }
    if !larp_exe.is_file() {
        return HeapStatus::Unknown;
    }
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = Command::new(larp_exe)
        .args(["nv-profile", "--exe", "hurricane-native.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(out) = out else {
        return HeapStatus::Unknown;
    };
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let exe_name = larp_exe.file_name().and_then(|s| s.to_str()).unwrap_or("larp-hurricane.exe");
    let classic = parse_nv_profile_for_exe(&text, exe_name);
    let native = parse_nv_profile_for_exe(&text, "hurricane-native.exe");
    match (classic, native) {
        (HeapStatus::Ok(a), HeapStatus::Ok(b)) => HeapStatus::Ok(a.min(b)),
        (HeapStatus::Low(m), _) | (_, HeapStatus::Low(m)) => HeapStatus::Low(m),
        (HeapStatus::Ok(a), _) => HeapStatus::Ok(a),
        _ => classic,
    }
}

pub fn parse_nv_profile_for_exe(text: &str, exe_name: &str) -> HeapStatus {
    let prefix = format!("{}:", exe_name.to_ascii_lowercase());
    let matched: Vec<&str> = text
        .lines()
        .filter(|l| l.trim_start().to_ascii_lowercase().starts_with(&prefix))
        .collect();
    if !matched.is_empty() {
        return parse_nv_profile_output(&matched.join("\n"));
    }
    parse_nv_profile_output(text)
}

pub fn parse_nv_profile_output(text: &str) -> HeapStatus {
    let lower = text.to_ascii_lowercase();
    for line in lower.lines() {
        if line.contains("2048") && (line.contains("mib") || line.contains("mb") || line.contains("heap")) {
            return HeapStatus::Ok(2048);
        }
        if line.contains("1024") && (line.contains("mib") || line.contains("mb") || line.contains("heap")) {
            return HeapStatus::Ok(1024);
        }
    }
    if lower.contains("not set") || lower.contains("512") || lower.contains("default") || lower.contains("no profile") {
        return HeapStatus::Low(512);
    }
    HeapStatus::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_scales_across_vram_tiers() {
        let hw24 = HardwareInfo {
            gpu_name: "NVIDIA GeForce RTX 4090".into(),
            vendor: GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 24_564,
            shared_vram_mb: 0,
            cpu_threads: 20,
            ram_gb: 64,
            commit_gb: 96,
            monitor_w: 2560,
            monitor_h: 1440,
            native_dx12: NativeDx12Caps::default(),
        };
        assert_eq!(hw24.recommended_profile(), RigTier::Enthusiast);
        let plan24 = compute_tuning(RigTier::Enthusiast, &hw24);
        assert_eq!(plan24.kept_mips_mb, 1536);
        assert_eq!(plan24.defer_threads, 8);

        let hw16 = HardwareInfo {
            gpu_name: "AMD Radeon RX 9060 XT".into(),
            vendor: GpuVendor::Amd,
            device_id: 0,
            vram_mb: 16_191,
            shared_vram_mb: 0,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w: 1920,
            monitor_h: 1080,
            native_dx12: NativeDx12Caps::default(),
        };
        let plan16 = compute_tuning(RigTier::Balanced, &hw16);
        assert_eq!(plan16.kept_mips_mb, 512);
        assert_eq!(plan16.defer_threads, 8);

        let hw8 = HardwareInfo {
            gpu_name: "NVIDIA GeForce RTX 4060 Laptop GPU".into(),
            vendor: GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 8_188,
            shared_vram_mb: 0,
            cpu_threads: 12,
            ram_gb: 16,
            commit_gb: 32,
            monitor_w: 1920,
            monitor_h: 1080,
            native_dx12: NativeDx12Caps::default(),
        };
        assert!(!hw8.commit_ok());
        assert!(hw16.commit_ok());
        assert_eq!(hw8.recommended_profile(), RigTier::LowVram);
        let plan8 = compute_tuning(RigTier::LowVram, &hw8);
        assert_eq!(plan8.kept_mips_mb, 256);
        assert_eq!(plan8.stream_budget_hint_mb, Some(3000));
    }

    #[test]
    fn strix_halo_detection_summary_and_tuning() {
        let hw = HardwareInfo {
            gpu_name: "AMD Radeon(TM) 8060S Graphics".into(),
            vendor: GpuVendor::Amd,
            device_id: 0x1586,
            vram_mb: 98_304,
            shared_vram_mb: 16_384,
            cpu_threads: 32,
            ram_gb: 32,
            commit_gb: 48,
            monitor_w: 2560,
            monitor_h: 1440,
            native_dx12: NativeDx12Caps::default(),
        };
        assert!(hw.is_amd_strix_halo());
        assert!(hw.commit_ok());
        assert_eq!(hw.recommended_profile(), RigTier::Enthusiast);
        let plan = compute_tuning(RigTier::Enthusiast, &hw);
        assert_eq!(plan.kept_mips_mb, 4096);
        assert_eq!(plan.defer_threads, 8);
        assert!(plan.w32_barrier_opt);
        let chip = hw.summary_chip();
        assert!(chip.contains("8060S Graphics"), "chip={chip}");
        assert!(chip.contains("96 GB VRAM"), "chip={chip}");
        assert!(chip.contains("32 GB RAM (128 GB UMA)"), "chip={chip}");

        let by_id = HardwareInfo { gpu_name: "AMD Radeon Graphics".into(), ..hw.clone() };
        assert!(by_id.is_amd_strix_halo());

        for name in ["AMD Radeon(TM) 8065S Graphics", "AMD Radeon(TM) 8050S Graphics", "AMD Radeon 8040S"] {
            let by_name = HardwareInfo { gpu_name: name.into(), device_id: 0, ..hw.clone() };
            assert!(by_name.is_amd_strix_halo(), "{name}");
        }

        let non_amd = HardwareInfo { vendor: GpuVendor::Nvidia, gpu_name: "Test GPU".into(), ..hw.clone() };
        assert!(!non_amd.is_amd_strix_halo());

        let auto_bios = HardwareInfo {
            vram_mb: 512,
            shared_vram_mb: 65_536,
            ram_gb: 127,
            ..hw
        };
        assert_eq!(auto_bios.recommended_profile(), RigTier::Enthusiast);
        let auto_chip = auto_bios.summary_chip();
        assert!(auto_chip.contains("UMA"), "auto_chip={auto_chip}");
        assert!(auto_chip.contains("Unified"), "auto_chip={auto_chip}");
    }

    #[test]
    fn nv_profile_parser_recognizes_2048_and_default() {
        assert_eq!(parse_nv_profile_output("Larp (shader heap): 2048 MiB (larp.exe)"), HeapStatus::Ok(2048));
        assert_eq!(parse_nv_profile_output("shader heap: not set (driver default 512 MiB)"), HeapStatus::Low(512));
        let dual = "larp.exe: profile \"Larp (shader heap)\", shader heap 2048 MiB (0x80000000)\nlarp-hurricane.exe: in no profile, shader heap not set (the driver's 512 MiB)\n";
        assert_eq!(parse_nv_profile_for_exe(dual, "larp-hurricane.exe"), HeapStatus::Low(512));
        assert_eq!(parse_nv_profile_for_exe(dual, "larp.exe"), HeapStatus::Ok(2048));
    }

    #[test]
    fn amd_zen5_cpuid_gate_strictly_requires_family_1a_and_isa() {
        assert!(is_amd_zen5_cpuid(b"AuthenticAMD", 0x1A, true));
        assert!(is_amd_zen5_cpuid(b"AuthenticAMD", 0x1B, true));
        // Zen 4 (family 0x19) and Zen 3 (0x19) must never be classified as znver5.
        assert!(!is_amd_zen5_cpuid(b"AuthenticAMD", 0x19, true));
        assert!(!is_amd_zen5_cpuid(b"AuthenticAMD", 0x17, true));
        // BIOS/OS-disabled AVX-512 on Zen 5 must fall back to x86-64-v3.
        assert!(!is_amd_zen5_cpuid(b"AuthenticAMD", 0x1A, false));
        // Intel must never match even if family/ISA bits were set.
        assert!(!is_amd_zen5_cpuid(b"GenuineIntel", 0x1A, true));
    }
}
