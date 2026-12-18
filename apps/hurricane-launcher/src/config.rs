//! Reads, preserves, and writes Hurricane's package files (`game-dir.txt`,
//! `options.ini`, `data\7952987A\menu_style.ini`, `data\7952987A\settings.ini`,
//! `hurricane.ini`, and `mods\*.asi`) and launches `bin\larp-hurricane.exe`.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::hw::{GpuVendor, HardwareInfo, ProfileChoice, compute_tuning};

pub const BUILD_TAG: &str = match option_env!("LARP_BUILD") {
    Some(s) if !s.is_empty() => s,
    _ => "Hurricane-v98",
};

/// Top-level graphics mode selector shown in the launcher (`Series S` / `Series X` / `Custom`).
/// Selecting `Custom` reveals the 5-tier PC quality strip (`Potato` .. `Ultra`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GraphicsMode {
    SeriesS,
    SeriesX,
    Custom,
}

impl GraphicsMode {
    pub const ALL: [GraphicsMode; 3] = [Self::SeriesS, Self::SeriesX, Self::Custom];

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::SeriesS => "series-s",
            Self::SeriesX => "series-x",
            Self::Custom => "custom",
        }
    }

    pub fn from_ini(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "series-s" | "seriess" => Some(Self::SeriesS),
            "series-x" | "seriesx" => Some(Self::SeriesX),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::SeriesS => "Series S",
            Self::SeriesX => "Series X",
            Self::Custom => "Custom",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::SeriesS => "SS",
            Self::SeriesX => "SX",
            Self::Custom => "PC",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::SeriesS => "Lighter console baseline — highest native FPS on 8 GB & mid-range GPUs.",
            Self::SeriesX => "Full console visual baseline — clean, balanced starting point.",
            Self::Custom => "Unlock Potato to Ultra PC quality presets and custom graphics tuning.",
        }
    }
}

/// Launcher-managed 5-tier PC graphics quality presets (+ auto-detected `Custom` when
/// the user tweaks individual engine settings in `F10`).
///
/// Safety invariant: no preset ever sets `taa = 0`, raises
/// `directional_screen_space_shadow_quality > 0`, or raises
/// `rt_directional_shadows` / `rt_local_shadows` above stock defaults.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GraphicsPreset {
    Potato,
    Low,
    Medium,
    High,
    Ultra,
    Custom,
}

impl GraphicsPreset {
    pub const SELECTABLE: [GraphicsPreset; 5] = [
        Self::Potato,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Ultra,
    ];

    /// Engine/F10 `[untested]` keys managed by PC quality presets.
    /// Verified verbatim against `crates/larp-game/src/settings.rs`.
    pub const MANAGED_UNTESTED_KEYS: &[&str] = &[
        "directional_shadow_quality",
        "local_shadow_quality",
        "shadow_soft_shadows",
        "shadow_alpha_shadow_quality",
        "shadow_grass_shadows",
        "shadow_long_shadows",
        "shadow_particle_shadows",
        "world_height_shadow_quality",
        "global_illumination_quality",
        "lighting_quality",
        "reflection_quality",
        "mirror_quality",
        "volumetrics_quality",
        "volumetrics_lighting_quality",
        "water_quality",
        "water_reflection_res_x",
        "water_reflection_res_y",
        "particle_quality",
        "tree_quality",
        "tree_tessellation_enabled",
        "imposter_quality",
        "tessellation",
        "pom_quality",
        "subsurface_scatter_quality",
        "object_detail_distance",
        "grass_lod",
        "texture_streaming_quality",
        "texture_upgrades_a_frame",
    ];

    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Potato => "potato",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Ultra => "ultra",
            Self::Custom => "custom",
        }
    }

    pub fn from_ini(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "potato" => Some(Self::Potato),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "ultra" => Some(Self::Ultra),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Potato => "Potato",
            Self::Low => "Low (Series S)",
            Self::Medium => "Medium (Series X)",
            Self::High => "High",
            Self::Ultra => "Ultra",
            Self::Custom => "Custom (F10)",
        }
    }

    pub fn summary_label(self) -> &'static str {
        match self {
            Self::Potato => "Potato (Max FPS)",
            Self::Low => "Low (Series S)",
            Self::Medium => "Medium (Series X)",
            Self::High => "High (PC Enhanced)",
            Self::Ultra => "Ultra (Max Quality)",
            Self::Custom => "Custom (F10 Tweaked)",
        }
    }

    pub fn console_for(self) -> &'static str {
        match self {
            Self::Potato | Self::Low => "series-s",
            Self::Medium | Self::High | Self::Ultra | Self::Custom => "series-x",
        }
    }

    pub fn densities(self) -> (&'static str, &'static str) {
        match self {
            Self::Potato => ("50%", "50%"),
            Self::Low | Self::Medium | Self::Custom => ("100%", "100%"),
            Self::High => ("125%", "125%"),
            Self::Ultra => ("150%", "150%"),
        }
    }

    pub fn texture_detail(self) -> &'static str {
        match self {
            Self::Potato => "1 level down",
            _ => "full",
        }
    }

    pub fn expected_override(self, key: &str) -> Option<&'static str> {
        let tier = match self {
            Self::Potato => "low",
            Self::High => "high",
            Self::Ultra => "ultra",
            Self::Low | Self::Medium | Self::Custom => return None,
        };
        match key {
            "directional_shadow_quality"
            | "local_shadow_quality"
            | "shadow_soft_shadows"
            | "shadow_alpha_shadow_quality"
            | "shadow_grass_shadows"
            | "global_illumination_quality"
            | "lighting_quality"
            | "reflection_quality"
            | "mirror_quality"
            | "volumetrics_quality"
            | "volumetrics_lighting_quality"
            | "water_quality"
            | "particle_quality"
            | "tree_quality"
            | "imposter_quality"
            | "tessellation"
            | "pom_quality"
            | "subsurface_scatter_quality"
            | "texture_streaming_quality" => Some(tier),
            "shadow_long_shadows" | "shadow_particle_shadows" | "tree_tessellation_enabled" => {
                Some(if self == Self::Potato { "off" } else { "on" })
            }
            "world_height_shadow_quality" => Some(match self {
                Self::Potato => "0",
                Self::High => "2",
                Self::Ultra => "3",
                _ => unreachable!(),
            }),
            "water_reflection_res_x" => Some(match self {
                Self::Potato => "256",
                Self::High => "1024",
                Self::Ultra => "2048",
                _ => unreachable!(),
            }),
            "water_reflection_res_y" => Some(match self {
                Self::Potato => "128",
                Self::High => "512",
                Self::Ultra => "1024",
                _ => unreachable!(),
            }),
            "object_detail_distance" | "grass_lod" => Some(match self {
                Self::Potato => "0.5",
                Self::High => "1.5",
                Self::Ultra => "2",
                _ => unreachable!(),
            }),
            "texture_upgrades_a_frame" => Some(match self {
                Self::Potato => "2",
                Self::High => "20",
                Self::Ultra => "40",
                _ => unreachable!(),
            }),
            _ => None,
        }
    }
}

pub const RESOLUTION_PRESETS: &[&str] = &[
    "default",
    "1280x720",
    "1600x900",
    "1920x1080",
    "1920x1200",
    "2560x1440",
    "2560x1600",
    "3440x1440",
    "3840x2160",
    "5120x1440",
];

pub fn parse_res_pair(s: &str) -> Option<(u32, u32)> {
    let s = s.trim().to_ascii_lowercase();
    let (w, h) = s.split_once('x')?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().parse().ok()?;
    (w >= 640 && h >= 480 && w <= 7680 && h <= 4320).then_some((w, h))
}

pub fn resolution_choices(hw: &HardwareInfo) -> Vec<String> {
    let mut out = Vec::new();
    for &preset in RESOLUTION_PRESETS {
        if preset == "default" {
            out.push(preset.to_owned());
            continue;
        }
        if let Some((w, h)) = parse_res_pair(preset)
            && w <= hw.monitor_w
            && h <= hw.monitor_h
        {
            out.push(preset.to_owned());
        }
    }
    let native = hw.monitor_res_str();
    if !out.iter().any(|r| r.eq_ignore_ascii_case(&native)) {
        out.push(native);
    }
    out
}

const TITLE_ID: &str = "7952987A";
const TITLE_EXE: &str = "game_scarlett_master.exe";
const SAVE_USER_DIR: &str = "0009000000000001";
const SAVE_TITLE_UUID: &str = "00000000-0000-0000-0000-00007952987a";

#[derive(Clone, Debug)]
pub struct SaveCandidate {
    pub source_dir: PathBuf,
    pub label: String,
    pub file_count: usize,
    pub newest: SystemTime,
}

#[derive(Clone, Debug)]
pub struct ModEntry {
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub required_deps: Vec<String>,
    pub missing_deps: Vec<String>,
    pub version: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ArchivedBuild {
    pub name: String,
    pub label: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub is_active: bool,
}

#[derive(Clone, Debug)]
pub struct SaveBackupEntry {
    pub name: String,
    pub label: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct LauncherConfig {
    pub root_dir: PathBuf,
    pub game_dir: String,
    // Play
    pub console: String,        // "series-x" | "series-s"
    pub graphics_mode: GraphicsMode,
    pub graphics_preset: GraphicsPreset,
    pub truekeys_enabled: bool,
    pub profile: ProfileChoice, // Auto / Enthusiast / Balanced / LowVram
    pub skip_intro: bool,
    pub advanced_info: bool, // false = simple everyday UI (default), true = unlocks Advanced tab + technical details
    pub capture_mode: bool,  // Discord / OBS / Clips-friendly GPU pacing and worker priority (keeps exact borderless + VRR)
    // Graphics
    pub resolution: String,         // "default" | "1920x1080" | "2560x1440" | ...
    pub ultrawide_virtual_hud: bool, // Experimental LARP_EXPERIMENTAL_VIRTUAL_HUD=1 (Series X 3440x1440 / 5120x1440)
    pub display_mode: String,       // "borderless" | "windowed"
    pub frame_rate: String,       // "default" (Unlimited) | "30" | "40" | "45" | "60" | "90" | "120"
    pub upscaler: String,         // "dlss" | "fsr" | "off"
    pub upscaler_mode: String,    // "native" | "ultra quality" | "quality" | "balanced" | "performance" | "ultra performance"
    pub frame_generation: String, // "2x" | "3x" | "4x" | "off"
    pub fg_backend: String,       // "streamline" | "ngx"
    pub mfg_unlocker: bool,
    pub ray_reconstruction: bool, // Experimental NVIDIA DLSS Ray Reconstruction (LARP_RR)
    pub has_dlssd: bool,          // bin\dlss\nvngx_dlssd.dll detected on disk
    pub depth_of_field: bool,     // On (console default) | Off (crisper ADS / less FG character wobble)
    pub hdr: bool,
    pub ped_density: String,     // "0%" | "25%" | "50%" | "75%" | "100%" | "125%" | "150%" | "200%"
    pub vehicle_density: String, // "0%" | "25%" | "50%" | "75%" | "100%" | "125%" | "150%" | "200%"
    pub perf_overlay: String, // "0" | "mini" | "1"
    // Engine
    pub reflex_sleep_off: bool,
    pub amd_anti_lag2: bool,     // AMD Radeon Anti-Lag 2 low-latency mode (synced with settings.ini `reflex`)
    pub is_amd_host: bool,       // Detected AMD GPU host (used to scope vendor-specific INI writes)
    pub preload_threads: String, // "low" | "medium" | "high" | "max"
    pub feed_direct: bool,
    pub shader_suite: bool,
    pub async_compute_mode: bool,
    pub kept_mips_override: String, // "auto" | "256" | "512" | "1024" | "1536" | "2048" | "4096" | "6144"
    pub stream_budget: String,      // "default" | "2000" | "3000" | "4000" | "5000"
    pub audio_buffer: String,       // "default" | "low" | "normal" | "high" | "safe"
    pub audio_force_stereo: bool,
    pub diagnostics_mode: bool,
    pub dred_mode: bool,
    pub pgo_gen_mode: bool,
    /// One-time migration flag so legacy v1-v87 `frame_rate = 60` (which used to run uncapped)
    /// migrates once to `default` (Unlimited) without overriding deliberate post-v88 `60` picks.
    pub fps_cap_migrated_v88: bool,
    /// One-time v89 migration flag so any pre-v89 non-Unlimited FPS cap migrates once to
    /// `default` (Unlimited) while keeping the FPS cap picker selectable afterward.
    pub fps_cap_migrated_v89: bool,
    /// One-time v94 migration flag so any saved `perf_overlay` auto-show resets once to `"0"`
    /// (hidden unless the user presses F9 or explicitly re-enables it in Settings).
    pub perf_overlay_migrated_v94: bool,
    /// One-time v97 migration flag resetting graphics/F10 settings to standard console defaults
    /// while preserving autodetected resolution/ultrawide, console profile, controls, mods & saves.
    pub graphics_reset_migrated_v97: bool,
    // Mods, Saves, Builds & Cache
    pub mods: Vec<ModEntry>,
    pub has_vice_hook: bool,
    pub has_script_hook_vi: bool,
    pub save_file_count: usize,
    pub save_backups: Vec<SaveBackupEntry>,
    pub selected_backup: usize,
    pub archived_builds: Vec<ArchivedBuild>,
    pub selected_build: usize,
    pub cache_pipelines_mb: u64,
    pub cache_shaders_mb: u64,
    /// Number of non-default engine/F10 graphics overrides in `settings.ini`
    /// (excluding launcher-managed display/upscaler/FG/HDR/density keys).
    pub custom_f10_overrides: usize,
    /// Specific `settings.ini` overrides known to cause blocky 16x16 black shadow
    /// artifacts (`taa=0` with FSR/DLSS, `directional_screen_space_shadow_quality > 0`,
    /// or `rt_directional_shadows`/`rt_local_shadows` raised to `high`/`ultra`).
    pub risky_shadow_overrides: Vec<String>,
}

const UPSCALER_AB_ENV_ALLOWLIST: &[&str] = &[
    "LARP_SECONDARY_BIAS",
    "LARP_DLSS_PRESET",
    "LARP_DLSS_JITTER",
    "LARP_DLSS_REACTIVE",
    "LARP_DLSS_LOG",
    "LARP_FFX_MASKS",
    "LARP_FFX_HALTON",
    "LARP_FFX_MV_JITTERED",
    "LARP_FFX_EXPOSURE",
    "LARP_MIP_BIAS_FILTER",
    "LARP_FG_PAUSE_SPEED",
    "LARP_DSTORAGE_WORKERS",
    "LARP_FSR_VERSION",
    "LARP_SECONDARY_MIP_BIAS",
    "LARP_RT_DROP_CLEAR",
    "LARP_WINDOW_CULL_BARRIER",
    "LARP_FMA_SPLIT",
    "LARP_AMD_FAST_FP",
    "LARP_HEAP_NONUNIFORM",
];

fn is_inherited_env_allowed(key: &str) -> bool {
    UPSCALER_AB_ENV_ALLOWLIST
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(key))
}

impl LauncherConfig {
    pub fn resolve_root() -> PathBuf {
        let has_engine = |root: &Path| {
            let b = root.join("bin");
            b.join("larp-hurricane.exe").is_file()
                || b.join("larp-khamcity.exe").is_file()
                || b.join("khamcity-larp.exe").is_file()
                || b.join("larp.exe").is_file()
        };
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            if has_engine(dir) {
                return dir.to_path_buf();
            }
            if let Some(parent) = dir.parent()
                && has_engine(parent)
            {
                return parent.to_path_buf();
            }
            return dir.to_path_buf();
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }

    pub fn bin_larp_exe(&self) -> PathBuf {
        let preferred = self.root_dir.join("bin").join("larp-hurricane.exe");
        if preferred.is_file() {
            return preferred;
        }
        for legacy_name in ["larp-khamcity.exe", "larp.exe", "khamcity-larp.exe"] {
            let legacy = self.root_dir.join("bin").join(legacy_name);
            if legacy.is_file() {
                return legacy;
            }
        }
        preferred
    }

    pub fn pgo_gen_exe(&self) -> PathBuf {
        self.root_dir.join("bin").join("larp.pgo-gen.exe")
    }

    pub fn pgo_saved_exe(&self) -> PathBuf {
        self.root_dir.join("bin").join("larp.pgo-saved.exe")
    }

    pub fn title_exe(&self) -> PathBuf {
        Path::new(self.game_dir.trim()).join(TITLE_EXE)
    }

    pub fn game_dir_valid(&self) -> bool {
        !self.game_dir.trim().is_empty() && self.title_exe().is_file()
    }

    /// Automatically locates the folder containing `game_scarlett_master.exe` when
    /// `game-dir.txt` is empty or points to a missing folder.
    ///
    /// Search order (fast, strictly bounded directory budget so startup never hangs):
    /// 1. Inside `root_dir`, sibling folders (`..\game`, etc.), and existing sibling `game-dir.txt` files
    /// 2. Parent / grandparent folders around Hurricane
    /// 3. Common game roots and top-level folders on every fixed local drive (`C:`..`Z:`)
    /// 4. Current user's `Desktop`, `Downloads`, `Documents`, and `Games` folders
    pub fn auto_detect_game_dir(&mut self) -> Option<String> {
        if self.game_dir_valid() {
            return None;
        }
        let found = find_scarlett_game_dir(&self.root_dir)?;
        let path_str = found.to_string_lossy().into_owned();
        self.game_dir = path_str.clone();
        let _ = self.save_all();
        Some(format!("Auto-detected game folder: {}", redact_user_path(&path_str)))
    }

    pub fn larp_exe_valid(&self) -> bool {
        self.bin_larp_exe().is_file()
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root_dir.join("logs")
    }

    pub fn mods_dir(&self) -> PathBuf {
        self.root_dir.join("mods")
    }

    pub fn data_title_dir(&self) -> PathBuf {
        self.root_dir.join("data").join(TITLE_ID)
    }

    pub fn saves_dir(&self) -> PathBuf {
        self.data_title_dir().join("saves")
    }

