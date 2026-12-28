//! Live PC Setup & System Health Diagnostics for `Hurricane.exe`.
//!
//! Runs lightweight, read-only Win32 probes (registry, Toolhelp process snapshot,
//! disk free space, shader-replace & runtime DLL verification) with zero external
//! dependencies and strict vendor adaptation (zero NVIDIA clutter on AMD/Intel).

use std::ffi::c_void;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::config::LauncherConfig;
use crate::hw::{GpuVendor, HardwareInfo, HeapStatus};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CheckLevel {
    Ok,
    Warn,
    Fix,
    Checking,
}

impl CheckLevel {
    pub fn badge(self) -> &'static str {
        match self {
            CheckLevel::Ok => "OK",
            CheckLevel::Warn => "WARN",
            CheckLevel::Fix => "FIX",
            CheckLevel::Checking => "...",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PcSetupReport {
    pub driver_version: Option<String>,
    pub pagefile_system_managed: bool,
    pub hags_enabled: Option<bool>,
    pub shader_dxil_count: usize,
    pub shader_heap_count: usize,
    pub shader_has_decal_interface: bool,
    pub shader_defines_nonempty: bool,
    pub shader_foreign_dirs: Vec<String>,
    pub remappers: Vec<String>,
    pub steam_running: bool,
    pub rtss_running: bool,
    pub rtss_profiles_dir: Option<PathBuf>,
    pub rtss_excluded: bool,
    pub disk_free_gb: u64,
    pub os_disk_free_gb: u64,
    pub runtime_missing: Vec<String>,
    pub amd_antilag2_dll: bool,
    pub truekeys_bundled_ok: bool,
    pub truekeys_external_ok: bool,
}

impl PcSetupReport {
    pub fn scan(cfg: &LauncherConfig, hw: &HardwareInfo) -> Self {
        let driver_version = query_gpu_driver_version(hw.vendor, &hw.gpu_name);
        let pagefile_system_managed = query_pagefile_system_managed();
        let hags_enabled = query_hags_enabled();
        let (shader_dxil_count, shader_heap_count, shader_has_decal_interface, shader_defines_nonempty, shader_foreign_dirs) =
            scan_shader_replacements(&cfg.root_dir);
        let (remappers, steam_running, rtss_running, rtss_proc_dir) = scan_running_tools();
        let rtss_profiles_dir = find_rtss_profiles_dir(rtss_proc_dir.as_deref());
        let rtss_excluded = rtss_profiles_dir
            .as_deref()
            .is_some_and(rtss_hurricane_excluded);
        let disk_free_gb = query_free_disk_gb(&cfg.root_dir);
        let os_disk_free_gb = query_os_disk_free_gb();
        let runtime_missing = scan_missing_runtimes(&cfg.root_dir, hw.vendor);
        let amd_antilag2_dll = if hw.vendor == GpuVendor::Amd {
            Path::new(r"C:\Windows\System32\amdxc64.dll").is_file()
        } else {
            false
        };
        let (truekeys_bundled_ok, truekeys_external_ok) = cfg.truekeys_files_ok();

        Self {
            driver_version,
            pagefile_system_managed,
            hags_enabled,
            shader_dxil_count,
            shader_heap_count,
            shader_has_decal_interface,
            shader_defines_nonempty,
            shader_foreign_dirs,
            remappers,
            steam_running,
            rtss_running,
            rtss_profiles_dir,
            rtss_excluded,
            disk_free_gb,
            os_disk_free_gb,
            runtime_missing,
            amd_antilag2_dll,
            truekeys_bundled_ok,
            truekeys_external_ok,
        }
    }

    /// Lightweight deterministic baseline used in unit tests without touching host registry/processes.
    #[cfg(test)]
    pub fn mock_clean() -> Self {
        Self {
            driver_version: Some("576.28".into()),
            pagefile_system_managed: true,
            hags_enabled: Some(true),
            shader_dxil_count: 299,
            shader_heap_count: 114,
            shader_has_decal_interface: true,
            shader_defines_nonempty: false,
            shader_foreign_dirs: Vec::new(),
            remappers: Vec::new(),
            steam_running: false,
            rtss_running: false,
            rtss_profiles_dir: None,
            rtss_excluded: false,
            disk_free_gb: 240,
            os_disk_free_gb: 240,
            runtime_missing: Vec::new(),
            amd_antilag2_dll: true,
            truekeys_bundled_ok: true,
            truekeys_external_ok: false,
        }
    }

    pub fn driver_level(&self) -> CheckLevel {
        if self.driver_version.is_some() {
            CheckLevel::Ok
        } else {
            CheckLevel::Warn
        }
    }

    pub fn pagefile_level(&self, hw: &HardwareInfo) -> CheckLevel {
        if self.pagefile_system_managed {
            if hw.commit_ok() || self.os_disk_free_gb >= 20 {
                CheckLevel::Ok
            } else {
                CheckLevel::Warn
            }
        } else if hw.commit_ok() {
            CheckLevel::Ok
        } else {
            CheckLevel::Fix
        }
    }

    pub fn vendor_runtime_level(&self, hw: &HardwareInfo, heap: HeapStatus) -> CheckLevel {
        match hw.vendor {
            GpuVendor::Nvidia => match heap {
                HeapStatus::Ok(_) => CheckLevel::Ok,
                HeapStatus::Low(_) => CheckLevel::Fix,
                HeapStatus::Checking => CheckLevel::Checking,
                _ => CheckLevel::Warn,
            },
            GpuVendor::Amd => {
                if self.runtime_missing.is_empty() && self.amd_antilag2_dll {
                    CheckLevel::Ok
                } else if self.runtime_missing.is_empty() {
                    CheckLevel::Warn
                } else {
                    CheckLevel::Fix
                }
            }
            _ => {
                if self.runtime_missing.is_empty() {
                    CheckLevel::Ok
                } else {
                    CheckLevel::Fix
                }
            }
        }
    }

    pub fn hags_level(&self, hw: &HardwareInfo) -> CheckLevel {
        match self.hags_enabled {
            Some(true) => CheckLevel::Ok,
            Some(false) if hw.vendor == GpuVendor::Nvidia => CheckLevel::Warn,
            Some(false) => CheckLevel::Ok,
            None if hw.vendor == GpuVendor::Nvidia => CheckLevel::Warn,
            None => CheckLevel::Ok,
        }
    }

    pub fn game_files_level(&self, cfg: &LauncherConfig) -> CheckLevel {
        if cfg.game_dir_valid() && cfg.larp_exe_valid() {
            CheckLevel::Ok
        } else {
            CheckLevel::Fix
        }
    }

    pub fn shaders_level(&self) -> CheckLevel {
        if self.shader_dxil_count == 0 {
            CheckLevel::Fix
        } else if self.shader_defines_nonempty || !self.shader_foreign_dirs.is_empty() {
            CheckLevel::Warn
        } else {
            CheckLevel::Ok
        }
    }

    pub fn remappers_level(&self) -> CheckLevel {
        if self.remappers.is_empty() {
            CheckLevel::Ok
        } else {
            CheckLevel::Warn
        }
    }

    pub fn rtss_level(&self) -> CheckLevel {
        if self.rtss_running && !self.rtss_excluded {
            CheckLevel::Warn
        } else {
            CheckLevel::Ok
        }
    }

    pub fn memory_disk_level(&self, hw: &HardwareInfo) -> CheckLevel {
        if !self.runtime_missing.is_empty() {
            CheckLevel::Fix
        } else if hw.ram_gb < 16 || self.disk_free_gb < 10 {
            CheckLevel::Warn
        } else {
            CheckLevel::Ok
        }
    }

    pub fn graphics_health_level(&self, cfg: &LauncherConfig) -> CheckLevel {
        if cfg.risky_shadow_overrides.is_empty() {
            CheckLevel::Ok
        } else {
            CheckLevel::Warn
        }
    }

    pub fn controls_level(&self, cfg: &LauncherConfig) -> CheckLevel {
        if !cfg.truekeys_enabled || self.truekeys_bundled_ok || self.truekeys_external_ok {
            CheckLevel::Ok
        } else {
            CheckLevel::Warn
        }
    }

    /// Overall worst check level for the `PC SETUP` tab indicator dot and summary footer.
    pub fn overall_summary(&self, cfg: &LauncherConfig, hw: &HardwareInfo, heap: HeapStatus) -> (CheckLevel, usize, usize) {
        let levels = [
            self.driver_level(),
            self.pagefile_level(hw),
            self.vendor_runtime_level(hw, heap),
            self.hags_level(hw),
            self.game_files_level(cfg),
            self.shaders_level(),
            self.remappers_level(),
            self.rtss_level(),
            self.memory_disk_level(hw),
            self.graphics_health_level(cfg),
        ];
        let total = levels.len();
        let ok_count = levels.iter().filter(|&&l| l == CheckLevel::Ok).count();
        let worst = if levels.contains(&CheckLevel::Fix) {
            CheckLevel::Fix
        } else if levels.contains(&CheckLevel::Warn) {
            CheckLevel::Warn
        } else if levels.contains(&CheckLevel::Checking) {
            CheckLevel::Checking
        } else {
            CheckLevel::Ok
        };
        (worst, ok_count, total)
    }
}

/// Converts Windows WDDM NVIDIA DriverVersion (e.g. `"32.0.15.7628"`) into the public
/// GeForce driver string (`"576.28"`).
pub fn format_nvidia_driver_version(wddm: &str) -> Option<String> {
    let parts: Vec<&str> = wddm.trim().split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let p2 = parts[2].trim();
    let p3 = parts[3].trim();
    if p2.is_empty() || p3.len() < 4 || !p2.bytes().all(|b| b.is_ascii_digit()) || !p3.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let last_p2 = p2.as_bytes()[p2.len() - 1] as char;
    let p3_pad = format!("{:0>4}", p3);
    let tail = &p3_pad[p3_pad.len() - 4..];
    Some(format!("{last_p2}{}.{}", &tail[0..2], &tail[2..4]))
}

fn wide_z(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
}

pub(crate) fn reg_read_string(hkey: windows::Win32::System::Registry::HKEY, subkey: &str, value_name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
    use windows::core::PCWSTR;

    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    let mut key = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(hkey, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut key) };
    if rc.is_err() {
        return None;
    }
    let mut ty = REG_VALUE_TYPE::default();
    let mut bytes = 0u32;
    let q1 = unsafe { RegQueryValueExW(key, PCWSTR(val_w.as_ptr()), None, Some(&mut ty), None, Some(&mut bytes)) };
    if q1.is_err() || bytes < 2 {
        unsafe { let _ = RegCloseKey(key); }
        return None;
    }
    let mut buf = vec![0u8; bytes as usize];
    let q2 = unsafe {
        RegQueryValueExW(key, PCWSTR(val_w.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut bytes))
    };
    unsafe { let _ = RegCloseKey(key); }
    if q2.is_err() || ty != REG_SZ {
        return None;
    }
    let u16s: Vec<u16> = buf[..(bytes as usize) & !1]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let nul = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
    let s = String::from_utf16_lossy(&u16s[..nul]).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn reg_read_multi_sz(hkey: windows::Win32::System::Registry::HKEY, subkey: &str, value_name: &str) -> Option<Vec<String>> {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, REG_MULTI_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
    use windows::core::PCWSTR;

    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    let mut key = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(hkey, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut key) };
    if rc.is_err() {
        return None;
    }
    let mut ty = REG_VALUE_TYPE::default();
    let mut bytes = 0u32;
    let q1 = unsafe { RegQueryValueExW(key, PCWSTR(val_w.as_ptr()), None, Some(&mut ty), None, Some(&mut bytes)) };
    if q1.is_err() || bytes < 2 {
        unsafe { let _ = RegCloseKey(key); }
        return None;
    }
    let mut buf = vec![0u8; bytes as usize];
    let q2 = unsafe {
        RegQueryValueExW(key, PCWSTR(val_w.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut bytes))
    };
    unsafe { let _ = RegCloseKey(key); }
    if q2.is_err() || (ty != REG_MULTI_SZ && ty != REG_SZ) {
        return None;
    }
    let u16s: Vec<u16> = buf[..(bytes as usize) & !1]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let out: Vec<String> = u16s
        .split(|&c| c == 0)
        .map(|seg| String::from_utf16_lossy(seg).trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    Some(out)
}

fn reg_read_dword(hkey: windows::Win32::System::Registry::HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, REG_DWORD, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
    use windows::core::PCWSTR;

    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    let mut key = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(hkey, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut key) };
    if rc.is_err() {
        return None;
    }
    let mut ty = REG_VALUE_TYPE::default();
    let mut val = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let q = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut ty),
            Some((&mut val as *mut u32).cast()),
            Some(&mut bytes),
        )
    };
    unsafe { let _ = RegCloseKey(key); }
    (q.is_ok() && ty == REG_DWORD).then_some(val)
}

