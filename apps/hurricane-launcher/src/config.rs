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
    _ => "Hurricane-v2.6.5",
};

/// Stable ABI stamp embedded into `bin\hurricane-native.exe` by `hurricane-builder`.
/// Bump ONLY when the patched executable layout changes — never tie to `BUILD_TAG`, because
/// rewriting `hurricane-native.exe` on every update invalidates Windows `D3DSCache` and AMD `DxcCache`.
pub const NATIVE_BUILDER_ABI_TAG: &str = "Hurricane-Native-v2";

/// Preserves the previous non-empty `logs\play.log` as `logs\play.prev.log` before truncating
/// for a new launch so crash logs survive an immediate relaunch.
pub fn rotate_play_log(logs_dir: &Path) {
    let current = logs_dir.join("play.log");
    let prev = logs_dir.join("play.prev.log");
    if let Ok(meta) = fs::metadata(&current)
        && meta.is_file()
        && meta.len() > 0
    {
        if fs::rename(&current, &prev).is_err() {
            let _ = fs::copy(&current, &prev);
        }
    }
}

/// User engine selection in `hurricane.ini` (`engine = auto|native|classic`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EngineMode {
    Auto,
    NativeDx12,
    Classic,
}

impl EngineMode {
    pub fn as_ini(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::NativeDx12 => "native",
            Self::Classic => "classic",
        }
    }

    pub fn from_ini(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "native" | "dx12" | "native-dx12" => Self::NativeDx12,
            "classic" | "legacy" => Self::Classic,
            _ => Self::Auto,
        }
    }
}

/// Resolved runtime engine used on PLAY.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResolvedEngine {
    NativeDx12,
    Classic,
}