    pub fn load(root_dir: PathBuf, hw: &HardwareInfo) -> Self {
        let vendor = hw.vendor;
        let game_dir = read_text_no_bom(&root_dir.join("game-dir.txt"))
            .lines()
            .next()
            .map(|l| l.trim().trim_matches('"').to_owned())
            .unwrap_or_default();

        let opts_text = read_text_no_bom(&root_dir.join("options.ini"));
        let menu_text = read_text_no_bom(&root_dir.join("data").join(TITLE_ID).join("menu_style.ini"));
        let set_text = read_text_no_bom(&root_dir.join("data").join(TITLE_ID).join("settings.ini"));
        let kham_text = {
            let primary = root_dir.join("hurricane.ini");
            if primary.is_file() {
                read_text_no_bom(&primary)
            } else {
                read_text_no_bom(&root_dir.join("khamcity.ini"))
            }
        };

        let raw_frame_rate = ini_get(&set_text, "frame_rate")
            .or_else(|| ini_get(&opts_text, "frame_rate"))
            .map(|v| if v.trim().eq_ignore_ascii_case("uncapped") { "default" } else { v });
        let mut frame_rate = pick_one(
            raw_frame_rate,
            &["default", "240", "165", "144", "120", "90", "60", "45", "40", "30"],
            "default",
        );
        let mut fps_cap_migrated_v88 = ini_bool(&kham_text, "fps_cap_migrated_v88", false);
        let migrated_legacy_60 = !fps_cap_migrated_v88 && frame_rate == "60";
        if migrated_legacy_60 {
            frame_rate = "default".to_owned();
        }
        fps_cap_migrated_v88 = true;
        let mut fps_cap_migrated_v89 = ini_bool(&kham_text, "fps_cap_migrated_v89", false);
        let migrated_v89 = !fps_cap_migrated_v89 && frame_rate != "default";
        if migrated_v89 {
            frame_rate = "default".to_owned();
        }
        fps_cap_migrated_v89 = true;
        let stream_budget = pick_one(ini_get(&opts_text, "stream_budget"), &["default", "2000", "3000", "4000", "5000"], "default");

        let console = pick_one(ini_get(&menu_text, "console"), &["series-x", "series-s"], "series-x");
        let display_mode = pick_one(ini_get(&menu_text, "display_mode"), &["borderless", "windowed"], "borderless");
        let default_fg_backend = if vendor == GpuVendor::Nvidia { "streamline" } else { "ngx" };
        let mfg_unlocker = ini_bool(&menu_text, "mfg_unlocker", false);
        let mut perf_overlay = pick_one(ini_get(&menu_text, "perf_overlay"), &["0", "mini", "1"], "0");
        let mut perf_overlay_migrated_v94 = ini_bool(&kham_text, "perf_overlay_migrated_v94", false);
        let migrated_perf_v94 = !perf_overlay_migrated_v94 && perf_overlay != "0";
        if migrated_perf_v94 {
            perf_overlay = "0".to_owned();
        }
        perf_overlay_migrated_v94 = true;
        let has_existing_config = root_dir.join("hurricane.ini").is_file()
            || root_dir.join("khamcity.ini").is_file()
            || root_dir.join("options.ini").is_file()
            || root_dir.join("data").join(TITLE_ID).join("settings.ini").is_file();
        let graphics_reset_migrated_v97_was = ini_bool(&kham_text, "graphics_reset_migrated_v97", false);
        let run_graphics_reset_v97 = has_existing_config && !graphics_reset_migrated_v97_was;

        // On fresh installs on any sub-4K monitor (1080p, 1440p, 21:9) OR any ultrawide
        // monitor (including 3840x1600, 5120x1440, 5120x2160), default to the user's native
        // monitor resolution so Series X does not silently render 16:9 4K back-buffers.
        let is_ultrawide_monitor =
            hw.monitor_w >= 640 && hw.monitor_h >= 360 && hw.monitor_w * 9 > hw.monitor_h * 17;
        let default_resolution = if (hw.monitor_w >= 640 && hw.monitor_w < 3840) || is_ultrawide_monitor {
            hw.monitor_res_str()
        } else {
            "default".to_owned()
        };
        let resolution = match ini_get(&set_text, "resolution").map(|s| s.trim().to_ascii_lowercase()) {
            Some(ref s) if s == "default" => "default".to_owned(),
            Some(ref s) => {
                if let Some((w, h)) = parse_res_pair(s) {
                    format!("{w}x{h}")
                } else {
                    default_resolution.clone()
                }
            }
            None => default_resolution.clone(),
        };

        let default_upscaler = if vendor == GpuVendor::Nvidia { "dlss" } else { "fsr" };
        let mut upscaler = pick_one(ini_get(&set_text, "upscaler"), &["dlss", "fsr", "off"], default_upscaler);
        if vendor != GpuVendor::Nvidia && upscaler == "dlss" {
            upscaler = "fsr".to_owned();
        }
        let upscaler_mode = pick_one(
            ini_get(&set_text, "upscaler_mode"),
            &["quality", "balanced", "performance", "ultra quality", "native", "ultra performance"],
            "quality",
        );
        let mut frame_generation = pick_one(ini_get(&set_text, "frame_generation"), &["2x", "3x", "4x", "off"], "2x");
        if vendor != GpuVendor::Nvidia && matches!(frame_generation.as_str(), "3x" | "4x") {
            frame_generation = "2x".to_owned();
        }
        let ray_reconstruction = if vendor == GpuVendor::Nvidia {
            ini_on_off(&set_text, "ray_reconstruction", false)
        } else {
            false
        };
        let has_dlssd = vendor == GpuVendor::Nvidia
            && root_dir.join("bin").join("dlss").join("nvngx_dlssd.dll").is_file();
        let depth_of_field = ini_on_off(&set_text, "depth_of_field", true);
        let audio_buffer = pick_one(
            ini_get(&set_text, "audio_buffer"),
            &["default", "low", "normal", "high", "safe"],
            "default",
        );
        let amd_anti_lag2 = !ini_get(&set_text, "reflex")
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false"));
        let hdr = ini_on_off(&set_text, "hdr", false);
        let ped_density = pick_density(ini_get(&set_text, "ped_density"));
        let vehicle_density = pick_density(ini_get(&set_text, "vehicle_density"));

        let profile = ini_get(&kham_text, "profile").map(ProfileChoice::from_ini).unwrap_or(ProfileChoice::Auto);
        let graphics_preset = ini_get(&kham_text, "graphics_preset")
            .and_then(|s| GraphicsPreset::from_ini(&s))
            .unwrap_or_else(|| if console == "series-s" { GraphicsPreset::Low } else { GraphicsPreset::Medium });
        let graphics_mode = ini_get(&kham_text, "graphics_mode")
            .and_then(|s| GraphicsMode::from_ini(&s))
            .unwrap_or_else(|| match graphics_preset {
                GraphicsPreset::Potato | GraphicsPreset::High | GraphicsPreset::Ultra | GraphicsPreset::Custom => {
                    GraphicsMode::Custom
                }
                _ if console == "series-s" => GraphicsMode::SeriesS,
                _ => GraphicsMode::SeriesX,
            });
        let truekeys_enabled = ini_bool(&kham_text, "truekeys", true);
        let skip_intro = ini_bool(&kham_text, "skip_intro", true);
        let advanced_info = ini_bool(&kham_text, "advanced_info", false);
        let capture_mode = ini_bool(&kham_text, "capture_mode", false);
        let reflex_sleep_off = ini_bool(&kham_text, "reflex_sleep_off", true);
        let preload_threads = pick_one(
            ini_get(&kham_text, "preload_threads"),
            &["medium", "low", "high", "max"],
            "medium",
        );
        // Auto-configured optimal hardware flags (not exposed as error-prone UI switches).
        let feed_direct = ini_bool(&kham_text, "feed_direct", true);
        let shader_suite = vendor != GpuVendor::Amd;
        let async_compute_mode = false;
        let kept_mips_override = pick_one(
            ini_get(&kham_text, "kept_mips_mb"),
            &["auto", "256", "512", "1024", "1536", "2048", "4096", "6144"],
            "auto",
        );
        let ultrawide_virtual_hud = ini_bool(&kham_text, "ultrawide_virtual_hud", false);
        let audio_force_stereo = ini_bool(&kham_text, "audio_force_stereo", false);
        let diagnostics_mode = ini_bool(&kham_text, "diagnostics_mode", false);
        let dred_mode = ini_bool(&kham_text, "dred_mode", false);
        let pgo_gen_mode = ini_bool(&kham_text, "pgo_gen_mode", false);

        let mut cfg = Self {
            root_dir,
            game_dir,
            console,
            graphics_mode,
            graphics_preset,
            truekeys_enabled,
            profile,
            skip_intro,
            advanced_info,
            capture_mode,
            resolution,
            ultrawide_virtual_hud,
            display_mode,
            frame_rate,
            upscaler,
            upscaler_mode,
            frame_generation,
            fg_backend: default_fg_backend.to_owned(),
            mfg_unlocker,
            ray_reconstruction,
            has_dlssd,
            depth_of_field,
            hdr,
            ped_density,
            vehicle_density,
            perf_overlay,
            reflex_sleep_off,
            amd_anti_lag2,
            is_amd_host: vendor == GpuVendor::Amd,
            preload_threads,
            feed_direct,
            shader_suite,
            async_compute_mode,
            kept_mips_override,
            stream_budget,
            audio_buffer,
            audio_force_stereo,
            diagnostics_mode,
            dred_mode,
            pgo_gen_mode,
            fps_cap_migrated_v88,
            fps_cap_migrated_v89,
            perf_overlay_migrated_v94,
            graphics_reset_migrated_v97: true,
            mods: Vec::new(),
            has_vice_hook: false,
            has_script_hook_vi: false,
            save_file_count: 0,
            save_backups: Vec::new(),
            selected_backup: 0,
            archived_builds: Vec::new(),
            selected_build: 0,
            cache_pipelines_mb: 0,
            cache_shaders_mb: 0,
            custom_f10_overrides: 0,
            risky_shadow_overrides: Vec::new(),
        };
        cfg.scan_mods();
        cfg.scan_saves();
        cfg.scan_save_backups();
        cfg.scan_builds();
        cfg.scan_cache();
        cfg.scan_console_overrides();
        if run_graphics_reset_v97 {
            cfg.apply_v97_standard_graphics_reset(vendor, &default_resolution);
        } else if migrated_legacy_60 || migrated_v89 || migrated_perf_v94 {
            // Persist migrated `frame_rate = default` (Unlimited), hidden-by-default F9 overlay,
            // and migration flags immediately so clicking PLAY right after upgrading applies them.
            let _ = cfg.save_all();
        }
        cfg
    }

    /// Keys managed directly by the launcher's Graphics tab (kept intact when resetting
    /// hidden F10 engine overrides back to authentic Xbox Series X / Series S defaults).
    const LAUNCHER_SETTINGS_KEYS: &[&str] = &[
        "resolution",
        "frame_rate",
        "upscaler",
        "upscaler_mode",
        "scaling_mode",
        "frame_generation",
        "frame_generator",
        "ray_reconstruction",
        "depth_of_field",
        "hdr",
        "ped_density",
        "vehicle_density",
        "reflex",
        "texture_detail",
        "nvapi_cvv",
        "hud_placement",
        "audio_buffer",
        "language",
    ];

    /// Layer/camera preferences in `settings.ini` that are not engine quality overrides, so
    /// setting e.g. `first_person = off` does not falsely mark `Medium`/`High` as `Custom (F10)`.
    const NON_PRESET_LAYER_KEYS: &[&str] = &[
        "first_person",
        "weather_fix",
        "hud_scale",
        "upscaler_sharpening",
        "exposure",
        "hdr_paper_white",
        "hdr_peak_nits",
        "vignette",
        "film_grain",
        "lens_flares",
        "fov_third_person",
        "fov_first_person",
        "fov_vehicle",
        "fov_vehicle_first_person",
        "fov_aiming",
    ];

    pub fn scan_console_overrides(&mut self) {
        let set_path = self.data_title_dir().join("settings.ini");
        let text = read_text_no_bom(&set_path);
        let mut count = 0usize;
        let mut quality_mismatches = 0usize;
        let mut risky = Vec::new();
        let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let upscaler_active = matches!(self.upscaler.as_str(), "fsr" | "dlss");
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') || trimmed.starts_with('[') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                seen.insert(key.clone(), val.to_owned());
                if Self::LAUNCHER_SETTINGS_KEYS.contains(&key.as_str()) {
                    continue;
                }
                if !val.is_empty() && !val.eq_ignore_ascii_case("default") {
                    let matches_preset = self
                        .graphics_preset
                        .expected_override(&key)
                        .is_some_and(|exp| val.eq_ignore_ascii_case(exp));
                    if !matches_preset {
                        count += 1;
                        if !Self::NON_PRESET_LAYER_KEYS.contains(&key.as_str()) {
                            quality_mismatches += 1;
                        }
                    }
                    match key.as_str() {
                        "taa" if upscaler_active && val == "0" => {
                            risky.push("taa=0 with FSR/DLSS".to_owned());
                        }
                        "directional_screen_space_shadow_quality" => {
                            if val.parse::<f32>().is_ok_and(|n| n > 0.0) {
                                risky.push(format!("{key}={val}"));
                            }
                        }
                        "rt_directional_shadows" | "rt_local_shadows" => {
                            if val.eq_ignore_ascii_case("ultra") || val.eq_ignore_ascii_case("high") {
                                risky.push(format!("{key}={val}"));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if self.graphics_preset == GraphicsPreset::Custom {
            if quality_mismatches == 0 {
                self.graphics_preset = if self.console == "series-s" {
                    GraphicsPreset::Low
                } else {
                    GraphicsPreset::Medium
                };
            }
        } else {
            let console_mismatch = self.console != self.graphics_preset.console_for();
            let missing_expected = GraphicsPreset::MANAGED_UNTESTED_KEYS.iter().any(|&key| {
                self.graphics_preset.expected_override(key).is_some_and(|exp| {
                    seen.get(key).is_none_or(|cur| !cur.eq_ignore_ascii_case(exp))
                })
            });
            if quality_mismatches > 0 || console_mismatch || missing_expected {
                self.graphics_preset = GraphicsPreset::Custom;
            }
        }
        self.custom_f10_overrides = count;
        self.risky_shadow_overrides = risky;
    }

    pub fn truekeys_files_ok(&self) -> (bool, bool) {
        let tk_dir = self.root_dir.join("bin").join("truekeys");
        let bundled = tk_dir.join("truekeys.dll").is_file()
            && tk_dir.join("input_icons_truekeys.gfx").is_file()
            && tk_dir.join("truekeys.ini").is_file();
        let game = self.game_dir.trim();
        let external = !game.is_empty()
            && Path::new(game).join("amd_fidelityfx_loader_xbox_original.dll").is_file();
        (bundled, external)
    }

    pub fn apply_graphics_mode(&mut self, mode: GraphicsMode) -> Result<String, String> {
        self.graphics_mode = mode;
        match mode {
            GraphicsMode::SeriesS => {
                self.console = "series-s".to_owned();
                self.reset_graphics_to_console_standard()?;
                self.graphics_mode = GraphicsMode::SeriesS;
                self.save_all()?;
                Ok("Graphics set to Series S baseline".to_owned())
            }
            GraphicsMode::SeriesX => {
                self.console = "series-x".to_owned();
                self.reset_graphics_to_console_standard()?;
                self.graphics_mode = GraphicsMode::SeriesX;
                self.save_all()?;
                Ok("Graphics set to Series X baseline".to_owned())
            }
            GraphicsMode::Custom => {
                self.save_all()?;
                Ok(format!("Custom graphics mode active ({})", self.graphics_preset.label()))
            }
        }
    }

    pub fn apply_graphics_preset(&mut self, preset: GraphicsPreset) -> Result<(), String> {
        if preset == GraphicsPreset::Custom {
            return Ok(());
        }
        self.graphics_mode = GraphicsMode::Custom;
        self.graphics_preset = preset;
        self.console = preset.console_for().to_owned();
        let (ped, veh) = preset.densities();
        self.ped_density = ped.to_owned();
        self.vehicle_density = veh.to_owned();

        let data_dir = self.data_title_dir();
        let _ = fs::create_dir_all(&data_dir);
        let set_path = data_dir.join("settings.ini");
        let mut set_text = if set_path.is_file() {
            read_text_no_bom(&set_path)
        } else {
            "[picture]\r\n".to_owned()
        };

        for &key in GraphicsPreset::MANAGED_UNTESTED_KEYS {
            if let Some(val) = preset.expected_override(key) {
                set_text = ini_upsert(&set_text, Some("untested"), key, val);
            } else if ini_get(&set_text, key)
                .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("default"))
            {
                set_text = ini_upsert(&set_text, Some("untested"), key, "default");
            }
        }

        if preset == GraphicsPreset::Potato {
            set_text = ini_upsert(&set_text, Some("picture"), "texture_detail", preset.texture_detail());
        } else if ini_get(&set_text, "texture_detail").is_some_and(|v| {
            let t = v.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("full") && !t.eq_ignore_ascii_case("default")
        }) {
            set_text = ini_upsert(&set_text, Some("picture"), "texture_detail", "full");
        }

        for risky_key in [
            "taa",
            "directional_screen_space_shadow_quality",
            "rt_directional_shadows",
            "rt_local_shadows",
        ] {
            if ini_get(&set_text, risky_key)
                .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("default"))
            {
                let sec = if risky_key == "taa" { Some("picture") } else { Some("untested") };
                set_text = ini_upsert(&set_text, sec, risky_key, "default");
            }
        }

        fs::write(&set_path, set_text).map_err(|e| format!("Failed saving settings.ini: {e}"))?;
        self.save_all()?;
        self.scan_console_overrides();
        Ok(())
    }

    /// Restores all engine/F10 graphics overrides (`taa`, `object_detail_distance`, shadows,
    /// trees, water, volumetrics, etc.) in `settings.ini` back to `default` (= authentic Xbox
    /// Series X / Series S console standard) and resets crowd/traffic density to `100%`, while
    /// keeping display resolution, upscaler, frame generation, HDR, and saves untouched.
    pub fn reset_graphics_to_console_standard(&mut self) -> Result<String, String> {
        let set_path = self.data_title_dir().join("settings.ini");
        let mut reset_count = 0usize;
        if set_path.is_file() {
            let mut text = read_text_no_bom(&set_path);
            let mut out_lines: Vec<String> = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || trimmed.starts_with(';')
                    || trimmed.starts_with('#')
                    || trimmed.starts_with('[')
                {
                    out_lines.push(line.to_owned());
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    let key_raw = k.trim();
                    let key = key_raw.to_ascii_lowercase();
                    let val = v.trim();
                    if !Self::LAUNCHER_SETTINGS_KEYS.contains(&key.as_str())
                        && !val.is_empty()
                        && !val.eq_ignore_ascii_case("default")
                    {
                        out_lines.push(format!("{key_raw} = default"));
                        reset_count += 1;
                        continue;
                    }
                }
                out_lines.push(line.to_owned());
            }
            text = out_lines.join("\r\n") + "\r\n";
            if ini_get(&text, "texture_detail").is_some_and(|v| {
                let t = v.trim();
                !t.is_empty() && !t.eq_ignore_ascii_case("full") && !t.eq_ignore_ascii_case("default")
            }) {
                text = ini_upsert(&text, Some("picture"), "texture_detail", "full");
            }
            fs::write(&set_path, text)
                .map_err(|e| format!("Failed updating settings.ini: {e}"))?;
        }
        let density_changed = self.ped_density != "100%" || self.vehicle_density != "100%";
        self.ped_density = "100%".to_owned();
        self.vehicle_density = "100%".to_owned();
        self.graphics_preset = if self.console == "series-s" {
            GraphicsPreset::Low
        } else {
            GraphicsPreset::Medium
        };
        self.save_all()?;
        self.scan_console_overrides();
        if reset_count == 0 && !density_changed {
            Ok("Already on authentic Xbox Series X / Series S standard settings".to_owned())
        } else {
            Ok(format!(
                "Restored {reset_count} override(s) to authentic Xbox Series X / Series S defaults (saves & upscaler kept)"
            ))
        }
    }

    /// One-time `Hurricane-v97` upgrade reset: puts every graphics/F10 setting
    /// back on the clean console baseline (and clears saved `frame_generator = fsr`
    /// so AMD installs auto-select XeSS FG), while preserving autodetected
    /// resolution/ultrawide, display mode, console profile, controls, mods & saves.
    fn apply_v97_standard_graphics_reset(&mut self, vendor: GpuVendor, default_resolution: &str) {
        let is_series_s = self.console == "series-s";
        self.graphics_mode = if is_series_s { GraphicsMode::SeriesS } else { GraphicsMode::SeriesX };
        self.graphics_preset = if is_series_s { GraphicsPreset::Low } else { GraphicsPreset::Medium };
        self.frame_rate = "default".to_owned();
        self.upscaler = if vendor == GpuVendor::Nvidia { "dlss" } else { "fsr" }.to_owned();
        self.upscaler_mode = "quality".to_owned();
        self.frame_generation = "2x".to_owned();
        self.fg_backend = if vendor == GpuVendor::Nvidia { "streamline" } else { "ngx" }.to_owned();
        self.mfg_unlocker = false;
        self.ray_reconstruction = false;
        self.depth_of_field = true;
        self.hdr = false;
        self.amd_anti_lag2 = true;
        self.ped_density = "100%".to_owned();
        self.vehicle_density = "100%".to_owned();
        if self.resolution == "default" && default_resolution != "default" {
            self.resolution = default_resolution.to_owned();
        }
        let set_path = self.data_title_dir().join("settings.ini");
        if set_path.is_file() {
            let mut text = read_text_no_bom(&set_path);
            text = ini_upsert(&text, Some("picture"), "frame_generator", "default");
            text = ini_upsert(&text, Some("picture"), "language", "en");
            let _ = fs::write(&set_path, text);
        }
        self.graphics_reset_migrated_v97 = true;
        let _ = self.reset_graphics_to_console_standard();
    }

    pub fn scan_saves(&mut self) {
        self.save_file_count = count_files_and_newest(&self.saves_dir()).0;
    }

    pub fn scan_save_backups(&mut self) {
        self.save_backups.clear();
        let data_dir = self.data_title_dir();
        let Ok(rd) = fs::read_dir(&data_dir) else {
            self.selected_backup = 0;
            return;
        };
        let mut items: Vec<(SystemTime, SaveBackupEntry)> = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !fname.starts_with("saves_backup_") {
                continue;
            }
            let (count, newest) = count_files_and_newest(&path);
            if count == 0 {
                continue;
            }
            let suffix = fname.trim_start_matches("saves_backup_");
            let label = format!("Backup #{suffix} ({count} files)");
            items.push((
                newest,
                SaveBackupEntry { name: fname.to_owned(), label, path },
            ));
        }
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.name.cmp(&a.1.name)));
        self.save_backups = items.into_iter().map(|(_, e)| e).collect();
        if self.selected_backup >= self.save_backups.len() {
            self.selected_backup = 0;
        }
    }