fn encode_multi_sz_utf16(entries: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for entry in entries {
        for unit in std::ffi::OsStr::new(entry).encode_wide().chain([0u16]) {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes
}

fn reg_write_value(
    subkey: &str,
    value_name: &str,
    value_type: windows::Win32::System::Registry::REG_VALUE_TYPE,
    data: &[u8],
) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, RegCloseKey, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    let sub_w = wide_z(subkey);
    let val_w = wide_z(value_name);
    let mut key = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(sub_w.as_ptr()), Some(0), KEY_SET_VALUE, &mut key) };
    if let Err(e) = rc.ok() {
        return Err(format!("Cannot open HKLM\\{subkey} for writing: {e}"));
    }
    let set_res = unsafe { RegSetValueExW(key, PCWSTR(val_w.as_ptr()), Some(0), value_type, Some(data)) };
    unsafe {
        let _ = RegCloseKey(key);
    }
    if let Err(e) = set_res.ok() {
        return Err(format!("Cannot update {value_name} under HKLM\\{subkey}: {e}"));
    }
    Ok(())
}

/// Configures Windows Virtual Memory to System Managed (`PagingFiles = ?:\pagefile.sys`).
pub fn apply_pagefile_system_managed() -> Result<(), String> {
    use windows::Win32::System::Registry::REG_MULTI_SZ;
    let payload = encode_multi_sz_utf16(&[r"?:\pagefile.sys"]);
    reg_write_value(
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management",
        "PagingFiles",
        REG_MULTI_SZ,
        &payload,
    )
}