/// True only in personal admin builds (`cargo build -p hurricane-launcher --features admin-tools`).
/// Public releases compile with `false` so heavy GPU debug toggles are hidden and ignored.
pub const ADMIN_TOOLS_COMPILED: bool = cfg!(feature = "admin-tools");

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
        "bvh_quality",
        "rt_directional_shadows",
        "rt_lod_light_shadows",
        "rt_dynamic_shadows",
        "directional_shadow_quality",
        "local_shadow_quality",
        "shadow_soft_shadows",
        "directional_screen_space_shadow_quality",
        "shadow_alpha_shadow_quality",
        "shadow_alpha_tinted_shadows",
        "shadow_grass_shadows",
        "shadow_long_shadows",
        "shadow_particle_shadows",
        "world_height_shadow_quality",
        "global_illumination_quality",
        "lighting_quality",
        "reflection_quality",
        "full_reflections",
        "mirror_quality",
        "volumetrics_quality",
        "volumetrics_lighting_quality",
        "volumetrics_raymarch_resolution_unclamped",
        "water_quality",
        "water_lighting_quality",
        "water_simulation_quality",
        "water_surface_wave_sim_quality",
        "water_reflection_res_x",
        "water_reflection_res_y",
        "particle_quality",
        "tree_quality",
        "tree_tessellation_enabled",
        "imposter_quality",
        "tessellation",
        "texture_quality",
        "pom_quality",
        "subsurface_scatter_quality",
        "async_compute_enabled",
        "damage_models_enabled",
        "decal_quality",
        "decoration_resolution_shift",
        "deepsurface_quality",
        "fur_display_quality",
        "hair_gpu_memory_budget",
        "hair_simulation_quality",
        "ped_max_texture_quality",
        "ped_prop_max_texture_quality",
        "vehicle_max_texture_quality",
        "vehicle_hd_count",
        "weapon_max_texture_quality",
        "map_msaa",
        "vrs_enabled",
        "timecycle_quality",
        "lod_scale",
        "grass_lod",
        "texture_streaming_quality",
        "max_tex_upgrades_per_frame",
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
            "ultra" | "ps5-pro" | "pro" => Some(Self::Ultra),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Potato => "FPS Saver",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Ultra => "Ultra",
            Self::Custom => "Custom (F10)",
        }
    }

    pub fn summary_label(self) -> &'static str {
        match self {
            Self::Potato => "FPS Saver (Series S)",
            Self::Low => "Low (Series S)",
            Self::Medium => "Medium (Series X)",
            Self::High => "High (Series X)",
            Self::Ultra => "Ultra (Series X)",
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
            Self::Low | Self::Medium | Self::Ultra | Self::Custom => ("100%", "100%"),
            Self::High => ("125%", "125%"),
        }
    }

    pub fn texture_detail(self) -> &'static str {
        "full"
    }

    pub fn upscaler_mode(self) -> &'static str {
        match self {
            Self::Potato | Self::Low => "performance",
            Self::Medium => "balanced",
            Self::High | Self::Ultra | Self::Custom => "quality",
        }
    }

    pub fn expected_override(self, key: &str) -> Option<&'static str> {
        // Clean 5-tier preset ladder grounded in verified Series S / Series X engine defaults:
        // - FPS Saver (Potato) -> Series S stock baseline + safe distance/density/reflection-res trims
        //                         (keeps GI, lighting, SSS, POM, particles, directional/soft shadows,
        //                         mirrors, level-4 water/volumetrics, and full textures untouched)
        // - Low                -> None (authentic Xbox Series S stock baseline)
        // - Medium             -> None (authentic Xbox Series X stock baseline)
        // - High               -> Series X + High PC lighting/shadows/GI/SSS/POM/water-res/LOD
        //                         (keeps reflection_quality, level-4 water/volumetrics,
        //                         volumetrics_lighting_quality, and tree_tessellation_enabled at default)
        // - Ultra              -> Series X + max safe detail (Ultra BVH, Ultra character/vehicle textures,
        //                         VRS off, High GI/lighting/shadows/POM/water-sim/hair/decals; keeps
        //                         level-4 water/volumetrics, safe reflections, and experimental flags opt-in)
        if self == Self::Ultra {
            return match key {
                "bvh_quality"
                | "ped_max_texture_quality"
                | "ped_prop_max_texture_quality"
                | "vehicle_max_texture_quality" => Some("ultra"),
                "rt_directional_shadows" => Some("low"),
                "volumetrics_lighting_quality" | "timecycle_quality" => Some("medium"),
                "global_illumination_quality"
                | "mirror_quality"
                | "directional_shadow_quality"
                | "local_shadow_quality"
                | "shadow_soft_shadows"
                | "lighting_quality"
                | "particle_quality"
                | "subsurface_scatter_quality"
                | "tessellation"
                | "decal_quality"
                | "deepsurface_quality"
                | "fur_display_quality"
                | "hair_gpu_memory_budget"
                | "hair_simulation_quality"
                | "texture_streaming_quality"
                | "pom_quality"
                | "shadow_alpha_shadow_quality"
                | "shadow_grass_shadows"
                | "water_lighting_quality"
                | "water_simulation_quality"
                | "water_surface_wave_sim_quality"
                | "weapon_max_texture_quality" => Some("high"),
                "rt_dynamic_shadows"
                | "async_compute_enabled"
                | "damage_models_enabled"
                | "shadow_alpha_tinted_shadows"
                | "shadow_particle_shadows" => Some("on"),
                "tree_tessellation_enabled" | "vrs_enabled" => Some("off"),
                "vehicle_hd_count" => Some("2"),
                "decoration_resolution_shift" => Some("0"),
                _ => None,
            };
        }
        if self == Self::Potato {
            return match key {
                "lod_scale" | "grass_lod" => Some("0.5"),
                "water_reflection_res_x" => Some("256"),
                "water_reflection_res_y" => Some("128"),
                "max_tex_upgrades_per_frame" => Some("2"),
                "shadow_particle_shadows" => Some("off"),
                _ => None,
            };
        }
        if self != Self::High {
            return None;
        }
        match key {
            "reflection_quality"
            | "volumetrics_quality"
            | "water_quality"
            | "volumetrics_lighting_quality"
            | "tree_tessellation_enabled" => None,
            "directional_shadow_quality"
            | "local_shadow_quality"
            | "shadow_soft_shadows"
            | "shadow_alpha_shadow_quality"
            | "shadow_grass_shadows"
            | "global_illumination_quality"
            | "lighting_quality"
            | "mirror_quality"
            | "particle_quality"
            | "tree_quality"
            | "imposter_quality"
            | "tessellation"
            | "pom_quality"
            | "subsurface_scatter_quality"
            | "texture_streaming_quality" => Some("high"),
            "shadow_long_shadows" | "shadow_particle_shadows" => Some("on"),
            "world_height_shadow_quality" => Some("1"),
            "water_reflection_res_x" => Some("1024"),
            "water_reflection_res_y" => Some("512"),
            "lod_scale" | "grass_lod" => Some("1.5"),
            "max_tex_upgrades_per_frame" => Some("10"),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModKind {
    /// Native `mods\` `.asi` / standalone `.dll` (ViceHook / ScriptHookVI / standalone).
    Native,
    /// ViceLua script folder in `mods\scripts\<mod>\main.lua` (toggled via `main.lua.disabled`).
    ViceLuaScript,
    /// VISE C/C++ `.asi` plugin in `bin\plugins\` (disabled in `bin\plugins\.disabled\`).
    VisePlugin,
    /// VISE Luau script in `bin\scripts\` (disabled in `bin\scripts\.disabled\`).
    ViseScript,
    /// VISE package directory in `bin\packages\<id>\` (disabled in `bin\packages\.disabled\<id>\`).
    VisePackage,
}

#[derive(Clone, Debug)]
pub struct ModMember {
    pub name: String,
    pub path: PathBuf,
    pub kind: ModKind,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub struct ModEntry {
    pub name: String,
    pub display_name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub kind: ModKind,
    pub members: Vec<ModMember>,
    pub required_deps: Vec<String>,
    pub missing_deps: Vec<String>,
    pub version: Option<String>,
    pub installer_dir: Option<String>,
    pub vise_only: bool,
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
    pub engine_mode: EngineMode, // Auto / NativeDx12 / Classic
    pub graphics_mode: GraphicsMode,
    pub graphics_preset: GraphicsPreset,
    pub truekeys_enabled: bool,
    pub profile: ProfileChoice, // Auto / Enthusiast / Balanced / LowVram
    pub skip_intro: bool,
    pub advanced_info: bool, // false = simple everyday UI (default), true = unlocks Advanced tab + technical details
    pub capture_mode: bool,  // Discord / OBS / Clips-friendly GPU pacing and worker priority (keeps exact borderless + VRR)
    pub adaptive_vrs: bool,     // Adaptive Tier 2 VRS on flat tiles (settings.ini [picture] adaptive_vrs; OFF by default)
    pub full_reflections: bool, // Full-detail car paint reflections (settings.ini full_reflections; OFF by default, ON in PS5 Pro)
    pub shadow_smoothing: bool, // Smooth 49-tap local lamp shadow filter (settings.ini [picture] shadow_smoothing; OFF by default)
    pub fast_simulation: bool,  // Throttle distant/off-screen ped, traffic, and sound simulation (settings.ini [picture] fast_simulation; ON by default)
    pub tree_lod_scale: String, // 3D tree model distance multiplier ("1x".."10x", default "1x")
    pub rt_ultra: String,            // Native DX12 Ultra RT reflections ("off" | "crisp" | "max", default "off")
    pub ultra_gi: bool,              // Native DX12 Ultra GI probe budget (settings.ini [picture] ultra_gi; OFF by default)
    pub rt_far_objects: bool,        // Opt-in distant RT reflections (hurricane.ini -> LARP_RT_FAR_OBJECTS=1; OFF by default to avoid zoom/exterior BLAS churn)
    pub amd_antilag2: bool,          // AMD Anti-Lag 2 low-latency frame-tick hold (auto-ON on AMD GPUs; hurricane.ini -> LARP_ANTILAG2=0 when off)
    pub sharp_shadows: bool,         // Sharp sun + night shadows preset (hurricane.ini -> LARP_SHADOW_FIX=1; OFF by default, half-res fix always ON)
    pub ram_trim: bool,              // Gentle idle driver shader-cache RAM trim under low memory (hurricane.ini -> LARP_RAM_TRIM=off when off; ON by default)
    pub sun_shadow_distance: String, // Native DX12 sun shadow cascade distance ("1x" | "1.5x" | "2x" | "2.5x" | "3x", default "1x")
    pub sharper_textures: bool,      // Native DX12 sharper streamed texture mip bias (settings.ini [picture] sharper_textures; OFF by default)
    pub independent_flip: bool, // Borderless Independent Flip topmost Z-order (hurricane.ini; ON by default)
    pub scope_precision: bool,  // FOV-scaled optical scope mouse aim (hurricane.ini; OFF by default)
    pub kbm_enabled: bool,      // Enable keyboard & mouse input (hurricane.ini; ON by default; OFF = controller-only)
    // Graphics
    pub resolution: String,         // "default" | "1920x1080" | "2560x1440" | ...
    pub ultrawide_virtual_hud: bool, // Experimental LARP_EXPERIMENTAL_VIRTUAL_HUD=1 (Series X 3440x1440 / 5120x1440)
    pub display_mode: String,       // "borderless" | "windowed"
    pub frame_rate: String,       // "default" (Unlimited) | "30" | "40" | "45" | "60" | "90" | "120"
    pub upscaler: String,         // "dlss" | "fsr" | "off"
    pub upscaler_mode: String,    // "native" | "ultra quality" | "quality" | "balanced" | "performance" | "ultra performance"
    pub dlss_preset: String,      // "auto" | "e" | "j" | "k" | "l" | "m" (default "auto" -> Preset E CNN)
    pub upscaler_sharpening: String, // "off" | "0.1" .. "1"
    pub texture_detail: String,   // "full" | "1 level down" | "2 levels down"
    pub frame_generation: String, // "2x" | "3x" | "4x" | "5x" | "6x" | "off"
    pub frame_generator: String,  // "default" (Auto) | "dlss" | "fsr" | "xess"
    pub fg_driving_pause: bool,   // false (default) -> LARP_FG_PAUSE_SPEED=0 so FG stays active while driving
    pub fg_backend: String,       // "streamline" | "ngx"
    pub mfg_unlocker: bool,
    pub ray_reconstruction: bool, // Experimental NVIDIA DLSS Ray Reconstruction (settings.ini)
    pub frame_warp: bool,         // NVIDIA Reflex 2 Frame Warp (settings.ini, Classic Core)
    pub reflex: String,           // NVIDIA Reflex in settings.ini: "default" | "off" | "on" | "boost"
    pub has_dlssd: bool,          // bin\dlss\nvngx_dlssd.dll detected on disk
    pub depth_of_field: bool,     // On (console default) | Off (crisper ADS / less FG character wobble)
    pub motion_blur: bool,        // settings.ini [picture] motion_blur
    pub rain_fix: bool,           // settings.ini [picture] rain_fix
    pub weather_mode: String,     // hurricane.ini: "varied" (default) | "fix" | "off"
    pub weather_variance: String, // hurricane.ini: "low" | "medium" | "high" (default) | "extreme"
    pub hdr: bool,
    pub hud_placement: String,    // "default" | "centered" | "screen edges"
    pub hud_scale: String,        // "default" | "50%" | "75%" | "100%" | "125%" | "150%"
    pub exposure: String,         // "default" | "-1.0" | "-0.5" | "0.0" | "+0.5" | "+1.0"
    pub first_person: bool,       // settings.ini [picture] first_person
    pub language: String,         // settings.ini [picture] language
    pub keep_graphics_pipelines: bool, // settings.ini [layer] keep_graphics_pipelines (64 GB+ RAM opt-in)
    pub ped_density: String,     // "0%" | "25%" | "50%" | "75%" | "100%" | "125%" | "150%" | "200%"
    pub vehicle_density: String, // "0%" | "25%" | "50%" | "75%" | "100%" | "125%" | "150%" | "200%"
    pub perf_overlay: String, // "0" | "mini" | "1"
    // Native PC Controls (`<root>\bindings.ini`, single source of truth — written only when edited)
    pub aim_sensitivity: String,     // AimSensitivity (default "0.0015")
    pub invert_y: bool,              // InvertY (0 / 1)
    pub vehicle_auto_center: String, // VehicleAutoCenter: "auto" | "on" | "off"
    pub prompt_icons: String,        // Prompts: "auto" | "keys" | "xbox" | "playstation"
    pub bindings_dirty: bool,
    pub keybinds_preview: Vec<(String, String)>,
    // Xbox settings.xml live clock health (`(desiredFPS, frameRateLimit)`)
    pub xml_clock_status: (Option<u32>, Option<u32>),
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
    pub audio_stereo_downmix: bool, // Opt-in 7.1.4 -> stereo downmix (LARP_AUDIO_STEREO_DOWNMIX=1) for virtual surround missing dialogue
    pub discord_rpc: bool,
    pub diagnostics_mode: bool,
    pub dred_mode: bool,
    pub pgo_gen_mode: bool,
    /// One-time migration flag so legacy v1-v87 `frame_rate = 60` (which used to run uncapped)
    /// migrates once to `default` (Unlimited) without overriding deliberate post-v88 `60` picks.
    pub fps_cap_migrated_v88: bool,
    /// One-time v89 migration flag so any pre-v89 non-Unlimited FPS cap migrates once to
    /// `default` (Unlimited) while keeping the FPS cap picker selectable afterward.
    pub fps_cap_migrated_v89: bool,
    /// One-time v99.6 migration flag so pre-v99.6 legacy caps start cleanly at `Unlimited`
    /// while preserving any optional cap the user manually selects afterward.
    pub fps_cap_migrated_v996: bool,
    /// One-time v94 migration flag so any saved `perf_overlay` auto-show resets once to `"0"`
    /// (hidden unless the user presses F9 or explicitly re-enables it in Settings).
    pub perf_overlay_migrated_v94: bool,
    /// One-time v97 migration flag resetting graphics/F10 settings to standard console defaults
    /// while preserving autodetected resolution/ultrawide, console profile, controls, mods & saves.
    pub graphics_reset_migrated_v97: bool,
    /// One-time v99.7 migration flag moving existing installs from TrueKeys to Hurricane's
    /// upgraded Built-in Native PC Controls (users can still opt back into TrueKeys afterward).
    pub truekeys_migrated_v997: bool,
    /// One-time v1.1.3 migration flag clearing v1.1.2's auto-seeded `high` overrides from
    /// Balanced (`series-x`) installs back to authentic Xbox Series X console defaults.
    pub balanced_clean_v113: bool,
    /// One-time v2.3.3 auto-heal flag resetting stale `profile = low-vram` and
    /// `stream_budget = 2000/3000` caps on 12+ GB GPUs back to `auto` / `default`.
    pub vram_budget_healed_v233: bool,
    // Mods, Saves, Builds & Cache
    pub mods: Vec<ModEntry>,
    pub has_vice_hook: bool,
    pub has_script_hook_vi: bool,
    pub has_vise: bool,
    pub vise_enabled: bool,
    pub vise_version: Option<String>,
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
    "LARP_FG_WITH_OPTISCALER",
    "LARP_MIPS_FRAME_BUDGET_US",
    "LARP_AUDIO_STEREO_DOWNMIX",
    "LARP_FSR_FG_DEBUG",
    "LARP_FSR_FG_DEPTH_COMP",
    "LARP_FSR_FG_SHADOW_FIX",
    "LARP_FSR_FG_PROXY",
    "LARP_FSR_FG_VERSION",
    "LARP_FSR_SWAPCHAIN_VERSION",
    "LARP_DSTORAGE_WORKERS",
    "LARP_FSR_VERSION",
    "LARP_FSR_MASKS",
    "LARP_SECONDARY_MIP_BIAS",
    "LARP_RT_DROP_CLEAR",
    "LARP_RT_COMPACT_PREBUILT",
    "LARP_RAY_BIN_OPT",
    "LARP_RR_FIREFLY",
    "LARP_RR_REFLECTION_BYPASS",
    "LARP_PC_RAYS_BATCH",
    "LARP_PC_RENDER_CHANGED",
    "LARP_PC_RENDER_ROWS_ALL",
    "LARP_WINDOW_CULL_BARRIER",
    "LARP_FMA_SPLIT",
    "LARP_AMD_FAST_FP",
    "LARP_HEAP_NONUNIFORM",
    "LARP_SUBMIT_PROF",
    "LARP_SUBRENDER_PHASE_PROF",
    "LARP_SUBRENDER_PROF",
    "LARP_RENDER_PROF",
    "LARP_PC_RENDER_TIMES",
    "LARP_HITCH_MS",
    "LARP_THIN_TRACE_MS",
    "LARP_THIN_TRACE_OPS",
    "LARP_SEND_AS_PREPARED",
    "LARP_SEND_AS_PREPARED_MAX_INFLIGHT",
    "LARP_SEND_AS_PREPARED_MIN_WEIGHT",
    "LARP_SEND_AS_PREPARED_PARTS",
    "LARP_ASYNC_CLOSE",
    "LARP_CBV_SCRATCH_REUSE",
    "LARP_COPY_SLAB_BINS",
    "LARP_HEAP_DIRECT",
    "LARP_HEAP_DIRECT_GAP",
    "LARP_OBJECT_DIRECT",
    "LARP_HEAP_SCATTER",
    "LARP_THIN_CORES",
    "LARP_THIN_THREADS",
    "LARP_SUBRENDER_FAST_POP",
    "LARP_SUBRENDER_A2_FIRST",
    "LARP_SUBRENDER_BOOST_PRIORITY",
    "LARP_SUBRENDER_WORKERS",
    "LARP_SUBRENDER_LPT",
    "LARP_LIGHTING_SPLIT",
    "LARP_P11_SPLIT",
    "LARP_AUDIO_CORES",
    "LARP_STRIPED_SWEEP",
    "LARP_THIN_PRIORITY",
    "LARP_TITLE_PRIORITY_MAX",
    "LARP_SINGLE_COPY_DRAIN",
    "LARP_INLINE_COPIES",
    "LARP_PARALLEL_OBJDIFF",
    "LARP_OBJDIRECT_WATCH",
    "LARP_OPT_FEED_UNLOCKED",
    "LARP_HEAP_GAP",
    "LARP_HEAP_PASS_DEFER_WAIT",
    "LARP_DSTORAGE_STORE_ZLIB",
    "LARP_ANISO_16",
    "LARP_RR_WATER",
    "LARP_DRIVER_CACHE_WARM",
    "LARP_RT_FULL_TLAS",
    "LARP_FRAME_WAITABLE_TIMER",
    "LARP_SWAPCHAIN_BUFFERS",
    "LARP_THIN_TAIL_BOOST",
    "LARP_THIN_EARLY_LARGE",
    "LARP_DESCRIPTOR_COARSE_STRIPES",
    "LARP_STAND_PREFETCH",
    "LARP_TRANSIENT_KEEP_ON_STREAM",
    "LARP_DESC_READ_YIELD",
    "LARP_SUBRENDER_DEFER_WAKE",
    "LARP_TEXTURE_AT_CACHE",
    "LARP_RECORD_PRIORITY",
    "LARP_DEFER_LISTS",
    "LARP_SUBMIT_AHEAD",
    "LARP_SUBMIT_AHEAD_TRANSLATE",
    "LARP_CARRIERS",
    "LARP_CARRIER_SMALL_WORDS",
    "LARP_CARRIER_RUN_WORDS",
    "LARP_PRELUDE_UPLOADS",
    "LARP_CARD_PRELUDE",
    "LARP_DEFER_CLOSE",
    "LARP_THIN_CAP_16T",
    "LARP_THIN_BACKGROUND_MAX",
    "LARP_THIN_BACKGROUND_PHASE",
    "LARP_THIN_SPIN_US",
    "LARP_SL_BUFFERS",
    "LARP_SL_REFLEX_SLEEP",
    "LARP_PROMOTED_CONTENT_REPLAY",
    "LARP_LOG_HITCH_DETAIL",
    "LARP_SUBRENDER_SKIP_YIELD",
    "LARP_SUBRENDER_WAVE_BOOST",
    "LARP_SNAPSHOT_SCATTER",
    "LARP_PAIR_GROUPS",
    "LARP_MESH_PACK_HALVES",
    "LARP_SCOPED_BARRIERS",
    "LARP_PRESENT_GATE",
    "LARP_TWIN_DIRECT",
    "LARP_DEPTH_STOPS",
    "LARP_KEPT_NEED",
    "LARP_PRESENT_ONE",
    "LARP_INDEPENDENT_FLIP",
    "LARP_SHADOW_RASTER",
    "LARP_ADAPTIVE_VRS",
    "LARP_SCOPE_PRECISION",
    "LARP_CABLE_AA",
    "LARP_DLSS_JITTER_32",
    "LARP_DLSS_BIAS_MASK",
    "LARP_RR_PRESET",
    "LARP_D3D12_DRED",
    "LARP_DROP_UNBUILT_RT",
    "LARP_EXPOSURE_UAV_BARRIER",
    "LARP_COPY_ENHANCED_BARRIER",
    "LARP_COMPILER_GUARD",
    "LARP_AMD_GFX_WAIT_MS",
    "LARP_AMD_COMPUTE_WAIT_MS",
    "LARP_AMD_PRETRANSLATE",
    "LARP_AMD_LIVE_COMPILE_THREADS",
    "LARP_BOUNDED_LOOPS",
    "LARP_MIP_BIAS",
    "LARP_ANISO_ALL",
    "LARP_RT_FAR_OBJECTS",
    "LARP_ANTILAG2",
    "LARP_SHADOW_FIX",
    "LARP_RAM_TRIM",
    "LARP_NGX_PRIORITY",
    "LARP_GLASS_PANES",
    "LARP_TREES_STAY",
    "LARP_RDNA2_NIGHT_SHADOWS",
    "LARP_RDNA2_BENT_CONES",
    "LARP_PC_RENDER_REUSE",
    "LARP_PC_RENDER_WRITTEN_PARTS",
    "LARP_PC_RENDER_EXACT_WAITS",
    "LARP_LIGHTING_SPLIT_3WAY",
    "LARP_LIGHTING_SPLIT_4WAY",
    "LARP_JOB_FUTEX",
    "LARP_TTAS_SPINFIX",
    "LARP_JOIN_WAKE",
    "LARP_MESH_TRIM",
    "LARP_CARD_AWAKE",
    "LARP_REFLEX_CPU_BOUND",
    "LARP_RR_FORCE",
    "LARP_RR_HIT_DISTANCE",
    "LARP_DLSS_MASK_COMBINE",
    "LARP_TITLE_DENOISERS",
    "LARP_HELPER_AT_ENTRY",
    "LARP_SUBMIT_ELIDE",
    "LARP_SUBMIT_DIAG",
];

fn is_inherited_env_allowed(key: &str) -> bool {
    UPSCALER_AB_ENV_ALLOWLIST
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(key))
}

impl LauncherConfig {
    pub const fn admin_tools_enabled(&self) -> bool {
        ADMIN_TOOLS_COMPILED
    }

    pub fn xess_fg_dlls_present(&self) -> bool {
        let dir = self.root_dir.join("bin").join("xess");
        dir.join("libxess_fg.dll").is_file() && dir.join("libxell.dll").is_file()
    }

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

    pub fn bin_native_exe(&self) -> PathBuf {
        self.root_dir.join("bin").join("hurricane-native.exe")
    }

    /// True when the Native DX12 runtime DLL, Agility SDK, and shader pack are staged in `bin\` (or `bin\D3D12\`).
    pub fn native_dx12_assets_ok(&self) -> bool {
        let bin = self.root_dir.join("bin");
        let d3d12 = bin.join("D3D12");
        let pack_ok = (d3d12.join("render.pack").is_file() && d3d12.join("render.pipelines").is_file())
            || (bin.join("render.pack").is_file() && bin.join("render.pipelines").is_file());
        bin.join("hurricane_dx12.dll").is_file()
            && d3d12.join("D3D12Core.dll").is_file()
            && pack_ok
    }

    /// True when an enabled external ultrawide mod DLL/ASI is present in `Larp\mods\`.
    pub fn has_external_ultrawide_mod(&self) -> bool {
        self.mods
            .iter()
            .any(|m| m.enabled && m.name.to_ascii_lowercase().contains("ultrawide"))
    }

    /// True only for genuine ultrawide aspect ratios (`> 16:9`, e.g. 21:9 / 32:9) or an active
    /// external ultrawide mod.
    pub fn is_true_ultrawide(&self, hw: &HardwareInfo) -> bool {
        if self.has_external_ultrawide_mod() {
            return true;
        }
        let (w, h) = self.effective_resolution_for(hw);
        h > 0 && u64::from(w) * 9 > u64::from(h) * 16
    }

    /// Estimates the internal render scale factor from launcher upscaler settings
    /// (used to check Native DX12's 4096-px tiled-lighting render-width ceiling).
    fn estimated_render_scale(&self) -> f64 {
        if self.upscaler.eq_ignore_ascii_case("off") {
            return 2.0 / 3.0;
        }
        match self.upscaler_mode.to_ascii_lowercase().as_str() {
            "native" | "dlaa" => 1.0,
            "ultra_quality" => 0.77,
            "balanced" => 0.58,
            "performance" => 0.50,
            "ultra_performance" => 0.33,
            _ => 2.0 / 3.0,
        }
    }

    /// Returns a plain-English reason if ultrawide/resolution settings require Classic Core under
    /// `EngineMode::Auto`; returns `None` when Native DX12 handles the resolution natively.
    pub fn native_dx12_ultrawide_fallback_reason(&self, hw: &HardwareInfo) -> Option<String> {
        if self.has_external_ultrawide_mod() {
            return Some("External ultrawide mod active — using Classic Core".to_owned());
        }
        let (w, h) = self.effective_resolution_for(hw);
        let scale = self.estimated_render_scale();
        let est_render_w = (f64::from(w) * scale).round() as u32;
        if est_render_w > 4096 {
            return Some(format!(
                "Render width > 4096 px ({w}×{h} at {:.0}%) — using Classic Core",
                scale * 100.0
            ));
        }
        if u64::from(w) * u64::from(h) > 14_400_000 {
            return Some(format!(
                "Output {w}×{h} exceeds Native DX12 pool limit — using Classic Core"
            ));
        }
        None
    }

    /// Resolves which engine core runs on PLAY and returns an optional plain-English status/fallback note.
    pub fn resolved_engine(&self, hw: &HardwareInfo) -> (ResolvedEngine, Option<String>) {
        match self.engine_mode {
            EngineMode::Classic => (ResolvedEngine::Classic, None),
            EngineMode::NativeDx12 => {
                if !self.native_dx12_assets_ok() {
                    (
                        ResolvedEngine::Classic,
                        Some("Native DX12 files missing in bin\\ — using Classic Core".to_owned()),
                    )
                } else if !hw.native_dx12.supported {
                    (
                        ResolvedEngine::Classic,
                        hw.native_dx12.reason.clone().or_else(|| {
                            Some("GPU does not meet Native DX12 requirements — using Classic Core".to_owned())
                        }),
                    )
                } else {
                    (ResolvedEngine::NativeDx12, None)
                }
            }
            EngineMode::Auto => {
                if let Some(reason) = self.native_dx12_ultrawide_fallback_reason(hw) {
                    (ResolvedEngine::Classic, Some(reason))
                } else if !self.native_dx12_assets_ok() {
                    (
                        ResolvedEngine::Classic,
                        Some("Native DX12 shader pack not installed — using Classic Core".to_owned()),
                    )
                } else if !hw.native_dx12.supported {
                    (
                        ResolvedEngine::Classic,
                        hw.native_dx12.reason.clone().or_else(|| {
                            Some("GPU does not meet Native DX12 requirements — using Classic Core".to_owned())
                        }),
                    )
                } else {
                    (ResolvedEngine::NativeDx12, None)
                }
            }
        }
    }

    /// Always `false`: every GPU passing the hardware DX12 12.1 + DXR 1.1 + Mesh + ReBAR
    /// probe runs Native DX12 automatically; unsupported GPUs are locked to Classic Core.
    pub fn is_native_dx12_experimental(&self, _hw: &HardwareInfo) -> bool {
        false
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

        // Optional FG-aware FPS cap: starts at `default` (Unlimited). One-time v99.6
        // migration clears any stale pre-v99.5 cap to Unlimited; manual choices afterward
        // are preserved cleanly in both F10 and the launcher (`0x660 = 1000`, `desired_fps = 60`
        // always stay locked so simulation speed stays 1.0x).
        let raw_frame_rate = ini_get(&set_text, "frame_rate")
            .or_else(|| ini_get(&opts_text, "frame_rate"))
            .map(|v| {
                let t = v.trim();
                if t.eq_ignore_ascii_case("uncapped") || t.eq_ignore_ascii_case("unlimited") || t == "0" {
                    "default"
                } else {
                    t
                }
            });
        let mut frame_rate = pick_one(
            raw_frame_rate,
            &["default", "240", "165", "144", "120", "90", "60", "40", "30", "20"],
            "default",
        );
        let fps_cap_migrated_v88 = true;
        let fps_cap_migrated_v89 = true;
        let fps_cap_migrated_v996_was = ini_bool(&kham_text, "fps_cap_migrated_v996", false);
        let migrated_fps_v996 = !fps_cap_migrated_v996_was && frame_rate != "default";
        if migrated_fps_v996 {
            frame_rate = "default".to_owned();
        }
        let fps_cap_migrated_v996 = true;
        let mut stream_budget = pick_one(ini_get(&opts_text, "stream_budget"), &["default", "2000", "3000", "4000", "5000"], "default");

        let console = pick_one(ini_get(&menu_text, "console"), &["series-x", "series-s"], "series-x");
        let display_mode = pick_one(
            ini_get(&set_text, "display_mode").or_else(|| ini_get(&menu_text, "display_mode")),
            &["borderless", "windowed"],
            "borderless",
        );
        let migrated_classic_menu = ini_get(&menu_text, "style")
            .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("new"));
        let default_fg_backend = if vendor == GpuVendor::Nvidia { "streamline" } else { "ngx" };
        let fg_backend_mismatch = ini_get(&menu_text, "fg_backend")
            .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case(default_fg_backend));
        let mfg_unlocker = ini_bool(&menu_text, "mfg_unlocker", false);
        let mut perf_overlay = pick_one(ini_get(&menu_text, "perf_overlay"), &["0", "mini", "1"], "0");
        let perf_overlay_migrated_v94_was = ini_bool(&kham_text, "perf_overlay_migrated_v94", false);
        let migrated_perf_v94 = !perf_overlay_migrated_v94_was && perf_overlay != "0";
        if migrated_perf_v94 {
            perf_overlay = "0".to_owned();
        }
        let perf_overlay_migrated_v94 = true;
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

        let mut vendor_sanitized = fg_backend_mismatch;
        let default_upscaler = match vendor {
            GpuVendor::Nvidia => "dlss",
            GpuVendor::Intel if root_dir.join("bin").join("xess").join("libxess.dll").is_file() => "xess",
            _ => "fsr",
        };
        let mut upscaler = pick_one(ini_get(&set_text, "upscaler"), &["dlss", "fsr", "xess", "off"], default_upscaler);
        if vendor != GpuVendor::Nvidia && upscaler == "dlss" {
            upscaler = default_upscaler.to_owned();
            vendor_sanitized = true;
        }
        let upscaler_mode = pick_one(
            ini_get(&set_text, "upscaler_mode"),
            &["quality", "balanced", "performance", "ultra quality", "native", "ultra performance"],
            "quality",
        );
        let dlss_preset = match ini_get(&set_text, "dlss_preset").as_deref().map(|s| s.trim().to_ascii_lowercase()) {
            Some(ref s) if matches!(s.as_str(), "e" | "j" | "k" | "l" | "m") => s.clone(),
            _ => "auto".to_owned(),
        };
        let upscaler_sharpening = pick_one(
            ini_get(&set_text, "upscaler_sharpening"),
            &["off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1"],
            "0.2",
        );
        let texture_detail = pick_one(
            ini_get(&set_text, "texture_detail"),
            &["full", "1 level down", "2 levels down"],
            "full",
        );
        let default_fg_gen = match vendor {
            GpuVendor::Nvidia => "dlss",
            GpuVendor::Intel
                if root_dir.join("bin").join("xess").join("libxess_fg.dll").is_file()
                    && root_dir.join("bin").join("xess").join("libxell.dll").is_file() =>
            {
                "xess"
            }
            _ => "fsr",
        };
        let raw_fg_gen = ini_get(&set_text, "frame_generator").map(|v| v.trim().to_ascii_lowercase());
        let frame_generator = match raw_fg_gen.as_deref() {
            Some("dlss") if vendor == GpuVendor::Nvidia => "dlss".to_owned(),
            Some("dlss") => {
                vendor_sanitized = true;
                default_fg_gen.to_owned()
            }
            Some("fsr") => "fsr".to_owned(),
            Some("xess") => "xess".to_owned(),
            Some("mvfg") => "mvfg".to_owned(),
            Some("auto" | "default") => "auto".to_owned(),
            _ => default_fg_gen.to_owned(),
        };
        let mut frame_generation = pick_one(
            ini_get(&set_text, "frame_generation"),
            &["2x", "3x", "4x", "5x", "6x", "off"],
            "2x",
        );
        // Option A: FSR automatically hands off 3x–6x to built-in MVFG, so AMD/non-NVIDIA
        // preserves 3x–6x for `auto`, `fsr`, and `mvfg`; only non-Intel XeSS is capped at 2x.
        if vendor != GpuVendor::Nvidia
            && !matches!(frame_generator.as_str(), "mvfg" | "auto" | "fsr")
            && matches!(frame_generation.as_str(), "3x" | "4x" | "5x" | "6x")
        {
            frame_generation = "2x".to_owned();
            vendor_sanitized = true;
        }
        let ray_reconstruction = if vendor == GpuVendor::Nvidia {
            ini_on_off(&set_text, "ray_reconstruction", false)
        } else {
            if ini_on_off(&set_text, "ray_reconstruction", false) {
                vendor_sanitized = true;
            }
            false
        };
        let frame_warp = if vendor == GpuVendor::Nvidia {
            ini_on_off(&set_text, "frame_warp", false)
        } else {
            if ini_on_off(&set_text, "frame_warp", false) {
                vendor_sanitized = true;
            }
            false
        };
        let stale_legacy_keys_in_ini = [
            "desired_fps",
            "hud_placement",
            "hud_scale",
            "exposure",
            "language",
            "audio_buffer",
            "keep_graphics_pipelines",
            "ped_density",
            "vehicle_density",
        ]
        .iter()
        .any(|k| ini_get(&set_text, k).is_some());
        let has_dlssd = vendor == GpuVendor::Nvidia
            && root_dir.join("bin").join("dlss").join("nvngx_dlssd.dll").is_file();
        let depth_of_field = ini_on_off(&set_text, "depth_of_field", true);
        let motion_blur = ini_on_off(&set_text, "motion_blur", true);
        let rain_fix = ini_on_off(&set_text, "rain_fix", true);
        let adaptive_vrs = ini_on_off(&set_text, "adaptive_vrs", false);
        let full_reflections = ini_on_off(&set_text, "full_reflections", false);
        let shadow_smoothing = ini_on_off(&set_text, "shadow_smoothing", false);
        let fast_simulation = ini_on_off(&set_text, "fast_simulation", true);
        let tree_lod_scale = {
            let raw = ini_get(&set_text, "tree_lod_scale").unwrap_or_default();
            let trimmed = raw.trim().trim_end_matches(['x', 'X']);
            match trimmed.parse::<u32>() {
                Ok(n @ 1..=10) => format!("{n}x"),
                _ => "1x".to_owned(),
            }
        };
        let rt_ultra = pick_one(
            ini_get(&set_text, "rt_ultra"),
            &["off", "crisp", "max"],
            "off",
        );
        let ultra_gi = ini_on_off(&set_text, "ultra_gi", false);
        let sun_shadow_distance = pick_one(
            ini_get(&set_text, "sun_shadow_distance"),
            &["1x", "1.5x", "2x", "2.5x", "3x"],
            "1x",
        );
        let sharper_textures = ini_on_off(&set_text, "sharper_textures", false);
        let reflex = pick_one(
            ini_get(&set_text, "reflex"),
            &["default", "off", "on", "boost"],
            "boost",
        );
        let hud_placement = "default".to_owned();
        let hud_scale = pick_one(
            ini_get(&set_text, "panel_scale").or_else(|| ini_get(&set_text, "hud_scale")),
            &["default", "75%", "100%", "125%", "150%", "200%"],
            "default",
        );
        let exposure = match ini_get(&set_text, "gamma").map(|s| s.trim().to_owned()) {
            Some(ref s) if s.eq_ignore_ascii_case("default") => "default".to_owned(),
            Some(ref s) if s.parse::<u32>().is_ok_and(|v| v <= 30) => s.parse::<u32>().unwrap().to_string(),
            _ => "default".to_owned(),
        };
        let first_person = ini_on_off(&set_text, "first_person", false);
        let language = "en".to_owned();
        let legacy_keep_pipelines_was = ini_bool(&kham_text, "keep_graphics_pipelines", false)
            || ini_on_off(&set_text, "keep_graphics_pipelines", false);
        let keep_graphics_pipelines = false;
        let audio_buffer = pick_one(
            ini_get(&set_text, "audio_buffer"),
            &["default", "low", "normal", "high", "safe"],
            "default",
        );
        let amd_anti_lag2 = !ini_get(&set_text, "reflex")
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false"));
        let hdr = ini_on_off(&set_text, "hdr", false);
        let ped_density = pick_density(
            ini_get(&set_text, "crowd_density").or_else(|| ini_get(&set_text, "ped_density")),
        );
        let vehicle_density = pick_density(
            ini_get(&set_text, "traffic_density").or_else(|| ini_get(&set_text, "vehicle_density")),
        );

        let mut profile = ini_get(&kham_text, "profile").map(ProfileChoice::from_ini).unwrap_or(ProfileChoice::Auto);
        let vram_budget_healed_v233_was = ini_bool(&kham_text, "vram_budget_healed_v233", false);
        let high_vram_gpu = hw.recommended_profile() != crate::hw::RigTier::LowVram;
        let mut healed_vram_budget_v233 = false;
        if high_vram_gpu && !vram_budget_healed_v233_was {
            if profile == ProfileChoice::LowVram {
                profile = ProfileChoice::Auto;
                healed_vram_budget_v233 = true;
            }
            if matches!(stream_budget.as_str(), "2000" | "3000") {
                stream_budget = "default".to_owned();
                healed_vram_budget_v233 = true;
            }
        }
        let vram_budget_healed_v233 = true;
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
        // Built-in Native PC Controls supersede TrueKeys; always migrate any legacy
        // `truekeys = 1` back to false so `LARP_TRUEKEYS=0` is always active.
        let truekeys_migrated_v997_was = ini_bool(&kham_text, "truekeys_migrated_v997", false);
        let migrated_truekeys_v997 = ini_bool(&kham_text, "truekeys", false);
        let truekeys_enabled = !ini_bool(&kham_text, "truekeys_user_off", false);
        let truekeys_migrated_v997 = true;
        let balanced_clean_v113_was = ini_bool(&kham_text, "balanced_clean_v113", false);
        let run_balanced_clean_v113 = has_existing_config
            && !balanced_clean_v113_was
            && graphics_mode == GraphicsMode::SeriesX
            && graphics_preset == GraphicsPreset::Medium
            && ini_get(&set_text, "reflection_quality").is_some_and(|v| v.eq_ignore_ascii_case("high"))
            && ini_get(&set_text, "lod_scale").is_some_and(|v| v.trim() == "1.5");
        let balanced_clean_v113 = true;
        let migrated_flag_missing = has_existing_config
            && (!fps_cap_migrated_v996_was
                || !perf_overlay_migrated_v94_was
                || !truekeys_migrated_v997_was
                || !balanced_clean_v113_was
                || !vram_budget_healed_v233_was);
        let skip_intro = ini_bool(&kham_text, "skip_intro", true);
        let advanced_info = ini_bool(&kham_text, "advanced_info", false);
        let capture_mode = ini_bool(&kham_text, "capture_mode", false);
        let independent_flip = ini_bool(&kham_text, "independent_flip", true);
        let scope_precision = ini_bool(&kham_text, "scope_precision", false);
        let kbm_enabled = ini_bool(&kham_text, "kbm_enabled", true);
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
        let ultrawide_virtual_hud = false;
        let audio_force_stereo = ini_bool(&kham_text, "audio_force_stereo", false);
        let audio_stereo_downmix = ini_bool(&kham_text, "audio_stereo_downmix", false);
        let discord_rpc = ini_bool(&kham_text, "discord_rpc", true);
        let fg_driving_pause = ini_bool(&kham_text, "fg_driving_pause", false);
        let rt_far_objects = ini_bool(&kham_text, "rt_far_objects", false);
        let amd_antilag2 = ini_bool(&kham_text, "amd_antilag2", true);
        let sharp_shadows = ini_bool(&kham_text, "sharp_shadows", false);
        let ram_trim = ini_bool(&kham_text, "ram_trim", true);
        let weather_mode = pick_one(
            ini_get(&kham_text, "weather_mode"),
            &["varied", "fix", "off"],
            "varied",
        );
        let weather_variance = pick_one(
            ini_get(&kham_text, "weather_variance"),
            &["low", "medium", "high", "extreme"],
            "high",
        );
        let diagnostics_mode = ini_bool(&kham_text, "diagnostics_mode", false);
        let dred_mode = ini_bool(&kham_text, "dred_mode", false);
        let pgo_gen_mode = ini_bool(&kham_text, "pgo_gen_mode", false);
        let engine_mode = ini_get(&kham_text, "engine")
            .map(EngineMode::from_ini)
            .unwrap_or(EngineMode::Auto);

        let mut cfg = Self {
            root_dir,
            game_dir,
            console,
            engine_mode,
            graphics_mode,
            graphics_preset,
            truekeys_enabled,
            profile,
            skip_intro,
            advanced_info,
            capture_mode,
            independent_flip,
            adaptive_vrs,
            full_reflections,
            shadow_smoothing,
            fast_simulation,
            tree_lod_scale,
            rt_ultra,
            ultra_gi,
            rt_far_objects,
            amd_antilag2,
            sharp_shadows,
            ram_trim,
            sun_shadow_distance,
            sharper_textures,
            scope_precision,
            kbm_enabled,
            resolution,
            ultrawide_virtual_hud,
            display_mode,
            frame_rate,
            upscaler,
            upscaler_mode,
            dlss_preset,
            upscaler_sharpening,
            texture_detail,
            frame_generation,
            frame_generator,
            fg_driving_pause,
            fg_backend: default_fg_backend.to_owned(),
            mfg_unlocker,
            ray_reconstruction,
            frame_warp,
            reflex,
            has_dlssd,
            depth_of_field,
            motion_blur,
            rain_fix,
            weather_mode,
            weather_variance,
            hdr,
            hud_placement,
            hud_scale,
            exposure,
            first_person,
            language,
            keep_graphics_pipelines,
            ped_density,
            vehicle_density,
            perf_overlay,
            aim_sensitivity: "0.0015".to_owned(),
            invert_y: false,
            vehicle_auto_center: "auto".to_owned(),
            prompt_icons: "auto".to_owned(),
            bindings_dirty: false,
            keybinds_preview: Vec::new(),
            xml_clock_status: (None, None),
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
            audio_stereo_downmix,
            discord_rpc,
            diagnostics_mode,
            dred_mode,
            pgo_gen_mode,
            fps_cap_migrated_v88,
            fps_cap_migrated_v89,
            fps_cap_migrated_v996,
            perf_overlay_migrated_v94,
            graphics_reset_migrated_v97: true,
            truekeys_migrated_v997,
            balanced_clean_v113,
            vram_budget_healed_v233,
            mods: Vec::new(),
            has_vice_hook: false,
            has_script_hook_vi: false,
            has_vise: false,
            vise_enabled: false,
            vise_version: None,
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
        cfg.scan_bindings();
        cfg.scan_xml_clock();
        if run_balanced_clean_v113 && !run_graphics_reset_v97 {
            let _ = cfg.reset_graphics_to_console_standard();
        }
        cfg.scan_console_overrides();
        ensure_truekeys_ini_current(&cfg.root_dir);
        if run_graphics_reset_v97 {
            cfg.apply_v97_standard_graphics_reset(vendor, &default_resolution);
        } else if migrated_fps_v996
            || migrated_perf_v94
            || migrated_classic_menu
            || migrated_truekeys_v997
            || healed_vram_budget_v233
            || migrated_flag_missing
            || vendor_sanitized
            || stale_legacy_keys_in_ini
            || legacy_keep_pipelines_was
        {
            // Persist migrated flags, uncapped `frame_rate = default` (Unlimited),
            // vendor-sanitized upscaler/FG/backend keys, and stripped legacy `desired_fps`
            // immediately so upgrading in-place refreshes disk state cleanly before PLAY.
            let _ = cfg.save_all();
        }
        cfg
    }

    /// Keys managed directly by the launcher's Graphics tab (kept intact when resetting
    /// hidden F10 engine overrides back to authentic Xbox Series X / Series S defaults).
    const LAUNCHER_SETTINGS_KEYS: &[&str] = &[
        "resolution",
        "display_mode",
        "frame_rate",
        "upscaler",
        "upscaler_mode",
        "dlss_preset",
        "upscaler_sharpening",
        "scaling_mode",
        "frame_generation",
        "frame_generator",
        "ray_reconstruction",
        "frame_warp",
        "depth_of_field",
        "motion_blur",
        "rain_fix",
        "adaptive_vrs",
        "shadow_smoothing",
        "fast_simulation",
        "tree_lod_scale",
        "rt_ultra",
        "ultra_gi",
        "sun_shadow_distance",
        "sharper_textures",
        "hdr",
        "crowd_density",
        "traffic_density",
        "ped_density",
        "vehicle_density",
        "reflex",
        "texture_detail",
        "nvapi_cvv",
        "hud_placement",
        "hud_scale",
        "panel_scale",
        "exposure",
        "gamma",
        "first_person",
        "audio_buffer",
        "keep_graphics_pipelines",
        "language",
    ];

    /// Layer/camera preferences in `settings.ini` that are not engine quality overrides, so
    /// setting e.g. `first_person = off` does not falsely mark `Medium`/`High` as `Custom (F10)`.
    const NON_PRESET_LAYER_KEYS: &[&str] = &[
        "first_person",
        "first_person_fov",
        "weather_fix",
        "hud_scale",
        "panel_scale",
        "upscaler_sharpening",
        "upscaler_sharpener",
        "dlss_preset",
        "upscaler_cable_aa",
        "adaptive_vrs",
        "exposure",
        "gamma",
        "hdr_paper_white",
        "hdr_peak_nits",
        "hdr_peak_brightness",
        "hdr_black_level",
        "hdr_brightness",
        "panel_key",
        "frame_pacing",
        "color_filter",
        "perf_alerts",
        "anisotropic_filtering",
        "texture_sharpness",
        "full_reflections",
        "shadow_smoothing",
        "fast_simulation",
        "tree_lod_scale",
        "rt_ultra",
        "ultra_gi",
        "sun_shadow_distance",
        "sharper_textures",
        "neural_rendering",
        "neural_rendering_preset",
        "neural_rendering_mode",
        "neural_rendering_quality",
        "neural_rendering_strength",
        "neural_rendering_light",
        "neural_rendering_ambient",
        "neural_rendering_detail",
        "neural_rendering_temporal",
        "neural_rendering_sharpness",
        "neural_rendering_specular",
        "neural_rendering_albedo",
        "neural_rendering_sun",
        "perf_alerts",
        "left_stick_sensitivity",
        "left_stick_curve",
        "right_stick_sensitivity",
        "right_stick_curve",
        "vignette",
        "aim_vignette",
        "dark_edges",
        "heat_haze",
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
                    // Hurricane v99.5 standard: `bvh_quality = medium` and legacy `desired_fps`
                    // do not flag the preset as `Custom (F10)`.
                    if (key == "bvh_quality" && val.eq_ignore_ascii_case("medium"))
                        || key == "desired_fps"
                    {
                        continue;
                    }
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
                            if !matches_preset && val.parse::<f32>().is_ok_and(|n| n > 0.0) {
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
        let any_managed_override = GraphicsPreset::MANAGED_UNTESTED_KEYS.iter().any(|&key| {
            seen.get(key)
                .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("default"))
        });
        if self.graphics_preset == GraphicsPreset::Custom {
            if quality_mismatches == 0 && !any_managed_override {
                self.graphics_preset = if self.console == "series-s" {
                    GraphicsPreset::Low
                } else {
                    GraphicsPreset::Medium
                };
            }
        } else {
            let console_mismatch = self.console != self.graphics_preset.console_for();
            let enforce_missing = any_managed_override
                || !matches!(self.graphics_preset, GraphicsPreset::Low | GraphicsPreset::Medium);
            let missing_expected = enforce_missing
                && GraphicsPreset::MANAGED_UNTESTED_KEYS.iter().any(|&key| {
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
                self.upscaler_mode = GraphicsPreset::Low.upscaler_mode().to_owned();
                self.reset_graphics_to_console_standard()?;
                self.graphics_mode = GraphicsMode::SeriesS;
                self.save_all()?;
                Ok("Performance preset active (Series S · Medium graphics · Performance upscaling)".to_owned())
            }
            GraphicsMode::SeriesX => {
                self.console = "series-x".to_owned();
                self.upscaler_mode = GraphicsPreset::Medium.upscaler_mode().to_owned();
                self.reset_graphics_to_console_standard()?;
                self.graphics_mode = GraphicsMode::SeriesX;
                self.save_all()?;
                Ok("Balanced preset active (Xbox Series X standard · Balanced upscaling)".to_owned())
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
        self.upscaler_mode = preset.upscaler_mode().to_owned();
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

        self.texture_detail = "full".to_owned();
        if ini_get(&set_text, "texture_detail").is_some_and(|v| {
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
            if preset.expected_override(risky_key).is_none()
                && ini_get(&set_text, risky_key)
                    .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("default"))
            {
                let sec = if risky_key == "taa" { Some("picture") } else { Some("untested") };
                set_text = ini_upsert(&set_text, sec, risky_key, "default");
            }
        }

        fs::write(&set_path, set_text).map_err(|e| format!("Failed saving settings.ini: {e}"))?;
        self.full_reflections = false;
        self.save_all()?;
        self.scan_console_overrides();
        Ok(())
    }

    /// Restores all non-preset engine/F10 graphics overrides in `settings.ini` back to `default`,
    /// binds Performance (`series-s`) to Medium settings and Balanced (`series-x`) to High settings,
    /// and resets crowd/traffic density to `100%`, while keeping display resolution, upscaler,
    /// frame generation, HDR, and saves untouched.
    pub fn reset_graphics_to_console_standard(&mut self) -> Result<String, String> {
        let data_dir = self.data_title_dir();
        let _ = fs::create_dir_all(&data_dir);
        let set_path = data_dir.join("settings.ini");
        let target_preset = if self.console == "series-s" {
            GraphicsPreset::Low
        } else {
            GraphicsPreset::Medium
        };
        let mut reset_count = 0usize;
        let mut text = if set_path.is_file() {
            let raw = read_text_no_bom(&set_path);
            let mut out_lines: Vec<String> = Vec::new();
            for line in raw.lines() {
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
            out_lines.join("\r\n") + "\r\n"
        } else {
            "[picture]\r\n".to_owned()
        };
        for &key in GraphicsPreset::MANAGED_UNTESTED_KEYS {
            if let Some(val) = target_preset.expected_override(key) {
                text = ini_upsert(&text, Some("untested"), key, val);
            }
        }
        if ini_get(&text, "texture_detail").is_some_and(|v| {
            let t = v.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("full") && !t.eq_ignore_ascii_case("default")
        }) {
            text = ini_upsert(&text, Some("picture"), "texture_detail", "full");
        }
        fs::write(&set_path, text)
            .map_err(|e| format!("Failed updating settings.ini: {e}"))?;
        self.texture_detail = "full".to_owned();
        self.full_reflections = false;
        let density_changed = self.ped_density != "100%" || self.vehicle_density != "100%";
        self.ped_density = "100%".to_owned();
        self.vehicle_density = "100%".to_owned();
        self.graphics_preset = target_preset;
        self.save_all()?;
        self.scan_console_overrides();
        let tier_name = if target_preset == GraphicsPreset::Low {
            "Medium (Performance)"
        } else {
            "Xbox Series X standard"
        };
        if reset_count == 0 && !density_changed {
            Ok(format!("Applied {tier_name} baseline cleanly"))
        } else {
            Ok(format!(
                "Applied {tier_name} baseline and cleared {reset_count} custom override(s) (saves & upscaler kept)"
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
        self.upscaler = match vendor {
            GpuVendor::Nvidia => "dlss",
            GpuVendor::Intel if self.root_dir.join("bin").join("xess").join("libxess.dll").is_file() => "xess",
            _ => "fsr",
        }
        .to_owned();
        self.upscaler_mode = "quality".to_owned();
        self.dlss_preset = "auto".to_owned();
        self.frame_generation = "2x".to_owned();
        self.frame_generator = match vendor {
            GpuVendor::Nvidia => "dlss",
            GpuVendor::Intel if self.xess_fg_dlls_present() => "xess",
            _ => "fsr",
        }
        .to_owned();
        self.fg_backend = if vendor == GpuVendor::Nvidia { "streamline" } else { "ngx" }.to_owned();
        self.mfg_unlocker = false;
        self.ray_reconstruction = false;
        self.frame_warp = false;
        self.depth_of_field = true;
        self.hdr = false;
        self.amd_anti_lag2 = true;
        self.ped_density = "100%".to_owned();
        self.vehicle_density = "100%".to_owned();
        self.language = "en".to_owned();
        if self.resolution == "default" && default_resolution != "default" {
            self.resolution = default_resolution.to_owned();
        }
        let set_path = self.data_title_dir().join("settings.ini");
        if set_path.is_file() {
            let mut text = read_text_no_bom(&set_path);
            text = ini_upsert(&text, Some("picture"), "frame_generator", &self.frame_generator);
            text = ini_remove_key(&text, "language");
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

                // Sync runtime DLLs, shader-replace, and locales beside the imported engine binary (never data/, cache/, mods/, *.ini!).
                let mut updated_extras = 0usize;
                if let Some(src_bin) = found_exe.parent() {
                    for sub in ["D3D12", "dlss", "fsr", "xess", "streamline"] {
                        let s = src_bin.join(sub);
                        if s.is_dir() {
                            let d = bin_dir.join(sub);
                            fs::create_dir_all(&d)
                                .map_err(|e| format!("Failed creating bin\\{sub}\\: {e}"))?;
                            updated_extras += copy_dir_recursive(&s, &d)
                                .map_err(|e| format!("Failed updating bin\\{sub}\\: {e}"))?;
                        }
                    }
                    updated_extras += sync_shader_replace_dir(
                        &src_bin.join("shader-replace"),
                        &bin_dir.join("shader-replace"),
                        true,
                    )?;
                    updated_extras += sync_truekeys_dir(&src_bin.join("truekeys"), &bin_dir.join("truekeys"));
                    if let Ok(rd) = fs::read_dir(src_bin) {
                        for entry in rd.flatten() {
                            let p = entry.path();
                            if p.is_file()
                                && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                                && let Some(name) = p.file_name()
                            {
                                fs::copy(&p, bin_dir.join(name)).map_err(|e| {
                                    format!("Failed updating bin\\{}: {e}", name.to_string_lossy())
                                })?;
                                updated_extras += 1;
                            }
                        }
                    }
                    if let Some(pkg_root) = src_bin.parent() {
                        let src_locales = pkg_root.join("locales");
                        if src_locales.is_dir() {
                            updated_extras += copy_dir_recursive(&src_locales, &self.root_dir.join("locales"))
                                .map_err(|e| format!("Failed updating locales\\: {e}"))?;
                        }
                    }
                }
                let _ = crate::updater::auto_repair_local_install(&self.root_dir, None);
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

    pub fn bindings_path(&self) -> PathBuf {
        let root_file = self.root_dir.join("bindings.ini");
        if root_file.is_file() {
            return root_file;
        }
        let bin_file = self.root_dir.join("bin").join("bindings.ini");
        if bin_file.is_file() {
            return bin_file;
        }
        root_file
    }

    pub fn scan_bindings(&mut self) {
        let path = self.bindings_path();
        let mut text = if path.is_file() { read_text_no_bom(&path) } else { String::new() };
        if path.is_file() && let Some(migrated) = migrate_bindings_v1_to_v2(&text) {
            if fs::write(&path, &migrated).is_ok() {
                text = migrated;
            }
        }
        self.aim_sensitivity = pick_one(
            ini_get(&text, "AimSensitivity"),
            &["0.0008", "0.0010", "0.0012", "0.0015", "0.0018", "0.0022", "0.0028"],
            "0.0015",
        );
        self.invert_y = ini_bool(&text, "InvertY", false);
        self.vehicle_auto_center = pick_one(
            ini_get(&text, "VehicleAutoCenter"),
            &["auto", "on", "off"],
            "auto",
        );
        self.prompt_icons = pick_one(
            ini_get(&text, "Prompts"),
            &["auto", "keys", "xbox", "playstation"],
            "auto",
        );
        let key_or = |k: &str, def: &str| -> String {
            ini_get(&text, k)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| def.to_owned())
        };
        self.keybinds_preview = vec![
            ("Move / Steer".to_owned(), format!("{} {} {} {}", key_or("MoveUp", "W"), key_or("MoveLeft", "A"), key_or("MoveDown", "S"), key_or("MoveRight", "D"))),
            ("Shoot / Aim".to_owned(), format!("{} / {}", key_or("RT", "Mouse1"), key_or("LT", "Mouse2"))),
            ("Sprint / Jump / Crouch".to_owned(), format!("{} / {} / {}", key_or("LS", "Shift"), key_or("A", "Space"), key_or("B", "Ctrl"))),
            ("Enter / Reload".to_owned(), format!("{} / {}", key_or("Y", "F"), key_or("X", "R"))),
            ("Interact / Loot".to_owned(), key_or("Interact", "E")),
            ("Cover / Car Radio".to_owned(), format!("{} / {}", key_or("RB", "Q"), key_or("VehicleRadio", "Q"))),
            ("Map / Camera".to_owned(), format!("{} / {}", key_or("View", "M"), key_or("Camera", "V"))),
            ("Phone / Radar / Ping".to_owned(), format!("{} / {} / {}", key_or("Phone", "N"), key_or("Radar", "Z"), key_or("Ping", "B"))),
            ("Throw / Detonate / Horn".to_owned(), format!("{} / {} / {}", key_or("QuickThrow", "G"), key_or("Detonate", "T"), key_or("Horn", "G"))),
            ("Holster / Duck / Lights".to_owned(), format!("{} / {} / {}", key_or("Holster", "X"), key_or("VehicleDuck", "X"), key_or("Headlights", "H"))),
        ];
    }

    pub fn save_bindings_ini(&self) -> Result<(), String> {
        let path = self.bindings_path();
        let mut text = if path.is_file() {
            read_text_no_bom(&path)
        } else {
            "# Hurricane Native PC Controls (edit here or live in F10 -> Controls)\r\n\
             BindingsSchema = 3\r\n\
             Sensitivity = 0.135\r\n\
             NativeAim = 1\r\n\
             AimSensitivity = 0.0015\r\n\
             InvertY = 0\r\n\
             MenuMouse = 1\r\n\
             Prompts = auto\r\n\
             AutoPadLayout = 1\r\n\
             KeyboardDriving = 1\r\n\
             VehicleAutoCenter = auto\r\n\
             NativeActions = 1\r\n\
             WheelWeaponSwitch = 1\r\n"
                .to_owned()
        };
        text = ini_upsert(&text, None, "AimSensitivity", &self.aim_sensitivity);
        text = ini_upsert(&text, None, "InvertY", if self.invert_y { "1" } else { "0" });
        text = ini_upsert(&text, None, "VehicleAutoCenter", &self.vehicle_auto_center);
        text = ini_upsert(&text, None, "Prompts", &self.prompt_icons);
        fs::write(&path, text).map_err(|e| format!("Failed saving bindings.ini: {e}"))?;
        Ok(())
    }

    pub fn scan_xml_clock(&mut self) {
        let xml_path = self.data_title_dir().join("storage").join("settings").join("settings.xml");
        let Ok(text) = fs::read_to_string(&xml_path) else {
            self.xml_clock_status = (None, None);
            return;
        };
        let extract = |tag: &str| -> Option<u32> {
            let needle = format!("<{tag} value=\"");
            let idx = text.find(&needle)?;
            let rest = &text[idx + needle.len()..];
            let end = rest.find('"')?;
            rest[..end].trim().parse::<u32>().ok()
        };
        self.xml_clock_status = (extract("desiredFPS"), extract("frameRateLimit"));
    }

    /// Rough real-time VRAM usage estimate `(used_gb, total_gb)` for the Graphics VRAM meter.
    pub fn estimated_vram_gb(&self, hw: &HardwareInfo) -> (f32, f32) {
        let mut gb = if self.console == "series-s" { 8.4f32 } else { 11.8f32 };
        let (rw, rh) = self.effective_resolution_for(hw);
        let px = rw as u64 * rh as u64;
        if px >= 3840 * 2160 || px >= 5120 * 1440 {
            gb += 2.3;
        } else if px >= 3440 * 1440 {
            gb += 1.2;
        } else if px <= 1920 * 1080 {
            gb -= 1.4;
        }
        match self.texture_detail.as_str() {
            "1 level down" => gb -= 2.4,
            "2 levels down" => gb -= 3.9,
            _ => {}
        }
        if self.frame_generation != "off" {
            gb += 0.9;
        }
        if self.ray_reconstruction && hw.vendor == GpuVendor::Nvidia {
            gb += 0.6;
        }
        if matches!(self.graphics_preset, GraphicsPreset::High) {
            gb += 0.8;
        } else if matches!(self.graphics_preset, GraphicsPreset::Ultra) {
            gb += 1.8;
        } else if matches!(self.graphics_preset, GraphicsPreset::Potato) {
            gb -= 1.2;
        }
        let max_gb = (hw.vram_gb() as f32).max(6.0);
        (gb.clamp(4.8, max_gb * 1.15), max_gb)
    }

    pub fn modified_setting_count(&self, hw: &HardwareInfo) -> usize {
        let mut n = 0usize;
        let def_upsc = match hw.vendor {
            GpuVendor::Nvidia => "dlss",
            GpuVendor::Intel if self.root_dir.join("bin").join("xess").join("libxess.dll").is_file() => "xess",
            _ => "fsr",
        };
        if self.upscaler != def_upsc { n += 1; }
        if self.upscaler_mode != "quality" { n += 1; }
        if hw.vendor == GpuVendor::Nvidia && self.dlss_preset != "auto" { n += 1; }
        if self.upscaler_sharpening != "0.2" { n += 1; }
        if self.texture_detail != "full" { n += 1; }
        if self.frame_generation != "2x" { n += 1; }
        if hw.vendor == GpuVendor::Nvidia && self.ray_reconstruction { n += 1; }
        if hw.vendor == GpuVendor::Nvidia && self.frame_warp { n += 1; }
        if hw.vendor == GpuVendor::Nvidia && self.reflex != "boost" { n += 1; }
        if hw.vendor == GpuVendor::Amd && !self.amd_anti_lag2 { n += 1; }
        if !self.depth_of_field { n += 1; }
        if !self.motion_blur { n += 1; }
        if !self.rain_fix { n += 1; }
        if self.display_mode != "borderless" { n += 1; }
        if !self.independent_flip { n += 1; }
        if self.capture_mode { n += 1; }
        if self.frame_rate != "default" { n += 1; }
        if self.hdr { n += 1; }
        if self.hud_scale != "default" { n += 1; }
        if self.exposure != "default" { n += 1; }
        if self.aim_sensitivity != "0.0015" { n += 1; }
        if self.invert_y { n += 1; }
        if self.vehicle_auto_center != "auto" { n += 1; }
        if self.prompt_icons != "auto" { n += 1; }
        if self.console != "series-x" { n += 1; }
        if self.ped_density != "100%" { n += 1; }
        if self.vehicle_density != "100%" { n += 1; }
        if self.first_person { n += 1; }
        if !self.skip_intro { n += 1; }
        if self.preload_threads != "medium" { n += 1; }
        if self.kept_mips_override != "auto" { n += 1; }
        if self.fg_driving_pause { n += 1; }
        if self.rt_far_objects { n += 1; }
        if !self.amd_antilag2 { n += 1; }
        if self.sharp_shadows { n += 1; }
        if !self.ram_trim { n += 1; }
        if !self.rt_ultra.eq_ignore_ascii_case("off") { n += 1; }
        if self.ultra_gi { n += 1; }
        if self.full_reflections { n += 1; }
        if self.perf_overlay != "0" { n += 1; }
        if !self.discord_rpc { n += 1; }
        n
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
    /// larp, upstream, upstream, and khamcity builds) and returns the newest non-empty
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

        // 1. %LOCALAPPDATA% & %APPDATA% standard larp / hurricane / khamcity data dirs
        for env_key in ["LOCALAPPDATA", "APPDATA"] {
            if let Ok(base) = std::env::var(env_key) {
                let bp = PathBuf::from(base);
                for app in ["larp", "Larp", "hurricane", "Hurricane", "khamcity", "Khamcity"] {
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

                // Depth 2: catches extracted archives like Downloads\larp-v1.3\Larp or D:\Games\Vice\upstream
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
        let bin_dir = self.root_dir.join("bin");
        self.has_vice_hook = dir.join("ViceHook.dll").is_file();
        if self.has_vice_hook {
            crate::mods::ensure_vicehook_updates_disabled(&self.root_dir);
        }
        self.has_script_hook_vi = dir.join("ScriptHookVI.dll").is_file();
        self.has_vise = crate::mods::is_vise_installed(&self.root_dir);
        self.vise_enabled = crate::mods::is_vise_enabled(&self.root_dir);
        self.vise_version = crate::mods::installed_vise_version(&self.root_dir);
        let manifest = crate::mods::load_manifest(&self.root_dir);

        // Pre-collect VISE plugin filenames so stale VISE-only duplicates in `mods\` are suppressed.
        let mut vise_plugin_names = std::collections::HashSet::new();
        for scan_dir in [
            bin_dir.join("plugins"),
            bin_dir.join("plugins").join(".disabled"),
        ] {
            if let Ok(rd) = fs::read_dir(&scan_dir) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && let Some(fname) = p.file_name().and_then(|s| s.to_str())
                        && fname.to_ascii_lowercase().ends_with(".asi")
                    {
                        vise_plugin_names.insert(fname.to_ascii_lowercase());
                    }
                }
            }
        }

        struct RawModItem {
            group_key: String,
            display_name: String,
            member: ModMember,
            required_deps: Vec<String>,
            missing_deps: Vec<String>,
            version: Option<String>,
            installer_dir: Option<String>,
            vise_only: bool,
        }

        let mut raw_items: Vec<RawModItem> = Vec::new();

        // 1. Native `mods\` binaries (`.asi`, standalone `.dll`, and `.disabled` variants)
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let lower = fname.to_ascii_lowercase();
                let (name, enabled) = if lower.ends_with(".asi") || crate::mods::is_standalone_mod_dll(&lower) {
                    (fname.to_owned(), true)
                } else if lower.ends_with(".asi.disabled")
                    || lower
                        .strip_suffix(".disabled")
                        .is_some_and(crate::mods::is_standalone_mod_dll)
                {
                    (fname[..fname.len() - ".disabled".len()].to_owned(), false)
                } else {
                    continue;
                };
                let vise_only = crate::mods::is_vise_only_plugin(&path);
                // If this VISE-only plugin already lives cleanly in `bin\plugins\`, skip the stale `mods\` duplicate.
                if vise_only && vise_plugin_names.contains(&name.to_ascii_lowercase()) {
                    continue;
                }
                let required_deps = crate::mods::required_runtime_deps(&path);
                let missing_deps = required_deps
                    .iter()
                    .filter(|dep| {
                        crate::mods::runtime_dll_for_dep(dep)
                            .is_some_and(|dll| !dir.join(dll).is_file())
                    })
                    .cloned()
                    .collect();
                let matched_rec = manifest.iter().find(|r| {
                    !r.files.iter().all(|f| f.starts_with("vise:"))
                        && (r.primary_file.eq_ignore_ascii_case(&name)
                            || r.files.iter().any(|f| {
                                !f.starts_with("vise:")
                                    && (f.eq_ignore_ascii_case(&name)
                                        || Path::new(f)
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .is_some_and(|n| n.eq_ignore_ascii_case(&name)))
                            }))
                });
                let version = matched_rec
                    .map(|r| r.version.clone())
                    .filter(|v| !v.is_empty() && v != "local" && v != "installer");
                let installer_dir = matched_rec
                    .and_then(|r| r.installer_dir.clone())
                    .or_else(|| crate::mods::find_installer_slug_for_mod(&self.root_dir, &name));
                let (group_key, display_name) = if let Some(ref slug) = installer_dir {
                    let nice = matched_rec
                        .map(|r| crate::mods::prettify_mod_name(&r.name))
                        .unwrap_or_else(|| crate::mods::prettify_mod_name(slug));
                    (format!("inst:{}", slug.to_ascii_lowercase()), nice)
                } else if let Some(rec) = matched_rec {
                    (
                        format!("rec:{}", rec.id.to_ascii_lowercase()),
                        crate::mods::prettify_mod_name(&rec.name),
                    )
                } else {
                    (
                        format!("solo:native:{}", name.to_ascii_lowercase()),
                        crate::mods::prettify_mod_name(&name),
                    )
                };
                raw_items.push(RawModItem {
                    group_key,
                    display_name,
                    member: ModMember {
                        name,
                        path,
                        kind: ModKind::Native,
                        enabled,
                    },
                    required_deps,
                    missing_deps,
                    version,
                    installer_dir,
                    vise_only,
                });
            }
        }

        // 1b. ViceLua scripts (`mods\scripts\<mod>\main.lua` and `main.lua.disabled`)
        {
            let vl_scripts_dir = dir.join("scripts");
            let vl_missing = if self.has_vice_hook && dir.join("ViceLua.asi").is_file() {
                Vec::new()
            } else {
                vec!["vicehook".to_owned()]
            };
            if let Ok(rd) = fs::read_dir(&vl_scripts_dir) {
                for entry in rd.flatten() {
                    let mod_dir = entry.path();
                    if !mod_dir.is_dir() {
                        continue;
                    }
                    let Some(dir_name) = mod_dir.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let low = dir_name.to_ascii_lowercase();
                    if dir_name.starts_with('.') || matches!(low.as_str(), "lib" | "examples") {
                        continue;
                    }
                    let active = mod_dir.join("main.lua");
                    let disabled = mod_dir.join("main.lua.disabled");
                    let (script_path, enabled) = if active.is_file() {
                        (active, true)
                    } else if disabled.is_file() {
                        (disabled, false)
                    } else {
                        continue;
                    };
                    let matched_rec = manifest.iter().find(|r| {
                        r.primary_file.eq_ignore_ascii_case(dir_name)
                            || r.files.iter().any(|f| {
                                let fl = f.replace('\\', "/").to_ascii_lowercase();
                                fl == format!("scripts/{low}/main.lua")
                            })
                    });
                    let (group_key, display_name) = if let Some(rec) = matched_rec {
                        (
                            format!("rec:{}", rec.id.to_ascii_lowercase()),
                            crate::mods::prettify_mod_name(&rec.name),
                        )
                    } else {
                        (
                            format!("solo:vlua:{low}"),
                            crate::mods::prettify_mod_name(dir_name),
                        )
                    };
                    raw_items.push(RawModItem {
                        group_key,
                        display_name,
                        member: ModMember {
                            name: dir_name.to_owned(),
                            path: script_path,
                            kind: ModKind::ViceLuaScript,
                            enabled,
                        },
                        required_deps: vec!["vicehook".to_owned()],
                        missing_deps: vl_missing.clone(),
                        version: None,
                        installer_dir: None,
                        vise_only: false,
                    });
                }
            }
        }

        // 2. VISE C/C++ plugins (`bin\plugins\*.asi` and `bin\plugins\.disabled\*.asi`)
        let vise_missing = if self.has_vise {
            Vec::new()
        } else {
            vec!["vise".to_owned()]
        };
        {
            let mut seen_plugins = std::collections::HashSet::new();
            let plugins_dir = bin_dir.join("plugins");
            for (scan_dir, enabled) in [(plugins_dir.clone(), true), (plugins_dir.join(".disabled"), false)] {
                let Ok(rd) = fs::read_dir(&scan_dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let low = fname.to_ascii_lowercase();
                    if !low.ends_with(".asi") || !seen_plugins.insert(low) {
                        continue;
                    }
                    // Hide VISE's internal runtime/sample plugins (`hello.asi`, `vise-luau.asi`,
                    // `vise-mnk.asi`, `vise-vfs.asi`, `vise-textures.asi`, `vise-console.asi`)
                    // from the user's mod list; `vise-menu.asi` stays visible as "VISE Trainer Menu".
                    if crate::mods::is_vise_internal_runtime_plugin(fname) {
                        continue;
                    }
                    let matched_rec = manifest.iter().find(|r| {
                        r.files.iter().any(|f| {
                            f.strip_prefix("vise:plugins/")
                                .is_some_and(|n| n.eq_ignore_ascii_case(fname))
                        })
                    });
                    let version = if crate::mods::is_vise_bundled_plugin(fname) {
                        self.vise_version.clone()
                    } else {
                        matched_rec
                            .map(|r| r.version.clone())
                            .filter(|v| !v.is_empty() && v != "local" && v != "installer")
                    };
                    let (group_key, display_name) = if let Some(rec) = matched_rec {
                        (
                            format!("rec:{}", rec.id.to_ascii_lowercase()),
                            crate::mods::prettify_mod_name(&rec.name),
                        )
                    } else {
                        (
                            format!("solo:vplug:{}", fname.to_ascii_lowercase()),
                            crate::mods::prettify_mod_name(fname),
                        )
                    };
                    raw_items.push(RawModItem {
                        group_key,
                        display_name,
                        member: ModMember {
                            name: fname.to_owned(),
                            path,
                            kind: ModKind::VisePlugin,
                            enabled,
                        },
                        required_deps: vec!["vise".to_owned()],
                        missing_deps: vise_missing.clone(),
                        version,
                        installer_dir: None,
                        vise_only: false,
                    });
                }
            }
        }

        // 3. VISE Luau scripts (`bin\scripts\*.luau` and `bin\scripts\.disabled\*.luau`)
        {
            let mut seen_scripts = std::collections::HashSet::new();
            let scripts_dir = bin_dir.join("scripts");
            for (scan_dir, enabled) in [(scripts_dir.clone(), true), (scripts_dir.join(".disabled"), false)] {
                let Ok(rd) = fs::read_dir(&scan_dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let low = fname.to_ascii_lowercase();
                    if !low.ends_with(".luau") || !seen_scripts.insert(low) {
                        continue;
                    }
                    let matched_rec = manifest.iter().find(|r| {
                        r.files.iter().any(|f| {
                            f.strip_prefix("vise:scripts/")
                                .is_some_and(|n| n.eq_ignore_ascii_case(fname))
                        })
                    });
                    let (group_key, display_name) = if let Some(rec) = matched_rec {
                        (
                            format!("rec:{}", rec.id.to_ascii_lowercase()),
                            crate::mods::prettify_mod_name(&rec.name),
                        )
                    } else {
                        (
                            format!("solo:vscr:{}", fname.to_ascii_lowercase()),
                            crate::mods::prettify_mod_name(fname),
                        )
                    };
                    raw_items.push(RawModItem {
                        group_key,
                        display_name,
                        member: ModMember {
                            name: fname.to_owned(),
                            path,
                            kind: ModKind::ViseScript,
                            enabled,
                        },
                        required_deps: vec!["vise".to_owned()],
                        missing_deps: vise_missing.clone(),
                        version: None,
                        installer_dir: None,
                        vise_only: false,
                    });
                }
            }
        }

        // 4. VISE packages (`bin\packages\<id>\` and `bin\packages\.disabled\<id>\`)
        {
            let mut seen_pkgs = std::collections::HashSet::new();
            let pkgs_dir = bin_dir.join("packages");
            for (scan_dir, enabled) in [(pkgs_dir.clone(), true), (pkgs_dir.join(".disabled"), false)] {
                let Ok(rd) = fs::read_dir(&scan_dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let path = entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let Some(dir_name) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if dir_name.starts_with('.') {
                        continue;
                    }
                    let manifest_file = path.join("vise.mod.json");
                    if !manifest_file.is_file() {
                        continue;
                    }
                    let low = dir_name.to_ascii_lowercase();
                    if !seen_pkgs.insert(low.clone()) {
                        continue;
                    }
                    let text = fs::read_to_string(&manifest_file).ok().unwrap_or_default();
                    let display_name = crate::updater::find_json_string_after(&text, "name", 0)
                        .map(|(n, _)| n)
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| crate::mods::prettify_mod_name(dir_name));
                    let version = crate::updater::find_json_string_after(&text, "version", 0)
                        .map(|(v, _)| v)
                        .filter(|v| !v.trim().is_empty());
                    raw_items.push(RawModItem {
                        group_key: format!("pkg:{low}"),
                        display_name,
                        member: ModMember {
                            name: dir_name.to_owned(),
                            path,
                            kind: ModKind::VisePackage,
                            enabled,
                        },
                        required_deps: vec!["vise".to_owned()],
                        missing_deps: vise_missing.clone(),
                        version,
                        installer_dir: None,
                        vise_only: false,
                    });
                }
            }
        }

        // 5. Collapse items sharing the same `group_key` into one grouped, named `ModEntry`.
        let mut group_order: Vec<String> = Vec::new();
        let mut grouped: std::collections::HashMap<String, ModEntry> = std::collections::HashMap::new();
        for item in raw_items {
            if let Some(existing) = grouped.get_mut(&item.group_key) {
                if item.member.enabled {
                    existing.enabled = true;
                }
                // Prefer `.asi` as the primary representative filename over helper `.dll`s.
                let new_is_asi = item.member.name.to_ascii_lowercase().ends_with(".asi");
                let cur_is_asi = existing.name.to_ascii_lowercase().ends_with(".asi");
                if new_is_asi && !cur_is_asi {
                    existing.name = item.member.name.clone();
                    existing.path = item.member.path.clone();
                    existing.kind = item.member.kind;
                }
                for dep in item.required_deps {
                    if !existing.required_deps.iter().any(|d| d.eq_ignore_ascii_case(&dep)) {
                        existing.required_deps.push(dep);
                    }
                }
                for dep in item.missing_deps {
                    if !existing.missing_deps.iter().any(|d| d.eq_ignore_ascii_case(&dep)) {
                        existing.missing_deps.push(dep);
                    }
                }
                if existing.version.is_none() {
                    existing.version = item.version;
                }
                if existing.installer_dir.is_none() {
                    existing.installer_dir = item.installer_dir;
                }
                existing.vise_only = existing.vise_only && item.vise_only;
                existing.members.push(item.member);
            } else {
                group_order.push(item.group_key.clone());
                grouped.insert(
                    item.group_key,
                    ModEntry {
                        name: item.member.name.clone(),
                        display_name: item.display_name,
                        path: item.member.path.clone(),
                        enabled: item.member.enabled,
                        kind: item.member.kind,
                        members: vec![item.member],
                        required_deps: item.required_deps,
                        missing_deps: item.missing_deps,
                        version: item.version,
                        installer_dir: item.installer_dir,
                        vise_only: item.vise_only,
                    },
                );
            }
        }

        for key in group_order {
            if let Some(mut entry) = grouped.remove(&key) {
                entry.members.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
                self.mods.push(entry);
            }
        }

        // Keep user/custom mods alphabetically at the top and built-in VISE Trainer Menu at the bottom.
        self.mods.sort_by(|a, b| {
            let a_bundled = a.kind == ModKind::VisePlugin && crate::mods::is_vise_bundled_plugin(&a.name);
            let b_bundled = b.kind == ModKind::VisePlugin && crate::mods::is_vise_bundled_plugin(&b.name);
            a_bundled
                .cmp(&b_bundled)
                .then_with(|| a.display_name.to_ascii_lowercase().cmp(&b.display_name.to_ascii_lowercase()))
        });
    }

    /// Deduplicated list of missing runtime dependency IDs (`"vicehook"`, `"scripthookvi"`, `"vise"`)
    /// detected across all installed mods.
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
        let bin_dir = self.root_dir.join("bin");
        let target_enabled = !entry.enabled;
        let toggle_one = |m: &mut ModMember| -> Result<(), String> {
            if m.enabled == target_enabled {
                return Ok(());
            }
            let next_path = match m.kind {
                ModKind::Native => {
                    let parent = m.path.parent().unwrap_or_else(|| Path::new("."));
                    if target_enabled {
                        parent.join(&m.name)
                    } else {
                        parent.join(format!("{}.disabled", m.name))
                    }
                }
                ModKind::ViceLuaScript => {
                    let parent = m.path.parent().unwrap_or_else(|| Path::new("."));
                    if target_enabled {
                        parent.join("main.lua")
                    } else {
                        parent.join("main.lua.disabled")
                    }
                }
                ModKind::VisePlugin => {
                    let base = bin_dir.join("plugins");
                    if target_enabled {
                        base.join(&m.name)
                    } else {
                        let dis = base.join(".disabled");
                        fs::create_dir_all(&dis).map_err(|e| format!("Cannot create bin\\plugins\\.disabled: {e}"))?;
                        dis.join(&m.name)
                    }
                }
                ModKind::ViseScript => {
                    let base = bin_dir.join("scripts");
                    if target_enabled {
                        base.join(&m.name)
                    } else {
                        let dis = base.join(".disabled");
                        fs::create_dir_all(&dis).map_err(|e| format!("Cannot create bin\\scripts\\.disabled: {e}"))?;
                        dis.join(&m.name)
                    }
                }
                ModKind::VisePackage => {
                    let base = bin_dir.join("packages");
                    if target_enabled {
                        base.join(&m.name)
                    } else {
                        let dis = base.join(".disabled");
                        fs::create_dir_all(&dis).map_err(|e| format!("Cannot create bin\\packages\\.disabled: {e}"))?;
                        dis.join(&m.name)
                    }
                }
            };
            if next_path.is_file() {
                let _ = fs::remove_file(&next_path);
            } else if next_path.is_dir() {
                let _ = fs::remove_dir_all(&next_path);
            }
            fs::rename(&m.path, &next_path).map_err(|e| format!("Failed toggling {}: {e}", m.name))?;
            m.path = next_path;
            m.enabled = target_enabled;
            Ok(())
        };

        if entry.members.is_empty() {
            let mut synthetic = ModMember {
                name: entry.name.clone(),
                path: entry.path.clone(),
                kind: entry.kind,
                enabled: entry.enabled,
            };
            toggle_one(&mut synthetic)?;
            entry.path = synthetic.path;
        } else {
            for m in &mut entry.members {
                toggle_one(m)?;
            }
            if let Some(primary) = entry.members.iter().find(|m| m.name.eq_ignore_ascii_case(&entry.name)) {
                entry.path = primary.path.clone();
            } else if let Some(first) = entry.members.first() {
                entry.path = first.path.clone();
            }
        }
        entry.enabled = target_enabled;
        let state = if entry.enabled { "enabled" } else { "disabled" };
        if entry.members.len() > 1 {
            Ok(format!("{} {state} ({} files)", entry.display_name, entry.members.len()))
        } else {
            Ok(format!("{} {state}", entry.display_name))
        }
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
        menu_text = ini_upsert(&menu_text, None, "style", "new");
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
        set_text = ini_upsert(&set_text, Some("picture"), "display_mode", &self.display_mode);
        set_text = ini_upsert(&set_text, Some("picture"), "frame_rate", &self.frame_rate);
        set_text = ini_upsert(&set_text, Some("picture"), "upscaler", &self.upscaler);
        set_text = ini_upsert(&set_text, Some("picture"), "upscaler_mode", &self.upscaler_mode);
        if !self.is_amd_host {
            let preset_out = if self.dlss_preset == "auto" { "default" } else { self.dlss_preset.as_str() };
            set_text = ini_upsert(&set_text, Some("picture"), "dlss_preset", preset_out);
        }
        set_text = ini_upsert(&set_text, Some("picture"), "upscaler_sharpening", &self.upscaler_sharpening);
        set_text = ini_upsert(&set_text, Some("picture"), "texture_detail", &self.texture_detail);
        // With Upscaler = Off, set scaling_mode = 1/1 so the title's own TAA2 renders and
        // resolves at full 100% native resolution (#5288) instead of the blurry 2/3 Series X stretch.
        let scaling_mode = if self.upscaler == "off" { "1/1" } else { "default" };
        set_text = ini_upsert(&set_text, Some("picture"), "scaling_mode", scaling_mode);
        set_text = ini_upsert(&set_text, Some("picture"), "frame_generation", &self.frame_generation);
        let fg_gen_out = match self.frame_generator.as_str() {
            "dlss" if !self.is_amd_host => "dlss",
            "fsr" => "fsr",
            "xess" => "xess",
            "mvfg" => "mvfg",
            "auto" | "default" => "default",
            _ if self.is_amd_host => "fsr",
            _ => "dlss",
        };
        set_text = ini_upsert(&set_text, Some("picture"), "frame_generator", fg_gen_out);
        if self.is_amd_host {
            set_text = ini_upsert(
                &set_text,
                Some("picture"),
                "reflex",
                if self.amd_anti_lag2 { "on" } else { "off" },
            );
            if ini_on_off(&set_text, "ray_reconstruction", false) {
                set_text = ini_upsert(&set_text, Some("picture"), "ray_reconstruction", "off");
            }
            if ini_on_off(&set_text, "frame_warp", false) {
                set_text = ini_upsert(&set_text, Some("picture"), "frame_warp", "off");
            }
        } else {
            set_text = ini_upsert(&set_text, Some("picture"), "reflex", &self.reflex);
            set_text = ini_upsert(
                &set_text,
                Some("picture"),
                "ray_reconstruction",
                if self.ray_reconstruction { "on" } else { "off" },
            );
            set_text = ini_upsert(
                &set_text,
                Some("picture"),
                "frame_warp",
                if self.frame_warp { "on" } else { "off" },
            );
        }
        // Strip legacy/ignored keys from older v88–v99.6 configs so settings.ini stays spotless.
        for legacy in [
            "desired_fps",
            "hud_placement",
            "hud_scale",
            "exposure",
            "language",
            "audio_buffer",
            "keep_graphics_pipelines",
            "ped_density",
            "vehicle_density",
        ] {
            set_text = ini_remove_key(&set_text, legacy);
        }
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "depth_of_field",
            if self.depth_of_field { "on" } else { "off" },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "motion_blur",
            if self.motion_blur { "on" } else { "off" },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "rain_fix",
            if self.rain_fix { "on" } else { "off" },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "adaptive_vrs",
            if self.adaptive_vrs { "on" } else { "off" },
        );
        if self.full_reflections {
            set_text = ini_upsert(&set_text, Some("picture"), "full_reflections", "on");
        } else if ini_get(&set_text, "full_reflections")
            .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("default"))
        {
            set_text = ini_upsert(&set_text, Some("picture"), "full_reflections", "default");
        }
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "shadow_smoothing",
            if self.shadow_smoothing { "on" } else { "off" },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "fast_simulation",
            if self.fast_simulation { "on" } else { "off" },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "tree_lod_scale",
            &self.tree_lod_scale,
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "rt_ultra",
            if self.rt_ultra.eq_ignore_ascii_case("off") { "default" } else { &self.rt_ultra },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "ultra_gi",
            if self.ultra_gi { "on" } else { "off" },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "sun_shadow_distance",
            if self.sun_shadow_distance.eq_ignore_ascii_case("1x") { "default" } else { &self.sun_shadow_distance },
        );
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "sharper_textures",
            if self.sharper_textures { "on" } else { "off" },
        );
        set_text = ini_upsert(&set_text, Some("picture"), "panel_scale", &self.hud_scale);
        set_text = ini_upsert(&set_text, Some("picture"), "gamma", &self.exposure);
        set_text = ini_upsert(
            &set_text,
            Some("picture"),
            "first_person",
            if self.first_person { "on" } else { "default" },
        );
        set_text = ini_upsert(&set_text, Some("picture"), "hdr", if self.hdr { "on" } else { "off" });
        set_text = ini_upsert(&set_text, Some("picture"), "crowd_density", &self.ped_density);
        set_text = ini_upsert(&set_text, Some("picture"), "traffic_density", &self.vehicle_density);
        fs::write(&set_path, set_text).map_err(|e| format!("Failed saving settings.ini: {e}"))?;
        if self.bindings_dirty {
            self.save_bindings_ini()?;
        }

        // hurricane.ini (launcher-managed engine flags)
        let kham_text = format!(
            "; Hurricane Launcher settings\r\n\
             engine = {}\r\n\
             profile = {}\r\n\
             graphics_mode = {}\r\n\
             graphics_preset = {}\r\n\
             truekeys = {}\r\n\
             truekeys_user_off = {}\r\n\
             skip_intro = {}\r\n\
             advanced_info = {}\r\n\
             capture_mode = {}\r\n\
             independent_flip = {}\r\n\
             scope_precision = {}\r\n\
             kbm_enabled = {}\r\n\
             reflex_sleep_off = {}\r\n\
             preload_threads = {}\r\n\
             feed_direct = {}\r\n\
             keep_graphics_pipelines = {}\r\n\
             shader_suite = {}\r\n\
             async_compute_mode = {}\r\n\
             kept_mips_mb = {}\r\n\
             ultrawide_virtual_hud = {}\r\n\
             audio_force_stereo = {}\r\n\
             audio_stereo_downmix = {}\r\n\
             discord_rpc = {}\r\n\
             fg_driving_pause = {}\r\n\
             rt_far_objects = {}\r\n\
             amd_antilag2 = {}\r\n\
             sharp_shadows = {}\r\n\
             ram_trim = {}\r\n\
             weather_mode = {}\r\n\
             weather_variance = {}\r\n\
             diagnostics_mode = {}\r\n\
             dred_mode = {}\r\n\
             pgo_gen_mode = {}\r\n\
             fps_cap_migrated_v88 = {}\r\n\
             fps_cap_migrated_v89 = {}\r\n\
             fps_cap_migrated_v996 = {}\r\n\
             perf_overlay_migrated_v94 = {}\r\n\
             graphics_reset_migrated_v97 = {}\r\n\
             truekeys_migrated_v997 = {}\r\n\
             balanced_clean_v113 = {}\r\n\
             vram_budget_healed_v233 = {}\r\n",
            self.engine_mode.as_ini(),
            self.profile.as_ini(),
            self.graphics_mode.as_ini(),
            self.graphics_preset.as_ini(),
            b01(self.truekeys_enabled),
            b01(!self.truekeys_enabled),
            b01(self.skip_intro),
            b01(self.advanced_info),
            b01(self.capture_mode),
            b01(self.independent_flip),
            b01(self.scope_precision),
            b01(self.kbm_enabled),
            b01(self.reflex_sleep_off),
            self.preload_threads,
            b01(self.feed_direct),
            b01(self.keep_graphics_pipelines),
            b01(self.shader_suite),
            b01(self.async_compute_mode),
            self.kept_mips_override,
            b01(self.ultrawide_virtual_hud),
            b01(self.audio_force_stereo),
            b01(self.audio_stereo_downmix),
            b01(self.discord_rpc),
            b01(self.fg_driving_pause),
            b01(self.rt_far_objects),
            b01(self.amd_antilag2),
            b01(self.sharp_shadows),
            b01(self.ram_trim),
            self.weather_mode,
            self.weather_variance,
            b01(self.diagnostics_mode),
            b01(self.dred_mode),
            b01(self.pgo_gen_mode),
            b01(self.fps_cap_migrated_v88),
            b01(self.fps_cap_migrated_v89),
            b01(self.fps_cap_migrated_v996),
            b01(self.perf_overlay_migrated_v94),
            b01(self.graphics_reset_migrated_v97),
            b01(self.truekeys_migrated_v997),
            b01(self.balanced_clean_v113),
            b01(self.vram_budget_healed_v233),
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

    /// Returns the launch env var (`LARP_RESOLUTION` or `LARP_ULTRAWIDE=1`) only when
    /// needed beyond `settings.ini`. Listed presets already saved into `settings.ini`
    /// leave `LARP_RESOLUTION` unset so F10 -> Display -> Resolution stays editable live
    /// for next-start changes. Skips when an enabled external ultrawide mod owns resolution.
    pub fn resolution_launch_env(&self, hw: &HardwareInfo) -> Option<(&'static str, String)> {
        if self
            .mods
            .iter()
            .any(|m| m.enabled && m.name.to_ascii_lowercase().contains("ultrawide"))
        {
            return None;
        }
        const SETTINGS_INI_PRESETS: [(u32, u32); 24] = [
            (5120, 2160), (5120, 1440), (3840, 2400), (3840, 2160), (3840, 1600), (3840, 1080),
            (3440, 1440), (2880, 1920), (2880, 1800), (2560, 1600), (2560, 1440), (2560, 1080),
            (2160, 1440), (1920, 1200), (1920, 1080), (1680, 1050), (1664, 936),  (1600, 1200),
            (1600, 900),  (1440, 1080), (1440, 900),  (1280, 960),  (1280, 800),  (1280, 720),
        ];
        // When `settings.ini` holds an explicit listed preset, both `mods::start_ultrawide`
        // and `larp_hle::settings` read it directly from `settings.ini` — leave `LARP_RESOLUTION`
        // unset so F10 Resolution stays unlocked!
        if let Some(pair) = parse_res_pair(&self.resolution)
            && SETTINGS_INI_PRESETS.contains(&pair)
        {
            return None;
        }
        if let Some(uw) = self.ultrawide_launch_env(hw) {
            return Some(uw);
        }
        // Only fall back to `LARP_RESOLUTION` if `resolution = default` on a non-console-default
        // 16:9 display (e.g. user manually set Auto on a 1080p/1440p monitor).
        let (w, h) = self.effective_resolution_for(hw);
        let console_default = if self.console == "series-s" { (1920, 1080) } else { (3840, 2160) };
        if (w, h) == console_default {
            None
        } else {
            Some(("LARP_RESOLUTION", format!("{w}x{h}")))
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
        // Always pass LARP_RESOLUTION for hosted ultrawide/16:10 presets — even when
        // resolution is "default" (Auto) — so the title's output size is not left at
        // 3840x2160 (which disables uiOverlay / LARP_UW_MAP=plane, leaving planes_over=0
        // and letting Frame Generation warp the minimap and break the ultrawide map).
        const UNLISTED_ENGINE_PRESETS: [(u32, u32); 9] = [
            (5120, 1440),
            (3840, 2400),
            (3840, 1600),
            (3440, 1440),
            (2560, 1600),
            (2560, 1080),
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

    /// Automatically keeps compiled DX12 graphics pipelines resident in RAM ONLY on
    /// 64 GB+ RAM machines with generous commit headroom (preventing Windows paging on 16–48 GB PCs).
    pub fn auto_keep_graphics_pipelines(hw: &HardwareInfo) -> bool {
        hw.ram_gb >= 60 && hw.commit_gb >= 72
    }

    pub(crate) fn borderless_composed_env(&self) -> &'static str {
        if self.capture_mode { "1" } else { "0" }
    }

    pub(crate) fn thin_priority_env(&self) -> Option<&'static str> {
        // Keep deferred-list translators on their default `Demand` priority +
        // `TailBoost` straggler rescue even when Capture Mode is ON: `Demand`
        // already stays NORMAL whenever the submit thread is not stalled,
        // whereas forcing `normal-unthrottled` disables both demand boost and
        // `TailBoost` and causes 30–45 ms `thin_wait` hitches on hybrid CPUs.
        None
    }

    pub(crate) fn fg_pause_speed_env(&self) -> Option<&'static str> {
        if self.fg_driving_pause {
            Some("on")
        } else {
            Some("0")
        }
    }

    /// Ensures Performance (`Low` -> Medium) has its `[untested]` quality overrides
    /// written when upgrading from an older `default`-only `settings.ini` without touching
    /// Balanced (authentic Series X `default`) or Custom F10 setups.
    fn sync_unseeded_preset_overrides(&self) -> Result<(), String> {
        if self.graphics_preset != GraphicsPreset::Low || self.graphics_mode == GraphicsMode::Custom {
            return Ok(());
        }
        let set_path = self.data_title_dir().join("settings.ini");
        if !set_path.is_file() {
            return Ok(());
        }
        let mut text = read_text_no_bom(&set_path);
        let any_managed = GraphicsPreset::MANAGED_UNTESTED_KEYS.iter().any(|&key| {
            ini_get(&text, key)
                .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("default"))
        });
        if any_managed {
            return Ok(());
        }
        for &key in GraphicsPreset::MANAGED_UNTESTED_KEYS {
            if let Some(val) = self.graphics_preset.expected_override(key) {
                text = ini_upsert(&text, Some("untested"), key, val);
            }
        }
        fs::write(&set_path, text).map_err(|e| format!("Failed syncing preset overrides: {e}"))
    }

    /// Spawns `bin\larp-hurricane.exe` with the exact tuned Hurricane environment and logs to `logs\play.log`.
    /// Returns `(Child, swapped_pgo_binary)` so the watcher restores `larp-hurricane.exe` when PGO-Gen ends.
    pub fn spawn_game(&self, hw: &HardwareInfo) -> Result<(Child, bool), String> {
        self.spawn_game_with_relaunch(hw, true)
    }

    pub fn spawn_game_with_relaunch(
        &self,
        hw: &HardwareInfo,
        allow_amd_cache_relaunch: bool,
    ) -> Result<(Child, bool), String> {
        self.save_all()?;
        let _ = self.sync_unseeded_preset_overrides();
        let target_xml_limit = if self.frame_rate.parse::<u32>().is_ok_and(|n| n > 120) {
            240
        } else {
            120
        };
        let _ = crate::updater::sanitize_title_settings_xml(&self.root_dir, target_xml_limit);
        crate::mods::ensure_vicehook_updates_disabled(&self.root_dir);
        if !self.game_dir_valid() {
            return Err(format!(
                "Game executable not found at {}",
                redact_user_path(&self.title_exe().display().to_string())
            ));
        }
        if let Some((pid, exe)) = crate::setup::find_running_game_process() {
            return Err(format!(
                "{exe} (PID {pid}) is still running — close it in Task Manager (or restart Windows if stuck in GPU driver) before launching again"
            ));
        }
        let live_exe = self.bin_larp_exe();
        let pgo_src = self.pgo_gen_exe();
        let pgo_bak = self.pgo_saved_exe();
        let mut swapped_pgo = false;

        if self.admin_tools_enabled() && self.pgo_gen_mode {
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

        rotate_play_log(&logs_dir);
        let log_path = logs_dir.join("play.log");
        let mut stdout_file = File::create(&log_path).map_err(|e| format!("Cannot create play.log: {e}"))?;

        let tier = self.profile.resolved(hw);
        let plan = compute_tuning(tier, hw);
        let kept_mips = self.launch_kept_mips_mb(hw);
        let bin_dir = self.root_dir.join("bin");

        let (resolved_engine, engine_note) = self.resolved_engine(hw);
        let use_native_dx12 = !swapped_pgo && resolved_engine == ResolvedEngine::NativeDx12;
        if let Some(note) = engine_note.as_deref() {
            let _ = std::io::Write::write_fmt(
                &mut stdout_file,
                format_args!(
                    "launcher       engine={} -> classic ({note}); gpu={} rebar={} dx12_supported={}\n",
                    self.engine_mode.as_ini(),
                    hw.gpu_name,
                    hw.native_dx12.rebar_supported,
                    hw.native_dx12.supported,
                ),
            );
            let _ = std::io::Write::flush(&mut stdout_file);
        }
        let stderr_file = stdout_file.try_clone().map_err(|e| format!("Cannot clone play.log handle: {e}"))?;

        if use_native_dx12 {
            let native_exe = self.bin_native_exe();
            hurricane_builder::build_to_file(&self.title_exe(), &native_exe, NATIVE_BUILDER_ABI_TAG)
                .map_err(|e| format!("Hurricane Builder failed: {e}"))?;

            let mut cmd = Command::new(&native_exe);
            cmd.current_dir(&self.root_dir);
            for (k, _) in std::env::vars() {
                if k.starts_with("LARP_") && !is_inherited_env_allowed(&k) {
                    cmd.env_remove(k);
                }
            }
            cmd.env("LARP_GAME_DIR", &self.game_dir)
                .env("LARP_CACHE_DIR", &cache_dir)
                .env("LARP_DATA_DIR", &data_dir)
                .env("LARP_CONSOLE", &self.console)
                .env("LARP_FSR_PATH", bin_dir.join("fsr"))
                .env("LARP_BORDERLESS_COMPOSED", self.borderless_composed_env())
                .env("LARP_TRUEKEYS", if self.truekeys_enabled { "1" } else { "0" })
                .env(
                    "HURRICANE_STARTS_AGAIN",
                    if allow_amd_cache_relaunch { "1" } else { "0" },
                );
            if self.audio_stereo_downmix && std::env::var_os("LARP_AUDIO_STEREO_DOWNMIX").is_none() {
                cmd.env("LARP_AUDIO_STEREO_DOWNMIX", "1");
            }
            if self.rt_far_objects && std::env::var_os("LARP_RT_FAR_OBJECTS").is_none() {
                cmd.env("LARP_RT_FAR_OBJECTS", "1");
            }
            if !self.amd_antilag2 && std::env::var_os("LARP_ANTILAG2").is_none() {
                cmd.env("LARP_ANTILAG2", "0");
            }
            if self.sharp_shadows && std::env::var_os("LARP_SHADOW_FIX").is_none() {
                cmd.env("LARP_SHADOW_FIX", "1");
            }
            if !self.ram_trim && std::env::var_os("LARP_RAM_TRIM").is_none() {
                cmd.env("LARP_RAM_TRIM", "off");
            }
            let xess_dir = bin_dir.join("xess");
            if xess_dir.join("libxess.dll").is_file() {
                cmd.env("LARP_XESS_PATH", &xess_dir);
            }
            if hw.ram_gb > 16 && std::env::var_os("MIMALLOC_ALLOW_LARGE_OS_PAGES").is_none() {
                cmd.env("MIMALLOC_ALLOW_LARGE_OS_PAGES", "1");
            }
            if self.admin_tools_enabled() && self.dred_mode {
                cmd.env("LARP_D3D12_DRED", "1");
            }
            if self.admin_tools_enabled()
                && self.diagnostics_mode
                && std::env::var_os("LARP_PC_RENDER_TIMES").is_none()
            {
                cmd.env("LARP_PC_RENDER_TIMES", "1");
            }
            if std::env::var_os("LARP_INDEPENDENT_FLIP").is_none()
                && (!self.independent_flip || self.capture_mode)
            {
                cmd.env("LARP_INDEPENDENT_FLIP", "0");
            }
            if std::env::var_os("LARP_MNK").is_none() && !self.kbm_enabled {
                cmd.env("LARP_MNK", "0");
            }
            let bind_path = self.bindings_path();
            if bind_path.is_file() && std::env::var_os("LARP_MNK_BINDINGS").is_none() {
                cmd.env("LARP_MNK_BINDINGS", bind_path);
            }
            if self.mods_dir().is_dir() {
                cmd.env("LARP_MODS_DIR", self.mods_dir());
            }
            if let Some((k, v)) = self.resolution_launch_env(hw) {
                cmd.env(k, v);
            }
            // For Native DX12, leave `LARP_STREAM_BUDGET_MB` unset when set to "default" so the
            // engine automatically detects <10 GB GPUs (starting at VRAM/3) and adapts per-second
            // to live DXGI VRAM headroom instead of pinning 8 GB cards to a static 3000 MiB target.
            if self.stream_budget != "default" {
                cmd.env("LARP_STREAM_BUDGET_MB", &self.stream_budget);
            }
            if std::env::var_os("LARP_WEATHER").is_none() {
                cmd.env("LARP_WEATHER", &self.weather_mode);
            }
            if self.weather_mode != "off" && std::env::var_os("LARP_WEATHER_FIX").is_none() {
                cmd.env("LARP_WEATHER_FIX", "1");
            }
            if self.weather_mode == "varied" && std::env::var_os("LARP_WEATHER_VARIANCE").is_none() {
                cmd.env("LARP_WEATHER_VARIANCE", &self.weather_variance);
            }
            if self.perf_overlay != "0" {
                cmd.env("LARP_PERF_OVERLAY", &self.perf_overlay);
            }
            if self.skip_intro {
                cmd.arg("-skipToIIS");
            }
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.stdin(Stdio::null())
                .stdout(Stdio::from(stdout_file))
                .stderr(Stdio::from(stderr_file))
                .creation_flags(CREATE_NO_WINDOW);
            return cmd
                .spawn()
                .map(|child| (child, false))
                .map_err(|e| format!("Failed to launch Hurricane Native DX12 Core: {e}"));
        }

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
            // Leave LARP_FRAME_RATE and LARP_DISPLAY_MODE unset (saved to settings.ini instead)
            // so F10 -> FPS cap and Window mode stay unlocked and apply live without restarting.
            .env("LARP_FSR_PATH", bin_dir.join("fsr"))
            // Always use exact borderless (`0`) for hardware Independent Flip / lowest latency.
            .env("LARP_BORDERLESS_COMPOSED", self.borderless_composed_env())
            .env("LARP_TRUEKEYS", if self.truekeys_enabled { "1" } else { "0" });
        if std::env::var_os("LARP_INDEPENDENT_FLIP").is_none()
            && (!self.independent_flip || self.capture_mode)
        {
            cmd.env("LARP_INDEPENDENT_FLIP", "0");
        }
        if self.audio_stereo_downmix && std::env::var_os("LARP_AUDIO_STEREO_DOWNMIX").is_none() {
            cmd.env("LARP_AUDIO_STEREO_DOWNMIX", "1");
        }
        if std::env::var_os("LARP_SCOPE_PRECISION").is_none() && self.scope_precision {
            cmd.env("LARP_SCOPE_PRECISION", "1");
        }
        if std::env::var_os("LARP_MNK").is_none() && !self.kbm_enabled {
            cmd.env("LARP_MNK", "0");
        }
        // Leave LARP_PROMPTS unset so larp defaults to `auto` with live controller <-> M&K
        // prompt switching AND keeps F10 -> Controls -> Button icons unlocked for live edits.
        // Leave upstream v0.9.0's tuned engine/threading/DirectStorage defaults unset
        // (`LARP_DEFER_LISTS`, `LARP_THIN_THREADS`, `LARP_THIN_PRIORITY`, `LARP_THIN_TAIL_BOOST`,
        // `LARP_SUBRENDER_FAST_POP`, `LARP_DSTORAGE_STORE_ZLIB=0`, `LARP_HEAP_DIRECT=0`,
        // `LARP_OBJECT_DIRECT=0`) so AMD & NVIDIA run on upstream v0.9.0's benchmarked topology;
        // explicit shell overrides in `UPSCALER_AB_ENV_ALLOWLIST` still pass through cleanly.
        if std::env::var_os("LARP_THIN_PRIORITY").is_none()
            && let Some(prio) = self.thin_priority_env()
        {
            cmd.env("LARP_THIN_PRIORITY", prio);
        }
        // Allow 2 MiB OS large pages in mimalloc on >16 GB RAM rigs (silently falls
        // back to 4 KiB pages when SeLockMemoryPrivilege is not granted).
        if hw.ram_gb > 16 && std::env::var_os("MIMALLOC_ALLOW_LARGE_OS_PAGES").is_none() {
            cmd.env("MIMALLOC_ALLOW_LARGE_OS_PAGES", "1");
        }

        if let Some(mb) = kept_mips {
            cmd.env("LARP_KEPT_MIPS_MB", mb.to_string());
        }
        // Automatically enable pipeline RAM retention ONLY on 64 GB+ RAM systems with
        // healthy commit headroom; never force it on 16–48 GB PCs where it causes paging.
        if Self::auto_keep_graphics_pipelines(hw)
            && std::env::var_os("LARP_KEEP_GRAPHICS_PIPELINES").is_none()
        {
            cmd.env("LARP_KEEP_GRAPHICS_PIPELINES", "1");
        }
        // Pass Larp\mods\ explicitly because bin\larp-hurricane.exe's mods loader checks
        // LARP_MODS_DIR and bin\mods\ (not ..\mods\).
        if self.mods_dir().is_dir() {
            cmd.env("LARP_MODS_DIR", self.mods_dir());
        }
        // upstream v0.9.0 reads output resolution strictly from `LARP_RESOLUTION` at launch
        // (ignoring `resolution = ...` in `settings.ini`), and `larp-ultrawide` runs in
        // `main.rs` before `settings.ini` loads. Pass the resolved output size every launch.
        if let Some((k, v)) = self.resolution_launch_env(hw) {
            cmd.env(k, v);
        }

        // Leave LARP_PRELOAD_THREADS unset on default ("medium" / Auto) so larp-gpu's own
        // RAM + CPU + RDNA4 auto-scaler runs (12T on 32 GB NVIDIA, 16T on 64 GB NVIDIA,
        // 8T on RDNA2/3 AMD, safe 4T on RDNA4 AMD and 16 GB PCs). On Strix Halo UMA APUs,
        // pass strix_halo_preload_cap() explicitly so 32-thread / 128 GB splits aren't
        // limited by OS-visible RAM alone.
        if self.preload_threads != "medium" || hw.is_amd_strix_halo() {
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
        // Built-in Ada MFG (2x-6x) runs natively inside the engine with zero external DLL/UI;
        // never inject a third-party `LARP_MFG_UNLOCKER` DLL path from the launcher.
        // Dynamic weather mode: `varied` (default, built-in varied weather), `fix` (seasonal fix),
        // or `off` (game default).
        if std::env::var_os("LARP_WEATHER").is_none() {
            cmd.env("LARP_WEATHER", &self.weather_mode);
        }
        if self.weather_mode == "varied" && std::env::var_os("LARP_WEATHER_VARIANCE").is_none() {
            cmd.env("LARP_WEATHER_VARIANCE", &self.weather_variance);
        }
        // Leave LARP_RR unset (saved to settings.ini instead) so F10 -> Upscaling ->
        // Ray reconstruction stays unlocked.
        // Leave LARP_HDR unset (saved to settings.ini `hdr = on/off` instead, applied via
        // `Target::Hdr => ask_hdr` at startup) so F10 -> HDR10 stays editable.
        if self.perf_overlay != "0" {
            cmd.env("LARP_PERF_OVERLAY", &self.perf_overlay);
        }
        // Keep Frame Generation active while driving by default so speed-based auto-pause
        // does not drop FPS in half or spike frame pacing during fast driving.
        if std::env::var_os("LARP_FG_PAUSE_SPEED").is_none()
            && let Some(v) = self.fg_pause_speed_env()
        {
            cmd.env("LARP_FG_PAUSE_SPEED", v);
        }
        if self.admin_tools_enabled() {
            if self.diagnostics_mode {
                cmd.env("LARP_CARD_TIMES", "1")
                    .env("LARP_SUBMIT_STATS", "1")
                    .env("LARP_SUBMIT_PROF", "1")
                    .env("LARP_SUBRENDER_PHASE_PROF", "1");
                if std::env::var_os("LARP_THIN_TRACE_MS").is_none() {
                    cmd.env("LARP_THIN_TRACE_MS", "8");
                }
            }
            if self.dred_mode {
                cmd.env("LARP_D3D12_DRED", "1");
            }
        }
        // Leave `LARP_ASYNC_COMPUTE` unset when false so `queues.rs` keeps its
        // upstream default (ON) without regressing existing `hurricane.ini` files.
        if self.async_compute_mode {
            cmd.env("LARP_ASYNC_COMPUTE", "1");
        }
        if self.admin_tools_enabled() && self.pgo_gen_mode {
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

fn file_has_pgo_section(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 4096];
    let Ok(n) = std::io::Read::read(&mut f, &mut header) else {
        return false;
    };
    header[..n].windows(6).any(|w| w == b".lprfc" || w == b".lprfn")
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
        // Only overwrite `live_exe` when it is missing or actually a PGO-gen instrumented
        // binary; if a fresh release binary was deployed over `live_exe`, drop the stale backup!
        if !live_exe.is_file() || file_has_pgo_section(&live_exe) {
            let _ = fs::remove_file(&live_exe);
            let _ = fs::rename(&pgo_bak, &live_exe);
        } else {
            let _ = fs::remove_file(&pgo_bak);
        }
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

pub const DENSITY_CHOICES: &[&str] = &["0%", "10%", "25%", "40%", "50%", "65%", "75%", "85%", "100%", "125%", "150%"];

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

/// One-time automatic migration for v1/v2 `bindings.ini` files to the 1:1 TrueKeys
/// Standard-first v3 PC layout (`A = Space, Enter`, `B = Ctrl, Backspace`, `X = R`,
/// `LS = Shift`), preserving all user mouse settings & custom rebinds.
pub fn migrate_bindings_v1_to_v2(text: &str) -> Option<String> {
    let cur_schema = ini_get(text, "BindingsSchema")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1);
    if cur_schema >= 3 {
        return None;
    }
    let looks_stock = cur_schema == 2
        || ini_get(text, "NativeActions").is_some()
        || ini_get(text, "Horn").is_some_and(|v| v.eq_ignore_ascii_case("N"))
        || ini_get(text, "View").is_some_and(|v| v.eq_ignore_ascii_case("V"))
        || ini_get(text, "X").is_some_and(|v| v.eq_ignore_ascii_case("Space, X"));
    if !looks_stock {
        return None;
    }
    let mut out = text.to_owned();
    let upgrade_if = |buf: &mut String, k: &str, old_stocks: &[&str], new_val: &str| {
        if let Some(cur) = ini_get(buf, k)
            && old_stocks.iter().any(|old| cur.eq_ignore_ascii_case(old))
        {
            *buf = ini_upsert(buf, None, k, new_val);
        }
    };
    let ensure_key = |buf: &mut String, k: &str, new_val: &str| {
        if ini_get(buf, k).is_none() {
            *buf = ini_upsert(buf, None, k, new_val);
        }
    };
    upgrade_if(&mut out, "Horn", &["N"], "G");
    upgrade_if(&mut out, "View", &["V"], "M");
    upgrade_if(&mut out, "Menu", &["Esc"], "Esc, P");
    upgrade_if(&mut out, "A", &["Shift, Enter", "Shift"], "Space, Enter");
    upgrade_if(&mut out, "B", &["R, Backspace", "R"], "Ctrl, Backspace");
    upgrade_if(&mut out, "X", &["Space, X", "Space"], "R");
    upgrade_if(&mut out, "LS", &["Ctrl", "LCtrl"], "Shift");
    ensure_key(&mut out, "Detonate", "T");
    ensure_key(&mut out, "VehicleDuck", "X");
    ensure_key(&mut out, "Holster", "X");
    ensure_key(&mut out, "Camera", "V");
    ensure_key(&mut out, "Interact", "E");
    ensure_key(&mut out, "Phone", "N");
    ensure_key(&mut out, "Radar", "Z");
    ensure_key(&mut out, "Ping", "B");
    ensure_key(&mut out, "VehicleRadio", "Q");
    out = ini_upsert(&out, None, "BindingsSchema", "3");
    Some(out)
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

/// Removes every `key = ...` line matching `target_key` (case-insensitive) while
/// preserving all comments, blank lines, sections, and line endings.
pub fn ini_remove_key(text: &str, target_key: &str) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut kept = Vec::new();
    let mut removed = false;
    for raw in text.lines() {
        let code = raw.split([';', '#']).next().unwrap_or("").trim();
        if !code.starts_with('[')
            && let Some((k, _)) = code.split_once('=')
            && k.trim().eq_ignore_ascii_case(target_key)
        {
            removed = true;
            continue;
        }
        kept.push(raw);
    }
    if !removed {
        return text.to_owned();
    }
    let mut out = kept.join(eol);
    if !out.is_empty() {
        out.push_str(eol);
    }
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
/// Inspects the tail of `logs\play.log` for non-fatal or post-crash hazards
/// (Discord Screen Share hook, mod main-thread freeze, or runaway mod access-violation storm)
/// and returns a plain-English warning for the launcher status bar.
pub fn check_last_session_advisory(logs_dir: &Path) -> Option<String> {
    let log_path = logs_dir.join("play.log");
    let meta = fs::metadata(&log_path).ok()?;
    if meta.len() == 0 {
        return None;
    }
    // Ignore stale logs older than 7 days so old warnings do not linger forever.
    if let Ok(modified) = meta.modified()
        && let Ok(age) = SystemTime::now().duration_since(modified)
        && age.as_secs() > 7 * 86_400
    {
        return None;
    }
    let bytes = fs::read(&log_path).ok()?;
    let start = bytes.len().saturating_sub(196_608);
    let text = String::from_utf8_lossy(&bytes[start..]);
    diagnose_advisory_text(&text)
}

/// Pure text helper for [`check_last_session_advisory`] and [`diagnose_exit_text`].
pub fn diagnose_advisory_text(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("discordhook64.dll") || lower.contains("wumpus-d3d12-teardown") {
        return Some(
            "Discord Screen Share hook detected — turn off Discord -> Voice & Video -> Screen Share -> 'Use our advanced technology to capture your screen' (breaks DLSS FG & can crash on stream stop)"
                .to_owned(),
        );
    }
    if lower.contains("stall: no frame begun") {
        if let Some(mod_name) = find_stalled_mod_name(text) {
            return Some(format!(
                "Last session froze for 20s+ while mod {mod_name} was busy — try disabling or updating {mod_name} in Mods"
            ));
        }
        return Some(
            "Last session froze for 20s+ (main thread stall) — check installed mods or click PLAY.LOG".to_owned(),
        );
    }
    if let Some((mod_name, count)) = find_mod_av_storm(text) {
        return Some(format!(
            "Mod {mod_name} triggered {count}+ memory errors in last run — disabling or updating it may improve smoothness"
        ));
    }
    None
}

fn find_stalled_mod_name(text: &str) -> Option<String> {
    // Prefer any `.asi` mentioned in stack frames or thread dumps after `stall: no frame begun`.
    let after = text
        .split_once("stall: no frame begun")
        .map(|(_, rest)| rest)
        .unwrap_or(text);
    for line in after.lines() {
        for token in line.split(|c: char| c.is_whitespace() || matches!(c, '+' | '(' | ')' | '"' | '\'' | ',' | ';')) {
            let trimmed = token.trim();
            if trimmed.to_ascii_lowercase().ends_with(".asi") && trimmed.len() > 4 {
                let name = Path::new(trimmed)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(trimmed);
                return Some(name.to_owned());
            }
        }
    }
    None
}

fn find_mod_av_storm(text: &str) -> Option<(String, u64)> {
    let mut worst: Option<(String, u64)> = None;
    for line in text.lines() {
        let Some(after_at) = line.split("repeated first-chance exception 0xc0000005 at ").nth(1) else {
            continue;
        };
        let Some((site, rest)) = after_at.split_once(" seen ") else {
            continue;
        };
        let Some((count_str, _)) = rest.split_once(" times") else {
            continue;
        };
        let Ok(count) = count_str.trim().parse::<u64>() else {
            continue;
        };
        if count < 4096 {
            continue;
        }
        let module = site.split('+').next().unwrap_or(site).trim();
        let low = module.to_ascii_lowercase();
        if !low.ends_with(".asi") {
            continue;
        }
        if worst.as_ref().is_none_or(|(_, best)| count > *best) {
            worst = Some((module.to_owned(), count));
        }
    }
    worst
}

/// Inspects the tail of `logs\play.log` when the game exits with a non-zero code and returns an
/// actionable crash diagnosis (Discord Screen Share hook, mod stall, VRAM over-budget, GPU hung/reset, driver fault, pagefile).
pub fn diagnose_exit_log(logs_dir: &Path, exit_code: i32) -> String {
    let log_path = logs_dir.join("play.log");
    let text = match fs::read(&log_path) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(196_608);
            String::from_utf8_lossy(&bytes[start..]).into_owned()
        }
        Err(_) => return format!("{BUILD_TAG} exited with code {exit_code} — click PLAY.LOG to inspect"),
    };
    diagnose_exit_text(&text, exit_code)
}

pub fn diagnose_exit_text(text: &str, exit_code: i32) -> String {
    // Surface Discord Screen Share hook / mod stall diagnostics first because they
    // often cascade into secondary driver/AV lines lower in the crash dump.
    let lower = text.to_ascii_lowercase();
    if lower.contains("discordhook64.dll") || lower.contains("wumpus-d3d12-teardown") {
        return "Crash while Discord Screen Share hook was active — disable Discord -> Voice & Video -> Screen Share -> 'Use our advanced technology to capture your screen'".to_owned();
    }
    if lower.contains("stall: no frame begun") {
        if let Some(mod_name) = find_stalled_mod_name(text) {
            return format!(
                "Game froze (20s+ stall) with mod {mod_name} active — try disabling or updating {mod_name} in Mods"
            );
        }
        return "Game froze (20s+ main-thread stall) — check installed mods or click PLAY.LOG".to_owned();
    }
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
            || name.contains("larp")
            || name.contains("hurricane")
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

    pub(super) fn test_hw(vendor: GpuVendor, vram_mb: u64, monitor_w: u32, monitor_h: u32) -> HardwareInfo {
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
            native_dx12: Default::default(),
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
        let cfg = LauncherConfig::load(kham_root.clone(), &hw);
        assert_eq!(cfg.upscaler, "fsr");
        assert_eq!(cfg.resolution, "1920x1080", "16 GB GPU on 1080p monitor must default to 1080p, not 4K");
        assert!(!cfg.shader_suite, "fresh AMD install should default shader_suite off for RDNA4 specular stability");
        assert_eq!(cfg.save_file_count, 0);

        // Loading on AMD with stale `frame_generator = mvfg` must default to native `fsr`
        // (never auto-hijacked by Intel XeSS), while preserving explicit `xess`/`fsr` and Ultra Quality.
        let data_dir = cfg.data_title_dir();
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\nframe_generator = mvfg\r\nupscaler_mode = ultra quality\r\n",
        )
        .unwrap();
        let mut cfg = LauncherConfig::load(kham_root.clone(), &hw);
        assert_eq!(cfg.frame_generator, "fsr");
        cfg.upscaler_mode = "ultra quality".to_owned();
        cfg.frame_generation = "2x".to_owned();
        cfg.save_all().expect("save_all on AMD");
        let saved_ini = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(saved_ini.contains("frame_generator = fsr"), "AMD must switch stale mvfg to native fsr: {saved_ini}");
        assert!(saved_ini.contains("upscaler_mode = ultra quality"), "Ultra Quality must persist: {saved_ini}");
        assert!(saved_ini.contains("reflex = on"), "AMD Anti-Lag 2 must persist: {saved_ini}");

        cfg.frame_generator = "xess".to_owned();
        cfg.save_all().expect("save_all writes explicit xess on AMD");
        let xess_ini = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(xess_ini.contains("frame_generator = xess"), "AMD must persist explicit xess: {xess_ini}");
        let reloaded_xess = LauncherConfig::load(kham_root.clone(), &hw);
        assert_eq!(reloaded_xess.frame_generator, "xess");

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
        assert!(!cfg.audio_stereo_downmix);
        assert_eq!(cfg.upscaler_sharpening, "0.2");
        assert!(!cfg.advanced_info);
        assert_eq!(cfg.preload_threads, "medium");
        assert_eq!(cfg.effective_preload_threads(&hw), 8);
        cfg.preload_threads = "max".into();
        assert_eq!(cfg.effective_preload_threads(&hw), 8, "AMD must stay capped at 8 workers");
        cfg.preload_threads = "low".into();
        assert_eq!(cfg.effective_preload_threads(&hw), 4);
        cfg.advanced_info = true;
        cfg.audio_force_stereo = true;
        cfg.audio_stereo_downmix = true;
        cfg.resolution = "2560x1440".into();
        cfg.save_all().expect("save_all");

        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert!(reloaded.audio_force_stereo);
        assert!(reloaded.audio_stereo_downmix);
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
    fn frame_rate_migrates_once_to_uncapped_then_preserves_manual_cap() {
        let base = std::env::temp_dir().join(format!("hurricane_v996_fps_cap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join("7952987A");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_rate = 60\r\n[untested]\r\nbvh_quality = medium\r\n").unwrap();
        fs::write(base.join("hurricane.ini"), "profile = auto\r\ngraphics_reset_migrated_v97 = 1\r\nfeed_direct = 0\r\ndred_mode = 1\r\n").unwrap();

        let hw = test_hw(GpuVendor::Nvidia, 24_576, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.frame_rate, "default", "legacy cap migrates once to Unlimited");
        assert!(!cfg.feed_direct, "feed_direct must load from hurricane.ini");
        assert!(cfg.dred_mode, "dred_mode must load from hurricane.ini");
        assert_eq!(cfg.custom_f10_overrides, 0, "bvh_quality = medium is standard, not Custom (F10)");
        let saved_set = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(saved_set.contains("frame_rate = default"), "uncapped default must persist to settings.ini: {saved_set}");

        // Manual FPS cap chosen after migration must persist cleanly across reloads.
        cfg.frame_rate = "120".to_owned();
        cfg.feed_direct = true;
        cfg.dred_mode = false;
        cfg.save_all().expect("save updated config");
        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(reloaded.frame_rate, "120");
        assert!(reloaded.feed_direct);
        assert!(!reloaded.dred_mode);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sync_shader_replace_dir_prunes_obsolete_shader_artifacts_on_full_update() {
        let base = std::env::temp_dir().join(format!("hurricane_sr_prune_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();

        // Destination has 2 stale v88.8 pixel shaders + companion metadata + a custom readme.
        fs::write(dst.join("1cd9bc634417a981.pixel.dxil"), b"STALE1").unwrap();
        fs::write(dst.join("78a7a69c077ecfdc.pixel.dxil"), b"STALE2").unwrap();
        fs::write(dst.join("old.pixel.views"), b"STALE_VIEWS").unwrap();
        fs::write(dst.join("old.pixel.interface"), b"STALE_IFACE").unwrap();
        fs::write(dst.join("keep.compute.dxil"), b"OLD_VER").unwrap();
        fs::write(dst.join("README.txt"), b"keep non-shader notes").unwrap();

        // Source ships the new set without the deleted files.
        fs::write(src.join("keep.compute.dxil"), b"NEW_VER").unwrap();
        fs::write(src.join("keep.compute.views"), b"NEW_VIEWS").unwrap();
        fs::write(src.join("added.pixel.dxil"), b"ADDED").unwrap();

        let copied = sync_shader_replace_dir(&src, &dst, true);
        assert_eq!(copied, Ok(3));
        assert_eq!(fs::read(dst.join("keep.compute.dxil")).unwrap(), b"NEW_VER");
        assert_eq!(fs::read(dst.join("keep.compute.views")).unwrap(), b"NEW_VIEWS");
        assert_eq!(fs::read(dst.join("added.pixel.dxil")).unwrap(), b"ADDED");
        assert!(!dst.join("1cd9bc634417a981.pixel.dxil").exists());
        assert!(!dst.join("78a7a69c077ecfdc.pixel.dxil").exists());
        assert!(!dst.join("old.pixel.views").exists());
        assert!(!dst.join("old.pixel.interface").exists());
        assert!(dst.join("README.txt").exists(), "non-shader files must not be pruned");

        // When prune_obsolete = false (small partial hotfix), existing shaders survive.
        let hotfix = base.join("hotfix");
        fs::create_dir_all(&hotfix).unwrap();
        fs::write(hotfix.join("single.pixel.dxil"), b"HOTFIX").unwrap();
        assert_eq!(sync_shader_replace_dir(&hotfix, &dst, false), Ok(1));
        assert!(dst.join("keep.compute.dxil").exists());
        assert!(dst.join("single.pixel.dxil").exists());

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
        // Legacy `desired_fps = 60` is stripped automatically on load, so only `taa = 0` and
        // `object_detail_distance = 1` remain as custom F10 overrides.
        assert_eq!(cfg.custom_f10_overrides, 2);

        let msg = cfg.reset_graphics_to_console_standard().expect("reset");
        assert!(msg.contains("2 custom override(s)"), "got: {msg}");
        assert_eq!(cfg.custom_f10_overrides, 0);
        assert_eq!(cfg.ped_density, "100%");
        let after = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(after.contains("resolution = 2560x1440"));
        assert!(after.contains("upscaler = dlss"));
        assert!(after.contains("frame_generation = 2x"));
        assert!(after.contains("taa = default"));
        assert!(!after.contains("desired_fps"), "stale desired_fps must stay stripped: {after}");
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
        cfg.hud_scale = "125%".into();
        cfg.exposure = "18".into();
        cfg.ped_density = "75%".into();
        cfg.vehicle_density = "125%".into();
        cfg.save_all().unwrap();
        let saved_ini = fs::read_to_string(cfg.data_title_dir().join("settings.ini")).unwrap();
        assert_eq!(ini_get(&saved_ini, "panel_scale").as_deref(), Some("125%"));
        assert_eq!(ini_get(&saved_ini, "gamma").as_deref(), Some("18"));
        assert_eq!(ini_get(&saved_ini, "crowd_density").as_deref(), Some("75%"));
        assert_eq!(ini_get(&saved_ini, "traffic_density").as_deref(), Some("125%"));
        assert_eq!(ini_get(&saved_ini, "hud_placement"), None);
        assert_eq!(ini_get(&saved_ini, "hud_scale"), None);
        assert_eq!(ini_get(&saved_ini, "exposure"), None);
        assert_eq!(ini_get(&saved_ini, "keep_graphics_pipelines"), None);
        let reloaded = LauncherConfig::load(base.clone(), &hw16);
        assert_eq!(reloaded.hud_scale, "125%");
        assert_eq!(reloaded.exposure, "18");
        assert_eq!(reloaded.ped_density, "75%");
        assert_eq!(reloaded.vehicle_density, "125%");
        assert!(!reloaded.keep_graphics_pipelines);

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
        assert!(cfg.truekeys_enabled, "TrueKeys is the default PC control system");
        assert!(cfg.truekeys_migrated_v997);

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
                if preset.expected_override(risky).is_none() {
                    assert!(
                        ini_get(&ini, risky).is_none_or(|v| v.eq_ignore_ascii_case("default")),
                        "Preset {preset:?} touched forbidden key {risky}"
                    );
                }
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
        let q_ini = fs::read_to_string(&set_path).unwrap();
        assert_eq!(custom_cfg.upscaler_mode, "quality");
        assert_eq!(ini_get(&q_ini, "directional_shadow_quality").as_deref(), Some("high"));
        assert_eq!(ini_get(&q_ini, "water_reflection_res_x").as_deref(), Some("1024"));
        // Safe console locks: never break night roads or downgrade level-4 water/volumetrics,
        // and never push volumetrics_lighting_quality or tree_tessellation_enabled above PS5 Pro.
        assert!(ini_get(&q_ini, "reflection_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&q_ini, "volumetrics_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&q_ini, "water_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&q_ini, "volumetrics_lighting_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&q_ini, "tree_tessellation_enabled").is_none_or(|v| v == "default"));

        // FPS Saver keeps real Series S stock lighting, skin, shadows, level-4 water/volumetrics
        // and full textures while only trimming distance, densities, water reflection res, and streaming speed.
        custom_cfg.apply_graphics_preset(GraphicsPreset::Potato).expect("apply FPS Saver");
        assert_eq!(custom_cfg.texture_detail, "full");
        let fps_ini = fs::read_to_string(&set_path).unwrap();
        assert!(ini_get(&fps_ini, "texture_detail").is_none_or(|v| v == "full" || v == "default"));
        assert_eq!(ini_get(&fps_ini, "lod_scale").as_deref(), Some("0.5"));
        assert_eq!(ini_get(&fps_ini, "water_reflection_res_x").as_deref(), Some("256"));
        for safe_default_key in [
            "global_illumination_quality",
            "lighting_quality",
            "subsurface_scatter_quality",
            "volumetrics_quality",
            "water_quality",
            "pom_quality",
            "directional_shadow_quality",
            "mirror_quality",
            "shadow_soft_shadows",
            "reflection_quality",
        ] {
            assert!(
                ini_get(&fps_ini, safe_default_key).is_none_or(|v| v == "default"),
                "FPS Saver must keep {safe_default_key} at Series S stock default"
            );
        }

        // Low (Series S) uses authentic Xbox Series S console defaults (0 untested overrides).
        custom_cfg.apply_graphics_mode(GraphicsMode::SeriesS).expect("apply Low");
        assert_eq!(custom_cfg.graphics_preset, GraphicsPreset::Low);
        assert_eq!(custom_cfg.upscaler_mode, "performance");
        assert_eq!(custom_cfg.custom_f10_overrides, 0);
        let perf_ini = fs::read_to_string(&set_path).unwrap();
        assert_eq!(ini_get(&perf_ini, "upscaler_mode").as_deref(), Some("performance"));
        for stock_key in [
            "directional_shadow_quality",
            "reflection_quality",
            "global_illumination_quality",
            "lighting_quality",
            "subsurface_scatter_quality",
            "volumetrics_quality",
            "water_quality",
            "water_reflection_res_x",
            "lod_scale",
            "shadow_long_shadows",
            "max_tex_upgrades_per_frame",
        ] {
            assert!(
                ini_get(&perf_ini, stock_key).is_none_or(|v| v == "default"),
                "Low (Series S) must keep {stock_key} at console default"
            );
        }

        // Ultra (PS5 Pro) keeps safe High/Ultra detail upgrades (incl. Ultra BVH) while leaving
        // level-4 water/volumetrics, safe reflections, and experimental flags at console defaults.
        custom_cfg.apply_graphics_preset(GraphicsPreset::Ultra).expect("apply PS5 Pro");
        assert_eq!(custom_cfg.graphics_preset, GraphicsPreset::Ultra);
        assert_eq!(custom_cfg.custom_f10_overrides, 0);
        assert!(custom_cfg.risky_shadow_overrides.is_empty());
        assert!(!custom_cfg.full_reflections);
        let pro_ini = fs::read_to_string(&set_path).unwrap();
        assert_eq!(ini_get(&pro_ini, "bvh_quality").as_deref(), Some("ultra"));
        assert_eq!(ini_get(&pro_ini, "vrs_enabled").as_deref(), Some("off"));
        assert_eq!(ini_get(&pro_ini, "ped_max_texture_quality").as_deref(), Some("ultra"));
        for default_key in [
            "volumetrics_quality",
            "water_quality",
            "texture_quality",
            "reflection_quality",
            "full_reflections",
            "directional_screen_space_shadow_quality",
            "volumetrics_raymarch_resolution_unclamped",
            "rt_lod_light_shadows",
            "shadow_long_shadows",
            "map_msaa",
        ] {
            assert!(
                ini_get(&pro_ini, default_key).is_none_or(|v| v == "default"),
                "Ultra (PS5 Pro) must keep {default_key} at console default"
            );
        }
        assert_eq!(custom_cfg.ped_density, "100%");
        assert_eq!(custom_cfg.vehicle_density, "100%");

        custom_cfg.apply_graphics_mode(GraphicsMode::SeriesX).expect("apply Balanced");
        assert_eq!(custom_cfg.graphics_preset, GraphicsPreset::Medium);
        assert_eq!(custom_cfg.upscaler_mode, "balanced");
        assert_eq!(custom_cfg.custom_f10_overrides, 0);
        let bal_ini = fs::read_to_string(&set_path).unwrap();
        assert_eq!(ini_get(&bal_ini, "upscaler_mode").as_deref(), Some("balanced"));
        assert!(ini_get(&bal_ini, "bvh_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "full_reflections").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "vrs_enabled").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "directional_shadow_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "reflection_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "volumetrics_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "water_quality").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "lod_scale").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "shadow_long_shadows").is_none_or(|v| v == "default"));
        assert!(ini_get(&bal_ini, "max_tex_upgrades_per_frame").is_none_or(|v| v == "default"));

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
            "LARP_FSR_FG_DEBUG",
            "LARP_FSR_FG_DEPTH_COMP",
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
        let mut cfg_16_9 = LauncherConfig::load(base.clone(), &hw_16_9);
        assert_eq!(cfg_16_9.ultrawide_launch_env(&hw_16_9), None);
        // Explicit listed preset saved in settings.ini leaves LARP_RESOLUTION unset so F10 stays unlocked.
        assert_eq!(cfg_16_9.resolution_launch_env(&hw_16_9), None);
        // Manual "default" on sub-4K Series X falls back to LARP_RESOLUTION.
        cfg_16_9.resolution = "default".to_owned();
        assert_eq!(
            cfg_16_9.resolution_launch_env(&hw_16_9),
            Some(("LARP_RESOLUTION", "2560x1440".to_owned()))
        );

        let hw_3440 = test_hw(GpuVendor::Nvidia, 16_300, 3440, 1440);
        let mut cfg_3440 = LauncherConfig::load(base.clone(), &hw_3440);
        assert_eq!(cfg_3440.resolution, "3440x1440");
        assert_eq!(
            cfg_3440.ultrawide_launch_env(&hw_3440),
            Some(("LARP_RESOLUTION", "3440x1440".to_owned()))
        );
        // Even with "default" (Auto) on an ultrawide preset display, pass LARP_RESOLUTION
        // so LARP_UW_MAP=plane keeps uiOverlay=1 (planes_over=1) for HUD-less Frame Gen.
        cfg_3440.resolution = "default".to_owned();
        assert_eq!(
            cfg_3440.ultrawide_launch_env(&hw_3440),
            Some(("LARP_RESOLUTION", "3440x1440".to_owned()))
        );

        let hw_5120 = test_hw(GpuVendor::Nvidia, 16_300, 5120, 1440);
        let mut cfg_5120 = LauncherConfig::load(base.clone(), &hw_5120);
        assert_eq!(cfg_5120.resolution, "5120x1440");
        assert_eq!(
            cfg_5120.ultrawide_launch_env(&hw_5120),
            Some(("LARP_RESOLUTION", "5120x1440".to_owned()))
        );
        cfg_5120.resolution = "default".to_owned();
        assert_eq!(
            cfg_5120.ultrawide_launch_env(&hw_5120),
            Some(("LARP_RESOLUTION", "5120x1440".to_owned()))
        );

        let hw_3840_uw = test_hw(GpuVendor::Nvidia, 16_300, 3840, 1600);
        let cfg_3840_uw = LauncherConfig::load(base.clone(), &hw_3840_uw);
        assert_eq!(
            cfg_3840_uw.ultrawide_launch_env(&hw_3840_uw),
            Some(("LARP_RESOLUTION", "3840x1600".to_owned()))
        );

        let hw_2560_uw = test_hw(GpuVendor::Nvidia, 16_300, 2560, 1080);
        let cfg_2560_uw = LauncherConfig::load(base.clone(), &hw_2560_uw);
        assert_eq!(
            cfg_2560_uw.ultrawide_launch_env(&hw_2560_uw),
            Some(("LARP_RESOLUTION", "2560x1080".to_owned()))
        );

        // Unlisted exotic ultrawide still falls back to LARP_ULTRAWIDE=1.
        let hw_5120_4k = test_hw(GpuVendor::Nvidia, 16_300, 5120, 2160);
        let cfg_5120_4k = LauncherConfig::load(base.clone(), &hw_5120_4k);
        assert_eq!(
            cfg_5120_4k.ultrawide_launch_env(&hw_5120_4k),
            Some(("LARP_ULTRAWIDE", "1".to_owned()))
        );

        // External enabled VI-Ultrawide mod in Larp\mods\ takes priority over built-in env.
        cfg_3440.mods.push(ModEntry {
            name: "VI-Ultrawide.asi".to_owned(),
            display_name: "VI Ultrawide".to_owned(),
            path: base.join("mods").join("VI-Ultrawide.asi"),
            enabled: true,
            kind: ModKind::Native,
            members: Vec::new(),
            required_deps: Vec::new(),
            missing_deps: Vec::new(),
            version: None,
            installer_dir: None,
            vise_only: false,
        });
        assert_eq!(cfg_3440.ultrawide_launch_env(&hw_3440), None);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn capture_mode_toggles_composed_flip_and_normal_worker_priority_and_keep_pipelines_gates_by_ram() {
        let base = std::env::temp_dir().join("hurricane_test_capture_mode_v115");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::create_dir_all(&base);
        fs::write(
            base.join("hurricane.ini"),
            "capture_mode = 1\r\nkeep_graphics_pipelines = 1\r\n",
        )
        .unwrap();
        let hw32 = test_hw(GpuVendor::Nvidia, 24_000, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw32);
        assert!(cfg.capture_mode);
        assert!(!cfg.keep_graphics_pipelines);
        assert_eq!(cfg.borderless_composed_env(), "1");
        assert_eq!(cfg.thin_priority_env(), None);
        cfg.capture_mode = false;
        assert_eq!(cfg.borderless_composed_env(), "0");
        assert_eq!(cfg.thin_priority_env(), None);
        assert!(!LauncherConfig::auto_keep_graphics_pipelines(&hw32));
        let mut hw64 = hw32.clone();
        hw64.ram_gb = 64;
        hw64.commit_gb = 80;
        assert!(LauncherConfig::auto_keep_graphics_pipelines(&hw64));
        let saved = fs::read_to_string(base.join("hurricane.ini")).unwrap();
        assert_eq!(ini_get(&saved, "capture_mode").as_deref(), Some("1"));
        assert_eq!(ini_get(&saved, "keep_graphics_pipelines").as_deref(), Some("0"));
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
        assert!(!cfg.ultrawide_virtual_hud);
        assert_eq!(cfg.display_mode, "windowed");
        assert_eq!(cfg.frame_rate, "default");
        assert!(cfg.depth_of_field);
        assert!(!cfg.hdr);

        let saved_set = read_text_no_bom(&data_dir.join("settings.ini"));
        assert_eq!(ini_get(&saved_set, "frame_generator").as_deref(), Some("fsr"));
        assert_eq!(ini_get(&saved_set, "language"), None);
        assert_eq!(ini_get(&saved_set, "global_illumination_quality").as_deref(), Some("default"));
        assert_eq!(ini_get(&saved_set, "resolution").as_deref(), Some("3440x1440"));

        // Subsequent edits (including an explicit optional FPS cap) must survive reload once migrated.
        let mut cfg2 = cfg;
        cfg2.frame_rate = "144".to_owned();
        cfg2.display_mode = "borderless".to_owned();
        cfg2.hdr = true;
        cfg2.save_all().unwrap();
        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(reloaded.frame_rate, "144");
        assert_eq!(reloaded.display_mode, "borderless");
        assert!(reloaded.hdr);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn admin_tools_enabled_matches_compile_time_feature() {
        let base = std::env::temp_dir().join(format!("hurricane_admin_gate_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let hw = test_hw(GpuVendor::Amd, 16_384, 1920, 1080);
        let cfg = LauncherConfig::load(base.clone(), &hw);
        assert_eq!(cfg.admin_tools_enabled(), cfg!(feature = "admin-tools"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fg_driving_pause_defaults_off_and_round_trips() {
        let base = std::env::temp_dir().join(format!("hurricane_fg_pause_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let hw = test_hw(GpuVendor::Amd, 16_384, 2560, 1440);
        let mut cfg = LauncherConfig::load(base.clone(), &hw);
        assert!(!cfg.fg_driving_pause);
        assert_eq!(cfg.fg_pause_speed_env(), Some("0"));
        cfg.fg_driving_pause = true;
        assert_eq!(cfg.fg_pause_speed_env(), Some("on"));
        cfg.save_all().unwrap();
        let reloaded = LauncherConfig::load(base.clone(), &hw);
        assert!(reloaded.fg_driving_pause);
        assert_eq!(reloaded.fg_pause_speed_env(), Some("on"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_classic_menu_style_is_reverted_on_load() {
        let base = std::env::temp_dir().join(format!("hurricane_revert_classic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join(TITLE_ID);
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(
            base.join("hurricane.ini"),
            "profile = auto\r\ngraphics_reset_migrated_v97 = 1\r\nperf_overlay_migrated_v94 = 1\r\n",
        )
        .unwrap();
        fs::write(data_dir.join("menu_style.ini"), "style = classic\r\nsee = 30\r\n").unwrap();

        let hw = test_hw(GpuVendor::Nvidia, 24_576, 2560, 1440);
        let _cfg = LauncherConfig::load(base.clone(), &hw);
        let updated = read_text_no_bom(&data_dir.join("menu_style.ini"));
        assert_eq!(ini_get(&updated, "style").as_deref(), Some("new"));
        assert_eq!(ini_get(&updated, "see").as_deref(), Some("30"));
        assert!(!updated.to_ascii_lowercase().contains("classic"), "{updated}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn v997_always_uses_builtin_native_pc_controls_and_allows_5x_6x_mfg_on_nvidia() {
        let base = std::env::temp_dir().join(format!("hurricane_tk_mig_v997_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join(TITLE_ID);
        fs::create_dir_all(&data_dir).unwrap();
        // Legacy install with `truekeys = 1` and `frame_generation = 6x`.
        fs::write(
            base.join("hurricane.ini"),
            "profile = auto\r\ngraphics_reset_migrated_v97 = 1\r\nperf_overlay_migrated_v94 = 1\r\nfps_cap_migrated_v996 = 1\r\ntruekeys = 1\r\ntruekeys_migrated_v997 = 1\r\n",
        )
        .unwrap();
        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_generation = 6x\r\n").unwrap();

        let nv_hw = test_hw(GpuVendor::Nvidia, 24_576, 2560, 1440);
        let nv_cfg = LauncherConfig::load(base.clone(), &nv_hw);
        assert!(nv_cfg.truekeys_enabled, "TrueKeys is the default PC control system");
        assert!(nv_cfg.truekeys_migrated_v997);
        assert_eq!(nv_cfg.frame_generation, "6x", "NVIDIA should preserve 6x MFG");

        let amd_hw = test_hw(GpuVendor::Amd, 16_384, 2560, 1440);
        let amd_cfg = LauncherConfig::load(base.clone(), &amd_hw);
        assert_eq!(amd_cfg.frame_generation, "6x", "AMD + FSR must preserve 3x-6x (hands off to MVFG)");

        // AMD + XeSS still clamps 3x-6x back to 2x (Intel caps XeSS FG at 2x on non-Intel GPUs).
        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_generator = xess\r\nframe_generation = 4x\r\n").unwrap();
        let amd_xess = LauncherConfig::load(base.clone(), &amd_hw);
        assert_eq!(amd_xess.frame_generator, "xess");
        assert_eq!(amd_xess.frame_generation, "2x", "AMD + XeSS must clamp 4x back to 2x");

        // AMD + MVFG or Auto preserves 3x-6x across launcher restarts.
        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_generator = mvfg\r\nframe_generation = 4x\r\n").unwrap();
        let amd_mvfg = LauncherConfig::load(base.clone(), &amd_hw);
        assert_eq!(amd_mvfg.frame_generator, "mvfg");
        assert_eq!(amd_mvfg.frame_generation, "4x", "AMD + MVFG must preserve 4x");

        fs::write(data_dir.join("settings.ini"), "[picture]\r\nframe_generator = auto\r\nframe_generation = 6x\r\n").unwrap();
        let amd_auto = LauncherConfig::load(base.clone(), &amd_hw);
        assert_eq!(amd_auto.frame_generator, "auto");
        assert_eq!(amd_auto.frame_generation, "6x", "AMD + Auto must preserve 6x (routes to MVFG)");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn load_persists_amd_vendor_sanitization_and_strips_legacy_desired_fps_on_disk() {
        let base = std::env::temp_dir().join(format!("hurricane_vendor_sanitize_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("data").join(TITLE_ID);
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(
            base.join("hurricane.ini"),
            "profile = auto\r\ngraphics_reset_migrated_v97 = 1\r\nperf_overlay_migrated_v94 = 1\r\nfps_cap_migrated_v996 = 1\r\ntruekeys_migrated_v997 = 1\r\n",
        )
        .unwrap();
        fs::write(
            data_dir.join("menu_style.ini"),
            "style = new\r\nfg_backend = streamline\r\n",
        )
        .unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\nupscaler = dlss\r\nframe_generator = dlss\r\nframe_generation = 4x\r\nray_reconstruction = on\r\ndesired_fps = 30\r\n",
        )
        .unwrap();

        let amd_hw = test_hw(GpuVendor::Amd, 16_384, 2560, 1440);
        let cfg = LauncherConfig::load(base.clone(), &amd_hw);
        assert_eq!(cfg.upscaler, "fsr");
        assert_eq!(cfg.frame_generator, "fsr");
        assert_eq!(cfg.frame_generation, "4x");
        assert!(!cfg.ray_reconstruction);
        assert_eq!(cfg.fg_backend, "ngx");

        let saved_ini = read_text_no_bom(&data_dir.join("settings.ini"));
        assert_eq!(ini_get(&saved_ini, "upscaler"), Some("fsr"));
        assert_eq!(ini_get(&saved_ini, "frame_generator"), Some("fsr"));
        assert_eq!(ini_get(&saved_ini, "frame_generation"), Some("4x"));
        assert_eq!(ini_get(&saved_ini, "ray_reconstruction"), Some("off"));
        assert_eq!(ini_get(&saved_ini, "desired_fps"), None, "stale desired_fps must be stripped");

        let saved_menu = read_text_no_bom(&data_dir.join("menu_style.ini"));
        assert_eq!(ini_get(&saved_menu, "fg_backend"), Some("ngx"));
        let _ = fs::remove_dir_all(&base);
    }
}

fn is_shader_artifact_name(low: &str) -> bool {
    low.ends_with(".dxil")
        || low.ends_with(".views")
        || low.ends_with(".interface")
        || low.ends_with(".cbvs")
        || low.ends_with(".srvs")
        || low.ends_with(".tsrvs")
        || low.ends_with(".tuavs")
}

fn prune_obsolete_shader_artifacts_in(src: &Path, dst: &Path, depth: usize) {
    if depth > 4 || !src.is_dir() || !dst.is_dir() {
        return;
    }
    let mut keep_lower: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut src_subdirs: Vec<(PathBuf, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(src) {
        for entry in rd.flatten() {
            let p = entry.path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_owned) {
                if p.is_file() {
                    keep_lower.insert(name.to_ascii_lowercase());
                } else if p.is_dir() {
                    let dst_sub = dst.join(&name);
                    src_subdirs.push((p, dst_sub));
                }
            }
        }
    }
    if let Ok(rd) = fs::read_dir(dst) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Some(name) = p.file_name().and_then(|n| n.to_str())
            {
                let low = name.to_ascii_lowercase();
                if is_shader_artifact_name(&low) && !keep_lower.contains(&low) {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
    for (s_sub, d_sub) in src_subdirs {
        prune_obsolete_shader_artifacts_in(&s_sub, &d_sub, depth + 1);
    }
}

/// Syncs `bin\shader-replace\` from an extracted update/release folder.
/// When `prune_obsolete` is true (and `src` contains at least one `.dxil` file),
/// removes stale shader artifact files (`.dxil`, `.views`, `.interface`, `.cbvs`,
/// `.srvs`, `.tsrvs`, `.tuavs`) in `dst` and matching subdirectories that are no
/// longer present in `src`, plus any stale non-empty `shader-replace.defines`.
pub(crate) fn sync_shader_replace_dir(src: &Path, dst: &Path, prune_obsolete: bool) -> Result<usize, String> {
    if !src.is_dir() {
        return Ok(0);
    }
    fs::create_dir_all(dst).map_err(|e| format!("Failed creating bin\\shader-replace\\: {e}"))?;
    let src_dxil_count = count_dxil_files(src);
    let copied = copy_dir_recursive(src, dst)
        .map_err(|e| format!("Failed updating bin\\shader-replace\\: {e}"))?;
    if prune_obsolete && src_dxil_count > 0 {
        prune_obsolete_shader_artifacts_in(src, dst, 0);
        let dst_defines = dst.join("shader-replace.defines");
        if !src.join("shader-replace.defines").is_file()
            && dst_defines.is_file()
            && fs::metadata(&dst_defines).is_ok_and(|m| m.len() > 0)
        {
            let _ = fs::remove_file(&dst_defines);
        }
    }
    Ok(copied)
}

/// Counts top-level `.dxil` files in a `shader-replace` directory.
pub(crate) fn count_dxil_files(dir: &Path) -> usize {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            let p = e.path();
            p.is_file()
                && p.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("dxil"))
        })
        .count()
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
    if src_ini.is_file() {
        if !dst_ini.is_file() {
            if fs::copy(&src_ini, &dst_ini).is_ok() {
                copied += 1;
            }
        } else if upgrade_truekeys_ini(&src_ini, &dst_ini) {
            copied += 1;
        }
    }
    copied
}

/// Marker line the shipped `truekeys.ini` carries. An installed ini without a marker of at least
/// this version predates the flying / `E` / vehicle fixes and is upgraded once: the new default
/// is written with the user's `[options]` / `[mouse]` values kept and the old file saved as
/// `truekeys.ini.bak`. An ini that has the marker is the user's and is never touched.
const TK_INI_MARKER: &str = "# hurricane-truekeys-config:";
const DEFAULT_TRUEKEYS_INI: &str = include_str!("../assets/truekeys.ini");

/// Upgrades an existing `bin\truekeys\truekeys.ini` to the shipped v2 layout on startup
/// (covers users updating from v99.8 where the old updater skipped existing truekeys.ini).
pub(crate) fn ensure_truekeys_ini_current(root_dir: &Path) -> bool {
    let tk_dir = root_dir.join("bin").join("truekeys");
    let dst_ini = tk_dir.join("truekeys.ini");
    if dst_ini.is_file() {
        return upgrade_truekeys_ini_text(DEFAULT_TRUEKEYS_INI, &dst_ini);
    }
    if tk_dir.join("truekeys.dll").is_file() {
        return fs::write(&dst_ini, DEFAULT_TRUEKEYS_INI).is_ok();
    }
    false
}

fn tk_ini_version(text: &str) -> u32 {
    text.lines()
        .find_map(|l| l.trim().strip_prefix(TK_INI_MARKER))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// `key = value` lines of the `[options]` and `[mouse]` sections (not the kind.* map).
fn tk_user_settings(text: &str) -> Vec<(String, String, String)> {
    let mut sec = String::new();
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sec = h.split(':').next().unwrap_or("").trim().to_owned();
        } else if (sec == "options" || sec == "mouse") && !line.starts_with('#') {
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                if !k.is_empty() && !k.starts_with("kind.") {
                    out.push((sec.clone(), k.to_owned(), v.trim().to_owned()));
                }
            }
        }
    }
    out
}

fn merge_tk_ini(new_text: &str, old_text: &str) -> String {
    let user = tk_user_settings(old_text);
    let old_ver = tk_ini_version(old_text);
    let new_ver = tk_ini_version(new_text);
    // v4 disables stock `pressure_key = LAlt` (which hijacked Alt+Tab with the trigger-pressure UI).
    // Clear the old stock LAlt default + banner note on upgrade while keeping any custom key bind.
    let drop_stock_lalt_pressure = old_ver < 4
        && new_ver >= 4
        && user
            .iter()
            .any(|(s, k, v)| s == "options" && k == "pressure_key" && v.eq_ignore_ascii_case("lalt"));
    let mut sec = String::new();
    let mut out = String::with_capacity(new_text.len());
    for raw in new_text.lines() {
        let line = raw.trim();
        if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sec = h.split(':').next().unwrap_or("").trim().to_owned();
        } else if (sec == "options" || sec == "mouse") && !line.starts_with('#') {
            if let Some((k, _)) = line.split_once('=') {
                let k = k.trim();
                if drop_stock_lalt_pressure && sec == "options" && matches!(k, "pressure_key" | "pressure_note") {
                    out.push_str(raw);
                    out.push_str("\r\n");
                    continue;
                }
                if let Some((_, _, v)) = user.iter().find(|(s, uk, _)| *s == sec && uk == k) {
                    out.push_str(&format!("{k} = {v}\r\n"));
                    continue;
                }
            }
        }
        out.push_str(raw);
        out.push_str("\r\n");
    }
    out
}

fn upgrade_truekeys_ini(src_ini: &Path, dst_ini: &Path) -> bool {
    let Ok(new_text) = fs::read_to_string(src_ini) else {
        return false;
    };
    upgrade_truekeys_ini_text(&new_text, dst_ini)
}

fn upgrade_truekeys_ini_text(new_text: &str, dst_ini: &Path) -> bool {
    let Ok(old_bytes) = fs::read(dst_ini) else {
        return false;
    };
    let old_text = String::from_utf8_lossy(&old_bytes).into_owned();
    let want = tk_ini_version(new_text);
    if want == 0 || tk_ini_version(&old_text) >= want {
        return false;
    }
    let _ = fs::write(dst_ini.with_extension("ini.bak"), &old_bytes);
    fs::write(dst_ini, merge_tk_ini(new_text, &old_text)).is_ok()
}

#[cfg(test)]
mod truekeys_ini_upgrade_tests {
    use super::*;

    #[test]
    fn v4_upgrade_disables_stock_lalt_pressure_key_but_preserves_custom_bind() {
        let new_ini = "# hurricane-truekeys-config: 4\r\n[options]\r\npressure_key =\r\npressure_note = off\r\n[mouse]\r\nsensitivity = 1.0\r\n";
        let old_stock = "# hurricane-truekeys-config: 3\r\n[options]\r\npressure_key = LAlt\r\npressure_note = on\r\n[mouse]\r\nsensitivity = 1.75\r\n";
        let merged_stock = merge_tk_ini(new_ini, old_stock);
        assert!(merged_stock.contains("pressure_key =\r\n"), "{merged_stock}");
        assert!(merged_stock.contains("pressure_note = off\r\n"), "{merged_stock}");
        assert!(merged_stock.contains("sensitivity = 1.75\r\n"), "{merged_stock}");

        let old_custom = "# hurricane-truekeys-config: 3\r\n[options]\r\npressure_key = RAlt\r\npressure_note = on\r\n[mouse]\r\nsensitivity = 1.25\r\n";
        let merged_custom = merge_tk_ini(new_ini, old_custom);
        assert!(merged_custom.contains("pressure_key = RAlt\r\n"), "{merged_custom}");
        assert!(merged_custom.contains("pressure_note = on\r\n"), "{merged_custom}");
    }

    #[test]
    fn old_ini_is_upgraded_keeping_user_settings_and_new_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("tk_ini_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (src, dst) = (dir.join("src"), dir.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("truekeys.dll"), b"DLL").unwrap();
        fs::write(
            src.join("truekeys.ini"),
            "# hurricane-truekeys-config: 2\r\n[options]\r\npressure_key = LAlt\r\nkind.2 = motorbike\r\n[mouse]\r\nsensitivity = 1.0\r\n[heli : vehicle]\r\nA = @ROLL_LEFT\r\n",
        )
        .unwrap();
        fs::write(
            dst.join("truekeys.ini"),
            "[options]\r\npressure_key =\r\nkind.2 = car\r\n[mouse]\r\nsensitivity = 2.00\r\n[heli : vehicle]\r\nA =\r\n",
        )
        .unwrap();
        assert!(sync_truekeys_dir(&src, &dst) >= 2);
        let got = fs::read_to_string(dst.join("truekeys.ini")).unwrap();
        assert!(got.contains("hurricane-truekeys-config: 2"));
        assert!(got.contains("sensitivity = 2.00") && got.contains("pressure_key = \r\n") || got.contains("pressure_key =\r\n") || got.contains("pressure_key = \r"));
        assert!(got.contains("kind.2 = motorbike"), "kind map comes from the new default");
        assert!(got.contains("A = @ROLL_LEFT"), "bindings come from the new default");
        assert!(dst.join("truekeys.ini.bak").is_file(), "old file saved");
        fs::write(dst.join("truekeys.ini"), "# hurricane-truekeys-config: 2\r\n[heli : vehicle]\r\nA = JUMP\r\n").unwrap();
        sync_truekeys_dir(&src, &dst);
        assert!(fs::read_to_string(dst.join("truekeys.ini")).unwrap().contains("A = JUMP"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn f10_roundtrip_audit_and_weather_mfg_persistence() {
        let dir = std::env::temp_dir().join(format!("hurricane_v114_audit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let data_dir = dir.join("data").join(TITLE_ID);
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(
            dir.join("hurricane.ini"),
            "fps_cap_migrated_v996 = 1\r\nperf_overlay_migrated_v94 = 1\r\ngraphics_reset_migrated_v97 = 1\r\ntruekeys_migrated_v997 = 1\r\nbalanced_clean_v113 = 1\r\n",
        )
        .unwrap();
        fs::write(
            data_dir.join("settings.ini"),
            "[picture]\r\nframe_rate = 30\r\ngamma = 13\r\ncrowd_density = 40%\r\ntraffic_density = 85%\r\nframe_generator = auto\r\n",
        )
        .unwrap();
        fs::write(data_dir.join("menu_style.ini"), "mfg_unlocker = 1\r\n").unwrap();

        let hw = tests::test_hw(GpuVendor::Nvidia, 24_576, 2560, 1440);
        let mut cfg = LauncherConfig::load(dir.clone(), &hw);
        assert_eq!(cfg.frame_rate, "30");
        assert_eq!(cfg.exposure, "13");
        assert_eq!(cfg.ped_density, "40%");
        assert_eq!(cfg.vehicle_density, "85%");
        assert_eq!(cfg.frame_generator, "auto");
        assert!(cfg.mfg_unlocker);
        assert_eq!(cfg.weather_mode, "varied");
        assert_eq!(cfg.weather_variance, "high");

        cfg.weather_mode = "fix".to_owned();
        cfg.weather_variance = "extreme".to_owned();
        cfg.save_all().unwrap();

        let saved_settings = fs::read_to_string(data_dir.join("settings.ini")).unwrap();
        assert!(saved_settings.contains("frame_generator = default"), "{saved_settings}");
        assert!(saved_settings.contains("frame_rate = 30"), "{saved_settings}");
        assert!(saved_settings.contains("gamma = 13"), "{saved_settings}");
        assert!(saved_settings.contains("crowd_density = 40%"), "{saved_settings}");
        assert!(saved_settings.contains("traffic_density = 85%"), "{saved_settings}");

        let saved_menu = fs::read_to_string(data_dir.join("menu_style.ini")).unwrap();
        assert!(saved_menu.contains("mfg_unlocker = 1"), "{saved_menu}");

        let reloaded = LauncherConfig::load(dir.clone(), &hw);
        assert_eq!(reloaded.weather_mode, "fix");
        assert_eq!(reloaded.weather_variance, "extreme");
        assert!(reloaded.mfg_unlocker);
        assert_eq!(reloaded.frame_generator, "auto");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn advisory_and_exit_diagnosis_flag_discord_hook_mod_stall_and_av_storm() {
        let disc = "INFO start\n#2 DiscordHook64.dll+0x1234\nthread 10 \"wumpus-d3d12-teardown\"\n#3 nvwgf2umx.dll+0x99\n";
        let adv = diagnose_advisory_text(disc).unwrap();
        assert!(adv.contains("Screen Share"), "{adv}");
        let exit = diagnose_exit_text(disc, -1073741819);
        assert!(exit.contains("Screen Share"), "{exit}");

        let stall = "ERROR stall: no frame begun for 20 s\nthread 12 #0 vise-luau.asi+0x4200\n";
        let adv_s = diagnose_advisory_text(stall).unwrap();
        assert!(adv_s.contains("vise-luau.asi"), "{adv_s}");
        let exit_s = diagnose_exit_text(stall, 1);
        assert!(exit_s.contains("vise-luau.asi"), "{exit_s}");

        let storm = "larp: repeated first-chance exception 0xc0000005 at trunk_outfits.asi+0x12ac seen 65536 times; reports after the first 8 left out\n";
        let adv_av = diagnose_advisory_text(storm).unwrap();
        assert!(adv_av.contains("trunk_outfits.asi") && adv_av.contains("65536"), "{adv_av}");

        assert_eq!(diagnose_advisory_text("INFO clean session\n"), None);
    }

    #[test]
    fn resolved_engine_auto_opts_in_nvidia_and_marks_amd_experimental() {
        let dir = std::env::temp_dir().join(format!("hurricane-eng-mode-{}", std::process::id()));
        let bin = dir.join("bin");
        let _ = fs::create_dir_all(bin.join("D3D12"));
        fs::write(bin.join("hurricane_dx12.dll"), b"dll").unwrap();
        fs::write(bin.join("render.pack"), b"pack").unwrap();
        fs::write(bin.join("render.pipelines"), b"pipe").unwrap();
        fs::write(bin.join("D3D12").join("D3D12Core.dll"), b"core").unwrap();

        let mut nv = tests::test_hw(GpuVendor::Nvidia, 24_576, 2560, 1440);
        nv.native_dx12.supported = true;
        let mut amd = tests::test_hw(GpuVendor::Amd, 16_384, 2560, 1440);
        amd.native_dx12.supported = true;

        let mut cfg = LauncherConfig::load(dir.clone(), &nv);
        cfg.engine_mode = EngineMode::Auto;
        assert_eq!(cfg.resolved_engine(&nv), (ResolvedEngine::NativeDx12, None));
        assert!(!cfg.is_native_dx12_experimental(&nv));

        // 3:2 (`2160x1440`), 21:9 (`3440x1440`), and 32:9 (`5120x1440` with upscaling <= 4096 px wide)
        // all run natively on Native DX12 under Auto on NVIDIA.
        cfg.resolution = "2160x1440".to_owned();
        assert_eq!(cfg.resolved_engine(&nv), (ResolvedEngine::NativeDx12, None));
        cfg.resolution = "3440x1440".to_owned();
        assert_eq!(cfg.resolved_engine(&nv), (ResolvedEngine::NativeDx12, None));
        cfg.resolution = "5120x1440".to_owned();
        cfg.upscaler = "dlss".to_owned();
        cfg.upscaler_mode = "quality".to_owned();
        assert_eq!(cfg.resolved_engine(&nv), (ResolvedEngine::NativeDx12, None));
        // 5120x1440 at Native AA (render width 5120 > 4096) routes cleanly to Classic Core under Auto.
        cfg.upscaler_mode = "native".to_owned();
        let (wide_auto, wide_note) = cfg.resolved_engine(&nv);
        assert_eq!(wide_auto, ResolvedEngine::Classic);
        assert!(wide_note.as_deref().is_some_and(|s| s.contains("4096")));
        cfg.upscaler_mode = "quality".to_owned();
        // External ultrawide mod enabled still routes to Classic Core under Auto.
        cfg.resolution = "3440x1440".to_owned();
        cfg.mods.push(ModEntry {
            name: "VI-Ultrawide.asi".to_owned(),
            display_name: "VI Ultrawide".to_owned(),
            path: dir.join("mods").join("VI-Ultrawide.asi"),
            enabled: true,
            kind: ModKind::Native,
            members: Vec::new(),
            required_deps: Vec::new(),
            missing_deps: Vec::new(),
            version: None,
            installer_dir: None,
            vise_only: false,
        });
        let (ext_auto, ext_note) = cfg.resolved_engine(&nv);
        assert_eq!(ext_auto, ResolvedEngine::Classic);
        assert!(ext_note.as_deref().is_some_and(|s| s.contains("External ultrawide")));
        cfg.mods.clear();
        cfg.resolution = "default".to_owned();

        let (amd_auto, amd_note) = cfg.resolved_engine(&amd);
        assert_eq!(amd_auto, ResolvedEngine::NativeDx12);
        assert_eq!(amd_note, None);
        assert!(!cfg.is_native_dx12_experimental(&amd));

        // Unsupported AMD or older NVIDIA GPUs lacking DX12 12.1 / DXR 1.1 / Mesh / ReBAR
        // are locked out of Native DX12 (even when NativeDx12 is selected) onto Classic Core.
        let mut old_amd = tests::test_hw(GpuVendor::Amd, 8_192, 1920, 1080);
        old_amd.native_dx12.supported = false;
        old_amd.native_dx12.reason = Some("Missing Resizable BAR / SAM (enable in BIOS)".to_owned());
        let mut old_nv = tests::test_hw(GpuVendor::Nvidia, 8_192, 1920, 1080);
        old_nv.native_dx12.supported = false;
        old_nv.native_dx12.reason = Some("Missing DXR 1.1, Mesh Shaders".to_owned());
        for mode in [EngineMode::Auto, EngineMode::NativeDx12] {
            cfg.engine_mode = mode;
            assert_eq!(cfg.resolved_engine(&old_amd).0, ResolvedEngine::Classic);
            assert_eq!(cfg.resolved_engine(&old_nv).0, ResolvedEngine::Classic);
        }

        cfg.engine_mode = EngineMode::Classic;
        assert_eq!(cfg.resolved_engine(&nv), (ResolvedEngine::Classic, None));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v233_auto_heals_stale_low_vram_profile_and_3000mb_stream_budget_on_16gb_gpu() {
        let dir = std::env::temp_dir().join(format!("hurricane-vram-heal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("hurricane.ini"),
            "profile = low-vram\r\nfps_cap_migrated_v996 = 1\r\nperf_overlay_migrated_v94 = 1\r\ngraphics_reset_migrated_v97 = 1\r\ntruekeys_migrated_v997 = 1\r\nbalanced_clean_v113 = 1\r\n",
        )
        .unwrap();
        fs::write(dir.join("options.ini"), "frame_rate = default\r\nstream_budget = 3000\r\n").unwrap();

        let mut rx9060 = tests::test_hw(GpuVendor::Amd, 16_191, 2560, 1440);
        rx9060.native_dx12.supported = true;
        let cfg = LauncherConfig::load(dir.clone(), &rx9060);
        assert_eq!(cfg.profile, ProfileChoice::Auto);
        assert_eq!(cfg.stream_budget, "default");
        assert!(cfg.vram_budget_healed_v233);
        // Persisted immediately to disk so subsequent runs stay healed.
        let opts = fs::read_to_string(dir.join("options.ini")).unwrap();
        assert!(opts.contains("stream_budget = default"), "{opts}");

        // 8 GB GPUs keep their Low-VRAM profile and 3000 MB cap untouched.
        let dir8 = std::env::temp_dir().join(format!("hurricane-vram-heal8-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir8);
        fs::create_dir_all(&dir8).unwrap();
        fs::write(
            dir8.join("hurricane.ini"),
            "profile = low-vram\r\nfps_cap_migrated_v996 = 1\r\nperf_overlay_migrated_v94 = 1\r\ngraphics_reset_migrated_v97 = 1\r\ntruekeys_migrated_v997 = 1\r\nbalanced_clean_v113 = 1\r\n",
        )
        .unwrap();
        fs::write(dir8.join("options.ini"), "frame_rate = default\r\nstream_budget = 3000\r\n").unwrap();
        let gpu8 = tests::test_hw(GpuVendor::Nvidia, 8_192, 1920, 1080);
        let cfg8 = LauncherConfig::load(dir8.clone(), &gpu8);
        assert_eq!(cfg8.profile, ProfileChoice::LowVram);
        assert_eq!(cfg8.stream_budget, "3000");

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir8);
    }

    #[test]
    fn rotate_play_log_preserves_prior_log_and_abi_tag_is_stable() {
        assert_ne!(NATIVE_BUILDER_ABI_TAG, BUILD_TAG);
        assert!(NATIVE_BUILDER_ABI_TAG.starts_with("Hurricane-Native-v"));
        let dir = std::env::temp_dir().join(format!("hurricane-log-rotate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cur = dir.join("play.log");
        let prev = dir.join("play.prev.log");
        fs::write(&cur, "crash run 1\n").unwrap();
        rotate_play_log(&dir);
        assert_eq!(fs::read_to_string(&prev).unwrap(), "crash run 1\n");
        // Empty play.log must not overwrite a preserved previous crash log.
        fs::write(&cur, "").unwrap();
        rotate_play_log(&dir);
        assert_eq!(fs::read_to_string(&prev).unwrap(), "crash run 1\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