    pub fn backup_saves_now(&mut self) -> Result<String, String> {
        self.scan_saves();
        if self.save_file_count == 0 {
            return Err("No saves found in data\\7952987A\\saves\\ to back up".to_owned());
        }
        let stamp = unix_timestamp_secs();
        let mut backup = self.data_title_dir().join(format!("saves_backup_{stamp}"));
        if backup.exists() {
            backup = self.data_title_dir().join(format!("saves_backup_{stamp}_{}", std::process::id()));
        }
        let copied = copy_dir_recursive(&self.saves_dir(), &backup)
            .map_err(|e| format!("Failed creating save backup: {e}"))?;
        self.scan_save_backups();
        Ok(format!("Backed up {copied} save file(s) to {}", backup.file_name().unwrap_or_default().to_string_lossy()))
    }

    pub fn restore_selected_backup(&mut self) -> Result<String, String> {
        let Some(chosen) = self.save_backups.get(self.selected_backup).cloned() else {
            return Err("No save backups available yet — click BACKUP first".to_owned());
        };
        if !chosen.path.is_dir() {
            self.scan_save_backups();
            return Err("Selected save backup folder no longer exists".to_owned());
        }
        // Protect current saves with a fresh safety backup before replacing them.
        if count_files_and_newest(&self.saves_dir()).0 > 0 {
            let stamp = unix_timestamp_secs();
            let safety = self.data_title_dir().join(format!("saves_backup_pre_restore_{stamp}"));
            let _ = copy_dir_recursive(&self.saves_dir(), &safety);
        }
        let dst = self.saves_dir();
        if dst.is_dir() {
            let _ = fs::remove_dir_all(&dst);
        }
        fs::create_dir_all(&dst).map_err(|e| format!("Failed creating saves folder: {e}"))?;
        let restored = copy_dir_recursive(&chosen.path, &dst)
            .map_err(|e| format!("Failed restoring save backup: {e}"))?;
        self.scan_saves();
        self.scan_save_backups();
        Ok(format!("Restored {restored} save file(s) from {}", chosen.name))
    }

    pub fn export_saves_zip(&self, dest_zip: &Path) -> Result<String, String> {
        let saves_dir = self.saves_dir();
        let count = count_files_and_newest(&saves_dir).0;
        if count == 0 {
            return Err("No saves found to export".to_owned());
        }
        if let Some(parent) = dest_zip.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if dest_zip.is_file() {
            let _ = fs::remove_file(dest_zip);
        }
        crate::zipio::create_zip_from_dir(&saves_dir, dest_zip)
            .map_err(|e| format!("Save export failed: {e}"))?;
        if !dest_zip.is_file() {
            return Err("Save export failed: zip archive was not created".to_owned());
        }
        Ok(format!(
            "Exported {count} save file(s) to {}",
            dest_zip.file_name().unwrap_or_default().to_string_lossy()
        ))
    }