/// Enables Windows Hardware-Accelerated GPU Scheduling (`HwSchMode = 2`).
pub fn apply_hags_enable() -> Result<(), String> {
    use windows::Win32::System::Registry::REG_DWORD;
    let data = 2u32.to_le_bytes();
    reg_write_value(
        r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
        "HwSchMode",
        REG_DWORD,
        &data,
    )
}

/// Removes a stale non-empty `bin\shader-replace\shader-replace.defines` file if present.
pub fn clean_stale_shader_defines(root_dir: &Path) -> Result<(), String> {
    let defines = root_dir.join("bin").join("shader-replace").join("shader-replace.defines");
    if defines.is_file() {
        fs::remove_file(&defines).map_err(|e| format!("Failed deleting {}: {e}", defines.display()))?;
    }
    Ok(())
}

/// Checks whether a RivaTuner Statistics Server `.cfg` file sets `EnableHooking=0`
/// under its `[Hooking]` section.
pub fn rtss_cfg_has_hooking_disabled(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let mut in_hooking = false;
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_hooking = line[1..line.len() - 1].trim().eq_ignore_ascii_case("Hooking");
            continue;
        }
        if in_hooking
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("EnableHooking")
        {
            return v.trim() == "0";
        }
    }
    false
}

fn rtss_hurricane_excluded(profiles_dir: &Path) -> bool {
    rtss_cfg_has_hooking_disabled(&profiles_dir.join("larp-hurricane.exe.cfg"))
}

fn upsert_rtss_hooking_disabled(existing: &str) -> String {
    let clean = existing.trim_start_matches('\u{feff}');
    if clean.trim().is_empty() {
        return "[Hooking]\r\nEnableHooking=0\r\n".to_owned();
    }
    let mut lines: Vec<String> = clean.lines().map(str::to_owned).collect();
    let mut hooking_header: Option<usize> = None;
    let mut hooking_end: Option<usize> = None;
    let mut enable_idx: Option<usize> = None;

    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = trimmed[1..trimmed.len() - 1].trim();
            if hooking_header.is_some() && hooking_end.is_none() {
                hooking_end = Some(idx);
            }
            if name.eq_ignore_ascii_case("Hooking") && hooking_header.is_none() {
                hooking_header = Some(idx);
            }
            continue;
        }
        if hooking_header.is_some()
            && hooking_end.is_none()
            && let Some((k, _)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("EnableHooking")
        {
            enable_idx = Some(idx);
        }
    }

    if let Some(idx) = enable_idx {
        lines[idx] = "EnableHooking=0".to_owned();
    } else if let Some(h_idx) = hooking_header {
        let insert_at = hooking_end.unwrap_or(lines.len()).max(h_idx + 1);
        lines.insert(insert_at, "EnableHooking=0".to_owned());
    } else {
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push("[Hooking]".to_owned());
        lines.push("EnableHooking=0".to_owned());
    }

    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}

fn normalize_rtss_install_dir(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    let dir = if p
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || p.is_file()
    {
        p.parent()?.to_path_buf()
    } else {
        p
    };
    dir.is_dir().then_some(dir)
}

fn find_rtss_profiles_dir(proc_dir: Option<&Path>) -> Option<PathBuf> {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;

    if let Some(dir) = proc_dir
        && dir.is_dir()
    {
        return Some(dir.join("Profiles"));
    }

    for subkey in [r"SOFTWARE\WOW6432Node\Unwinder\RTSS", r"SOFTWARE\Unwinder\RTSS"] {
        for value in ["InstallPath", "InstallDir", "AppPath"] {
            if let Some(raw) = reg_read_string(HKEY_LOCAL_MACHINE, subkey, value)
                && let Some(dir) = normalize_rtss_install_dir(&raw)
            {
                return Some(dir.join("Profiles"));
            }
        }
    }

    let mut candidates = Vec::new();
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(base) = std::env::var(env_key) {
            candidates.push(PathBuf::from(base).join("RivaTuner Statistics Server"));
        }
    }
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\RivaTuner Statistics Server"));
    candidates.push(PathBuf::from(r"C:\Program Files\RivaTuner Statistics Server"));

    for dir in candidates {
        if dir.is_dir() {
            return Some(dir.join("Profiles"));
        }
    }
    None
}