    pub fn scan_builds(&mut self) {
        self.archived_builds.clear();
        let bin_dir = self.root_dir.join("bin");
        let live_fp = file_fingerprint(&self.bin_larp_exe());
        let Ok(rd) = fs::read_dir(&bin_dir) else {
            self.selected_build = 0;
            return;
        };
        let mut items: Vec<(SystemTime, ArchivedBuild)> = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = fname.to_ascii_lowercase();
            if !(lower.starts_with("larp-hurricane.")
                || lower.starts_with("larp-khamcity.")
                || lower.starts_with("khamcity-larp.")
                || lower.starts_with("larp."))
                || !lower.ends_with(".exe")
            {
                continue;
            }
            if lower == "larp-hurricane.exe"
                || lower == "larp-khamcity.exe"
                || lower == "khamcity-larp.exe"
                || lower == "larp.exe"
                || lower == "larp.pgo-gen.exe"
                || lower == "larp.pgo-saved.exe"
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            let size_bytes = meta.len();
            let is_active = live_fp.is_some_and(|(lsize, lhash)| {
                lsize == size_bytes && file_fingerprint(&path).is_some_and(|(_, h)| h == lhash)
            });
            let label = friendly_build_label(fname);
            items.push((
                mtime,
                ArchivedBuild { name: fname.to_owned(), label, path, size_bytes, is_active },
            ));
        }
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.name.cmp(&a.1.name)));
        self.archived_builds = items.into_iter().map(|(_, b)| b).collect();
        if self.selected_build >= self.archived_builds.len() {
            self.selected_build = 0;
        }
    }

    fn backup_live_binary_if_unique(&self) -> Result<(), String> {
        let live = self.bin_larp_exe();
        let Some((lsize, lhash)) = file_fingerprint(&live) else {
            return Ok(());
        };
        let already_archived = self
            .archived_builds
            .iter()
            .any(|b| b.size_bytes == lsize && file_fingerprint(&b.path).is_some_and(|(_, h)| h == lhash));
        if already_archived {
            return Ok(());
        }
        let stamp = unix_timestamp_secs();
        let dst = self.root_dir.join("bin").join(format!("larp-hurricane.backup-{stamp}.exe"));
        fs::copy(&live, &dst).map_err(|e| format!("Failed backing up current bin\\larp-hurricane.exe: {e}"))?;
        Ok(())
    }

    pub fn switch_to_selected_build(&mut self) -> Result<String, String> {
        let Some(chosen) = self.archived_builds.get(self.selected_build).cloned() else {
            return Err("No archived builds found in bin\\ — use Import Build first".to_owned());
        };
        if chosen.is_active {
            return Ok(format!("Already active: {}", chosen.label));
        }
        if !chosen.path.is_file() {
            self.scan_builds();
            return Err("Selected build file is missing".to_owned());
        }
        self.backup_live_binary_if_unique()?;
        fs::copy(&chosen.path, self.bin_larp_exe())
            .map_err(|e| format!("Failed switching bin\\larp-hurricane.exe (is the game closed?): {e}"))?;
        self.scan_builds();
        Ok(format!("Switched active build to {} (saves & shader cache untouched)", chosen.label))
    }

    /// Imports a newer or older engine build from a `.zip` package or standalone `larp*.exe`,
    /// archiving the previous `bin\larp-hurricane.exe` and keeping `data\`, `cache\`, `mods\`, and `.ini` intact.
    pub fn import_build_from_file(&mut self, picked: &Path) -> Result<String, String> {
        if !picked.is_file() {
            return Err(format!("File not found: {}", redact_user_path(&picked.display().to_string())));
        }
        let ext = picked.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let fname = picked.file_name().and_then(|n| n.to_str()).unwrap_or("build");
        let lower_name = fname.to_ascii_lowercase();
        let bin_dir = self.root_dir.join("bin");
        fs::create_dir_all(&bin_dir).map_err(|e| format!("Cannot create bin\\: {e}"))?;

        if ext == "exe" {
            if lower_name == "hurricane.exe" || lower_name == "khamcity.exe" || lower_name.contains("launcher") {
                return Err("Pick an engine binary (larp-hurricane.exe / larp.exe), not a launcher executable".to_owned());
            }
            if !is_valid_pe_file(picked) {
                return Err("Selected .exe is not a valid Windows executable".to_owned());
            }
            self.scan_builds();
            self.backup_live_binary_if_unique()?;
            let stem = sanitize_build_stem(picked.file_stem().and_then(|s| s.to_str()).unwrap_or("imported"));
            let archive_name = if stem.to_ascii_lowercase().starts_with("larp-hurricane.")
                || stem.to_ascii_lowercase().starts_with("larp-khamcity.")
                || stem.to_ascii_lowercase().starts_with("larp.")
            {
                format!("{stem}.exe")
            } else {
                format!("larp-hurricane.imported-{stem}.exe")
            };
            let archive_path = bin_dir.join(&archive_name);
            if !paths_same(picked, &archive_path) {
                let _ = fs::copy(picked, &archive_path);
            }
            fs::copy(picked, self.bin_larp_exe())
                .map_err(|e| format!("Failed installing bin\\larp-hurricane.exe (is the game closed?): {e}"))?;
            self.scan_builds();
            return Ok(format!("Imported {} cleanly (saves & shaders preserved)", friendly_build_label(&archive_name)));
        }

        if ext == "zip" {
            let stamp = unix_timestamp_secs();
            let stage = std::env::temp_dir().join(format!("hurricane-import-{}-{stamp}", std::process::id()));
            let _ = fs::remove_dir_all(&stage);
            fs::create_dir_all(&stage).map_err(|e| format!("Failed creating staging dir: {e}"))?;
            let res = (|| -> Result<String, String> {
                crate::zipio::extract_zip_to_dir(picked, &stage)
                    .map_err(|e| format!("Failed extracting zip: {e}"))?;
                let Some(found_exe) = find_engine_exe_in_dir(&stage, 3) else {
                    return Err("No bin\\larp-hurricane.exe or larp.exe found inside the selected .zip".to_owned());
                };
                if !is_valid_pe_file(&found_exe) {
                    return Err("Engine binary inside .zip is not a valid Windows executable".to_owned());
                }
                self.scan_builds();
                self.backup_live_binary_if_unique()?;
                let stem = sanitize_build_stem(picked.file_stem().and_then(|s| s.to_str()).unwrap_or("zip-build"));
                let archive_name = format!("larp-hurricane.{stem}.exe");
                let _ = fs::copy(&found_exe, bin_dir.join(&archive_name));
                fs::copy(&found_exe, self.bin_larp_exe())
                    .map_err(|e| format!("Failed updating bin\\larp-hurricane.exe (is the game closed?): {e}"))?;

                // Sync runtime DLLs & shader-replace beside the imported engine binary (never data/, cache/, mods/, *.ini!).
                let mut updated_extras = 0usize;
                if let Some(src_bin) = found_exe.parent() {
                    for sub in ["D3D12", "dlss", "fsr", "streamline", "shader-replace"] {
                        let s = src_bin.join(sub);
                        if s.is_dir() {
                            let d = bin_dir.join(sub);
                            let _ = fs::create_dir_all(&d);
                            if let Ok(n) = copy_dir_recursive(&s, &d) {
                                updated_extras += n;
                            }
                        }
                    }
                    updated_extras += sync_truekeys_dir(&src_bin.join("truekeys"), &bin_dir.join("truekeys"));
                    if let Ok(rd) = fs::read_dir(src_bin) {
                        for entry in rd.flatten() {
                            let p = entry.path();
                            if p.is_file()
                                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                                && let Some(name) = p.file_name()
                            {
                                if fs::copy(&p, bin_dir.join(name)).is_ok() {
                                    updated_extras += 1;
                                }
                            }
                        }
                    }
                }
                self.scan_builds();
                Ok(format!(
                    "Imported {stem} (+{updated_extras} runtime files) — saves, shaders & mods preserved"
                ))
            })();
            let _ = fs::remove_dir_all(&stage);
            return res;
        }

        Err("Unsupported file type — select a build .zip package or larp*.exe binary".to_owned())
    }

    /// Fast O(1) cache presence/size probe (`< 1 ms`, never walks 80k+ individual
    /// shader/blob files on startup).
    pub fn scan_cache(&mut self) {
        let cache = self.root_dir.join("cache");
        let pipe = cache.join("pipelines");
        let mut pipe_bytes = 0u64;
        for name in ["created-pipelines.bin", "created-shaders.bin", "warm-manifest-v1.bin", "warm-manifest.json"] {
            if let Ok(m) = fs::metadata(pipe.join(name)) {
                pipe_bytes = pipe_bytes.saturating_add(m.len());
            }
        }
        let pipe_has_any = pipe_bytes > 0
            || fs::read_dir(&pipe).ok().and_then(|mut rd| rd.next()).is_some();
        self.cache_pipelines_mb = if pipe_bytes > 0 {
            (pipe_bytes / (1024 * 1024)).max(1)
        } else if pipe_has_any {
            1
        } else {
            0
        };
        let shaders_has_any = fs::read_dir(cache.join("shaders"))
            .ok()
            .and_then(|mut rd| rd.next())
            .is_some();
        self.cache_shaders_mb = u64::from(shaders_has_any);
    }

    /// Safely clears `cache\pipelines` and `cache\shaders` ONLY (never touches
    /// `cache\dstorage`, saves, mods, or `.ini` configuration files).
    pub fn clear_shader_pipeline_cache(&mut self) -> Result<String, String> {
        let cache = self.root_dir.join("cache");
        let mut cleared = 0u32;
        for sub in ["pipelines", "shaders"] {
            let dir = cache.join(sub);
            if dir.is_dir() {
                fs::remove_dir_all(&dir)
                    .map_err(|e| format!("Failed clearing cache\\{sub} (is the game closed?): {e}"))?;
                cleared += 1;
            }
        }
        self.scan_cache();
        if cleared == 0 {
            Ok("Shader & pipeline cache is already empty".to_owned())
        } else {
            Ok("Cleared shader & pipeline cache cleanly (saves, dstorage & settings untouched)".to_owned())
        }
    }

    /// Scans common other-build save locations (sibling folders up to 2 levels
    /// deep beside this install, the game folder, `Downloads`, `Desktop`,
    /// `Documents`, `<drive>:\Games`, plus `%LOCALAPPDATA%` / `%APPDATA%` for
    /// larp, darner, vodka, and khamcity builds) and returns the newest non-empty
    /// save tree.
    pub fn auto_find_external_saves(&self) -> Option<SaveCandidate> {
        let own_canon = canonical_or_self(&self.saves_dir());
        let mut roots: Vec<(PathBuf, String)> = Vec::new();
        let mut seen_roots: Vec<PathBuf> = Vec::new();
        let mut push_root = |p: PathBuf, label: String| {
            if !p.is_dir() || paths_same(&p, &self.root_dir) {
                return;
            }
            if !seen_roots.iter().any(|existing| paths_same(existing, &p)) {
                seen_roots.push(p.clone());
                roots.push((p, label));
            }
        };

        // 1. %LOCALAPPDATA% & %APPDATA% standard larp / darner / vodka / khamcity data dirs
        for env_key in ["LOCALAPPDATA", "APPDATA"] {
            if let Ok(base) = std::env::var(env_key) {
                let bp = PathBuf::from(base);
                for app in ["larp", "Larp", "darner", "Darner", "vodka", "Vodka", "khamcity", "Khamcity"] {
                    let p = bp.join(app);
                    if p.is_dir() {
                        push_root(p, format!("{env_key}\\{app}"));
                    }
                }
            }
        }

        // 2. Parent directories to search up to 2 levels deep (fast, bounded, skips huge/backup trees)
        let mut search_parents: Vec<PathBuf> = Vec::new();
        let mut add_parent = |p: PathBuf| {
            if p.is_dir() && !search_parents.iter().any(|existing| paths_same(existing, &p)) {
                search_parents.push(p);
            }
        };
        if let Some(p) = self.root_dir.parent() {
            add_parent(p.to_path_buf());
        }
        if !self.game_dir.trim().is_empty()
            && let Some(p) = Path::new(self.game_dir.trim()).parent()
        {
            add_parent(p.to_path_buf());
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let up = PathBuf::from(profile);
            for sub in ["Downloads", "Desktop", "Documents"] {
                add_parent(up.join(sub));
            }
        }
        for drive in ["C", "D", "E", "F"] {
            add_parent(PathBuf::from(format!("{drive}:\\Games")));
        }

        for parent in search_parents {
            let Ok(rd1) = fs::read_dir(&parent) else { continue };
            for e1 in rd1.flatten() {
                let p1 = e1.path();
                if !p1.is_dir() || paths_same(&p1, &self.root_dir) {
                    continue;
                }
                let name1 = e1.file_name().to_string_lossy().into_owned();
                if should_skip_save_scan_dir(&name1) {
                    continue;
                }
                push_root(p1.clone(), name1.clone());

                // Depth 2: catches extracted archives like Downloads\larp-v1.3\Larp or D:\Games\Vice\Vodka
                let Ok(rd2) = fs::read_dir(&p1) else { continue };
                for e2 in rd2.flatten() {
                    let p2 = e2.path();
                    if !p2.is_dir() || paths_same(&p2, &self.root_dir) {
                        continue;
                    }
                    let name2 = e2.file_name().to_string_lossy().into_owned();
                    if should_skip_save_scan_dir(&name2) {
                        continue;
                    }
                    push_root(p2, format!("{name1}\\{name2}"));
                }
            }
        }

        let mut best: Option<SaveCandidate> = None;
        for (candidate_root, label) in roots {
            let Some(src) = resolve_auto_saves_source(&candidate_root) else {
                continue;
            };
            if paths_same(&src, &own_canon) {
                continue;
            }
            let (count, newest) = count_files_and_newest(&src);
            if count == 0 {
                continue;
            }
            let replace = match &best {
                None => true,
                Some(prev) => (newest, count) > (prev.newest, prev.file_count),
            };
            if replace {
                best = Some(SaveCandidate { source_dir: src, label, file_count: count, newest });
            }
        }
        best
    }

    /// Automatically imports saves from another build ONLY when Khamcity
    /// currently has zero saves (safe on first launch & after choosing game_dir).
    pub fn auto_snatch_if_empty(&mut self) -> Option<String> {
        self.scan_saves();
        if self.save_file_count > 0 {
            return None;
        }
        let found = self.auto_find_external_saves()?;
        let label = found.label.clone();
        let count = self.import_saves_resolved(&found.source_dir, None).ok()?;
        Some(format!("Auto-imported {count} save file(s) from {label}"))
    }

    /// Auto-scans for saves from other builds and imports the newest set.
    pub fn snatch_saves_auto(&mut self) -> Result<String, String> {
        let Some(found) = self.auto_find_external_saves() else {
            return Err("No other build saves found automatically — click Import Saves from Folder to browse".to_owned());
        };
        let label = found.label.clone();
        let count = self.import_saves_resolved(&found.source_dir, None)?;
        Ok(format!("Snatched {count} save file(s) from {label}"))
    }

    /// Imports saves from a user-chosen build folder, `data\`, `7952987A\`,
    /// `saves\`, `0009000000000001\`, or raw UUID save folder.
    pub fn import_saves_from(&mut self, picked: &Path) -> Result<String, String> {
        let Some((src, subpath)) = resolve_saves_source(picked) else {
            return Err(format!(
                "No game saves found under {} (pick a compatible build folder or a saves folder)",
                redact_user_path(&picked.display().to_string())
            ));
        };
        let label = picked
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| picked.display().to_string());
        let count = self.import_saves_resolved(&src, subpath)?;
        Ok(format!("Imported {count} save file(s) from {label}"))
    }

    fn import_saves_resolved(&mut self, src: &Path, subpath: Option<&str>) -> Result<usize, String> {
        let dst_root = self.saves_dir();
        let dst = match subpath {
            Some(rel) => dst_root.join(rel),
            None => dst_root.clone(),
        };
        if paths_same(src, &dst) || paths_same(src, &dst_root) {
            return Err("Selected folder is already Hurricane's own saves folder".to_owned());
        }
        let (src_count, _) = count_files_and_newest(src);
        if src_count == 0 {
            return Err(format!("No save files found inside {}", redact_user_path(&src.display().to_string())));
        }

        // Back up existing Khamcity saves first so nothing is ever lost.
        let existing_count = count_files_and_newest(&dst_root).0;
        if existing_count > 0 {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let backup = self.data_title_dir().join(format!("saves_backup_{stamp}"));
            copy_dir_recursive(&dst_root, &backup)
                .map_err(|e| format!("Failed backing up existing saves: {e}"))?;
        }

        fs::create_dir_all(&dst).map_err(|e| format!("Failed creating saves folder: {e}"))?;
        let copied = copy_dir_recursive(src, &dst).map_err(|e| format!("Failed copying saves: {e}"))?;
        self.scan_saves();
        Ok(copied)
    }

    pub fn scan_mods(&mut self) {
        self.mods.clear();
        let dir = self.mods_dir();
        self.has_vice_hook = dir.join("ViceHook.dll").is_file();
        self.has_script_hook_vi = dir.join("ScriptHookVI.dll").is_file();
        let manifest = crate::mods::load_manifest(&self.root_dir);
        let Ok(rd) = fs::read_dir(&dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = fname.to_ascii_lowercase();
            let (name, enabled) = if lower.ends_with(".asi") {
                (fname.to_owned(), true)
            } else if lower.ends_with(".asi.disabled") {
                (fname[..fname.len() - ".disabled".len()].to_owned(), false)
            } else {
                continue;
            };
            let required_deps = crate::mods::required_runtime_deps(&path);
            let missing_deps = required_deps
                .iter()
                .filter(|dep| {
                    crate::mods::runtime_dll_for_dep(dep)
                        .is_some_and(|dll| !dir.join(dll).is_file())
                })
                .cloned()
                .collect();
            let version = manifest
                .iter()
                .find(|r| r.primary_file.eq_ignore_ascii_case(&name))
                .map(|r| r.version.clone())
                .filter(|v| !v.is_empty() && v != "local");
            self.mods.push(ModEntry {
                name,
                path,
                enabled,
                required_deps,
                missing_deps,
                version,
            });
        }
        self.mods.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    }

    /// Deduplicated list of missing runtime dependency IDs (`"vicehook"`, `"scripthookvi"`)
    /// detected across all installed `.asi` mods via PE32+ import table inspection.
    pub fn missing_mod_deps(&self) -> Vec<String> {
        let mut out = Vec::new();
        for m in &self.mods {
            for dep in &m.missing_deps {
                if !out.iter().any(|d: &String| d.eq_ignore_ascii_case(dep)) {
                    out.push(dep.clone());
                }
            }
        }
        out
    }

    pub fn toggle_mod(&mut self, index: usize) -> Result<String, String> {
        let Some(entry) = self.mods.get_mut(index) else {
            return Err("Mod not found".to_owned());
        };
        let parent = entry.path.parent().unwrap_or_else(|| Path::new("."));
        let next_path = if entry.enabled {
            parent.join(format!("{}.disabled", entry.name))
        } else {
            parent.join(&entry.name)
        };
        fs::rename(&entry.path, &next_path).map_err(|e| format!("Failed toggling {}: {e}", entry.name))?;
        entry.path = next_path;
        entry.enabled = !entry.enabled;
        Ok(format!("{} {}", entry.name, if entry.enabled { "enabled" } else { "disabled" }))
    }

    pub fn save_all(&self) -> Result<(), String> {
        if !self.game_dir.trim().is_empty() {
            fs::write(self.root_dir.join("game-dir.txt"), format!("{}\r\n", self.game_dir.trim()))
                .map_err(|e| format!("Failed saving game-dir.txt: {e}"))?;
        }

        // options.ini (preserve comments)
        let opts_path = self.root_dir.join("options.ini");
        let mut opts_text = fs::read_to_string(&opts_path).unwrap_or_else(|_| {
            "; Hurricane launch options\r\nframe_rate = default\r\nstream_budget = default\r\n".to_owned()
        });
        opts_text = ini_upsert(&opts_text, None, "frame_rate", &self.frame_rate);
        opts_text = ini_upsert(&opts_text, None, "stream_budget", &self.stream_budget);
        fs::write(&opts_path, opts_text).map_err(|e| format!("Failed saving options.ini: {e}"))?;

        // data/7952987A/menu_style.ini
        let data_dir = self.data_title_dir();
        let _ = fs::create_dir_all(&data_dir);
        let menu_path = data_dir.join("menu_style.ini");
        let mut menu_text = fs::read_to_string(&menu_path).unwrap_or_default();
        menu_text = ini_upsert(&menu_text, None, "console", &self.console);
        menu_text = ini_upsert(&menu_text, None, "display_mode", &self.display_mode);
        menu_text = ini_upsert(&menu_text, None, "fg_backend", &self.fg_backend);
        menu_text = ini_upsert(&menu_text, None, "mfg_unlocker", if self.mfg_unlocker { "1" } else { "0" });
        menu_text = ini_upsert(&menu_text, None, "perf_overlay", &self.perf_overlay);
        fs::write(&menu_path, menu_text).map_err(|e| format!("Failed saving menu_style.ini: {e}"))?;

        // data/7952987A/settings.ini (only update existing keys cleanly if file exists, or create [picture])
        let set_path = data_dir.join("settings.ini");
        let mut set_text = fs::read_to_string(&set_path).unwrap_or_else(|_| "[picture]\r\n".to_owned());
        set_text = ini_upsert(&set_text, Some("picture"), "resolution", &self.resolution);
        set_text = ini_upsert(&set_text, Some("picture"), "frame_rate", &self.frame_rate);
        set_text = ini_upsert(&set_text, Some("picture"), "upscaler", &self.upscaler);
        set_text = ini_upsert(&set_text, Some("picture"), "upscaler_mode", &self.upscaler_mode);
        // With Upscaler = Off, set scaling_mode = 1/1 so the title's own TAA2 renders and
        // resolves at full 100% native resolution (#5288) instead of the blurry 2/3 Series X stretch.
        let scaling_mode = if self.upscaler == "off" { "1/1" } else { "default" };
        set_text = ini_upsert(&set_text, Some("picture"), "scaling_mode", scaling_mode);
        set_text = ini_upsert(&set_text, Some("picture"), "frame_generation", &self.frame_generation);
        if self.is_amd_host {
            // Upgrade stale NVIDIA/legacy `frame_generator` values (`mvfg`/`dlss`)
            // to `auto`, while preserving `auto`, `xess`, `fsr`, or `dittosr`.
            if self.frame_generation != "off" {
                let cur_fg_gen = ini_get(&set_text, "frame_generator")
                    .map(|v| v.trim().to_ascii_lowercase());
                if matches!(cur_fg_gen.as_deref(), Some("mvfg") | Some("dlss")) {
                    set_text = ini_upsert(&set_text, Some("picture"), "frame_generator", "auto");
                }
            }
            set_text = ini_upsert(
                &set_text,
                Some("picture"),
                "reflex",
                if self.amd_anti_lag2 { "on" } else { "off" },
            );
        } else {
            set_text = ini_upsert(
                &set_text,
                Some("picture"),
                "ray_reconstruction",
                if self.ray_reconstruction { "on" } else { "off" },
            );
        }
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "depth_of_field",
            if self.depth_of_field { "on" } else { "off" },
        );
        if self.ultrawide_virtual_hud {
            set_text = ini_upsert(&set_text, Some("picture"), "hud_placement", "screen edges");
        } else if ini_get(&set_text, "hud_placement").is_some_and(|v| v.trim().eq_ignore_ascii_case("screen edges")) {
            set_text = ini_upsert(&set_text, Some("picture"), "hud_placement", "centered");
        }
        set_text = ini_upsert(&set_text, Some("layer"), "audio_buffer", &self.audio_buffer);
        set_text = ini_upsert(&set_text, Some("picture"), "hdr", if self.hdr { "on" } else { "off" });
        set_text = ini_upsert(&set_text, Some("picture"), "ped_density", &self.ped_density);
        set_text = ini_upsert(&set_text, Some("picture"), "vehicle_density", &self.vehicle_density);
        fs::write(&set_path, set_text).map_err(|e| format!("Failed saving settings.ini: {e}"))?;

        // hurricane.ini (launcher-managed engine flags)
        let kham_text = format!(
            "; Hurricane Launcher settings\r\n\
             profile = {}\r\n\
             graphics_mode = {}\r\n\
             graphics_preset = {}\r\n\
             truekeys = {}\r\n\
             skip_intro = {}\r\n\
             advanced_info = {}\r\n\
             capture_mode = {}\r\n\
             reflex_sleep_off = {}\r\n\
             preload_threads = {}\r\n\
             feed_direct = {}\r\n\
             shader_suite = {}\r\n\
             async_compute_mode = {}\r\n\
             kept_mips_mb = {}\r\n\
             ultrawide_virtual_hud = {}\r\n\
             audio_force_stereo = {}\r\n\
             diagnostics_mode = {}\r\n\
             dred_mode = {}\r\n\
             pgo_gen_mode = {}\r\n\
             fps_cap_migrated_v88 = {}\r\n\
             fps_cap_migrated_v89 = {}\r\n\
             perf_overlay_migrated_v94 = {}\r\n\
             graphics_reset_migrated_v97 = {}\r\n",
            self.profile.as_ini(),
            self.graphics_mode.as_ini(),
            self.graphics_preset.as_ini(),
            b01(self.truekeys_enabled),
            b01(self.skip_intro),
            b01(self.advanced_info),
            b01(self.capture_mode),
            b01(self.reflex_sleep_off),
            self.preload_threads,
            b01(self.feed_direct),
            b01(self.shader_suite),
            b01(self.async_compute_mode),
            self.kept_mips_override,
            b01(self.ultrawide_virtual_hud),
            b01(self.audio_force_stereo),
            b01(self.diagnostics_mode),
            b01(self.dred_mode),
            b01(self.pgo_gen_mode),
            b01(self.fps_cap_migrated_v88),
            b01(self.fps_cap_migrated_v89),
            b01(self.perf_overlay_migrated_v94),
            b01(self.graphics_reset_migrated_v97),
        );
        fs::write(self.root_dir.join("hurricane.ini"), kham_text)
            .map_err(|e| format!("Failed saving hurricane.ini: {e}"))?;
        Ok(())
    }

    /// Value to pass in `LARP_KEPT_MIPS_MB`, or `None` when `auto` on Balanced /
    /// LowVram so `larp-gpu::mips` dynamically scales to the live DXGI budget.
    pub fn launch_kept_mips_mb(&self, hw: &HardwareInfo) -> Option<u32> {
        if let Ok(v) = self.kept_mips_override.parse::<u32>() {
            return Some(v);
        }
        let tier = self.profile.resolved(hw);
        match tier {
            crate::hw::RigTier::Enthusiast if !(hw.is_amd_strix_halo() && hw.vram_mb < 18_000) => {
                Some(compute_tuning(tier, hw).kept_mips_mb)
            }
            _ => None,
        }
    }

    pub fn ultrawide_virtual_hud_supported(&self, hw: &HardwareInfo) -> bool {
        matches!(self.effective_resolution_for(hw), (3440, 1440) | (5120, 1440))
    }

    pub fn ultrawide_virtual_hud_active(&self, hw: &HardwareInfo) -> bool {
        self.ultrawide_virtual_hud && self.console == "series-x" && self.ultrawide_virtual_hud_supported(hw)
    }

    /// Startup shader-compiler thread count for a preset (`"low" | "medium" | "high" | "max"`).
    /// Mirrors `larp-gpu::pipeline::make`: caps RDNA4 AMD at 4 threads, other discrete AMD at
    /// 8 threads, and Strix Halo UMA APUs up to 24 threads when OS RAM is sufficient (≥28 GiB
    /// OS RAM / ≥60–96 GiB unified), while keeping physical RAM caps (4T ≤16 GB, 6T ≤24 GB,
    /// 12T ≤32 GB, 16T ≤64 GB, 24T >64 GB).
    pub fn preload_threads_for(mode: &str, hw: &HardwareInfo) -> u32 {
        let t = hw.cpu_threads.max(2);
        let is_amd = hw.vendor == GpuVendor::Amd;
        let rdna4 = is_amd_rdna4(hw);
        let strix_halo = !rdna4 && hw.is_amd_strix_halo();
        let amd_cap = if rdna4 {
            4
        } else if strix_halo {
            strix_halo_preload_cap(hw.ram_gb, hw.vram_mb)
        } else {
            8
        };
        let mem_cap = if strix_halo { amd_cap } else { preload_memory_cap(hw.ram_gb) };
        match mode {
            "low" => (t / 4).clamp(1, 4).min(if is_amd { amd_cap } else { mem_cap }),
            "high" => (t * 3 / 4).clamp(2, if is_amd { amd_cap } else { 16 }).min(mem_cap),
            "max" => t.clamp(2, if is_amd { amd_cap } else { 24 }).min(mem_cap),
            _ => {
                if strix_halo {
                    (t * 3 / 4).clamp(2, amd_cap).min(mem_cap)
                } else {
                    let base = t.clamp(2, 24).min(mem_cap);
                    if is_amd { base.min(amd_cap) } else { base }
                }
            }
        }
    }

    pub fn effective_preload_threads(&self, hw: &HardwareInfo) -> u32 {
        Self::preload_threads_for(&self.preload_threads, hw)
    }

    pub fn preload_threads_label(&self, hw: &HardwareInfo) -> String {
        let n = self.effective_preload_threads(hw);
        match self.preload_threads.as_str() {
            "low" => format!("Quiet / Laptop ({n}T)"),
            "high" => format!("Fast · Hotter ({n}T)"),
            "max" => format!("Maximum · Very Hot ({n}T)"),
            _ => format!("Auto · Fast & Safe ({n}T)"),
        }
    }

    pub fn effective_resolution_for(&self, hw: &HardwareInfo) -> (u32, u32) {
        if let Some(pair) = parse_res_pair(&self.resolution) {
            return pair;
        }
        let (dw, dh) = (hw.monitor_w.max(640), hw.monitor_h.max(480));
        let ultrawide = dw * 9 > dh * 17;
        if self.console == "series-s" {
            if !ultrawide && dw >= 1920 && dh >= 1080 { (1920, 1080) } else { (dw, dh) }
        } else if !ultrawide && dw >= 3840 && dh >= 2160 {
            (3840, 2160)
        } else {
            (dw, dh)
        }
    }

    /// Returns the launch env var (`LARP_RESOLUTION` or `LARP_ULTRAWIDE=1`) needed for
    /// `bin\larp-hurricane.exe`'s built-in `larp-ultrawide` patcher, which starts in
    /// `main.rs` BEFORE `settings.ini` is loaded. Returns `None` for standard 16:9 title
    /// sizes or when an enabled external ultrawide mod is already present in `Larp\mods\`.
    pub fn ultrawide_launch_env(&self, hw: &HardwareInfo) -> Option<(&'static str, String)> {
        if self
            .mods
            .iter()
            .any(|m| m.enabled && m.name.to_ascii_lowercase().contains("ultrawide"))
        {
            return None;
        }
        let (w, h) = self.effective_resolution_for(hw);
        const TITLE_16_9: [(u32, u32); 5] = [
            (3840, 2160),
            (2560, 1440),
            (1920, 1080),
            (1664, 936),
            (1280, 720),
        ];
        if TITLE_16_9.contains(&(w, h)) {
            return None;
        }
        const UNLISTED_ENGINE_PRESETS: [(u32, u32); 6] = [
            (3840, 2400),
            (3440, 1440),
            (2560, 1600),
            (1920, 1200),
            (1680, 1050),
            (1280, 800),
        ];
        if UNLISTED_ENGINE_PRESETS.contains(&(w, h)) {
            Some(("LARP_RESOLUTION", format!("{w}x{h}")))
        } else {
            Some(("LARP_ULTRAWIDE", "1".to_owned()))
        }
    }

    pub fn resolution_exceeds_monitor(&self, hw: &HardwareInfo) -> bool {
        let (w, h) = self.effective_resolution_for(hw);
        w > hw.monitor_w || h > hw.monitor_h
    }

    pub fn resolution_display_label(&self, hw: &HardwareInfo) -> String {
        if self.resolution.eq_ignore_ascii_case("default") {
            let (w, h) = self.effective_resolution_for(hw);
            format!("Auto ({w}×{h} · Your Display)")
        } else if let Some((w, h)) = parse_res_pair(&self.resolution) {
            if w == hw.monitor_w && h == hw.monitor_h {
                format!("{w}×{h} (Native)")
            } else {
                format!("{w}×{h}")
            }
        } else {
            self.resolution.clone()
        }
    }

    pub(crate) fn borderless_composed_env(&self) -> &'static str {
        if self.capture_mode { "1" } else { "0" }
    }

    pub(crate) fn thin_priority_env(&self) -> Option<&'static str> {
        self.capture_mode.then_some("normal-unthrottled")
    }

    /// Spawns `bin\larp-hurricane.exe` with the exact tuned Hurricane environment and logs to `logs\play.log`.
    /// Returns `(Child, swapped_pgo_binary)` so the watcher restores `larp-hurricane.exe` when PGO-Gen ends.
    pub fn spawn_game(&self, hw: &HardwareInfo) -> Result<(Child, bool), String> {
        self.save_all()?;
        if !self.game_dir_valid() {
            return Err(format!(
                "Game executable not found at {}",
                redact_user_path(&self.title_exe().display().to_string())
            ));
        }
        let live_exe = self.bin_larp_exe();
        let pgo_src = self.pgo_gen_exe();
        let pgo_bak = self.pgo_saved_exe();
        let mut swapped_pgo = false;

        if self.pgo_gen_mode {
            if !pgo_src.is_file() {
                return Err(format!("Missing PGO binary: {}", redact_user_path(&pgo_src.display().to_string())));
            }
            if !pgo_bak.is_file() {
                if !live_exe.is_file() {
                    return Err(format!("Missing binary: {}", redact_user_path(&live_exe.display().to_string())));
                }
                fs::rename(&live_exe, &pgo_bak).map_err(|e| format!("PGO backup swap failed: {e}"))?;
            }
            fs::copy(&pgo_src, &live_exe).map_err(|e| format!("PGO copy failed: {e}"))?;
            swapped_pgo = true;
        } else {
            if pgo_bak.is_file() {
                let _ = fs::remove_file(&live_exe);
                let _ = fs::rename(&pgo_bak, &live_exe);
            }
            if !live_exe.is_file() {
                return Err(format!("Missing engine binary: {}", redact_user_path(&live_exe.display().to_string())));
            }
        }

        let cache_dir = self.root_dir.join("cache");
        let data_dir = self.root_dir.join("data");
        let logs_dir = self.logs_dir();
        let _ = fs::create_dir_all(&cache_dir);
        let _ = fs::create_dir_all(&data_dir);
        let _ = fs::create_dir_all(&logs_dir);

        let log_path = logs_dir.join("play.log");
        let stdout_file = File::create(&log_path).map_err(|e| format!("Cannot create play.log: {e}"))?;
        let stderr_file = stdout_file.try_clone().map_err(|e| format!("Cannot clone play.log handle: {e}"))?;

        let tier = self.profile.resolved(hw);
        let plan = compute_tuning(tier, hw);
        let kept_mips = self.launch_kept_mips_mb(hw);
        let bin_dir = self.root_dir.join("bin");

        let mut cmd = Command::new(&live_exe);
        cmd.current_dir(&self.root_dir);
        // Strip inherited LARP_* so launch behavior is 100% deterministic, while
        // forwarding the explicit upscaler A/B test env vars when set in the shell.
        for (k, _) in std::env::vars() {
            if k.starts_with("LARP_") && !is_inherited_env_allowed(&k) {
                cmd.env_remove(k);
            }
        }

        let is_nvidia = hw.vendor == GpuVendor::Nvidia;
        let is_amd = hw.vendor == GpuVendor::Amd;

        cmd.env("LARP_CACHE_DIR", &cache_dir)
            .env("LARP_DATA_DIR", &data_dir)
            // Leave LARP_FRAME_RATE unset (saved to settings.ini instead) so F10 -> Frames ->
            // Frame-rate cap stays unlocked and applies live without restarting (#3563).
            .env("LARP_FSR_PATH", bin_dir.join("fsr"))
            .env("LARP_DISPLAY_MODE", &self.display_mode)
            // In Capture Mode, keep borderless 1 px short (`LARP_BORDERLESS_COMPOSED=1`,
            // with focus-gated `HWND_TOPMOST` hiding the taskbar) so Streamline DLSS Frame Gen
            // stays in DWM Composed Flip instead of Direct Flip, preventing frozen/black/20fps
            // Discord Screen Share and OBS capture (#1765/#2121). When Capture Mode is off,
            // keep exact borderless (`0`) for hardware Independent Flip / lowest latency.
            .env("LARP_BORDERLESS_COMPOSED", self.borderless_composed_env())
            .env("LARP_CAPTURE_MODE", if self.capture_mode { "1" } else { "0" })
            .env("LARP_TRUEKEYS", if self.truekeys_enabled { "1" } else { "0" })
            // Leave LARP_PROMPTS unset so larp defaults to `auto` with live controller <-> M&K
            // prompt switching AND keeps F10 -> Controls -> Button icons unlocked for live edits.
            // On AMD (amdxc64 blob loads take 6–10 ms), use a tighter 4 ms per-frame
            // pipeline wait budget so new area PSOs compile asynchronously on workers
            // instead of stalling the draw thread; NVIDIA keeps 8 ms.
            .env("LARP_PIPELINE_WAIT_MS", if is_nvidia { "8" } else { "4" })
            // Leave LARP_AUDIO_LOCK unset so Legend's AutoSmallRings policy locks small
            // non-cached DMA rings (<=4 MiB, capped at 64/128 MiB) without pinning 1 GiB RAM.
            // Keep XMA audio decoder at +2 HIGHEST (or +1 in Capture Mode so Discord/OBS
            // capture & audio encoder threads never starve on Windows).
            .env("LARP_XMA_PRIORITY", if self.capture_mode { "1" } else { "2" })
            .env("LARP_DESCRIPTOR_STRIPES", plan.descriptor_stripes.to_string())
            .env("LARP_DSTORAGE_STAGING_MB", plan.dstorage_staging_mb.to_string())
            // Leave LARP_DSTORAGE_WORKERS unset so hybrid Intel CPUs pin decompression 100%
            // to E-cores (pinned_bg=true) and homogeneous AMD CPUs auto-scale cleanly by RAM/cores.
            .env("LARP_TEXTURE_AT_CACHE", "1")
            .env("LARP_COPY_MEMO", "1")
            .env("LARP_RECORD_PRIORITY", if self.capture_mode { "0" } else { "1" })
            .env("LARP_FEED_DIRECT", if self.feed_direct { "1" } else { "0" })
            .env("LARP_DEFER_LISTS", "1");
        // In Capture Mode, drop deferred-list workers (`LARP_THIN_PRIORITY`) to
        // `normal-unthrottled` so Discord Screen Share / OBS encoders get clean
        // CPU scheduling headroom without Windows 11 EcoQoS throttling/parking
        // the translators onto E-cores. When off, leave unset so `thin.rs` uses
        // adaptive `demand_above_normal`.
        if let Some(prio) = self.thin_priority_env() {
            cmd.env("LARP_THIN_PRIORITY", prio);
        }

        if let Some(mb) = kept_mips {
            cmd.env("LARP_KEPT_MIPS_MB", mb.to_string());
        }
        if self.ultrawide_virtual_hud_active(hw) {
            cmd.env("LARP_EXPERIMENTAL_VIRTUAL_HUD", "1");
        }
        // Pass Larp\mods\ explicitly because bin\larp-hurricane.exe's mods loader checks
        // LARP_MODS_DIR and bin\mods\ (not ..\mods\).
        if self.mods_dir().is_dir() {
            cmd.env("LARP_MODS_DIR", self.mods_dir());
        }
        // Built-in larp-ultrawide runs in main.rs BEFORE settings.ini is loaded, so non-16:9
        // resolutions must be signalled via LARP_RESOLUTION (for unlisted engine presets like
        // 3440x1440 / 16:10) or LARP_ULTRAWIDE=1 (for 5120x1440 / 3840x1600 / 2560x1080 / etc.).
        if let Some((k, v)) = self.ultrawide_launch_env(hw) {
            cmd.env(k, v);
        }

        // Leave LARP_PRELOAD_THREADS unset on default ("medium" / Auto) so larp-gpu's own
        // RAM + CPU + RDNA4 auto-scaler runs (12T on 32 GB NVIDIA, 16T on 64 GB NVIDIA,
        // 8T on RDNA2/3 AMD, safe 4T on RDNA4 AMD and 16 GB PCs). Only pass an explicit
        // override when the user selects Quiet, Fast, or Maximum.
        if self.preload_threads != "medium" {
            cmd.env("LARP_PRELOAD_THREADS", self.effective_preload_threads(hw).to_string());
        }

        // Leave LARP_NO_TEARING unset even in capture_mode so DXGI ALLOW_TEARING stays
        // enabled for VRR/G-SYNC (capture_mode selects DWM Composed Flip via
        // LARP_BORDERLESS_COMPOSED=1 plus `normal-unthrottled` workers for Discord/OBS).

        if is_nvidia {
            // Streamline manages Reflex pre-tick sleep pacing automatically on v0.7.7+
            // (`LARP_REFLEX_SLEEP` is no longer read by the engine; `reflex_sleep_off`
            // is kept in `hurricane.ini` only for backwards-compatible config loading).
            cmd.env("LARP_DLSS_PATH", bin_dir.join("dlss"))
                .env("LARP_STREAMLINE_DIR", bin_dir.join("streamline"));
        } else if is_amd {
            let anti_lag = if self.amd_anti_lag2 { "1" } else { "0" };
            cmd.env("LARP_ANTI_LAG", anti_lag)
                .env("LARP_ANTILAG2", anti_lag);
        }

        let xess_dir = bin_dir.join("xess");
        if xess_dir.join("libxess.dll").is_file() {
            cmd.env("LARP_XESS_PATH", &xess_dir);
        }
        // Leave LARP_HOST_FLOAT unset so larp-shader uses v0.7.7's verified per-profile
        // translation manifest table instead of falling back to custom cold re-translation.
        if is_nvidia && self.mfg_unlocker {
            cmd.env("LARP_MFG_UNLOCKER", "1");
        }
        // Leave LARP_RR unset (saved to settings.ini instead) so F10 -> Upscaling ->
        // Ray reconstruction stays unlocked.
        if self.hdr {
            cmd.env("LARP_HDR", "1");
        }
        if self.perf_overlay != "0" {
            cmd.env("LARP_PERF_OVERLAY", &self.perf_overlay);
        }
        if self.audio_force_stereo {
            cmd.env("LARP_AUDIO_FORCE_STEREO", "1");
        }
        if self.diagnostics_mode {
            cmd.env("LARP_CARD_TIMES", "1")
                .env("LARP_SUBMIT_STATS", "1");
        }
        if self.dred_mode {
            cmd.env("LARP_D3D12_DRED", "1");
        }
        // Leave `LARP_ASYNC_COMPUTE` unset when false so `queues.rs` keeps its
        // upstream default (ON) without regressing existing `hurricane.ini` files.
        if self.async_compute_mode {
            cmd.env("LARP_ASYNC_COMPUTE", "1");
        }
        if self.pgo_gen_mode {
            let pgo_dir = self.root_dir.join("pgo-data");
            let _ = fs::create_dir_all(&pgo_dir);
            cmd.env("LLVM_PROFILE_FILE", pgo_dir.join("larp-game-%m-%p.profraw"));
        }

        cmd.arg("run").arg(self.title_exe()).arg("--execute");
        if self.console == "series-s" {
            cmd.args(["--console", "series-s"]);
        }
        let budget = if self.stream_budget != "default" {
            Some(self.stream_budget.clone())
        } else {
            plan.stream_budget_hint_mb.map(|m| m.to_string())
        };
        if let Some(mb) = budget {
            cmd.args(["--stream-budget", &mb]);
        }
        cmd.arg("--");
        if self.skip_intro {
            cmd.arg("-skipToIIS");
        }

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file))
            .creation_flags(CREATE_NO_WINDOW);

        match cmd.spawn() {
            Ok(child) => Ok((child, swapped_pgo)),
            Err(e) => {
                if swapped_pgo && pgo_bak.is_file() {
                    let _ = fs::remove_file(&live_exe);
                    let _ = fs::rename(&pgo_bak, &live_exe);
                }
                Err(format!("Failed to launch Hurricane engine: {e}"))
            }
        }
    }
}