/// Writes RTSS per-application exclusion profiles (`EnableHooking=0`) for
/// `larp-hurricane.exe` and `Hurricane.exe` inside `profiles_dir`.
pub fn apply_rtss_exclude_in(profiles_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(profiles_dir)
        .map_err(|e| format!("Cannot create RTSS Profiles folder {}: {e}", profiles_dir.display()))?;
    for name in ["larp-hurricane.exe.cfg", "Hurricane.exe.cfg"] {
        let path = profiles_dir.join(name);
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let updated = upsert_rtss_hooking_disabled(&existing);
        fs::write(&path, updated)
            .map_err(|e| format!("Cannot write RTSS profile {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Locates the installed RivaTuner Statistics Server `Profiles` directory and excludes
/// `larp-hurricane.exe` + `Hurricane.exe` from DXGI hooking (`EnableHooking=0`).
pub fn apply_rtss_exclude() -> Result<(), String> {
    let (_, _, _, proc_dir) = scan_running_tools();
    let Some(profiles_dir) = find_rtss_profiles_dir(proc_dir.as_deref()) else {
        return Err("Could not find your RivaTuner Statistics Server folder automatically.".to_owned());
    };
    apply_rtss_exclude_in(&profiles_dir)
}

/// Summary returned after clearing GPU driver / Windows DirectX shader caches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheResetReport {
    pub files_removed: usize,
    pub bytes_removed: u64,
    pub files_skipped: usize,
    pub folders_touched: usize,
}

fn clear_dir_contents_best_effort(dir: &Path, report: &mut CacheResetReport) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    report.folders_touched += 1;
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else {
            report.files_skipped += 1;
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            clear_dir_contents_best_effort(&p, report);
            let _ = fs::remove_dir(&p);
        } else if meta.is_file() {
            let len = meta.len();
            match fs::remove_file(&p) {
                Ok(()) => {
                    report.files_removed += 1;
                    report.bytes_removed = report.bytes_removed.saturating_add(len);
                }
                Err(_) => report.files_skipped += 1,
            }
        }
    }
}

/// Safely removes temporary compiled shader files from `%LOCALAPPDATA%` GPU driver
/// and Windows DirectX shader cache folders, skipping any file currently locked by
/// Windows or other open apps. Never touches saves, mods, settings, or game files.
pub fn clear_gpu_driver_shader_cache(vendor: GpuVendor) -> Result<CacheResetReport, String> {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| "Could not find your Windows LocalAppData folder.".to_owned())?;
    let rels: &[&str] = match vendor {
        GpuVendor::Amd => &[r"AMD\DxCache", r"AMD\DxcCache", r"AMD\GLCache", r"AMD\VkCache", "D3DSCache"],
        GpuVendor::Nvidia => &[r"NVIDIA\DXCache", r"NVIDIA\GLCache", r"NVIDIA Corporation\NV_Cache", "D3DSCache"],
        GpuVendor::Intel => &[r"Intel\ShaderCache", r"Intel\DXCache", "D3DSCache"],
        GpuVendor::Other => &["D3DSCache"],
    };
    let mut report = CacheResetReport::default();
    for rel in rels {
        let dir = local.join(rel);
        if dir.is_dir() {
            clear_dir_contents_best_effort(&dir, &mut report);
        }
    }
    Ok(report)
}

pub(crate) fn query_gpu_driver_version(vendor: GpuVendor, gpu_name: &str) -> Option<String> {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    const BASE: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let target_name = gpu_name.to_ascii_lowercase();
    let vendor_hint = match vendor {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
        GpuVendor::Intel => "intel",
        GpuVendor::Other => "",
    };

    let mut fallback: Option<String> = None;
    for idx in 0..16u32 {
        let sub = format!(r"{BASE}\{idx:04}");
        let Some(desc) = reg_read_string(HKEY_LOCAL_MACHINE, &sub, "DriverDesc") else {
            continue;
        };
        let desc_low = desc.to_ascii_lowercase();
        let exact = !target_name.is_empty() && (desc_low.contains(&target_name) || target_name.contains(&desc_low));
        let vendor_match = !vendor_hint.is_empty()
            && (desc_low.contains(vendor_hint) || (vendor == GpuVendor::Amd && desc_low.contains("radeon")));

        let formatted = match vendor {
            GpuVendor::Nvidia => reg_read_string(HKEY_LOCAL_MACHINE, &sub, "DriverVersion")
                .and_then(|v| format_nvidia_driver_version(&v).or(Some(v))),
            GpuVendor::Amd => reg_read_string(HKEY_LOCAL_MACHINE, &sub, "RadeonSoftwareVersion")
                .or_else(|| reg_read_string(HKEY_LOCAL_MACHINE, &sub, "DriverVersion")),
            _ => reg_read_string(HKEY_LOCAL_MACHINE, &sub, "DriverVersion"),
        };

        if let Some(ver) = formatted {
            if exact {
                return Some(ver);
            }
            if vendor_match && fallback.is_none() {
                fallback = Some(ver);
            }
        }
    }
    fallback
}

fn query_pagefile_system_managed() -> bool {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let Some(entries) = reg_read_multi_sz(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management",
        "PagingFiles",
    ) else {
        return true;
    };
    if entries.is_empty() {
        return false;
    }
    entries.iter().any(|e| {
        let t = e.trim();
        t.starts_with("?:\\") || t.ends_with(" 0 0")
    })
}

fn query_hags_enabled() -> Option<bool> {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    reg_read_dword(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers",
        "HwSchMode",
    )
    .map(|v| v == 2)
}

fn scan_shader_replacements(root_dir: &Path) -> (usize, usize, bool, bool, Vec<String>) {
    let sr = root_dir.join("bin").join("shader-replace");
    if !sr.is_dir() {
        return (0, 0, false, false, Vec::new());
    }
    let mut total_dxil = 0usize;
    let mut heap_dxil = 0usize;
    let mut foreign_dirs = Vec::new();
    let defines = sr.join("shader-replace.defines");
    let defines_nonempty = defines.is_file() && fs::metadata(&defines).is_ok_and(|m| m.len() > 0);
    let has_decal_iface = sr.join("e4a9f58e3acfcf7b.compute.interface").is_file();

    fn count_dxil(dir: &Path) -> usize {
        let mut n = 0usize;
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    n += count_dxil(&p);
                } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dxil")) {
                    n += 1;
                }
            }
        }
        n
    }

    if let Ok(rd) = fs::read_dir(&sr) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let low = name.to_ascii_lowercase();
                let sub_n = count_dxil(&p);
                total_dxil += sub_n;
                if low == "heap-2097152" {
                    heap_dxil = sub_n;
                } else if low != "nvidia-od" && low != "nvidia-float4" {
                    foreign_dirs.push(name);
                }
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dxil")) {
                total_dxil += 1;
            }
        }
    }
    foreign_dirs.sort();
    (total_dxil, heap_dxil, has_decal_iface, defines_nonempty, foreign_dirs)
}