pub fn restore_pgo_binary(root_dir: &Path) {
    let preferred = root_dir.join("bin").join("larp-hurricane.exe");
    let live_exe = if preferred.is_file() || !root_dir.join("bin").join("larp.exe").is_file() {
        preferred
    } else {
        root_dir.join("bin").join("larp.exe")
    };
    let pgo_bak = root_dir.join("bin").join("larp.pgo-saved.exe");
    if pgo_bak.is_file() {
        let _ = fs::remove_file(&live_exe);
        let _ = fs::rename(&pgo_bak, &live_exe);
    }
}

/// Masks Windows account usernames in paths displayed in the UI or status banners
/// (`C:\Users\RealName\Desktop\Game` -> `C:\Users\<user>\Desktop\Game`) so streamers
/// and screenshots never accidentally reveal personal Windows usernames.
pub fn redact_user_path(input: &str) -> String {
    let profile = std::env::var("USERPROFILE").ok();
    redact_user_path_with(input, profile.as_deref())
}

fn redact_user_path_with(input: &str, userprofile: Option<&str>) -> String {
    let mut out = input.to_owned();
    if let Some(raw) = userprofile {
        let trimmed = raw.trim().trim_end_matches(['\\', '/']);
        if let Some(sep) = trimmed.rfind(['\\', '/']) {
            let masked = format!("{}<user>", &trimmed[..=sep]);
            out = replace_path_prefix_icase(&out, trimmed, &masked);
        }
    }
    mask_users_drive_segments(&out)
}

fn replace_path_prefix_icase(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || haystack.len() < needle.len() {
        return haystack.to_owned();
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0usize;
    let mut last = 0usize;
    while i + nb.len() <= hb.len() {
        if hb[i..i + nb.len()].eq_ignore_ascii_case(nb) {
            let next_ok = hb.get(i + nb.len()).is_none_or(|&b| matches!(b, b'\\' | b'/' | b' ' | b'"' | b'\''));
            if next_ok {
                out.push_str(&haystack[last..i]);
                out.push_str(replacement);
                i += nb.len();
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if last == 0 {
        return haystack.to_owned();
    }
    out.push_str(&haystack[last..]);
    out
}

fn mask_users_drive_segments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut i = 0usize;
    while i + 7 <= bytes.len() {
        let sep_before = bytes[i] == b'\\' || bytes[i] == b'/';
        let sep_after = bytes[i + 6] == b'\\' || bytes[i + 6] == b'/';
        let has_drive = i >= 2 && bytes[i - 1] == b':' && bytes[i - 2].is_ascii_alphabetic();
        if has_drive && sep_before && sep_after && bytes[i + 1..i + 6].eq_ignore_ascii_case(b"users") {
            let name_start = i + 7;
            let mut name_end = name_start;
            while name_end < bytes.len() && !matches!(bytes[name_end], b'\\' | b'/' | b'\r' | b'\n' | b'"' | b'\'') {
                name_end += 1;
            }
            let seg = &input[name_start..name_end];
            if !seg.is_empty() && seg != "<user>" && seg != "Public" && seg != "Default" {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[last..name_start]);
                buf.push_str("<user>");
                last = name_end;
                i = name_end;
                continue;
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[last..]);
            buf
        }
        None => input.to_owned(),
    }
}

fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn paths_same(a: &Path, b: &Path) -> bool {
    let ca = canonical_or_self(a).to_string_lossy().to_ascii_lowercase();
    let cb = canonical_or_self(b).to_string_lossy().to_ascii_lowercase();
    ca.trim_end_matches(['\\', '/']) == cb.trim_end_matches(['\\', '/'])
}

fn should_skip_save_scan_dir(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.starts_with('.')
        || low.contains("backup")
        || matches!(
            low.as_str(),
            "game"
                | "cache"
                | "logs"
                | "mods"
                | "bin"
                | "shaders"
                | "pipelines"
                | "target"
                | "node_modules"
                | "my games"
                | "saved games"
                | "$recycle.bin"
                | "system volume information"
        )
}

fn is_hex_user_dir(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn has_title_save_leaf_files(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        entry.path().is_file() && (name.starts_with("sarc") || name.starts_with("player~"))
    })
}

fn has_title_save_tree(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|entry| {
        let child = entry.path();
        if !child.is_dir() {
            return false;
        }
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if !is_hex_user_dir(&name) {
            return false;
        }
        let title_uuid = child.join(SAVE_TITLE_UUID);
        if title_uuid.is_dir() && count_files_and_newest(&title_uuid).0 > 0 {
            return true;
        }
        name.eq_ignore_ascii_case(SAVE_USER_DIR)
            && count_files_and_newest(&child).0 > 0
            && (title_uuid.is_dir() || has_title_save_leaf_files(&child))
    })
}

/// Resolves an auto-discovered candidate root into its validated `7952987A` saves root,
/// refusing unrelated game `Saves` folders (e.g., `My Games\Fallout4\Saves`).
pub fn resolve_auto_saves_source(candidate_root: &Path) -> Option<PathBuf> {
    if !candidate_root.is_dir() {
        return None;
    }
    let nested = [
        candidate_root.join("data").join(TITLE_ID).join("saves"),
        candidate_root.join(TITLE_ID).join("saves"),
        candidate_root.join("saves"),
    ];
    nested.into_iter().find(|cand| has_title_save_tree(cand))
}

/// Resolves any user-selected folder into `(source_dir, optional_target_subpath)`
/// so builds using `<root>\data\7952987A\saves`, `<root>\7952987A\saves`, `<root>\saves`,
/// `<user_id>`, or raw `SARC*` / `Player~*` folders all import cleanly into `data\7952987A\saves\`.
pub fn resolve_saves_source(picked: &Path) -> Option<(PathBuf, Option<&'static str>)> {
    if !picked.is_dir() {
        return None;
    }
    let nested = [
        picked.join("data").join(TITLE_ID).join("saves"),
        picked.join(TITLE_ID).join("saves"),
        picked.join("saves"),
    ];
    for cand in nested {
        if has_title_save_tree(&cand) {
            return Some((cand, None));
        }
    }
    if picked.join(SAVE_USER_DIR).is_dir() && count_files_and_newest(picked).0 > 0 {
        return Some((picked.to_path_buf(), None));
    }
    if picked.join(SAVE_TITLE_UUID).is_dir() && count_files_and_newest(picked).0 > 0 {
        return Some((picked.to_path_buf(), Some(SAVE_USER_DIR)));
    }
    // Check if the user selected the deepest UUID folder containing SARC*/Player~* files.
    if has_title_save_leaf_files(picked) {
        return Some((picked.to_path_buf(), Some("0009000000000001\\00000000-0000-0000-0000-00007952987a")));
    }
    None
}

const MAX_SAVE_DIR_DEPTH: usize = 32;

fn count_files_and_newest(dir: &Path) -> (usize, SystemTime) {
    count_files_and_newest_inner(dir, 0)
}

fn count_files_and_newest_inner(dir: &Path, depth: usize) -> (usize, SystemTime) {
    if depth > MAX_SAVE_DIR_DEPTH {
        return (0, UNIX_EPOCH);
    }
    let mut count = 0usize;
    let mut newest = UNIX_EPOCH;
    let Ok(rd) = fs::read_dir(dir) else {
        return (0, UNIX_EPOCH);
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            let (c, t) = count_files_and_newest_inner(&path, depth + 1);
            count += c;
            if t > newest {
                newest = t;
            }
        } else if ft.is_file() {
            count += 1;
            if let Ok(meta) = entry.metadata()
                && let Ok(m) = meta.modified()
                && m > newest
            {
                newest = m;
            }
        }
    }
    (count, newest)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<usize> {
    copy_dir_recursive_inner(src, dst, 0)
}

fn copy_dir_recursive_inner(src: &Path, dst: &Path, depth: usize) -> std::io::Result<usize> {
    if depth > MAX_SAVE_DIR_DEPTH {
        return Ok(0);
    }
    fs::create_dir_all(dst)?;
    let mut copied = 0usize;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if ft.is_dir() {
            copied += copy_dir_recursive_inner(&sp, &dp, depth + 1)?;
        } else if ft.is_file() {
            fs::copy(&sp, &dp)?;
            copied += 1;
        }
    }
    Ok(copied)
}

fn read_text_no_bom(path: &Path) -> String {
    let raw = fs::read_to_string(path).unwrap_or_default();
    raw.strip_prefix('\u{FEFF}').unwrap_or(&raw).to_owned()
}

fn b01(v: bool) -> &'static str {
    if v { "1" } else { "0" }
}

pub const DENSITY_CHOICES: &[&str] = &["0%", "25%", "50%", "75%", "100%", "125%", "150%", "200%"];

fn pick_density(val: Option<&str>) -> String {
    let Some(v) = val else {
        return "100%".to_owned();
    };
    let t = v.trim();
    if t.eq_ignore_ascii_case("default") {
        return "100%".to_owned();
    }
    for &c in DENSITY_CHOICES {
        if t.eq_ignore_ascii_case(c) {
            return c.to_owned();
        }
    }
    if let Ok(f) = t.parse::<f64>() {
        let pct = format!("{}%", (f * 100.0).round() as i64);
        for &c in DENSITY_CHOICES {
            if pct == c {
                return c.to_owned();
            }
        }
    }
    "100%".to_owned()
}

fn pick_one(val: Option<&str>, allowed: &[&str], fallback: &str) -> String {
    if let Some(v) = val {
        let low = v.trim().to_ascii_lowercase();
        for &a in allowed {
            if low == a {
                return a.to_owned();
            }
        }
    }
    fallback.to_owned()
}

fn ini_bool(text: &str, key: &str, default: bool) -> bool {
    match ini_get(text, key).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        _ => default,
    }
}

fn ini_on_off(text: &str, key: &str, default: bool) -> bool {
    match ini_get(text, key).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("on" | "1" | "true") => true,
        Some("off" | "0" | "false") => false,
        _ => default,
    }
}

pub fn ini_get<'a>(text: &'a str, target_key: &str) -> Option<&'a str> {
    let mut found = None;
    for raw in text.lines() {
        let stripped = raw.split([';', '#']).next().unwrap_or("").trim();
        if stripped.is_empty() || stripped.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = stripped.split_once('=')
            && k.trim().eq_ignore_ascii_case(target_key)
        {
            found = Some(v.trim());
        }
    }
    found
}

/// Replaces `key = ...` in-place while preserving all comments, blank lines, and unrelated keys.
pub fn ini_upsert(text: &str, section: Option<&str>, key: &str, value: &str) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(ToOwned::to_owned).collect();
    let mut replaced = false;
    let mut section_end: Option<usize> = None;
    let mut in_target = section.is_none();

    for (idx, raw) in lines.iter_mut().enumerate() {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if let Some(sec) = section {
                let name = &trimmed[1..trimmed.len() - 1];
                in_target = name.eq_ignore_ascii_case(sec);
                if in_target {
                    section_end = Some(idx + 1);
                }
            }
            continue;
        }
        if in_target {
            section_end = Some(idx + 1);
        }
        let code = raw.split([';', '#']).next().unwrap_or("").trim();
        if let Some((k, _)) = code.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            *raw = format!("{key} = {value}");
            replaced = true;
            break;
        }
    }

    if !replaced {
        let entry = format!("{key} = {value}");
        if let Some(pos) = section_end {
            lines.insert(pos, entry);
        } else {
            if let Some(sec) = section {
                lines.push(format!("[{sec}]"));
            }
            lines.push(entry);
        }
    }
    let mut out = lines.join(eol);
    out.push_str(eol);
    out
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn file_fingerprint(path: &Path) -> Option<(u64, u64)> {
    use std::io::Read;
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut buf = vec![0u8; 65_536];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    Some((len, hash))
}