fn scan_missing_runtimes(root_dir: &Path, vendor: GpuVendor) -> Vec<String> {
    let bin = root_dir.join("bin");
    let mut missing = Vec::new();
    let mut check = |rel: &str, label: &str| {
        if !bin.join(rel).is_file() {
            missing.push(label.to_owned());
        }
    };
    check(r"D3D12\D3D12Core.dll", "D3D12Core.dll");
    check("SDL3.dll", "SDL3.dll");
    match vendor {
        GpuVendor::Nvidia => {
            check(r"dlss\nvngx_dlss.dll", "nvngx_dlss.dll");
            check(r"streamline\sl.interposer.dll", "sl.interposer.dll");
            check(
                r"shader-replace\nvidia-od\191ecaed66eea3b1.compute.dxil",
                "nvidia-od shader",
            );
        }
        GpuVendor::Amd | GpuVendor::Intel => {
            check(r"fsr\amd_fidelityfx_upscaler_dx12.dll", "FSR Upscaler DLL");
            check(r"fsr\amd_fidelityfx_framegeneration_dx12.dll", "FSR FrameGen DLL");
            check(r"fsr\amd_fidelityfx_loader_dx12.dll", "FSR Loader DLL");
        }
        GpuVendor::Other => {}
    }
    if !root_dir.join("locales").join("en.json").is_file() {
        missing.push("locales\\en.json".to_owned());
    }
    missing
}

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
    fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> *mut c_void;
    fn QueryFullProcessImageNameW(
        h_process: *mut c_void,
        dw_flags: u32,
        lp_exe_name: *mut u16,
        lpdw_size: *mut u32,
    ) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetDiskFreeSpaceExW(
        lp_directory_name: *const u16,
        lp_free_bytes_available_to_caller: *mut u64,
        lp_total_number_of_bytes: *mut u64,
        lp_total_number_of_free_bytes: *mut u64,
    ) -> i32;
}

fn query_process_dir(pid: u32) -> Option<PathBuf> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok == 0 || len == 0 {
        return None;
    }
    let exe_path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
    exe_path.parent().map(Path::to_path_buf)
}

fn scan_running_tools() -> (Vec<String>, bool, bool, Option<PathBuf>) {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE: isize = -1;
    const KNOWN: &[(&str, &str)] = &[
        ("ds4windows.exe", "DS4Windows"),
        ("rewasd.exe", "reWASD"),
        ("rewasdengine.exe", "reWASD"),
        ("joytokey.exe", "JoyToKey"),
        ("x360ce.exe", "x360ce"),
        ("betterjoyforcemu.exe", "BetterJoy"),
        ("betterjoy.exe", "BetterJoy"),
        ("dsx.exe", "DSX"),
        ("dualsensex.exe", "DualSenseX"),
        ("inputmapper.exe", "InputMapper"),
        ("antimicrox.exe", "AntiMicroX"),
    ];

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap as isize == INVALID_HANDLE {
        return (Vec::new(), false, false, None);
    }

    let mut found: Vec<String> = Vec::new();
    let mut steam_running = false;
    let mut rtss_running = false;
    let mut rtss_dir: Option<PathBuf> = None;
    let mut entry = ProcessEntry32W {
        dw_size: size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0; 260],
    };

    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        let nul = entry.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(entry.sz_exe_file.len());
        let exe = String::from_utf16_lossy(&entry.sz_exe_file[..nul]).to_ascii_lowercase();
        if exe == "steam.exe" {
            steam_running = true;
        } else if exe == "rtss.exe" {
            rtss_running = true;
            if rtss_dir.is_none() {
                rtss_dir = query_process_dir(entry.th32_process_id);
            }
        }
        for &(needle, display) in KNOWN {
            if exe == needle && !found.iter().any(|x| x == display) {
                found.push(display.to_owned());
            }
        }
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    found.sort();
    (found, steam_running, rtss_running, rtss_dir)
}

/// Checks whether a previous Hurricane engine process is still running (or stuck in kernel teardown)
/// before launching a new session, so PLAY surfaces a clear error instead of rotating `play.log`
/// and silently failing 16 seconds later with "already running".
pub(crate) fn find_running_game_process() -> Option<(u32, String)> {
    const TH32CS_SNAPPROCESS: u32 = 0x2;
    const INVALID_HANDLE: isize = -1;
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap as isize == INVALID_HANDLE {
        return None;
    }
    let mut entry = ProcessEntry32W {
        dw_size: size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0; 260],
    };
    let mut found = None;
    let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
    while ok != 0 {
        let nul = entry.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(entry.sz_exe_file.len());
        let raw = String::from_utf16_lossy(&entry.sz_exe_file[..nul]);
        let exe = raw.to_ascii_lowercase();
        if exe == "hurricane-native.exe" || exe == "larp-hurricane.exe" {
            found = Some((entry.th32_process_id, raw));
            break;
        }
        ok = unsafe { Process32NextW(snap, &mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    found
}

fn query_free_disk_gb(dir: &Path) -> u64 {
    let w = wide_z(&dir.to_string_lossy());
    let mut avail = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 {
        avail / (1024 * 1024 * 1024)
    } else {
        0
    }
}

fn query_os_disk_free_gb() -> u64 {
    let root = std::env::var("SystemDrive")
        .ok()
        .map(|d| d.trim().trim_end_matches('\\').to_owned())
        .filter(|d| !d.is_empty())
        .map_or_else(|| "C:\\".to_owned(), |d| format!("{d}\\"));
    query_free_disk_gb(Path::new(&root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_nvidia_wddm_driver_version() {
        assert_eq!(format_nvidia_driver_version("32.0.15.7628").as_deref(), Some("576.28"));
        assert_eq!(format_nvidia_driver_version("32.0.16.1692").as_deref(), Some("616.92"));
        assert_eq!(format_nvidia_driver_version("31.0.15.3623").as_deref(), Some("536.23"));
        assert_eq!(format_nvidia_driver_version("invalid"), None);
    }

    #[test]
    fn overall_summary_tracks_ok_warn_and_fix_levels() {
        let hw = HardwareInfo {
            gpu_name: "NVIDIA GeForce RTX 4080".into(),
            vendor: GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 16_384,
            shared_vram_mb: 0,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w: 2560,
            monitor_h: 1440,
            native_dx12: Default::default(),
        };
        let mut cfg = LauncherConfig::load(std::env::temp_dir().join("hurricane-setup-test"), &hw);
        let mut rep = PcSetupReport::mock_clean();
        let (lvl, _, total) = rep.overall_summary(&cfg, &hw, HeapStatus::Ok(2048));
        assert_eq!(total, 10);
        assert_eq!(rep.rtss_level(), CheckLevel::Ok);
        rep.rtss_running = true;
        assert_eq!(rep.rtss_level(), CheckLevel::Warn);
        rep.rtss_excluded = true;
        assert_eq!(rep.rtss_level(), CheckLevel::Ok);
        rep.rtss_running = false;
        rep.rtss_excluded = false;
        assert_eq!(rep.controls_level(&cfg), CheckLevel::Ok);
        cfg.truekeys_enabled = true;
        rep.truekeys_bundled_ok = false;
        rep.truekeys_external_ok = false;
        assert_eq!(rep.controls_level(&cfg), CheckLevel::Warn);
        cfg.truekeys_enabled = false;
        assert_eq!(rep.controls_level(&cfg), CheckLevel::Ok);
        cfg.truekeys_enabled = true;
        rep.truekeys_bundled_ok = true;
        assert_eq!(rep.graphics_health_level(&cfg), CheckLevel::Ok);
        cfg.risky_shadow_overrides.push("taa=0 with FSR/DLSS".into());
        assert_eq!(rep.graphics_health_level(&cfg), CheckLevel::Warn);
        cfg.risky_shadow_overrides.clear();
        // Game dir isn't valid in temp dir, so game_files triggers Fix
        assert_eq!(lvl, CheckLevel::Fix);
        rep.remappers.push("DS4Windows".into());
        assert_eq!(rep.remappers_level(), CheckLevel::Warn);
        cfg.game_dir.clear();
        assert_eq!(rep.game_files_level(&cfg), CheckLevel::Fix);

        // Missing HwSchMode registry key (None) warns on NVIDIA (needed for DLSS FG)
        // but is OK on AMD where HAGS is optional.
        rep.hags_enabled = None;
        assert_eq!(rep.hags_level(&hw), CheckLevel::Warn);
        let mut hw_amd = hw;
        hw_amd.vendor = GpuVendor::Amd;
        hw_amd.gpu_name = "AMD Radeon RX 7800 XT".into();
        assert_eq!(rep.hags_level(&hw_amd), CheckLevel::Ok);
    }

    #[test]
    fn scan_shader_replacements_allows_nvidia_float4_sidecar_dir() {
        let root = std::env::temp_dir().join(format!("hurricane-setup-sr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sr = root.join("bin").join("shader-replace");
        for sub in ["", "heap-2097152", "nvidia-od", "nvidia-float4", "nvidia-float4\\heap-2097152", "foreign-pack"] {
            let dir = if sub.is_empty() { sr.clone() } else { sr.join(sub) };
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("191ecaed66eea3b1.compute.dxil"), b"dxil").unwrap();
        }
        let (total, heap, _iface, defines_nonempty, foreign) = scan_shader_replacements(&root);
        assert_eq!(total, 6);
        assert_eq!(heap, 1);
        assert!(!defines_nonempty);
        assert_eq!(foreign, vec!["foreign-pack".to_owned()]);
        fs::remove_dir_all(sr.join("foreign-pack")).unwrap();
        let (total_clean, _, _, _, foreign_clean) = scan_shader_replacements(&root);
        assert_eq!(total_clean, 5);
        assert!(foreign_clean.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn encode_multi_sz_utf16_matches_windows_pagefile_format() {
        let raw = encode_multi_sz_utf16(&[r"?:\pagefile.sys"]);
        let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let expected: Vec<u16> = r"?:\pagefile.sys".encode_utf16().chain([0, 0]).collect();
        assert_eq!(units, expected);
    }

    #[test]
    fn pagefile_level_distinguishes_system_managed_low_ssd_and_fixed_cap() {
        let mut hw = HardwareInfo {
            gpu_name: "NVIDIA GeForce RTX 4080".into(),
            vendor: GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 16_384,
            shared_vram_mb: 0,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 34,
            monitor_w: 2560,
            monitor_h: 1440,
            native_dx12: Default::default(),
        };
        let mut rep = PcSetupReport::mock_clean();
        rep.pagefile_system_managed = true;
        rep.os_disk_free_gb = 40;
        assert_eq!(rep.pagefile_level(&hw), CheckLevel::Ok);

        // Low OS SSD free space prevents automatic growth -> Warn.
        rep.os_disk_free_gb = 12;
        assert_eq!(rep.pagefile_level(&hw), CheckLevel::Warn);

        // Fixed/capped pagefile below 48 GB -> Fix.
        rep.pagefile_system_managed = false;
        rep.os_disk_free_gb = 200;
        assert_eq!(rep.pagefile_level(&hw), CheckLevel::Fix);

        // Fixed pagefile at >= 48 GB commit -> Ok.
        hw.commit_gb = 64;
        assert_eq!(rep.pagefile_level(&hw), CheckLevel::Ok);
    }

    #[test]
    fn clear_dir_contents_removes_nested_files_and_keeps_root_folder() {
        let base = std::env::temp_dir().join(format!("hurricane_cache_clear_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let sub = base.join("nested");
        fs::create_dir_all(&sub).unwrap();
        fs::write(base.join("a.bin"), vec![1u8; 120]).unwrap();
        fs::write(sub.join("b.bin"), vec![2u8; 80]).unwrap();

        let mut report = CacheResetReport::default();
        clear_dir_contents_best_effort(&base, &mut report);
        assert!(base.is_dir());
        assert!(!sub.exists());
        assert_eq!(report.files_removed, 2);
        assert_eq!(report.bytes_removed, 200);
        assert_eq!(report.files_skipped, 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn clean_stale_shader_defines_removes_foreign_defines_file() {
        let root = std::env::temp_dir().join(format!("hurricane-clean-def-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sr = root.join("bin").join("shader-replace");
        fs::create_dir_all(&sr).unwrap();
        let defines = sr.join("shader-replace.defines");
        fs::write(&defines, b"-DFOREIGN=1").unwrap();
        assert!(defines.is_file());
        clean_stale_shader_defines(&root).unwrap();
        assert!(!defines.exists());
        // Calling again when absent succeeds cleanly.
        clean_stale_shader_defines(&root).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shaders_level_accepts_clean_zero_heap_install() {
        let mut rep = PcSetupReport::mock_clean();
        rep.shader_dxil_count = 111;
        rep.shader_heap_count = 0;
        rep.shader_defines_nonempty = false;
        rep.shader_foreign_dirs.clear();
        assert_eq!(rep.shaders_level(), CheckLevel::Ok);
        rep.shader_dxil_count = 0;
        assert_eq!(rep.shaders_level(), CheckLevel::Fix);
    }

    #[test]
    fn rtss_exclude_writes_and_updates_profiles_cleanly() {
        let dir = std::env::temp_dir().join(format!("hurricane-rtss-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let profiles = dir.join("Profiles");
        assert!(!rtss_hurricane_excluded(&profiles));

        // Fresh creation writes EnableHooking=0 for both engine & launcher.
        apply_rtss_exclude_in(&profiles).unwrap();
        assert!(rtss_hurricane_excluded(&profiles));
        assert!(rtss_cfg_has_hooking_disabled(&profiles.join("Hurricane.exe.cfg")));

        // Updating an existing profile with EnableHooking=1 preserves other sections.
        let engine_cfg = profiles.join("larp-hurricane.exe.cfg");
        fs::write(
            &engine_cfg,
            "[OSD]\r\nCoordinateSpace=0\r\n[Hooking]\r\nEnableHooking=1\r\nEnableDynamicDetection=1\r\n",
        )
        .unwrap();
        assert!(!rtss_hurricane_excluded(&profiles));
        apply_rtss_exclude_in(&profiles).unwrap();
        assert!(rtss_hurricane_excluded(&profiles));
        let text = fs::read_to_string(&engine_cfg).unwrap();
        assert!(text.contains("CoordinateSpace=0"));
        assert!(text.contains("EnableDynamicDetection=1"));
        assert!(text.contains("EnableHooking=0"));

        let _ = fs::remove_dir_all(&dir);
    }
}