fn is_valid_pe_file(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut sig = [0u8; 2];
    f.read_exact(&mut sig).is_ok() && &sig == b"MZ"
}

fn sanitize_build_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '-' })
        .collect();
    let trimmed = cleaned.trim_matches(['.', '-', '_']);
    if trimmed.is_empty() { "build".to_owned() } else { trimmed.chars().take(48).collect() }
}

fn friendly_build_label(filename: &str) -> String {
    let stem = filename
        .strip_prefix("larp-hurricane.")
        .or_else(|| filename.strip_prefix("LARP-HURRICANE."))
        .or_else(|| filename.strip_prefix("larp-khamcity."))
        .or_else(|| filename.strip_prefix("LARP-KHAMCITY."))
        .or_else(|| filename.strip_prefix("khamcity-larp."))
        .or_else(|| filename.strip_prefix("KHAMCITY-LARP."))
        .or_else(|| filename.strip_prefix("larp."))
        .or_else(|| filename.strip_prefix("LARP."))
        .unwrap_or(filename);
    let stem = stem
        .strip_suffix(".exe")
        .or_else(|| stem.strip_suffix(".EXE"))
        .unwrap_or(stem);
    if let Some((hash, rest)) = stem.split_once('.')
        && hash.len() >= 7
        && hash.chars().all(|c| c.is_ascii_hexdigit())
        && !rest.is_empty()
    {
        return format!("{rest} ({})", &hash[..hash.len().min(8)]);
    }
    stem.to_owned()
}

fn find_engine_exe_in_dir(dir: &Path, depth: usize) -> Option<PathBuf> {
    for rel in [
        "bin\\larp-hurricane.exe",
        "larp-hurricane.exe",
        "bin\\larp-khamcity.exe",
        "larp-khamcity.exe",
        "bin\\khamcity-larp.exe",
        "khamcity-larp.exe",
        "bin\\larp.exe",
        "larp.exe",
    ] {
        let cand = dir.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    if depth == 0 {
        return None;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return None;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir()
            && let Some(found) = find_engine_exe_in_dir(&p, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

/// Parses the tail of `logs\play.log` after a non-zero exit and returns a concise,
/// actionable crash diagnosis (VRAM over-budget, GPU hung/reset, driver fault, pagefile).
pub fn diagnose_exit_log(logs_dir: &Path, exit_code: i32) -> String {
    let log_path = logs_dir.join("play.log");
    let text = match fs::read(&log_path) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(65_536);
            String::from_utf8_lossy(&bytes[start..]).into_owned()
        }
        Err(_) => return format!("{BUILD_TAG} exited with code {exit_code} — click PLAY.LOG to inspect"),
    };
    diagnose_exit_text(&text, exit_code)
}

pub fn diagnose_exit_text(text: &str, exit_code: i32) -> String {
    // Track peak VRAM usage vs budget reported in the log tail.
    let mut peak_over: Option<(u64, u64)> = None;
    for line in text.lines() {
        if let Some(after_use) = line.split("own in use ").nth(1)
            && let Some((used_str, rest)) = after_use.split_once(" MB of a budget of ")
            && let Some((budget_str, _)) = rest.split_once(" MB")
            && let (Ok(used), Ok(budget)) = (used_str.trim().parse::<u64>(), budget_str.trim().parse::<u64>())
            && used > budget
        {
            if peak_over.is_none_or(|(pu, _)| used > pu) {
                peak_over = Some((used, budget));
            }
        }
    }
    let lower = text.to_ascii_lowercase();
    if let Some((used, budget)) = peak_over
        && (lower.contains("device removed") || lower.contains("0x887a0006") || lower.contains("0x887a0005"))
    {
        return format!(
            "VRAM OOM crash ({used} / {budget} MB) — lower Output Resolution or switch to Series S"
        );
    }
    if lower.contains("0x887a0006") || lower.contains("0x887a0005") || lower.contains("host gpu device removed") {
        return format!(
            "GPU hung / device removed (code {exit_code}) — lower Output Resolution / Kept Mips or click PLAY.LOG"
        );
    }
    // Only attribute a crash to the GPU driver when an actual exception/fault/stack line
    // names the driver DLL (not the normal startup INFO line about amdxc64.dll crash guard).
    let driver_fault = text.lines().any(|line| {
        let l = line.to_ascii_lowercase();
        if !(l.contains("amdxc64") || l.contains("nvwgf2umx")) {
            return false;
        }
        if l.contains(" info ") || l.contains("guard is not installed") || l.contains("worker crash survival active") {
            return false;
        }
        l.contains("exception")
            || l.contains("fault")
            || l.contains("crashed")
            || l.contains("access violation")
            || l.trim_start().starts_with('#')
    });
    if driver_fault {
        return format!("GPU driver fault (code {exit_code}) — check driver version or click PLAY.LOG");
    }
    if (exit_code as u32 == 0x8000_0003 || lower.contains("0x80000003"))
        && (lower.contains("xmemvirtualalloc")
            || lower.contains("status_no_memory")
            || lower.contains("address_32bit")
            || lower.contains("low-4gib")
            || lower.contains("low 4 gib"))
    {
        return "Low-4GiB memory space exhausted (0x80000003) — close overlays/mods or click PLAY.LOG".to_owned();
    }
    if lower.contains("d3d12createdevice") || lower.contains("enhanced barriers") || lower.contains("no host d3d12 device") {
        return "D3D12 initialization failed — update Windows/GPU driver or click PLAY.LOG".to_owned();
    }
    if exit_code as u32 == 0xC000_0135
        || lower.contains("status_dll_not_found")
        || lower.contains("missing import")
        || (lower.contains("could not load") && lower.contains(".dll"))
    {
        return format!("Missing runtime DLL / import error (code {exit_code}) — check PC Setup or click PLAY.LOG");
    }
    if lower.contains("unhandled exception 0xc0000005") {
        return format!("Access violation (0xC0000005) — click PLAY.LOG to inspect");
    }
    if lower.contains("0xe06d7363") || lower.contains("pagefile") || lower.contains("out of memory") {
        return format!("Memory / pagefile error (code {exit_code}) — raise Windows pagefile or click PLAY.LOG");
    }
    format!("{BUILD_TAG} exited with code {exit_code} — click PLAY.LOG to inspect")
}

fn is_amd_rdna4(hw: &HardwareInfo) -> bool {
    if hw.vendor != GpuVendor::Amd {
        return false;
    }
    let n = hw.gpu_name.to_ascii_lowercase();
    n.contains("9070") || n.contains("9060") || n.contains("9080") || n.contains("9090") || n.contains("rdna 4")
}

fn preload_memory_cap(ram_gb: u32) -> u32 {
    match ram_gb {
        0..=16 => 4,
        17..=24 => 6,
        25..=32 => 12,
        33..=64 => 16,
        _ => 24,
    }
}

fn strix_halo_preload_cap(ram_gb: u32, vram_mb: u64) -> u32 {
    let vram_gb = (vram_mb / 1024) as u32;
    let total_gb = ram_gb.saturating_add(vram_gb);
    if ram_gb >= 28 && total_gb >= 96 {
        24
    } else if ram_gb >= 28 && total_gb >= 60 {
        16
    } else {
        preload_memory_cap(ram_gb).min(24)
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLogicalDrives() -> u32;
    fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
}

fn is_skip_scan_dir(name_low: &str) -> bool {
    matches!(
        name_low,
        "windows"
            | "programdata"
            | "$recycle.bin"
            | "$winreagent"
            | "system volume information"
            | "recovery"
            | "perflogs"
            | "msocache"
            | "boot"
            | "efi"
            | "temp"
            | "tmp"
            | "appdata"
            | "node_modules"
            | ".git"
            | "target"
            | "cache"
            | "logs"
            | "mods"
            | "loading"
            | "pgo-data"
            | "shader-replace"
            | "truekeys"
            | "dlss"
            | "fsr"
            | "streamline"
            | "d3d12"
            | "intel"
            | "amd"
            | "nvidia"
            | "drivers"
    )
}

fn scan_dir_for_title_exe(dir: &Path, depth_left: usize, budget: &mut usize) -> Option<PathBuf> {
    if *budget == 0 || !dir.is_dir() {
        return None;
    }
    *budget -= 1;
    if dir.join(TITLE_EXE).is_file() {
        return Some(dir.to_path_buf());
    }
    if depth_left == 0 {
        return None;
    }
    let rd = fs::read_dir(dir).ok()?;
    let mut prioritized: Vec<PathBuf> = Vec::new();
    let mut others: Vec<PathBuf> = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with('.') || is_skip_scan_dir(&name) {
            continue;
        }
        let p = entry.path();
        if name == "game"
            || name == "content"
            || name.contains("scarlett")
            || name.contains("larp")
            || name.contains("hurricane")
            || name.contains("vodka")
        {
            prioritized.push(p);
        } else {
            others.push(p);
        }
    }
    for sub in prioritized.into_iter().chain(others) {
        if let Some(hit) = scan_dir_for_title_exe(&sub, depth_left - 1, budget) {
            return Some(hit);
        }
        if *budget == 0 {
            break;
        }
    }
    None
}

/// Resolves a user-picked folder to the exact directory containing `game_scarlett_master.exe`.
/// Accepts either the exact folder or a parent folder up to `max_depth` levels above it.
pub fn resolve_game_dir_in(dir: &Path, max_depth: usize) -> Option<PathBuf> {
    if dir.join(TITLE_EXE).is_file() {
        return Some(dir.to_path_buf());
    }
    let mut budget = 160usize;
    scan_dir_for_title_exe(dir, max_depth, &mut budget)
}

fn read_valid_game_dir_txt(dir: &Path) -> Option<PathBuf> {
    let txt = dir.join("game-dir.txt");
    if !txt.is_file() {
        return None;
    }
    let raw = read_text_no_bom(&txt);
    let line = raw.lines().next()?.trim().trim_matches('"');
    if line.is_empty() {
        return None;
    }
    let p = PathBuf::from(line);
    p.join(TITLE_EXE).is_file().then_some(p)
}

#[cfg(windows)]
fn fixed_drive_roots() -> Vec<PathBuf> {
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_str = format!("{letter}:\\");
        let wide: Vec<u16> = root_str.encode_utf16().chain([0]).collect();
        if unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED {
            out.push(PathBuf::from(root_str));
        }
    }
    out
}

#[cfg(not(windows))]
fn fixed_drive_roots() -> Vec<PathBuf> {
    Vec::new()
}

fn find_scarlett_game_dir_local(root_dir: &Path) -> Option<PathBuf> {
    // 1. Inside root_dir itself or root_dir\game
    if let Some(hit) = resolve_game_dir_in(root_dir, 2) {
        return Some(hit);
    }
    // 2. Sibling folders + sibling game-dir.txt (e.g. C:\Games\Title\Larp + C:\Games\Title\game)
    if let Some(parent) = root_dir.parent() {
        if parent.join(TITLE_EXE).is_file() {
            return Some(parent.to_path_buf());
        }
        if let Some(hit) = read_valid_game_dir_txt(parent) {
            return Some(hit);
        }
        if let Ok(rd) = fs::read_dir(parent) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() && p != root_dir {
                    if let Some(hit) = read_valid_game_dir_txt(&p) {
                        return Some(hit);
                    }
                }
            }
        }
        let mut budget = 140usize;
        if let Some(hit) = scan_dir_for_title_exe(parent, 3, &mut budget) {
            return Some(hit);
        }
        // 3. Grandparent (e.g. D:\Games\Hurricane -> D:\Games\Title\game)
        if let Some(grand) = parent.parent() {
            let is_drive_root = grand.parent().is_none();
            if !is_drive_root {
                let mut gbudget = 160usize;
                if let Some(hit) = scan_dir_for_title_exe(grand, 3, &mut gbudget) {
                    return Some(hit);
                }
            }
        }
    }
    None
}

fn find_scarlett_game_dir(root_dir: &Path) -> Option<PathBuf> {
    if let Some(hit) = find_scarlett_game_dir_local(root_dir) {
        return Some(hit);
    }

    // 4. Common game libraries and top-level folders across every fixed local drive
    let mut budget = 700usize;
    let common_rel = [
        "Games",
        "XboxGames",
        r"Program Files\ModifiableWindowsApps",
        r"SteamLibrary\steamapps\common",
        r"Program Files (x86)\Steam\steamapps\common",
        "Epic Games",
    ];
    let drives = fixed_drive_roots();
    for drive in &drives {
        if drive.join(TITLE_EXE).is_file() {
            return Some(drive.clone());
        }
        for rel in common_rel {
            let candidate = drive.join(rel);
            if candidate.is_dir() {
                if let Some(hit) = scan_dir_for_title_exe(&candidate, 3, &mut budget) {
                    return Some(hit);
                }
            }
            if budget == 0 {
                return None;
            }
        }
    }

    // 5. Custom top-level folders on fixed drives (skipping Windows / Program Files / Users)
    for drive in &drives {
        let Ok(rd) = fs::read_dir(drive) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with('.')
                || is_skip_scan_dir(&name)
                || name == "program files"
                || name == "program files (x86)"
                || name == "users"
                || name == "games"
                || name == "xboxgames"
            {
                continue;
            }
            if let Some(hit) = scan_dir_for_title_exe(&entry.path(), 3, &mut budget) {
                return Some(hit);
            }
            if budget == 0 {
                return None;
            }
        }
    }

    // 6. Current user's Desktop, Downloads, Documents, Games
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let prof = PathBuf::from(profile);
        for sub in ["Games", "Desktop", "Downloads", "Documents"] {
            let dir = prof.join(sub);
            if dir.is_dir() {
                if let Some(hit) = scan_dir_for_title_exe(&dir, 3, &mut budget) {
                    return Some(hit);
                }
            }
            if budget == 0 {
                break;
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_hw(vendor: GpuVendor, vram_mb: u64, monitor_w: u32, monitor_h: u32) -> HardwareInfo {
        HardwareInfo {
            gpu_name: "Test GPU".into(),
            vendor,
            device_id: 0,
            vram_mb,
            shared_vram_mb: 0,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w,
            monitor_h,
        }
    }

    #[test]
    fn ini_upsert_preserves_comments_and_other_keys() {
        let src = "; header comment\r\n[picture]\r\nupscaler = dlss\r\n; keep me\r\ngamma = 15\r\n";
        let out = ini_upsert(src, Some("picture"), "upscaler", "fsr");
        assert!(out.contains("; header comment"));
        assert!(out.contains("; keep me"));
        assert!(out.contains("upscaler = fsr"));
        assert!(out.contains("gamma = 15"));
    }

    #[test]
    fn strips_utf8_bom_from_game_dir_and_ini() {
        let dir = std::env::temp_dir().join(format!("khamcity-bom-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("game-dir.txt");
        fs::write(&p, "\u{FEFF}C:\\Games\\Vice\\game\r\n").unwrap();
        let hw = test_hw(GpuVendor::Nvidia, 24_564, 2560, 1440);
        let loaded = LauncherConfig::load(dir.clone(), &hw);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(loaded.game_dir, r"C:\Games\Vice\game");
        assert_eq!(loaded.upscaler, "dlss");
        assert!(loaded.shader_suite);
        assert_eq!(loaded.resolution, "2560x1440");
    }

    #[test]
    fn amd_defaults_to_fsr_native_res_safe_shader_suite_and_snatcher_works() {
        let base = std::env::temp_dir().join(format!("khamcity-snatch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let kham_root = base.join("Khamcity");
        let other_root = base.join("OtherLarp");
        let other_leaf = other_root
            .join("data")
            .join(TITLE_ID)
            .join("saves")
            .join(SAVE_USER_DIR)
            .join(SAVE_TITLE_UUID);
        fs::create_dir_all(&kham_root).unwrap();
        fs::create_dir_all(&other_leaf).unwrap();
        fs::write(other_leaf.join("SARC0000"), b"save-slot-0").unwrap();
        fs::write(other_leaf.join("Player~3"), b"player-profile").unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_191, 1920, 1080);
        let mut cfg = LauncherConfig::load(kham_root.clone(), &hw);
        assert_eq!(cfg.upscaler, "fsr");
        assert_eq!(cfg.resolution, "1920x1080", "16 GB GPU on 1080p monitor must default to 1080p, not 4K");
        assert!(!cfg.shader_suite, "fresh AMD install should default shader_suite off for RDNA4 specular stability");
        assert_eq!(cfg.save_file_count, 0);

        // Saving on AMD with stale `frame_generator = mvfg` must upgrade it to `auto`
        // while preserving explicit `xess`/`fsr`/`dittosr` and Ultra Quality.
        let data_dir = cfg.data_title_dir();
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\nframe_generator = mvfg\r\nupscaler_mode = ultra quality\r\n",
        )
        .unwrap();
        cfg.upscaler_mode = "ultra quality".to_owned();
        cfg.frame_generation = "2x".to_owned();
        cfg.save_all().expect("save_all on AMD");
        let saved_ini = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(saved_ini.contains("frame_generator = auto"), "AMD must switch stale mvfg to auto: {saved_ini}");
        assert!(saved_ini.contains("upscaler_mode = ultra quality"), "Ultra Quality must persist: {saved_ini}");
        assert!(saved_ini.contains("reflex = on"), "AMD Anti-Lag 2 must persist: {saved_ini}");

        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_generator = xess\r\n").unwrap();
        cfg.save_all().expect("save_all preserves xess on AMD");
        let xess_ini = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(xess_ini.contains("frame_generator = xess"), "AMD must preserve explicit xess: {xess_ini}");

        let msg = cfg.snatch_saves_auto().expect("auto snatch should find sibling build");
        assert!(msg.contains("2 save file(s)"), "unexpected message: {msg}");
        assert_eq!(cfg.save_file_count, 2);
        assert!(
            kham_root
                .join("data")
                .join(TITLE_ID)
                .join("saves")
                .join(SAVE_USER_DIR)
                .join(SAVE_TITLE_UUID)
                .join("SARC0000")
                .is_file()
        );

        // Importing directly from a raw UUID leaf folder also works and backs up existing saves.
        let leaf_only = base.join("RawLeaf");
        fs::create_dir_all(&leaf_only).unwrap();
        fs::write(leaf_only.join("SARC0001"), b"slot-1").unwrap();
        let msg2 = cfg.import_saves_from(&leaf_only).expect("leaf import");
        assert!(msg2.contains("1 save file(s)"), "unexpected message: {msg2}");
        assert_eq!(cfg.save_file_count, 3);
        let has_backup = fs::read_dir(cfg.data_title_dir())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("saves_backup_"));
        assert!(has_backup, "expected backup folder before overwriting saves");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn auto_snatch_if_empty_finds_nested_build_and_skips_when_already_loaded() {
        let base = std::env::temp_dir().join(format!("khamcity-nested-snatch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let kham_root = base.join("Khamcity-v66");
        let nested_leaf = base
            .join("larp-v1.3-release")
            .join("Larp")
            .join("data")
            .join(TITLE_ID)
            .join("saves")
            .join(SAVE_USER_DIR)
            .join(SAVE_TITLE_UUID);
        fs::create_dir_all(&kham_root).unwrap();
        fs::create_dir_all(&nested_leaf).unwrap();
        fs::write(nested_leaf.join("SARC0000"), b"nested-save").unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_191, 1920, 1080);
        let mut cfg = LauncherConfig::load(kham_root.clone(), &hw);
        assert_eq!(cfg.save_file_count, 0);

        let imported = cfg.auto_snatch_if_empty().expect("should auto-import nested build saves on first boot");
        assert!(imported.contains("Auto-imported"), "unexpected: {imported}");
        assert!(cfg.save_file_count >= 1);

        assert!(cfg.auto_snatch_if_empty().is_none());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn save_snatcher_rejects_fallout4_my_games_generic_saves_and_settings_ini() {
        assert!(should_skip_save_scan_dir("My Games"));
        assert!(should_skip_save_scan_dir("Saved Games"));

        let base = std::env::temp_dir().join(format!("khamcity-save-guard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let kham_root = base.join("Khamcity");
        fs::create_dir_all(&kham_root).unwrap();

        let fo4_root = base.join("Documents").join("My Games").join("Fallout4");
        let fo4_saves = fo4_root.join("Saves");
        fs::create_dir_all(&fo4_saves).unwrap();
        fs::write(fo4_saves.join("Autosave1_1234.fos"), b"FO4_SAVEGAME").unwrap();
        assert!(resolve_auto_saves_source(&fo4_root).is_none());
        assert!(resolve_saves_source(&fo4_root).is_none());
        assert!(resolve_auto_saves_source(&fo4_saves).is_none());
        assert!(resolve_saves_source(&fo4_saves).is_none());

        let other_game = base.join("OtherGame");
        let other_saves = other_game.join("saves");
        fs::create_dir_all(&other_saves).unwrap();
        fs::write(other_saves.join("slot1.sav"), b"unrelated").unwrap();
        assert!(resolve_auto_saves_source(&other_game).is_none());
        assert!(resolve_saves_source(&other_game).is_none());

        let random_app = base.join("RandomApp");
        fs::create_dir_all(&random_app).unwrap();
        fs::write(random_app.join("settings.ini"), b"[app]\nkey=1\n").unwrap();
        assert!(resolve_auto_saves_source(&random_app).is_none());
        assert!(resolve_saves_source(&random_app).is_none());

        let hw = test_hw(GpuVendor::Amd, 16_191, 1920, 1080);
        let mut cfg = LauncherConfig::load(kham_root.clone(), &hw);
        assert!(cfg.import_saves_from(&fo4_root).is_err());
        assert!(cfg.import_saves_from(&fo4_saves).is_err());
        assert!(cfg.import_saves_from(&random_app).is_err());
        assert_eq!(cfg.save_file_count, 0);

        let valid_build = base.join("ValidBuild");
        let valid_leaf = valid_build
            .join("data")
            .join(TITLE_ID)
            .join("saves")
            .join(SAVE_USER_DIR)
            .join(SAVE_TITLE_UUID);
        fs::create_dir_all(&valid_leaf).unwrap();
        fs::write(valid_leaf.join("SARC0000"), b"slot-0").unwrap();
        assert!(resolve_auto_saves_source(&valid_build).is_some());
        assert!(resolve_saves_source(&valid_build).is_some());

        let alt_xuid = base.join("AltXuidBuild");
        let alt_leaf = alt_xuid
            .join("data")
            .join(TITLE_ID)
            .join("saves")
            .join("0009000000000002")
            .join(SAVE_TITLE_UUID);
        fs::create_dir_all(&alt_leaf).unwrap();
        fs::write(alt_leaf.join("SARC0000"), b"alt-xuid").unwrap();
        assert!(resolve_auto_saves_source(&alt_xuid).is_some());
        assert!(resolve_saves_source(&alt_xuid).is_some());

        let flat_build = base.join("FlatSavesBuild");
        let flat_leaf = flat_build
            .join("saves")
            .join(SAVE_USER_DIR)
            .join(SAVE_TITLE_UUID);
        fs::create_dir_all(&flat_leaf).unwrap();
        fs::write(flat_leaf.join("Player~3"), b"player").unwrap();
        assert!(resolve_auto_saves_source(&flat_build).is_some());
        assert!(resolve_saves_source(&flat_build).is_some());

        let raw_leaf = base.join("RawLeaf");
        fs::create_dir_all(&raw_leaf).unwrap();
        fs::write(raw_leaf.join("SARC0001"), b"raw-leaf").unwrap();
        assert!(resolve_auto_saves_source(&raw_leaf).is_none());
        assert_eq!(
            resolve_saves_source(&raw_leaf),
            Some((raw_leaf.clone(), Some("0009000000000001\\00000000-0000-0000-0000-00007952987a")))
        );

        let user_dir_only = base.join("UserDirOnly");
        let user_uuid = user_dir_only.join(SAVE_TITLE_UUID);
        fs::create_dir_all(&user_uuid).unwrap();
        fs::write(user_uuid.join("SARC0000"), b"user-uuid").unwrap();
        assert!(resolve_auto_saves_source(&user_dir_only).is_none());
        assert_eq!(
            resolve_saves_source(&user_dir_only),
            Some((user_dir_only.clone(), Some(SAVE_USER_DIR)))
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn audio_force_stereo_and_resolution_roundtrip() {
        let base = std::env::temp_dir().join(format!("khamcity-stereo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_191, 1920, 1080);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert!(!cfg.audio_force_stereo);
        assert!(!cfg.advanced_info);
        assert_eq!(cfg.preload_threads, "medium");
        assert_eq!(cfg.effective_preload_threads(&hw), 8);
        cfg.preload_threads = "max".into();
        assert_eq!(cfg.effective_preload_threads(&hw), 8, "AMD must stay capped at 8 workers");
        cfg.preload_threads = "low".into();
        assert_eq!(cfg.effective_preload_threads(&hw), 4);
        cfg.advanced_info = true;
        cfg.audio_force_stereo = true;
        cfg.resolution = "2560x1440".into();
        cfg.save_all().expect("save_all");

        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert!(reloaded.audio_force_stereo);
        assert!(reloaded.advanced_info);
        assert_eq!(reloaded.preload_threads, "low");
        assert_eq!(reloaded.resolution, "2560x1440");
        assert!(reloaded.resolution_exceeds_monitor(&hw));

        // Fresh 24 GB NVIDIA GPU on 1440p monitor must default to 2560x1440 (no silent 4K supersampling)
        // and auto-scale preload threads to 12 on 16T/32GB (matching larp-gpu make.rs).
        let base_nv = std::env::temp_dir().join(format!("khamcity-nv-res-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_nv);
        fs::create_dir_all(&base_nv).unwrap();
        let hw_nv = test_hw(GpuVendor::Nvidia, 24_564, 2560, 1440);
        let cfg_nv = LauncherConfig::load(base_nv.clone(), &hw_nv);
        assert_eq!(cfg_nv.resolution, "2560x1440");
        assert_eq!(cfg_nv.effective_preload_threads(&hw_nv), 12);
        // RDNA4 AMD stays capped at 4 threads for amdxc64 parallel compiler safety.
        let mut hw_rdna4 = test_hw(GpuVendor::Amd, 16_384, 2560, 1440);
        hw_rdna4.gpu_name = "AMD Radeon RX 9070 XT".into();
        assert_eq!(LauncherConfig::preload_threads_for("medium", &hw_rdna4), 4);
        assert_eq!(LauncherConfig::preload_threads_for("max", &hw_rdna4), 4);
        // 16 GB RAM PCs stay capped at 4 workers to prevent warmup OOM.
        let mut hw_16g = test_hw(GpuVendor::Nvidia, 8_192, 1920, 1080);
        hw_16g.ram_gb = 16;
        assert_eq!(LauncherConfig::preload_threads_for("medium", &hw_16g), 4);
        let _ = fs::remove_dir_all(&base_nv);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn strix_halo_preload_threads_and_kept_mips_are_monotonic_and_ram_safe() {
        let halo_hw = |threads: u32, ram_gb: u32, vram_mb: u64, shared_vram_mb: u64| -> HardwareInfo {
            let mut hw = test_hw(GpuVendor::Amd, vram_mb, 2560, 1440);
            hw.gpu_name = "AMD Radeon(TM) 8060S Graphics".into();
            hw.device_id = 0x1586;
            hw.shared_vram_mb = shared_vram_mb;
            hw.cpu_threads = threads;
            hw.ram_gb = ram_gb;
            hw
        };

        // 128 GB split (96G VRAM / 32G OS RAM) on 32T: monotonic 4 <= 24 <= 24 <= 24, kept_mips=4096.
        let hw_96_32 = halo_hw(32, 32, 98_304, 16_384);
        assert_eq!(LauncherConfig::preload_threads_for("low", &hw_96_32), 4);
        assert_eq!(LauncherConfig::preload_threads_for("medium", &hw_96_32), 24);
        assert_eq!(LauncherConfig::preload_threads_for("high", &hw_96_32), 24);
        assert_eq!(LauncherConfig::preload_threads_for("max", &hw_96_32), 24);
        let cfg_96_32 = LauncherConfig::load(std::env::temp_dir().join("hurricane-halo-96-32"), &hw_96_32);
        assert_eq!(cfg_96_32.launch_kept_mips_mb(&hw_96_32), Some(4096));

        // 24T, 96G VRAM / 32G OS RAM: 4 <= 18 <= 18 <= 24.
        let hw_24t = halo_hw(24, 32, 98_304, 16_384);
        assert_eq!(LauncherConfig::preload_threads_for("low", &hw_24t), 4);
        assert_eq!(LauncherConfig::preload_threads_for("medium", &hw_24t), 18);
        assert_eq!(LauncherConfig::preload_threads_for("high", &hw_24t), 18);
        assert_eq!(LauncherConfig::preload_threads_for("max", &hw_24t), 24);

        // 16T, 32G VRAM / 32G OS RAM (64 GB split): 4 <= 12 <= 12 <= 16, kept_mips=1536.
        let hw_32_32 = halo_hw(16, 32, 32_768, 16_384);
        assert_eq!(LauncherConfig::preload_threads_for("low", &hw_32_32), 4);
        assert_eq!(LauncherConfig::preload_threads_for("medium", &hw_32_32), 12);
        assert_eq!(LauncherConfig::preload_threads_for("high", &hw_32_32), 12);
        assert_eq!(LauncherConfig::preload_threads_for("max", &hw_32_32), 16);
        let cfg_32_32 = LauncherConfig::load(std::env::temp_dir().join("hurricane-halo-32-32"), &hw_32_32);
        assert_eq!(cfg_32_32.launch_kept_mips_mb(&hw_32_32), Some(1536));

        // Low OS RAM splits (16G OS RAM) stay OOM-safe at 4 threads.
        let hw_16_16 = halo_hw(16, 16, 16_384, 8_192);
        let hw_112_16 = halo_hw(32, 16, 114_688, 8_192);
        for hw_low_ram in [&hw_16_16, &hw_112_16] {
            for mode in ["low", "medium", "high", "max"] {
                assert_eq!(LauncherConfig::preload_threads_for(mode, hw_low_ram), 4);
            }
        }

        // Auto BIOS (512 MB dedicated + 64 GB shared, 127 GB OS RAM): 24T medium/high/max, DXGI auto kept_mips (None).
        let hw_auto = halo_hw(32, 127, 512, 65_536);
        assert_eq!(LauncherConfig::preload_threads_for("low", &hw_auto), 4);
        assert_eq!(LauncherConfig::preload_threads_for("medium", &hw_auto), 24);
        assert_eq!(LauncherConfig::preload_threads_for("high", &hw_auto), 24);
        assert_eq!(LauncherConfig::preload_threads_for("max", &hw_auto), 24);
        let cfg_auto = LauncherConfig::load(std::env::temp_dir().join("hurricane-halo-auto"), &hw_auto);
        assert_eq!(cfg_auto.launch_kept_mips_mb(&hw_auto), None);
    }

    #[test]
    fn crash_diagnostics_detects_vram_oom_and_gpu_hang() {
        let oom_log = "card memory, the system's count: the card's own in use 17460 MB of a budget of 14350 MB\n\
                       host GPU device removed (0x887A0006)";
        let diag = diagnose_exit_text(oom_log, 1);
        assert!(diag.contains("17460 / 14350 MB"), "got: {diag}");

        let hang_log = "host GPU device removed (0x887A0005)";
        let diag2 = diagnose_exit_text(hang_log, -1);
        assert!(diag2.contains("GPU hung"), "got: {diag2}");

        // Startup INFO line mentioning amdxc64.dll crash guard must NOT misclassify a title 0xc0000005 as GPU driver fault.
        let title_av = "2026-12-13T15:39:39Z INFO larp_gpu::pipeline::make: pipeline guard (v65): amdxc64.dll worker crash survival active\n\
                        larp: unhandled exception 0xc0000005 at larp-image-b99f876b74d4a77f.dll+0xbfb84c (read 0xc: nothing mapped there)";
        let diag3 = diagnose_exit_text(title_av, -1073741819);
        assert!(diag3.contains("0xC0000005"), "got: {diag3}");
        assert!(!diag3.contains("GPU driver fault"), "false driver fault: {diag3}");

        // Actual exception inside amdxc64.dll SHOULD still be diagnosed as GPU driver fault.
        let real_drv = "larp: unhandled exception 0xc0000005 at amdxc64.dll+0x123456";
        let diag4 = diagnose_exit_text(real_drv, -1073741819);
        assert!(diag4.contains("GPU driver fault"), "got: {diag4}");

        // Low-4GiB VA exhaustion (0x80000003) gives actionable overlay/cushion hint.
        let low4g = "error: out of low 4 GiB address space during allocation";
        let diag5 = diagnose_exit_text(low4g, -2147483645);
        assert!(diag5.contains("low-4GiB") || diag5.contains("0x80000003"), "got: {diag5}");

        // D3D12 Enhanced Barriers / init failure gives driver update hint.
        let d3d_err = "failed to create D3D12 device: Enhanced Barriers unsupported";
        let diag6 = diagnose_exit_text(d3d_err, 1);
        assert!(diag6.contains("D3D12"), "got: {diag6}");

        // Missing runtime DLL gives reinstall/redist hint.
        let dll_err = "STATUS_DLL_NOT_FOUND: missing dxil.dll";
        let diag7 = diagnose_exit_text(dll_err, -1073741515);
        assert!(diag7.contains("DLL"), "got: {diag7}");
    }

    #[test]
    fn frame_rate_caps_support_unlimited_45_60_90_120() {
        let base = std::env::temp_dir().join(format!("hurricane_fps_caps_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("data").join("7952987A")).unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_384, 1920, 1080);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.frame_rate, "default", "fresh install defaults to Unlimited");

        for cap in ["30", "40", "45", "60", "90", "120", "144", "165", "240", "default"] {
            cfg.frame_rate = cap.to_owned();
            cfg.save_all().expect("save_all");
            let reloaded = LauncherConfig::load(base.clone(), &hw);
            assert_eq!(reloaded.frame_rate, cap, "roundtrip failed for {cap}");
        }
        // F10 `frame_rate = uncapped` maps cleanly to Launcher `"default"` (Unlimited).
        fs::write(
            base.join("data").join("7952987A").join("settings.ini"),
            "[picture]\r\nframe_rate = uncapped\r\n",
        )
        .unwrap();
        let from_uncapped = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(from_uncapped.frame_rate, "default", "uncapped must load as Unlimited (default)");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_v87_frame_rate_60_migrates_once_to_unlimited_then_respects_explicit_60() {
        let base = std::env::temp_dir().join(format!("hurricane_v87_fps_mig_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_rate = 60\r\n").unwrap();
        fs::write(base.join("hurricane.ini"), "profile = auto\r\n").unwrap();

        let hw = test_hw(GpuVendor::Nvidia, 24_576, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.frame_rate, "default", "legacy v87 frame_rate=60 must migrate to Unlimited");
        assert!(cfg.fps_cap_migrated_v88);
        let saved_set = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(saved_set.contains("frame_rate = default"), "migration must persist to settings.ini: {saved_set}");

        // Deliberately picking 60 FPS after migration must stick permanently.
        cfg.frame_rate = "60".to_owned();
        cfg.save_all().expect("save explicit 60");
        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(reloaded.frame_rate, "60", "explicit post-v88 60 FPS cap must persist");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn v89_migrates_pre_v89_fps_caps_once_and_persists_dred_and_feed_direct() {
        let base = std::env::temp_dir().join(format!("hurricane_v89_mig_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_rate = 45\r\n").unwrap();
        fs::write(
            base.join("hurricane.ini"),
            "profile = auto\r\nfps_cap_migrated_v88 = 1\r\nfeed_direct = 0\r\ndred_mode = 1\r\n",
        )
        .unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_384, 1920, 1080);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.frame_rate, "default", "pre-v89 cap must reset once to Unlimited");
        assert!(cfg.fps_cap_migrated_v89);
        assert!(!cfg.feed_direct, "feed_direct must load from hurricane.ini");
        assert!(cfg.dred_mode, "dred_mode must load from hurricane.ini");

        // Deliberate subsequent selections must persist across reloads.
        cfg.frame_rate = "90".to_owned();
        cfg.feed_direct = true;
        cfg.dred_mode = false;
        cfg.save_all().expect("save updated v89 config");
        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(reloaded.frame_rate, "90");
        assert!(reloaded.feed_direct);
        assert!(!reloaded.dred_mode);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn v94_migrates_saved_perf_overlay_to_hidden_once_and_respects_explicit_choice() {
        let base = std::env::temp_dir().join(format!("hurricane_v94_perf_mig_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("menu_style.ini"), "perf_overlay = 1\r\n").unwrap();
        fs::write(
            base.join("hurricane.ini"),
            "profile = auto\r\nfps_cap_migrated_v88 = 1\r\nfps_cap_migrated_v89 = 1\r\n",
        )
        .unwrap();

        let hw = test_hw(GpuVendor::Nvidia, 16_384, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.perf_overlay, "0", "pre-v94 perf_overlay must reset once to hidden (F9 on demand)");
        assert!(cfg.perf_overlay_migrated_v94);

        // Explicit post-v94 choice must persist across reloads.
        cfg.perf_overlay = "mini".to_owned();
        cfg.save_all().expect("save explicit mini overlay");
        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(reloaded.perf_overlay, "mini");
        assert!(reloaded.perf_overlay_migrated_v94);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn build_import_rollback_save_backup_and_safe_cache_clear_preserve_saves() {
        let base = std::env::temp_dir().join(format!("khamcity-builds-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let bin = base.join("bin");
        let saves = base.join("data").join(TITLE_ID).join("saves").join(SAVE_USER_DIR).join(SAVE_TITLE_UUID);
        let pipe_cache = base.join("cache").join("pipelines");
        let dstorage = base.join("cache").join("dstorage");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&saves).unwrap();
        fs::create_dir_all(&pipe_cache).unwrap();
        fs::create_dir_all(&dstorage).unwrap();

        fs::write(bin.join("larp.exe"), b"MZ-original-v68-payload").unwrap();
        fs::write(bin.join("larp.cd0e0a84.Khamcity-v68.exe"), b"MZ-original-v68-payload").unwrap();
        fs::write(saves.join("SARC0000"), b"story-save-v1").unwrap();
        fs::write(pipe_cache.join("created-pipelines.bin"), vec![0u8; 4096]).unwrap();
        fs::write(dstorage.join("data.bin"), b"keep-dstorage").unwrap();

        let ext_exe = base.join("external_v70.exe");
        fs::write(&ext_exe, b"MZ-new-v70-payload").unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_191, 1920, 1080);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.archived_builds.len(), 1);
        assert!(cfg.archived_builds[0].is_active);

        // Import new .exe build in-place -> archives v70, activates it, preserves saves & dstorage.
        let msg = cfg.import_build_from_file(&ext_exe).expect("import exe");
        assert!(msg.contains("Imported"), "got: {msg}");
        assert_eq!(fs::read(bin.join("larp.exe")).unwrap(), b"MZ-new-v70-payload");
        assert_eq!(fs::read(saves.join("SARC0000")).unwrap(), b"story-save-v1");

        // Rollback to archived v68.
        let v68_idx = cfg.archived_builds.iter().position(|b| b.name.contains("Khamcity-v68")).expect("v68 archived");
        cfg.selected_build = v68_idx;
        let rb = cfg.switch_to_selected_build().expect("rollback");
        assert!(rb.contains("Switched active build"), "got: {rb}");
        assert_eq!(fs::read(bin.join("larp.exe")).unwrap(), b"MZ-original-v68-payload");

        // Backup saves, mutate live save, then restore backup.
        cfg.backup_saves_now().expect("backup saves");
        assert!(!cfg.save_backups.is_empty());
        fs::write(saves.join("SARC0000"), b"corrupted-save").unwrap();
        cfg.selected_backup = 0;
        cfg.restore_selected_backup().expect("restore backup");
        assert_eq!(fs::read(saves.join("SARC0000")).unwrap(), b"story-save-v1");

        // Safe cache clear deletes pipelines/shaders ONLY and preserves saves + dstorage.
        cfg.clear_shader_pipeline_cache().expect("clear cache");
        assert!(!pipe_cache.exists());
        assert!(dstorage.join("data.bin").is_file());
        assert_eq!(fs::read(saves.join("SARC0000")).unwrap(), b"story-save-v1");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn reset_graphics_to_console_standard_clears_hidden_overrides_only() {
        let base = std::env::temp_dir().join(format!("hurricane_console_std_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(base.join("hurricane.ini"), "[hurricane]\r\ngraphics_reset_migrated_v97 = 1\r\n").unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\nresolution = 2560x1440\r\nupscaler = dlss\r\nframe_generation = 2x\r\ntaa = 0\r\nped_density = 150%\r\n[untested]\r\ndesired_fps = 60\r\nobject_detail_distance = 1\r\n",
        )
        .unwrap();

        let hw = test_hw(GpuVendor::Nvidia, 24_576, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.custom_f10_overrides, 3);

        let msg = cfg.reset_graphics_to_console_standard().expect("reset");
        assert!(msg.contains("3 override(s)"), "got: {msg}");
        assert_eq!(cfg.custom_f10_overrides, 0);
        assert_eq!(cfg.ped_density, "100%");
        let after = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(after.contains("resolution = 2560x1440"));
        assert!(after.contains("upscaler = dlss"));
        assert!(after.contains("frame_generation = 2x"));
        assert!(after.contains("taa = default"));
        assert!(after.contains("desired_fps = default"));
        assert!(after.contains("object_detail_distance = default"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn redact_user_path_masks_windows_username_cleanly() {
        assert_eq!(
            redact_user_path_with(r"C:\Users\JaneDoe\Desktop\Game", None),
            r"C:\Users\<user>\Desktop\Game"
        );
        assert_eq!(
            redact_user_path_with(r"D:\Profiles\John Smith\Games\Title", Some(r"D:\Profiles\John Smith")),
            r"D:\Profiles\<user>\Games\Title"
        );
        assert_eq!(
            redact_user_path_with(r"C:\Games\Hurricane\game", None),
            r"C:\Games\Hurricane\game"
        );
    }

    #[test]
    fn upscaler_off_writes_native_1_1_scaling_mode() {
        let base = std::env::temp_dir().join(format!("hurricane_native_scale_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        let hw = test_hw(GpuVendor::Amd, 16_384, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        cfg.upscaler = "off".to_owned();
        cfg.frame_generation = "off".to_owned();
        cfg.save_all().expect("save_all off");
        let off_ini = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(off_ini.contains("scaling_mode = 1/1"), "upscaler=off must write scaling_mode=1/1: {off_ini}");

        cfg.upscaler = "fsr".to_owned();
        cfg.save_all().expect("save_all fsr");
        let fsr_ini = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(fsr_ini.contains("scaling_mode = default"), "upscaler=fsr must reset scaling_mode=default: {fsr_ini}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn auto_detects_scarlett_game_dir_from_siblings_and_parent_browse() {
        let base = std::env::temp_dir().join(format!("hurricane_autodetect_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Hurricane");
        let game = base.join("ScarlettTitle").join("game");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join(TITLE_EXE), b"MZ").unwrap();

        // 1. Parent-folder browse drills down cleanly to the exact folder containing game_scarlett_master.exe
        assert_eq!(resolve_game_dir_in(&base, 3).as_deref(), Some(game.as_path()));
        assert_eq!(resolve_game_dir_in(&base.join("ScarlettTitle"), 3).as_deref(), Some(game.as_path()));

        // 2. Startup auto-detection finds sibling game folder and persists game-dir.txt
        let hw = test_hw(GpuVendor::Nvidia, 16_384, 1920, 1080);
        let mut cfg = LauncherConfig::load(root.clone(), &hw);
        assert!(!cfg.game_dir_valid());
        let msg = cfg.auto_detect_game_dir().expect("auto-detected game dir");
        assert!(msg.contains("Auto-detected game folder"));
        assert!(cfg.game_dir_valid());
        assert_eq!(PathBuf::from(&cfg.game_dir), game);
        assert!(root.join("game-dir.txt").is_file());

        // 3. Sibling game-dir.txt reuse works even when game lives elsewhere
        let root2 = base.join("Hurricane2");
        fs::create_dir_all(&root2).unwrap();
        let mut cfg2 = LauncherConfig::load(root2.clone(), &hw);
        assert!(cfg2.auto_detect_game_dir().is_some());
        assert_eq!(PathBuf::from(&cfg2.game_dir), game);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn launcher_never_overwrites_user_controls_ini() {
        let base = std::env::temp_dir().join(format!("hurricane_ctrl_untouched_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("data").join("7952987A")).unwrap();
        let ctrl_path = base.join("controls.ini");
        let original = "# Custom user binds\r\nprofile = classic\r\nflight_pitch_up = K\r\n";
        fs::write(&ctrl_path, original).unwrap();

        let hw = test_hw(GpuVendor::Nvidia, 16_384, 2560, 1440);
        let cfg = LauncherConfig::load(base.clone(), &hw);
        cfg.save_all().expect("save_all");

        let after = fs::read_to_string(&ctrl_path).unwrap();
        assert_eq!(after, original, "launcher must leave controls.ini completely untouched");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn risky_shadow_and_taa_overrides_detected_and_cleared_by_reset() {
        let base = std::env::temp_dir().join(format!("hurricane_shadow_health_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(base.join("hurricane.ini"), "[hurricane]\r\ngraphics_reset_migrated_v97 = 1\r\n").unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\nupscaler = fsr\r\ntaa = 0\r\ndirectional_screen_space_shadow_quality = 3\r\nrt_directional_shadows = ultra\r\nrt_local_shadows = ultra\r\n",
        )
        .unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_176, 1920, 1080);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.risky_shadow_overrides.len(), 4);
        assert!(cfg.risky_shadow_overrides.iter().any(|s| s.contains("taa=0")));
        assert!(cfg.risky_shadow_overrides.iter().any(|s| s.contains("directional_screen_space_shadow_quality=3")));
        assert!(cfg.risky_shadow_overrides.iter().any(|s| s.contains("rt_directional_shadows=ultra")));
        assert!(cfg.risky_shadow_overrides.iter().any(|s| s.contains("rt_local_shadows=ultra")));

        cfg.reset_graphics_to_console_standard().expect("reset clears risky shadow overrides");
        assert!(cfg.risky_shadow_overrides.is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn kept_mips_omits_balanced_and_lowvram_auto_while_keeping_enthusiast_and_ultrawide_hud_gate() {
        let base = std::env::temp_dir().join(format!("hurricane_v885_vram_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("data").join("7952987A")).unwrap();

        let hw24 = test_hw(GpuVendor::Nvidia, 24_576, 3440, 1440);
        let hw16 = test_hw(GpuVendor::Nvidia, 16_300, 3440, 1440);
        let hw8 = test_hw(GpuVendor::Nvidia, 8_188, 1920, 1080);

        let mut cfg = LauncherConfig::load(base.clone(), &hw16);
        assert_eq!(cfg.launch_kept_mips_mb(&hw24), Some(1536));
        assert_eq!(cfg.launch_kept_mips_mb(&hw16), None);
        assert_eq!(cfg.launch_kept_mips_mb(&hw8), None);
        cfg.kept_mips_override = "512".into();
        assert_eq!(cfg.launch_kept_mips_mb(&hw16), Some(512));

        assert!(RESOLUTION_PRESETS.contains(&"5120x1440"));
        assert!(!RESOLUTION_PRESETS.contains(&"2560x1080"));
        assert!(!cfg.ultrawide_virtual_hud);
        assert!(!cfg.ultrawide_virtual_hud_active(&hw16));
        cfg.ultrawide_virtual_hud = true;
        assert!(cfg.ultrawide_virtual_hud_active(&hw16));
        cfg.save_all().unwrap();
        let saved_ini = fs::read_to_string(cfg.data_title_dir().join("settings.ini")).unwrap();
        assert_eq!(ini_get(&saved_ini, "hud_placement").as_deref(), Some("screen edges"));
        cfg.ultrawide_virtual_hud = false;
        cfg.save_all().unwrap();
        let saved_ini = fs::read_to_string(cfg.data_title_dir().join("settings.ini")).unwrap();
        assert_eq!(ini_get(&saved_ini, "hud_placement").as_deref(), Some("centered"));
        cfg.ultrawide_virtual_hud = true;
        cfg.console = "series-s".into();
        assert!(!cfg.ultrawide_virtual_hud_active(&hw16));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn graphics_presets_apply_persist_and_detect_custom_f10_drift() {
        let base = std::env::temp_dir().join(format!("hurricane_v90_presets_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("data").join("7952987A")).unwrap();

        let hw = test_hw(GpuVendor::Amd, 16_176, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.graphics_preset, GraphicsPreset::Medium);
        assert_eq!(cfg.console, "series-x");
        assert!(cfg.truekeys_enabled);

        // Apply every selectable preset and verify valid keys, densities, zero drift,
        // and strict shadow/TAA safety invariant across save + fresh reload.
        for &preset in &GraphicsPreset::SELECTABLE {
            cfg.apply_graphics_preset(preset).expect("apply preset");
            assert_eq!(cfg.graphics_preset, preset);
            assert_eq!(cfg.console, preset.console_for());
            assert_eq!(cfg.custom_f10_overrides, 0);
            assert!(cfg.risky_shadow_overrides.is_empty());

            let ini = fs::read_to_string(cfg.data_title_dir().join("settings.ini")).unwrap();
            for risky in [
                "taa",
                "directional_screen_space_shadow_quality",
                "rt_directional_shadows",
                "rt_local_shadows",
            ] {
                assert!(
                    ini_get(&ini, risky).is_none_or(|v| v.eq_ignore_ascii_case("default")),
                    "Preset {preset:?} touched forbidden key {risky}"
                );
            }

            let reloaded = LauncherConfig::load(base.clone(), &hw);
            assert_eq!(reloaded.graphics_preset, preset, "Reloaded preset mismatch for {preset:?}");
            assert_eq!(reloaded.custom_f10_overrides, 0);
            assert!(reloaded.risky_shadow_overrides.is_empty());
        }

        // Modifying a managed F10 key in settings.ini flips reloaded preset to Custom and is preserved.
        let set_path = cfg.data_title_dir().join("settings.ini");
        let cur_ini = fs::read_to_string(&set_path).unwrap();
        let mutated = ini_upsert(&cur_ini, Some("untested"), "grass_lod", "4");
        fs::write(&set_path, mutated).unwrap();
        let custom_cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(custom_cfg.graphics_preset, GraphicsPreset::Custom);
        assert_eq!(custom_cfg.custom_f10_overrides, 1);
        custom_cfg.truekeys_enabled.then_some(());
        custom_cfg.save_all().expect("save_all preserves custom settings");
        let after_save = fs::read_to_string(&set_path).unwrap();
        assert_eq!(ini_get(&after_save, "grass_lod").as_deref(), Some("4"));

        // Re-applying High cleans up the drift cleanly back to High + 0 custom overrides.
        let mut custom_cfg = custom_cfg;
        custom_cfg.apply_graphics_preset(GraphicsPreset::High).expect("apply High");
        assert_eq!(custom_cfg.graphics_preset, GraphicsPreset::High);
        assert_eq!(custom_cfg.custom_f10_overrides, 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn first_person_layer_key_does_not_cause_false_custom_preset() {
        let base = std::env::temp_dir().join(format!("hurricane_v90_fp_drift_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(
            base.join("hurricane.ini"),
            "graphics_preset = custom\r\n",
        )
        .unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\nresolution = 2560x1440\r\nfirst_person = off\r\nvignette = on\r\n",
        )
        .unwrap();

        let hw = test_hw(GpuVendor::Nvidia, 16_300, 2560, 1440);
        let cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.graphics_preset, GraphicsPreset::Medium);

        // Real engine quality override still resolves to Custom.
        let cur_ini = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            ini_upsert(&cur_ini, Some("untested"), "grass_lod", "4"),
        )
        .unwrap();
        let mutated = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(mutated.graphics_preset, GraphicsPreset::Custom);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn inherited_ab_env_allowlist_forwards_only_diagnostic_upscaler_switches() {
        for key in [
            "LARP_SECONDARY_BIAS",
            "LARP_DLSS_PRESET",
            "LARP_DLSS_JITTER",
            "LARP_DLSS_REACTIVE",
            "LARP_DLSS_LOG",
            "LARP_FFX_MASKS",
            "LARP_FFX_HALTON",
            "LARP_FFX_MV_JITTERED",
            "LARP_FFX_EXPOSURE",
            "LARP_MIP_BIAS_FILTER",
        ] {
            assert!(is_inherited_env_allowed(key), "{key} should be forwarded");
        }
        for blocked in ["LARP_FAST_LEGACY_MUL", "LARP_DATA_DIR", "LARP_UNKNOWN", "LARP_CONTROLS"] {
            assert!(!is_inherited_env_allowed(blocked), "{blocked} must be stripped");
        }
    }

    #[test]
    fn ultrawide_launch_env_passes_preset_or_toggle_and_yields_to_external_mod() {
        let base = std::env::temp_dir().join(format!("hurricane_uw_env_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("data").join("7952987A")).unwrap();

        let hw_16_9 = test_hw(GpuVendor::Nvidia, 16_300, 2560, 1440);
        let cfg_16_9 = LauncherConfig::load(base.clone(), &hw_16_9);
        assert_eq!(cfg_16_9.ultrawide_launch_env(&hw_16_9), None);

        let hw_3440 = test_hw(GpuVendor::Nvidia, 16_300, 3440, 1440);
        let mut cfg_3440 = LauncherConfig::load(base.clone(), &hw_3440);
        assert_eq!(cfg_3440.resolution, "3440x1440");
        assert_eq!(
            cfg_3440.ultrawide_launch_env(&hw_3440),
            Some(("LARP_RESOLUTION", "3440x1440".to_owned()))
        );
        // Even with "default" on a 3440x1440 display, Auto resolves to 3440x1440.
        cfg_3440.resolution = "default".to_owned();
        assert_eq!(
            cfg_3440.ultrawide_launch_env(&hw_3440),
            Some(("LARP_RESOLUTION", "3440x1440".to_owned()))
        );

        let hw_5120 = test_hw(GpuVendor::Nvidia, 16_300, 5120, 1440);
        let cfg_5120 = LauncherConfig::load(base.clone(), &hw_5120);
        assert_eq!(cfg_5120.resolution, "5120x1440");
        assert_eq!(
            cfg_5120.ultrawide_launch_env(&hw_5120),
            Some(("LARP_ULTRAWIDE", "1".to_owned()))
        );

        let hw_2560_uw = test_hw(GpuVendor::Nvidia, 16_300, 2560, 1080);
        let cfg_2560_uw = LauncherConfig::load(base.clone(), &hw_2560_uw);
        assert_eq!(
            cfg_2560_uw.ultrawide_launch_env(&hw_2560_uw),
            Some(("LARP_ULTRAWIDE", "1".to_owned()))
        );

        // External enabled VI-Ultrawide mod in Larp\mods\ takes priority over built-in env.
        cfg_3440.mods.push(ModEntry {
            name: "VI-Ultrawide.asi".to_owned(),
            path: base.join("mods").join("VI-Ultrawide.asi"),
            enabled: true,
            required_deps: Vec::new(),
            missing_deps: Vec::new(),
            version: None,
        });
        assert_eq!(cfg_3440.ultrawide_launch_env(&hw_3440), None);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn capture_mode_enables_composed_borderless_and_normal_thin_priority() {
        let base = std::env::temp_dir().join("hurricane_test_capture_mode_v93");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::create_dir_all(&base);
        let hw = test_hw(GpuVendor::Nvidia, 24_000, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        cfg.capture_mode = false;
        assert_eq!(cfg.borderless_composed_env(), "0");
        assert_eq!(cfg.thin_priority_env(), None);

        cfg.capture_mode = true;
        assert_eq!(cfg.borderless_composed_env(), "1");
        assert_eq!(cfg.thin_priority_env(), Some("normal-unthrottled"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn v97_migration_resets_graphics_once_while_preserving_resolution_ultrawide_and_console() {
        let base = std::env::temp_dir().join("hurricane_test_v97_graphics_reset");
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(
            base.join("hurricane.ini"),
            "[hurricane]\r\n\
             graphics_mode = custom\r\n\
             graphics_preset = ultra\r\n\
             ultrawide_virtual_hud = 1\r\n\
             fps_cap_migrated_v88 = 1\r\n\
             fps_cap_migrated_v89 = 1\r\n\
             perf_overlay_migrated_v94 = 1\r\n",
        )
        .unwrap();
        fs::write(data_dir.join("menu_style.ini"), "console = series-s\r\ndisplay_mode = windowed\r\n").unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\n\
             resolution = 3440x1440\r\n\
             frame_rate = 60\r\n\
             frame_generator = fsr\r\n\
             depth_of_field = off\r\n\
             hdr = on\r\n\
             language = de\r\n\
             [untested]\r\n\
             global_illumination_quality = high\r\n",
        )
        .unwrap();

        let hw = test_hw(GpuVendor::Amd, 24_000, 3440, 1440);
        let cfg = LauncherConfig::load(base.clone(), &hw);
        assert!(cfg.graphics_reset_migrated_v97);
        assert_eq!(cfg.console, "series-s");
        assert_eq!(cfg.graphics_mode, GraphicsMode::SeriesS);
        assert_eq!(cfg.graphics_preset, GraphicsPreset::Low);
        assert_eq!(cfg.resolution, "3440x1440");
        assert!(cfg.ultrawide_virtual_hud);
        assert_eq!(cfg.display_mode, "windowed");
        assert_eq!(cfg.frame_rate, "default");
        assert!(cfg.depth_of_field);
        assert!(!cfg.hdr);

        let saved_set = read_text_no_bom(&data_dir.join("settings.ini"));
        assert_eq!(ini_get(&saved_set, "frame_generator").as_deref(), Some("default"));
        assert_eq!(ini_get(&saved_set, "language").as_deref(), Some("en"));
        assert_eq!(ini_get(&saved_set, "global_illumination_quality").as_deref(), Some("default"));
        assert_eq!(ini_get(&saved_set, "resolution").as_deref(), Some("3440x1440"));

        // Subsequent edits must survive reload once migrated.
        let mut cfg2 = cfg;
        cfg2.frame_rate = "120".to_owned();
        cfg2.hdr = true;
        cfg2.save_all().unwrap();
        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(reloaded.frame_rate, "120");
        assert!(reloaded.hdr);

        let _ = fs::remove_dir_all(&base);
    }
}

/// Syncs `bin\truekeys\` runtime assets (`truekeys.dll`, `input_icons_truekeys.gfx`, licenses)
/// without overwriting an existing user-customized `truekeys.ini`.
pub(crate) fn sync_truekeys_dir(src: &Path, dst: &Path) -> usize {
    if !src.is_dir() {
        return 0;
    }
    let _ = fs::create_dir_all(dst);
    let mut copied = 0usize;
    for name in [
        "truekeys.dll",
        "input_icons_truekeys.gfx",
        "LICENSE.txt",
        "THIRD-PARTY.txt",
    ] {
        let s = src.join(name);
        if s.is_file() && fs::copy(&s, dst.join(name)).is_ok() {
            copied += 1;
        }
    }
    let src_ini = src.join("truekeys.ini");
    let dst_ini = dst.join("truekeys.ini");
    if src_ini.is_file() && !dst_ini.is_file() && fs::copy(&src_ini, &dst_ini).is_ok() {
        copied += 1;
    }
    copied
}
