//! Hurricane Launcher v2 — Native Win32 HURRICANE | VICE Unified UI.
//!
//! Matched 1:1 to the approved unified obsidian-plum & sunset design:
//! - 5-item left rail (`PLAY · GRAPHICS · ADVANCED GRAPHICS · SHADERS · MODS & SYSTEM`)
//! - Play Hero front-end with native sunset-horizon artwork, engine switch, 5 preset tiles, and launch deck
//! - AAA Graphics & Advanced Graphics tabs with 12-segment Sunset VRAM meter, vendor filtering, and GPU/VRAM/CPU inspector
//! - Soulful circular-ring Shaders Studio page with plain-English controls and zero CLI jargon
//! - Unified `MODS & SYSTEM` bar linking Mods, Saves & Builds, and PC Setup & Runtimes.

use super::*;
use crate::config::{GraphicsMode, GraphicsPreset, LauncherConfig};
use crate::hw::{GpuVendor, HardwareInfo};
use crate::shaders::{PrepRunState, PrepareModeChoice, fmt_commas};

// Boosted Classic Obsidian-Plum & Neon Vice-Rose palette (1:1 with hurricane-boosted-classic-ui.html)
const H_BG: Rgb = (0x0C, 0x07, 0x14);
const H_TOPBAR_TOP: Rgb = (0x13, 0x0A, 0x20);
const H_TOPBAR_BOT: Rgb = (0x0E, 0x08, 0x18);
const H_TOPBAR_BDR: Rgb = (0x28, 0x18, 0x3D);
const H_RAIL_TOP: Rgb = (0x10, 0x08, 0x1B);
const H_RAIL_BOT: Rgb = (0x0B, 0x06, 0x12);
const H_RAIL_BDR: Rgb = (0x26, 0x17, 0x3B);
const H_FOOT_TOP: Rgb = (0x11, 0x09, 0x1D);
const H_FOOT_BOT: Rgb = (0x0B, 0x06, 0x12);

const H_PANEL: Rgb = (0x12, 0x0A, 0x1E);
const H_PANEL_HDR: Rgb = (0x15, 0x0C, 0x24);
const H_CARD_TOP: Rgb = (0x13, 0x0B, 0x20);
const H_CARD_BOT: Rgb = (0x12, 0x0A, 0x1E);
const H_CARD_BDR: Rgb = (0x2B, 0x1B, 0x42);
const H_CARD_HOV: Rgb = (0x1C, 0x11, 0x2F);
const H_SUBBAR_BDR: Rgb = (0x24, 0x16, 0x38);
const H_PRESET_BG: Rgb = (0x18, 0x0E, 0x27);
const H_PRESET_BDR: Rgb = (0x2E, 0x1C, 0x46);
const H_PRESET_HOV: Rgb = (0x56, 0x34, 0x78);
const H_ROW_HOV_BG: Rgb = (0x1C, 0x11, 0x2D);
const H_ROW_SEL_L: Rgb = (0x3D, 0x16, 0x39);
const H_ROW_SEL_R: Rgb = (0x1E, 0x11, 0x30);
const H_ROW_SEL_BDR: Rgb = (0x5E, 0x2F, 0x7A);
const H_RECESS_BG: Rgb = (0x14, 0x0B, 0x22);
const H_INPUT_BG: Rgb = (0x1A, 0x0F, 0x2C);
const H_INPUT_BDR: Rgb = (0x35, 0x21, 0x50);

const H_PINK: Rgb = (0xFF, 0x4D, 0x8D);
const H_PINK_MID: Rgb = (0xEC, 0x48, 0x99);
const H_PINK_DEEP: Rgb = (0xE1, 0x35, 0x84);
const H_PINK_TXT: Rgb = (0xFF, 0x79, 0xB0);
const H_PINK_RIM: Rgb = (0xFF, 0x85, 0xB3);
const H_PEACH: Rgb = (0xFF, 0x9F, 0x68);
const H_GOLD: Rgb = (0xFF, 0xBA, 0x68);
const H_CORAL: Rgb = (0xFF, 0x6B, 0x7D);
const H_MINT: Rgb = (0x2E, 0xE6, 0xC5);
const H_MINT_BG: Rgb = (0x10, 0x2A, 0x27);
const H_MINT_BDR: Rgb = (0x20, 0x64, 0x56);
const H_SKY: Rgb = (0x4C, 0xC9, 0xF0);
const H_SKY_BG: Rgb = (0x13, 0x22, 0x38);
const H_SKY_BDR: Rgb = (0x23, 0x4C, 0x72);
const H_NV_BG: Rgb = (0x1A, 0x28, 0x10);
const H_NV_BDR: Rgb = (0x43, 0x6B, 0x16);
const H_NV_TXT: Rgb = (0xA6, 0xE2, 0x2E);
const H_TEXT_ROW: Rgb = (0xEF, 0xE7, 0xFA);
const H_TEXT_MUTED: Rgb = (0x98, 0x84, 0xB2);
const H_TEXT_DESC: Rgb = (0xC7, 0xB8, 0xDB);
const H_BADGE_BG: Rgb = (0x26, 0x14, 0x3B);
const H_BADGE_BDR: Rgb = (0x4A, 0x27, 0x6B);
const H_WARN_BG: Rgb = (0x28, 0x1E, 0x14);
const H_WARN_BDR: Rgb = (0x66, 0x4B, 0x22);
const H_WARN_TXT: Rgb = (0xFF, 0xB4, 0x54);
const H_AMD_BG: Rgb = (0x2E, 0x14, 0x1E);
const H_AMD_BDR: Rgb = (0x72, 0x2A, 0x3A);
const H_AMD_TXT: Rgb = (0xFF, 0x70, 0x82);
const H_VIOLET_BG: Rgb = (0x1F, 0x14, 0x38);
const H_VIOLET_TXT: Rgb = (0xD6, 0xC5, 0xFF);
const H_INK: Rgb = (0x16, 0x05, 0x16);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingsSubTab {
    Graphics,
    Display,
    Controls,
    Game,
    Launcher,
    Advanced,
}

impl SettingsSubTab {
    pub const ALL: [Self; 6] = [
        Self::Graphics,
        Self::Display,
        Self::Controls,
        Self::Game,
        Self::Launcher,
        Self::Advanced,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Graphics => "Graphics",
            Self::Display => "Display",
            Self::Controls => "Controls",
            Self::Game => "Game",
            Self::Launcher => "Launcher",
            Self::Advanced => "Advanced",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SystemSubTab {
    Health,
    Runtimes,
    Updates,
}

impl SystemSubTab {
    pub const ALL: [Self; 3] = [Self::Health, Self::Runtimes, Self::Updates];

    pub fn label(self) -> &'static str {
        match self {
            Self::Health => "PC Setup & Health",
            Self::Runtimes => "Runtimes",
            Self::Updates => "Updates & Logs",
        }
    }
}

#[derive(Clone)]
enum ControlWidget {
    Stepper {
        value: String,
        index: usize,
        count: usize,
        has_picker: bool,
    },
    Toggle(bool),
    PathButton {
        value: String,
        valid: bool,
        action: Action,
    },
    ActionButton {
        label: String,
        action: Action,
        danger: bool,
    },
}

#[derive(Clone)]
enum SettingItem {
    Group(&'static str),
    Row(SettingRowSpec),
    KeybindsGrid,
}

#[derive(Clone)]
struct SettingRowSpec {
    id: RowId,
    title: String,
    badge: Option<(String, Rgb, Rgb)>, // (text, bg, fg)
    modified: bool,
    widget: ControlWidget,
    // Inspector metadata
    insp_desc: String,
    sync_badge: &'static str,
    storage: &'static str,
    applies: &'static str,
    default_label: String,
}

fn opt_index(val: &str, list: &[&str]) -> usize {
    list.iter().position(|&v| v.eq_ignore_ascii_case(val)).unwrap_or(0)
}

pub fn recommended_preset_for_hw(hw: &HardwareInfo) -> (&'static str, GraphicsPreset) {
    let vram = hw.vram_gb();
    if vram >= 20.0 {
        ("Ultra", GraphicsPreset::Ultra)
    } else if vram >= 14.0 {
        ("High", GraphicsPreset::High)
    } else if vram >= 11.0 {
        ("Medium", GraphicsPreset::Medium)
    } else {
        ("Low", GraphicsPreset::Low)
    }
}

fn preset_subtitle(p: GraphicsPreset) -> &'static str {
    match p {
        GraphicsPreset::Potato => "Fastest · 0.5× LOD",
        GraphicsPreset::Low => "Series S Stock",
        GraphicsPreset::Medium => "Series X Stock",
        GraphicsPreset::High => "Enhanced Detail",
        GraphicsPreset::Ultra => "Max Safe Detail",
        GraphicsPreset::Custom => "F10 Tweaked",
    }
}

fn row_impact(id: RowId) -> (&'static str, &'static str, &'static str) {
    match id {
        RowId::EngineMode => ("Faster", "Lower", "Much Lower"),
        RowId::Resolution => ("High", "Medium", "None"),
        RowId::DisplayMode | RowId::IndependentFlip | RowId::CaptureMode | RowId::Hdr => ("None", "None", "None"),
        RowId::FrameRate => ("Varies", "None", "Varies"),
        RowId::Upscaler => ("Major +FPS", "Low", "None"),
        RowId::UpscalerMode => ("High", "Low", "None"),
        RowId::DlssPreset => ("Low", "None", "None"),
        RowId::UpscalerSharpening => ("Minimal", "None", "None"),
        RowId::FrameGeneration | RowId::FrameGenerator => ("Low Cost", "+0.6 GB", "None"),
        RowId::NvidiaReflex | RowId::AntiLag2 => ("None", "None", "None"),
        RowId::FullReflections => ("Medium", "+0.4 GB", "Low"),
        RowId::RtUltra => ("Medium", "Low", "None"),
        RowId::UltraGi => ("High", "+0.8 GB", "None"),
        RowId::RayReconstruction => ("Medium", "+0.5 GB", "None"),
        RowId::RtFarObjects => ("Medium", "Low", "High"),
        RowId::AmdAntiLag2 => ("None", "None", "Lower Lag"),
        RowId::SharpShadows => ("Medium", "+0.3 GB", "Low"),
        RowId::RamTrim => ("None", "Saves RAM", "None"),
        RowId::TextureDetail => ("None", "High", "None"),
        RowId::SharperTextures => ("Minimal", "+0.3 GB", "None"),
        RowId::FastSimulation => ("None", "None", "Major +FPS"),
        RowId::SunShadowDistance => ("Low", "None", "Low"),
        RowId::ShadowSmoothing => ("Low", "None", "None"),
        RowId::TreeLodScale => ("Medium", "Low", "Medium"),
        RowId::DepthOfField | RowId::MotionBlur => ("Low", "None", "None"),
        RowId::PedDensity | RowId::VehicleDensity => ("Low", "Low", "High"),
        RowId::AdaptiveVrs => ("Faster", "None", "None"),
        RowId::FrameWarp => ("Minimal", "None", "None"),
        RowId::KeptMips => ("None", "Varies", "None"),
        RowId::PreloadThreads => ("None", "None", "Startup"),
        _ => ("Low", "None", "None"),
    }
}

fn row_timing(id: RowId) -> (&'static str, Rgb, Rgb) {
    match id {
        RowId::DisplayMode
        | RowId::FrameRate
        | RowId::FrameGeneration
        | RowId::FrameGenerator
        | RowId::NvidiaReflex
        | RowId::FullReflections
        | RowId::RtUltra
        | RowId::RayReconstruction
        | RowId::TextureDetail
        | RowId::UpscalerSharpening
        | RowId::DlssPreset
        | RowId::SunShadowDistance
        | RowId::SharperTextures
        | RowId::HudScale
        | RowId::Exposure
        | RowId::PedDensity
        | RowId::VehicleDensity
        | RowId::FirstPerson
        | RowId::AimSensitivity
        | RowId::InvertY
        | RowId::VehicleAutoCenter => ("Live", H_MINT_BG, H_MINT),
        RowId::UpscalerMode | RowId::MotionBlur | RowId::DepthOfField => ("Quick Refresh", H_WARN_BG, H_WARN_TXT),
        _ => ("Next Launch", H_VIOLET_BG, H_VIOLET_TXT),
    }
}

fn vendor_badge_style(hw: &HardwareInfo) -> (&'static str, &'static str, Rgb, Rgb, Rgb) {
    match hw.vendor {
        GpuVendor::Nvidia => ("NVIDIA RTX", "NVIDIA", H_NV_BG, H_NV_BDR, H_NV_TXT),
        GpuVendor::Amd => ("AMD RADEON", "AMD", H_AMD_BG, H_AMD_BDR, H_AMD_TXT),
        GpuVendor::Intel => ("INTEL ARC", "INTEL", H_SKY_BG, H_SKY_BDR, H_SKY),
        GpuVendor::Other => ("DIRECTX 12", "GPU", H_VIOLET_BG, H_BADGE_BDR, H_VIOLET_TXT),
    }
}

fn preset_short_name(p: GraphicsPreset) -> &'static str {
    match p {
        GraphicsPreset::Potato => "FPS Saver",
        GraphicsPreset::Low => "Low",
        GraphicsPreset::Medium => "Medium",
        GraphicsPreset::High => "High",
        GraphicsPreset::Ultra => "Ultra",
        GraphicsPreset::Custom => "Custom",
    }
}

fn preset_description(p: GraphicsPreset) -> &'static str {
    match p {
        GraphicsPreset::Potato => "Maximum FPS on 8 GB GPUs — 0.5× draw distance, 50% traffic & 256×128 water reflections, keeping clean Series S lighting & full textures.",
        GraphicsPreset::Low => "Authentic Xbox Series S baseline — lighter shadows & VRAM with full textures and untouched console lighting, skin & level-4 water/volumetrics.",
        GraphicsPreset::Medium => "Authentic Xbox Series X baseline — balanced shadows, level-4 water & volumetrics, safe console reflections, and 1.0× draw distance.",
        GraphicsPreset::High => "Enhanced PC detail on Series X — 1.5× draw & grass distance, High GI/lighting/shadows, 1024×512 water reflections & 125% traffic.",
        GraphicsPreset::Ultra => "Max safe detail on Series X — Ultra BVH & character/vehicle textures, VRS off, High GI/lighting/shadows & level-4 water/volumetrics.",
        GraphicsPreset::Custom => "Custom mix of in-game F10 and launcher settings. Pick any preset above to return to a clean tier.",
    }
}

fn preset_tier_label(p: GraphicsPreset) -> &'static str {
    match p {
        GraphicsPreset::Potato => "FPS Saver (Series S)",
        GraphicsPreset::Low => "Low (Series S)",
        GraphicsPreset::Medium => "Medium (Series X)",
        GraphicsPreset::High => "High (Series X)",
        GraphicsPreset::Ultra => "Ultra (Series X)",
        GraphicsPreset::Custom => "Custom F10",
    }
}

fn build_subtab_items(sub: SettingsSubTab, cfg: &LauncherConfig, hw: &HardwareInfo) -> Vec<SettingItem> {
    let is_nv = hw.vendor == GpuVendor::Nvidia;
    let is_amd = hw.vendor == GpuVendor::Amd;
    let def_upsc = match hw.vendor {
        GpuVendor::Nvidia => "dlss",
        GpuVendor::Intel if cfg.root_dir.join("bin").join("xess").join("libxess.dll").is_file() => "xess",
        _ => "fsr",
    };

    match sub {
        SettingsSubTab::Graphics => {
            let mut items = vec![SettingItem::Group("CORE & DISPLAY")];

            // 1. Graphics Engine
            let (resolved_eng, engine_note) = cfg.resolved_engine(hw);
            let eng_idx = match cfg.engine_mode {
                crate::config::EngineMode::Auto => 0,
                crate::config::EngineMode::NativeDx12 => 1,
                crate::config::EngineMode::Classic => 2,
            };
            let eng_label = match (cfg.engine_mode, resolved_eng) {
                (crate::config::EngineMode::Auto, crate::config::ResolvedEngine::NativeDx12) => "Native DX12 (Auto)",
                (crate::config::EngineMode::Auto, crate::config::ResolvedEngine::Classic) => "Classic Core (Auto)",
                (crate::config::EngineMode::NativeDx12, crate::config::ResolvedEngine::NativeDx12) => "Native DX12",
                (crate::config::EngineMode::NativeDx12, crate::config::ResolvedEngine::Classic) => "Native DX12 (Fallback)",
                (crate::config::EngineMode::Classic, _) => "Classic Core",
            };
            let eng_desc = match (resolved_eng, engine_note) {
                (crate::config::ResolvedEngine::NativeDx12, Some(note)) => {
                    format!("{note}. Runs directly on Native DirectX 12 for smoother frame pacing and higher FPS.")
                }
                (_, Some(reason)) => {
                    format!("Currently using Classic Core ({reason}). Native DX12 runs native PC shaders directly when supported.")
                }
                _ => "Runs the game directly on Native DirectX 12 for smoother frame pacing and higher FPS. Switch to Classic anytime if testing older mods.".into(),
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::EngineMode,
                title: "Graphics Engine".into(),
                badge: Some((
                    if resolved_eng == crate::config::ResolvedEngine::NativeDx12 { "DX12" } else { "CLASSIC" }.into(),
                    H_SKY_BG,
                    H_SKY,
                )),
                modified: cfg.engine_mode != crate::config::EngineMode::Auto,
                widget: ControlWidget::Stepper {
                    value: eng_label.into(),
                    index: eng_idx,
                    count: 3,
                    has_picker: true,
                },
                insp_desc: eng_desc,
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "Native DX12 (Auto)".into(),
            }));

            // 2. Resolution
            let res_choices = crate::config::resolution_choices(hw);
            let res_idx = res_choices
                .iter()
                .position(|r| r.eq_ignore_ascii_case(&cfg.resolution))
                .unwrap_or(0);
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::Resolution,
                title: "Resolution".into(),
                badge: None,
                modified: cfg.resolution != "default" && !cfg.resolution.eq_ignore_ascii_case(&hw.monitor_res_str()),
                widget: ControlWidget::Stepper {
                    value: cfg.resolution_display_label(hw),
                    index: res_idx,
                    count: res_choices.len().max(1),
                    has_picker: true,
                },
                insp_desc: "Output window resolution. Standard 16:9 and ultrawide (21:9 / 32:9) resolutions are supported automatically.".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: format!("Native ({})", hw.monitor_res_str().replace('x', "×")),
            }));

            // 3. Display Mode
            let dm_keys = &["borderless", "windowed"];
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::DisplayMode,
                title: "Display Mode".into(),
                badge: None,
                modified: cfg.display_mode != "borderless",
                widget: ControlWidget::Stepper {
                    value: if cfg.display_mode == "windowed" { "Windowed" } else { "Borderless" }.into(),
                    index: opt_index(&cfg.display_mode, dm_keys),
                    count: dm_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Borderless fullscreen gives instant Alt+Tab and clean VRR / G-Sync / FreeSync pacing. Press Alt+Enter anytime in-game to toggle.".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "Borderless".into(),
            }));

            // 4. Frame Rate Cap
            let fps_keys = &["default", "240", "165", "144", "120", "90", "60", "40", "30"];
            let fps_val = if cfg.frame_rate == "default" {
                "Unlimited".to_owned()
            } else {
                format!("{} FPS", cfg.frame_rate)
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FrameRate,
                title: "Frame Rate Cap".into(),
                badge: None,
                modified: cfg.frame_rate != "default",
                widget: ControlWidget::Stepper {
                    value: fps_val,
                    index: opt_index(&cfg.frame_rate, fps_keys),
                    count: fps_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Optional FPS limit (30 / 40 / 60 / Unlimited). Leave Unlimited when using Frame Generation.".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "Unlimited".into(),
            }));

            // ---- GROUP 2: UPSCALING & FRAME GENERATION ----
            items.push(SettingItem::Group(if is_nv {
                "UPSCALING & FRAME GENERATION (NVIDIA)"
            } else if is_amd {
                "UPSCALING & FRAME GENERATION (AMD)"
            } else {
                "UPSCALING & FRAME GENERATION"
            }));

            // 5. Upscaling
            let upsc_keys: &[&str] = if is_nv { &["dlss", "fsr", "xess", "off"] } else { &["fsr", "xess", "off"] };
            let upsc_val = match cfg.upscaler.as_str() {
                "dlss" if is_nv => "DLSS",
                "fsr" => if is_amd { "FSR 3.1 / 4" } else { "FSR 3.1" },
                "xess" => "Intel XeSS",
                _ => "Off (Native TAA)",
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::Upscaler,
                title: "Upscaling".into(),
                badge: None,
                modified: cfg.upscaler != def_upsc,
                widget: ControlWidget::Stepper {
                    value: upsc_val.into(),
                    index: opt_index(&cfg.upscaler, upsc_keys),
                    count: upsc_keys.len(),
                    has_picker: true,
                },
                insp_desc: if is_nv {
                    format!("NVIDIA DLSS Super Resolution auto-detected for your {}. Also supports FSR or Off.", compact_gpu_short(hw))
                } else {
                    format!("AMD FidelityFX Super Resolution auto-detected for your {} (FSR 4 auto-enabled on RDNA 4).", compact_gpu_short(hw))
                },
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: if is_nv { "DLSS".into() } else { "FSR 3.1 / 4".into() },
            }));

            // 6. Upscaling Quality
            let q_keys = &["native", "ultra quality", "quality", "balanced", "performance", "ultra performance"];
            let q_val = match cfg.upscaler_mode.as_str() {
                "native" => "Native AA",
                "ultra quality" => "Ultra Quality",
                "quality" => "Quality",
                "balanced" => "Balanced",
                "performance" => "Performance",
                "ultra performance" => "Ultra Perf",
                other => other,
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::UpscalerMode,
                title: "Upscaling Quality".into(),
                badge: None,
                modified: cfg.upscaler_mode != "quality",
                widget: ControlWidget::Stepper {
                    value: q_val.into(),
                    index: opt_index(&cfg.upscaler_mode, q_keys),
                    count: q_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Controls internal render scale. Quality (67%) gives the best FPS-to-sharpness balance; Native AA (100%) maximizes clarity.".into(),
                sync_badge: "Quick Refresh",
                storage: "settings.ini [picture]",
                applies: "Quick Refresh",
                default_label: "Quality".into(),
            }));

            // 7. Frame Generation
            let is_mvfg = cfg.frame_generator == "mvfg";
            let is_auto_fg = cfg.frame_generator == "auto";
            let fg_keys: &[&str] = if is_nv || is_mvfg || is_auto_fg {
                &["off", "2x", "3x", "4x", "5x", "6x"]
            } else {
                &["off", "2x"]
            };
            let fg_val = if cfg.frame_generation.eq_ignore_ascii_case("off") {
                "Off".to_owned()
            } else {
                let backend = match cfg.frame_generator.as_str() {
                    "dlss" if is_nv => "DLSS FG",
                    "fsr" => "FSR FG",
                    "xess" => "XeSS FG",
                    "mvfg" => "MVFG",
                    _ if is_nv => "DLSS FG",
                    _ => "FSR FG",
                };
                format!("{} ({backend})", cfg.frame_generation.to_ascii_lowercase().replace('x', "×"))
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FrameGeneration,
                title: "Frame Generation".into(),
                badge: if is_mvfg || (is_auto_fg && is_amd && !matches!(cfg.frame_generation.as_str(), "off" | "2x")) {
                    Some(("MVFG 6×".into(), H_AMD_BG, H_AMD_TXT))
                } else {
                    None
                },
                modified: !cfg.frame_generation.eq_ignore_ascii_case("2x"),
                widget: ControlWidget::Stepper {
                    value: fg_val,
                    index: opt_index(&cfg.frame_generation, fg_keys),
                    count: fg_keys.len(),
                    has_picker: true,
                },
                insp_desc: if is_nv {
                    "Generates smooth intermediate frames with HUD isolation (supports 2× to 4× on RTX 40/50). Pairs with NVIDIA Reflex.".into()
                } else {
                    "AMD FSR Frame Generation doubles perceived smoothness with HUD isolation and clean pacing (switch Frame Generator to Auto/MVFG for 3×–6×).".into()
                },
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "2×".into(),
            }));

            // 8. Frame Generator Backend
            let fgb_keys: &[&str] = if is_nv {
                if cfg.xess_fg_dlls_present() {
                    &["auto", "dlss", "fsr", "xess", "mvfg"]
                } else {
                    &["auto", "dlss", "fsr", "mvfg"]
                }
            } else if cfg.xess_fg_dlls_present() {
                &["auto", "fsr", "xess", "mvfg"]
            } else {
                &["auto", "fsr", "mvfg"]
            };
            let fgb_val = match cfg.frame_generator.as_str() {
                "dlss" if is_nv => "DLSS FG",
                "xess" if cfg.xess_fg_dlls_present() => "XeSS FG",
                "mvfg" => "MVFG (2×–6×)",
                "auto" if is_nv => "Auto (DLSS)",
                "auto" => "Auto (FSR / MVFG)",
                _ => "FSR 3.1 FG",
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FrameGenerator,
                title: "Frame Generator".into(),
                badge: None,
                modified: (is_nv && cfg.frame_generator != "dlss") || (!is_nv && cfg.frame_generator != "fsr"),
                widget: ControlWidget::Stepper {
                    value: fgb_val.into(),
                    index: opt_index(&cfg.frame_generator, fgb_keys),
                    count: fgb_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Chooses which frame-generation engine runs when Frame Generation is enabled. Never forces an incompatible vendor backend.".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: if is_nv { "DLSS FG".into() } else { "FSR 3.1 FG".into() },
            }));

            // 9. Vendor Latency (NVIDIA Reflex / AMD Anti-Lag 2)
            if is_nv {
                let r_keys = &["off", "on", "boost"];
                let r_cur = if cfg.reflex == "default" { "on" } else { cfg.reflex.as_str() };
                let r_val = match r_cur {
                    "off" => "Off",
                    "boost" => "On + Boost",
                    _ => "On",
                };
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::NvidiaReflex,
                    title: "NVIDIA Reflex".into(),
                    badge: None,
                    modified: cfg.reflex != "boost",
                    widget: ControlWidget::Stepper {
                        value: r_val.into(),
                        index: opt_index(r_cur, r_keys),
                        count: r_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Minimizes input latency and keeps GPU clocks active for consistent aim response.".into(),
                    sync_badge: "Live",
                    storage: "settings.ini [picture]",
                    applies: "Live",
                    default_label: "On + Boost".into(),
                }));
            } else if is_amd {
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::AntiLag2,
                    title: "AMD Radeon Anti-Lag 2".into(),
                    badge: Some(("AMD".into(), H_AMD_BG, H_AMD_TXT)),
                    modified: !cfg.amd_anti_lag2,
                    widget: ControlWidget::Toggle(cfg.amd_anti_lag2),
                    insp_desc: "Driver-level frame pacing and latency reduction for Radeon GPUs, paired cleanly with FSR Frame Generation.".into(),
                    sync_badge: "Next Launch",
                    storage: "settings.ini",
                    applies: "Next Launch",
                    default_label: "On".into(),
                }));
            }

            // ---- GROUP 3: RAY TRACING & TEXTURES ----
            items.push(SettingItem::Group("RAY TRACING & TEXTURES"));

            // 10. Ray-Traced Reflections (Full vs Console Standard)
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FullReflections,
                title: "Ray-Traced Reflections".into(),
                badge: None,
                modified: cfg.full_reflections,
                widget: ControlWidget::Toggle(cfg.full_reflections),
                insp_desc: "Raises ray-traced car paint, glass, and water reflections from half-resolution to full crisp resolution.".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "Off (Half-Res)".into(),
            }));

            // 11. RT Reflection Tuning (User-requested on main Graphics tab!)
            let rt_keys = &["off", "crisp", "max"];
            let rt_lbl = match cfg.rt_ultra.to_ascii_lowercase().as_str() {
                "crisp" => "Crisp",
                "max" => "Max",
                _ => "Off (Default)",
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::RtUltra,
                title: "RT Reflection Tuning".into(),
                badge: Some(("DX12".into(), H_SKY_BG, H_SKY)),
                modified: !cfg.rt_ultra.eq_ignore_ascii_case("off"),
                widget: ControlWidget::Stepper {
                    value: rt_lbl.to_owned(),
                    index: opt_index(&cfg.rt_ultra, rt_keys),
                    count: rt_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Fine-tunes ray-traced reflection ray distance and roughness cutoff live in Native DX12 (Off / Crisp / Max).".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "Off (Default)".into(),
            }));

            // 12. Ultra Global Illumination (User-requested on main Graphics tab!)
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::UltraGi,
                title: "Ultra Global Illumination".into(),
                badge: Some(("DX12".into(), H_SKY_BG, H_SKY)),
                modified: cfg.ultra_gi,
                widget: ControlWidget::Toggle(cfg.ultra_gi),
                insp_desc: "Doubles GI probe resolution and SSR step budget for richer bounce light. Heavy at Native 1440p/4K.".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));

            // 13. Ray Reconstruction (NVIDIA RTX only)
            if is_nv {
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::RayReconstruction,
                    title: "Ray Reconstruction".into(),
                    badge: Some(("RTX".into(), H_NV_BG, H_NV_TXT)),
                    modified: cfg.ray_reconstruction,
                    widget: ControlWidget::Toggle(cfg.ray_reconstruction),
                    insp_desc: "AI ray-tracing denoiser with Hurricane spatial-blur bypass and full-res hit-distance tracking. NVIDIA RTX exclusive.".into(),
                    sync_badge: "Live",
                    storage: "settings.ini [picture]",
                    applies: "Live",
                    default_label: "Off".into(),
                }));
            }

            // 14. Texture Detail
            let t_keys = &["full", "1 level down", "2 levels down"];
            let t_val = match cfg.texture_detail.as_str() {
                "1 level down" => "High (-1 mip)",
                "2 levels down" => "Medium (-2 mip)",
                _ => "Full",
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::TextureDetail,
                title: "Texture Detail".into(),
                badge: None,
                modified: cfg.texture_detail != "full",
                widget: ControlWidget::Stepper {
                    value: t_val.into(),
                    index: opt_index(&cfg.texture_detail, t_keys),
                    count: t_keys.len(),
                    has_picker: false,
                },
                insp_desc: "Keeps full-resolution world, vehicle, and character textures. Drop 1 level only if VRAM runs low on 8 GB cards.".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "Full".into(),
            }));

            items
        }

        SettingsSubTab::Display => {
            let hud_s_keys = &["default", "75%", "100%", "125%", "150%", "200%"];
            let hud_s_val = if cfg.hud_scale == "default" { "Auto" } else { cfg.hud_scale.as_str() };
            let exp_keys = &["default", "10", "12", "14", "15", "16", "18", "20", "22", "25"];
            let exp_val = match cfg.exposure.as_str() {
                "default" => "Default (15)".to_owned(),
                other => other.to_owned(),
            };

            vec![
                SettingItem::Group("HDR & PRESENTATION"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::Hdr,
                    title: "HDR10 Output".into(),
                    badge: None,
                    modified: cfg.hdr,
                    widget: ControlWidget::Toggle(cfg.hdr),
                    insp_desc: "Enables 10-bit BT.2020 PQ HDR10 swapchain output for HDR monitors and OLED TVs. Requires Windows HDR turned on before launch.".into(),
                    sync_badge: "Next Launch",
                    storage: "settings.ini [picture]",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }),
                SettingItem::Group("OVERLAY & PICTURE"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::HudScale,
                    title: "Overlay scale".into(),
                    badge: None,
                    modified: cfg.hud_scale != "default",
                    widget: ControlWidget::Stepper {
                        value: hud_s_val.into(),
                        index: opt_index(&cfg.hud_scale, hud_s_keys),
                        count: hud_s_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Resizes the F9 performance overlay and its text (75%–200%). Synced live with F10 -> Performance overlay size.".into(),
                    sync_badge: "Live in F10",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "Auto".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::Exposure,
                    title: "Brightness (Gamma)".into(),
                    badge: None,
                    modified: cfg.exposure != "default",
                    widget: ControlWidget::Stepper {
                        value: exp_val,
                        index: opt_index(&cfg.exposure, exp_keys),
                        count: exp_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Adjusts the title's live gamma curve (0–30; console default is 15 = 2.4). Synced live with F10 -> Brightness (Gamma).".into(),
                    sync_badge: "Live in F10",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "Default (15)".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::IndependentFlip,
                    title: "Borderless Independent Flip".into(),
                    badge: if cfg.capture_mode {
                        Some(("Paused by Capture Mode".into(), H_WARN_BG, H_WARN_TXT))
                    } else if cfg.independent_flip {
                        Some(("Low Latency".into(), H_SKY_BG, H_SKY))
                    } else {
                        None
                    },
                    modified: !cfg.independent_flip,
                    widget: ControlWidget::Toggle(cfg.independent_flip),
                    insp_desc: "Uses exact-monitor non-topmost Borderless from startup (matching native PC titles) so Windows DWM enters hardware Independent Flip with clean MPO overlay support and smoother VRR/FG pacing. Paused automatically when Discord / OBS capture mode is on.".into(),
                    sync_badge: "Next Launch",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "On".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::CaptureMode,
                    title: "Discord / OBS capture mode".into(),
                    badge: if cfg.capture_mode {
                        Some(("Stream Safe".into(), H_SKY_BG, H_SKY))
                    } else {
                        None
                    },
                    modified: cfg.capture_mode,
                    widget: ControlWidget::Toggle(cfg.capture_mode),
                    insp_desc: "Optional fallback for capture setups that show a black screen in Independent Flip: uses DWM Composed Flip (pausing Borderless Independent Flip). For Discord Screen Share, also turn off Discord -> Voice & Video -> Screen Share -> 'Use our advanced technology to capture your screen'.".into(),
                    sync_badge: "Next Launch",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }),
            ]
        }

        SettingsSubTab::Controls => {
            let sens_keys = &["0.0008", "0.0010", "0.0012", "0.0015", "0.0018", "0.0022", "0.0028"];
            let sens_val = match cfg.aim_sensitivity.as_str() {
                "0.0008" => "Very Low",
                "0.0010" => "Low",
                "0.0012" => "Med-Low",
                "0.0015" => "Default",
                "0.0018" => "Med-High",
                "0.0022" => "High",
                "0.0028" => "Very High",
                other => other,
            };
            let vac_keys = &["auto", "on", "off"];
            let vac_val = match cfg.vehicle_auto_center.as_str() {
                "on" => "On",
                "off" => "Off",
                _ => "Auto",
            };
            let pr_keys = &["auto", "keys", "xbox", "playstation"];
            let pr_val = match cfg.prompt_icons.as_str() {
                "keys" => "Keyboard / Mouse",
                "xbox" => "Xbox Icons",
                "playstation" => "PlayStation Icons",
                _ => "Auto-Detect",
            };

            vec![
                SettingItem::Group("NATIVE PC CONTROLS (BINDINGS.INI)"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::AimSensitivity,
                    title: "Mouse look sensitivity".into(),
                    badge: None,
                    modified: cfg.aim_sensitivity != "0.0015",
                    widget: ControlWidget::Stepper {
                        value: sens_val.into(),
                        index: opt_index(&cfg.aim_sensitivity, sens_keys),
                        count: sens_keys.len(),
                        has_picker: true,
                    },
                    insp_desc: "Native 1:1 PC mouse aim speed stored directly in bindings.ini (no legacy TrueKeys needed). Also adjustable live in-game with [ and ] keys.".into(),
                    sync_badge: "bindings.ini",
                    storage: "bindings.ini",
                    applies: "Live / Next Launch",
                    default_label: "Default (0.0015)".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::InvertY,
                    title: "Invert mouse Y-axis".into(),
                    badge: None,
                    modified: cfg.invert_y,
                    widget: ControlWidget::Toggle(cfg.invert_y),
                    insp_desc: "Flips vertical mouse pitch when looking around or aiming. Writes InvertY straight to bindings.ini.".into(),
                    sync_badge: "bindings.ini",
                    storage: "bindings.ini",
                    applies: "Live / Next Launch",
                    default_label: "Off".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::VehicleAutoCenter,
                    title: "Vehicle camera auto-center".into(),
                    badge: None,
                    modified: cfg.vehicle_auto_center != "auto",
                    widget: ControlWidget::Stepper {
                        value: vac_val.into(),
                        index: opt_index(&cfg.vehicle_auto_center, vac_keys),
                        count: vac_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Smoothly centers the camera behind your vehicle while driving. Toggle live anytime with F8.".into(),
                    sync_badge: "F8 Hotkey",
                    storage: "bindings.ini",
                    applies: "Live / F8 Hotkey",
                    default_label: "Auto".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::PromptIcons,
                    title: "On-screen button prompts".into(),
                    badge: None,
                    modified: cfg.prompt_icons != "auto",
                    widget: ControlWidget::Stepper {
                        value: pr_val.into(),
                        index: opt_index(&cfg.prompt_icons, pr_keys),
                        count: pr_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Auto seamlessly switches between Keyboard/Mouse keycaps and Xbox / PlayStation icons as soon as you press a key or stick.".into(),
                    sync_badge: "bindings.ini",
                    storage: "bindings.ini",
                    applies: "Next Launch",
                    default_label: "Auto-Detect".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::ScopePrecision,
                    title: "Scoped mouse precision".into(),
                    badge: None,
                    modified: cfg.scope_precision,
                    widget: ControlWidget::Toggle(cfg.scope_precision),
                    insp_desc: "Scales mouse aim sensitivity automatically when zoomed through sniper and weapon scopes so fine micro-adjustments stay controlled.".into(),
                    sync_badge: "Controls",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::KbmEnabled,
                    title: "Keyboard & Mouse controls".into(),
                    badge: None,
                    modified: !cfg.kbm_enabled,
                    widget: ControlWidget::Toggle(cfg.kbm_enabled),
                    insp_desc: "Enables built-in PC keyboard and mouse controls. Turn Off if you play strictly on a controller and want zero keyboard/mouse interference.".into(),
                    sync_badge: "Controls",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "On".into(),
                }),
                SettingItem::Group("ACTIVE KEYBINDINGS (REBIND LIVE IN F10)"),
                SettingItem::KeybindsGrid,
            ]
        }

        SettingsSubTab::Game => {
            let dens_keys = crate::config::DENSITY_CHOICES;
            vec![
                SettingItem::Group("WORLD SIMULATION & CAMERA"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::ConsoleTarget,
                    title: "Console profile".into(),
                    badge: None,
                    modified: cfg.console != "series-x",
                    widget: ControlWidget::Stepper {
                        value: if cfg.console == "series-s" { "Xbox Series S" } else { "Xbox Series X" }.into(),
                        index: usize::from(cfg.console == "series-s"),
                        count: 2,
                        has_picker: false,
                    },
                    insp_desc: "Chooses which Xbox hardware tier the game boots as. Series X delivers full visual fidelity; Series S reduces memory and RT load on 8 GB GPUs.".into(),
                    sync_badge: "Launch Profile",
                    storage: "hurricane.ini + menu_style.ini",
                    applies: "Next Launch",
                    default_label: "Xbox Series X".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::PedDensity,
                    title: "Crowd / NPC density".into(),
                    badge: None,
                    modified: cfg.ped_density != "100%",
                    widget: ControlWidget::Stepper {
                        value: cfg.ped_density.clone(),
                        index: opt_index(&cfg.ped_density, dens_keys),
                        count: dens_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Controls pedestrian density across the city (0%–150%). Dropping to 75% can lift minimum FPS in heavy beach and downtown areas.".into(),
                    sync_badge: "Live in F10",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "100%".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::VehicleDensity,
                    title: "Traffic density".into(),
                    badge: None,
                    modified: cfg.vehicle_density != "100%",
                    widget: ControlWidget::Stepper {
                        value: cfg.vehicle_density.clone(),
                        index: opt_index(&cfg.vehicle_density, dens_keys),
                        count: dens_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Controls AI vehicle volume on city streets and highways (0%–150%).".into(),
                    sync_badge: "Live in F10",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "100%".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::FirstPerson,
                    title: "First-person mode".into(),
                    badge: None,
                    modified: cfg.first_person,
                    widget: ControlWidget::Toggle(cfg.first_person),
                    insp_desc: "Starts in first-person camera on foot and while driving. You can always toggle live in-game with F7.".into(),
                    sync_badge: "Live / F7",
                    storage: "settings.ini [picture]",
                    applies: "Instant (F7 Hotkey)",
                    default_label: "Off".into(),
                }),
            ]
        }

        SettingsSubTab::Launcher => {
            let ov_keys = &["0", "mini", "1"];
            let ov_val = match cfg.perf_overlay.as_str() {
                "mini" => "Mini HUD",
                "1" => "Full Telemetry",
                _ => "Off (F9 Live)",
            };
            vec![
                SettingItem::Group("STARTUP & OVERLAYS"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::SkipIntro,
                    title: "Skip startup intro movies".into(),
                    badge: None,
                    modified: !cfg.skip_intro,
                    widget: ControlWidget::Toggle(cfg.skip_intro),
                    insp_desc: "Jumps straight to the title screen & shader loader (-skipToIIS) for faster boot without affecting saves.".into(),
                    sync_badge: "Faster Boot",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "On".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::PerfOverlay,
                    title: "Performance HUD (F9)".into(),
                    badge: None,
                    modified: cfg.perf_overlay != "0",
                    widget: ControlWidget::Stepper {
                        value: ov_val.into(),
                        index: opt_index(&cfg.perf_overlay, ov_keys),
                        count: ov_keys.len(),
                        has_picker: true,
                    },
                    insp_desc: "Chooses whether Hurricane's 0-ms performance HUD starts visible on boot. Press F9 anytime while playing to cycle Off / Mini / Full.".into(),
                    sync_badge: "F9 Hotkey",
                    storage: "menu_style.ini",
                    applies: "Next Launch / F9 Live",
                    default_label: "Off (F9 Live)".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::DiscordRpc,
                    title: "Discord Rich Presence".into(),
                    badge: None,
                    modified: !cfg.discord_rpc,
                    widget: ControlWidget::Toggle(cfg.discord_rpc),
                    insp_desc: "Displays live game activity on your Discord profile while the game is open (auto-skips if a standalone RPC mod is installed).".into(),
                    sync_badge: "Launcher",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "On".into(),
                }),
                SettingItem::Group("AUDIO"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::AudioStereoDownmix,
                    title: "7.1.4 -> Stereo audio downmix".into(),
                    badge: None,
                    modified: cfg.audio_stereo_downmix,
                    widget: ControlWidget::Toggle(cfg.audio_stereo_downmix),
                    insp_desc: "Folds 7.1.4 spatial audio bed channels (center, LFE, surrounds, tops) into stereo Front L/R. Enable only if dialogue or footsteps go missing on virtual 7.1 headsets or speakers.".into(),
                    sync_badge: "Optional Fix",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }),
                SettingItem::Group("GAME INSTALLATION PATH"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::GameDir,
                    title: "Game folder".into(),
                    badge: None,
                    modified: false,
                    widget: ControlWidget::PathButton {
                        value: if cfg.game_dir.trim().is_empty() {
                            "Not Set — Browse...".into()
                        } else {
                            crate::config::redact_user_path(&cfg.game_dir)
                        },
                        valid: cfg.game_dir_valid(),
                        action: Action::BrowseGameDir,
                    },
                    insp_desc: "Folder containing game_scarlett_master.exe. Shared by both PLAY and the offline Shader Pre-Loader.".into(),
                    sync_badge: "Auto-Detected",
                    storage: "game-dir.txt",
                    applies: "Next Launch",
                    default_label: "Auto-Detected".into(),
                }),
            ]
        }

        SettingsSubTab::Advanced => {
            let sh_keys = &["off", "0.1", "0.2", "0.3", "0.5", "0.7", "1"];
            let sh_val = if cfg.upscaler_sharpening == "off" {
                "Off".to_owned()
            } else {
                cfg.upscaler_sharpening.clone()
            };
            let weather_keys = &["varied", "fix", "off"];
            let weather_val = match cfg.weather_mode.as_str() {
                "fix" => "Seasonal Fix",
                "off" => "Game Default",
                _ => "Varied (Recommended)",
            };
            let sun_keys = &["1x", "1.5x", "2x", "2.5x", "3x"];
            let sun_lbl = if cfg.sun_shadow_distance.eq_ignore_ascii_case("1x") {
                "1× (Standard)".to_owned()
            } else {
                format!("{} Extended", cfg.sun_shadow_distance.replace('x', "×"))
            };
            let tree_keys = &["1x", "2x", "3x", "4x", "5x", "6x", "7x", "8x", "9x", "10x"];
            let tree_lbl = if cfg.tree_lod_scale.eq_ignore_ascii_case("1x") {
                "1× (Standard)".to_owned()
            } else {
                cfg.tree_lod_scale.replace('x', "×")
            };
            let th_keys = &["medium", "low", "high", "max"];
            let th_val = match cfg.preload_threads.as_str() {
                "low" => "Quiet (Low)",
                "high" => "Fast (High)",
                "max" => "Maximum",
                _ => "Auto (Safe)",
            };
            let mip_keys = &["auto", "512", "1024", "2048"];
            let mip_val = match cfg.kept_mips_override.as_str() {
                "512" => "512 MB",
                "1024" => "1 GB",
                "2048" => "2 GB",
                _ => "Auto (VRAM)",
            };

            let mut items = vec![
                SettingItem::Group("POST-PROCESSING & CAMERA"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::DepthOfField,
                    title: "Depth of Field".into(),
                    badge: None,
                    modified: !cfg.depth_of_field,
                    widget: ControlWidget::Toggle(cfg.depth_of_field),
                    insp_desc: "Cinematic background focus blur during cutscenes and aiming.".into(),
                    sync_badge: "Quick Refresh",
                    storage: "settings.ini [picture]",
                    applies: "Quick Refresh",
                    default_label: "On".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::MotionBlur,
                    title: "Motion Blur".into(),
                    badge: None,
                    modified: !cfg.motion_blur,
                    widget: ControlWidget::Toggle(cfg.motion_blur),
                    insp_desc: "Camera and high-speed driving motion blur. Turn off for maximum clarity when turning quickly.".into(),
                    sync_badge: "Quick Refresh",
                    storage: "settings.ini [picture]",
                    applies: "Quick Refresh",
                    default_label: "On".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::UpscalerSharpening,
                    title: "Image Sharpness".into(),
                    badge: None,
                    modified: cfg.upscaler_sharpening != "0.2",
                    widget: ControlWidget::Stepper {
                        value: sh_val,
                        index: opt_index(&cfg.upscaler_sharpening, sh_keys),
                        count: sh_keys.len(),
                        has_picker: true,
                    },
                    insp_desc: "Post-upscale sharpening filter (Off to 1.0). Helps restore crisp edges at Quality or Balanced upscaling.".into(),
                    sync_badge: "Live",
                    storage: "settings.ini [picture]",
                    applies: "Live",
                    default_label: "0.2".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::WeatherMode,
                    title: "Dynamic Weather".into(),
                    badge: if cfg.weather_mode == "varied" { Some(("VARIED".into(), H_SKY_BG, H_SKY)) } else { None },
                    modified: cfg.weather_mode != "varied",
                    widget: ControlWidget::Stepper {
                        value: weather_val.into(),
                        index: opt_index(&cfg.weather_mode, weather_keys),
                        count: weather_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Varied Weather runs dynamic sun, overcast, rain, and storm cycles timed on the in-game clock.".into(),
                    sync_badge: "Next Launch",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Varied (Recommended)".into(),
                }),
            ];

            if cfg.weather_mode == "varied" {
                let var_keys = &["low", "medium", "high", "extreme"];
                let var_val = match cfg.weather_variance.as_str() {
                    "low" => "Low",
                    "medium" => "Medium",
                    "extreme" => "Extreme",
                    _ => "High",
                };
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::WeatherVariance,
                    title: "Weather Variance".into(),
                    badge: None,
                    modified: cfg.weather_variance != "high",
                    widget: ControlWidget::Stepper {
                        value: var_val.into(),
                        index: opt_index(&cfg.weather_variance, var_keys),
                        count: var_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "Controls how frequently Varied Weather shifts between fair spells, overcast skies, showers, and tropical storms.".into(),
                    sync_badge: "Next Launch",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "High".into(),
                }));
            }

            items.push(SettingItem::Group("WORLD, SHADOWS & ENVIRONMENT"));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::SunShadowDistance,
                title: "Sun Shadow Distance".into(),
                badge: Some(("DX12".into(), H_SKY_BG, H_SKY)),
                modified: !cfg.sun_shadow_distance.eq_ignore_ascii_case("1x"),
                widget: ControlWidget::Stepper {
                    value: sun_lbl,
                    index: opt_index(&cfg.sun_shadow_distance, sun_keys),
                    count: sun_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Pushes sharp sun shadow cascades farther down streets (1× to 3×) without breaking distant shadow fade.".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "1× (Standard)".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::ShadowSmoothing,
                title: "Soft Lamp Shadows".into(),
                badge: None,
                modified: cfg.shadow_smoothing,
                widget: ControlWidget::Toggle(cfg.shadow_smoothing),
                insp_desc: "Uses Hurricane's smoother 49-tap shadow filter for streetlamps and indoor lights instead of grainy dithered shadows.".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::TreeLodScale,
                title: "Tree Draw Distance".into(),
                badge: None,
                modified: !cfg.tree_lod_scale.eq_ignore_ascii_case("1x"),
                widget: ControlWidget::Stepper {
                    value: tree_lbl,
                    index: opt_index(&cfg.tree_lod_scale, tree_keys),
                    count: tree_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Multiplies how far full 3D palms and foliage stay visible before switching to distant billboards.".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "1× (Standard)".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::SharperTextures,
                title: "Sharper Streamed Textures".into(),
                badge: Some(("DX12".into(), H_SKY_BG, H_SKY)),
                modified: cfg.sharper_textures,
                widget: ControlWidget::Toggle(cfg.sharper_textures),
                insp_desc: "Requests one mip level finer from the texture streamer when upscaling in Native DX12. Slight VRAM increase.".into(),
                sync_badge: "Live",
                storage: "settings.ini [picture]",
                applies: "Live",
                default_label: "Off".into(),
            }));

            items.push(SettingItem::Group("ENGINE & GPU TUNING"));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FastSimulation,
                title: "Fast Background Simulation".into(),
                badge: None,
                modified: !cfg.fast_simulation,
                widget: ControlWidget::Toggle(cfg.fast_simulation),
                insp_desc: "Reduces off-screen ped and vehicle update overhead to improve 1% low frametimes in dense areas.".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "On".into(),
            }));
            if is_nv {
                let dlss_keys = &["auto", "e", "j", "k", "l", "m"];
                let dlss_val = match cfg.dlss_preset.to_ascii_lowercase().as_str() {
                    "e" => "Preset E (Fast CNN)",
                    "j" => "Preset J (Transf.)",
                    "k" => "Preset K (Transf.)",
                    "l" => "Preset L (Transf.)",
                    "m" => "Preset M (Transf.)",
                    _ => "Auto (Preset E)",
                };
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::DlssPreset,
                    title: "DLSS Model Preset".into(),
                    badge: Some(("RTX".into(), H_NV_BG, H_NV_TXT)),
                    modified: cfg.dlss_preset != "auto",
                    widget: ControlWidget::Stepper {
                        value: dlss_val.into(),
                        index: opt_index(&cfg.dlss_preset, dlss_keys),
                        count: dlss_keys.len(),
                        has_picker: true,
                    },
                    insp_desc: "Switches DLSS model live. Preset E is fastest (0.29 ms); Preset K uses the heavier Transformer model.".into(),
                    sync_badge: "Live",
                    storage: "settings.ini [picture]",
                    applies: "Live",
                    default_label: "Auto (Preset E)".into(),
                }));
            }
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::RtFarObjects,
                title: "Far RT Reflections".into(),
                badge: Some(("DX12".into(), H_SKY_BG, H_SKY)),
                modified: cfg.rt_far_objects,
                widget: ControlWidget::Toggle(cfg.rt_far_objects),
                insp_desc: "Extends ray-tracing scene radius to distant exterior buildings. Off by default to avoid camera-zoom and exterior LOD stutters.".into(),
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));
            if is_amd {
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::AmdAntiLag2,
                    title: "AMD Anti-Lag 2".into(),
                    badge: Some(("Auto on AMD".into(), H_AMD_BG, H_AMD_TXT)),
                    modified: !cfg.amd_antilag2,
                    widget: ControlWidget::Toggle(cfg.amd_antilag2),
                    insp_desc: "Automatically cuts input latency on AMD Radeon GPUs via the built-in driver Anti-Lag 2 interface. Turn off only if troubleshooting AMD driver pacing.".into(),
                    sync_badge: "Next Launch",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "On (Auto AMD)".into(),
                }));
            }
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::SharpShadows,
                title: "Sharp Sun & Night Shadows".into(),
                badge: Some(("DX12".into(), H_SKY_BG, H_SKY)),
                modified: cfg.sharp_shadows,
                widget: ControlWidget::Toggle(cfg.sharp_shadows),
                insp_desc: "Upgrades sun shadows to 3072x12288 full-frustum cascades and boosts nighttime local-light shadow sharpness for zero pop-in. Costs extra VRAM and GPU load (the blocky 1024 half-res shadow fallback is already fixed by default even with this Off).".into(),
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::RamTrim,
                title: "Idle Shader Cache RAM Trim".into(),
                badge: Some(("DX12".into(), H_SKY_BG, H_SKY)),
                modified: !cfg.ram_trim,
                widget: ControlWidget::Toggle(cfg.ram_trim),
                insp_desc: "Gently trims idle graphics-driver shader cache pages from system RAM when free memory runs low. Never touches active game data and pauses automatically while shaders compile.".into(),
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "On".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::PreloadThreads,
                title: "Shader Preload Threads".into(),
                badge: is_amd.then(|| ("AMD Safe".into(), H_AMD_BG, H_AMD_TXT)),
                modified: cfg.preload_threads != "medium",
                widget: ControlWidget::Stepper {
                    value: th_val.into(),
                    index: opt_index(&cfg.preload_threads, th_keys),
                    count: th_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Controls CPU concurrency for startup shader warmup and the offline Shader Pre-Loader. Auto enforces safe caps on AMD RDNA drivers.".into(),
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "Auto (Safe)".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::KeptMips,
                title: "Texture Mip Cache Budget".into(),
                badge: None,
                modified: cfg.kept_mips_override != "auto",
                widget: ControlWidget::Stepper {
                    value: mip_val.into(),
                    index: opt_index(&cfg.kept_mips_override, mip_keys),
                    count: mip_keys.len(),
                    has_picker: false,
                },
                insp_desc: "VRAM pool reserved for recently streamed texture mips. Auto dynamically scales to your GPU's DXGI budget.".into(),
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "Auto (VRAM)".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FgDrivingPause,
                title: "Pause FG on High-Speed Blur".into(),
                badge: None,
                modified: cfg.fg_driving_pause,
                widget: ControlWidget::Toggle(cfg.fg_driving_pause),
                insp_desc: "Optional guard that suspends Frame Generation during extreme high-speed driving whips. Leave Off for continuous FG smoothness.".into(),
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));

            items.push(SettingItem::Group("CLASSIC CORE ONLY"));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::AdaptiveVrs,
                title: "Adaptive VRS (Tier 2)".into(),
                badge: Some(("CLASSIC".into(), H_BADGE_BG, H_PEACH)),
                modified: cfg.adaptive_vrs,
                widget: ControlWidget::Toggle(cfg.adaptive_vrs),
                insp_desc: "Dynamically lowers shading rate on low-contrast background tiles in Classic Core. Ignored in Native DX12.".into(),
                sync_badge: "Classic Core",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));
            if is_nv {
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::FrameWarp,
                    title: "Reflex 2 Frame Warp".into(),
                    badge: Some(("CLASSIC".into(), H_BADGE_BG, H_PEACH)),
                    modified: cfg.frame_warp,
                    widget: ControlWidget::Toggle(cfg.frame_warp),
                    insp_desc: "Reprojects camera frames using latest input right before present in Classic Core. Ignored in Native DX12.".into(),
                    sync_badge: "Classic Core",
                    storage: "settings.ini [picture]",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }));
            }

            items.push(SettingItem::Group("TOOLS & MAINTENANCE"));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::SetupGameFiles,
                title: "Open Hurricane Folder".into(),
                badge: None,
                modified: false,
                widget: ControlWidget::ActionButton {
                    label: "Open Folder".into(),
                    action: Action::OpenRoot,
                    danger: false,
                },
                insp_desc: "Opens your Hurricane installation folder in Windows Explorer (bin\\, logs\\, mods\\, settings.ini).".into(),
                sync_badge: "Quick Tool",
                storage: "Hurricane root",
                applies: "Immediate",
                default_label: "—".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::SetupDriver,
                title: "View Latest play.log".into(),
                badge: None,
                modified: false,
                widget: ControlWidget::ActionButton {
                    label: "Open play.log".into(),
                    action: Action::ViewPlayLog,
                    danger: false,
                },
                insp_desc: "Opens logs\\play.log from your most recent play session for FPS and crash inspection.".into(),
                sync_badge: "Logs",
                storage: "logs\\play.log",
                applies: "Immediate",
                default_label: "—".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::SetupShaders,
                title: "Warm Shaders Offline".into(),
                badge: None,
                modified: false,
                widget: ControlWidget::ActionButton {
                    label: "Open Shaders".into(),
                    action: Action::SelectTab(Tab::Shaders),
                    danger: false,
                },
                insp_desc: "Opens the Shaders screen to pre-compile GPU pipelines before launching.".into(),
                sync_badge: "Pre-Loader",
                storage: "cache\\",
                applies: "Immediate",
                default_label: "—".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::ResetConsoleDefaults,
                title: "Reset Console Defaults".into(),
                badge: None,
                modified: false,
                widget: ControlWidget::ActionButton {
                    label: "Reset Defaults".into(),
                    action: Action::ResetConsoleDefaults,
                    danger: false,
                },
                insp_desc: "Restores clean console graphics & F10 overrides to Hurricane's verified Series X baseline without touching saves or mods.".into(),
                sync_badge: "Safe Reset",
                storage: "settings.ini",
                applies: "Immediate",
                default_label: "—".into(),
            }));
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::ClearCache,
                title: "Clear Shader Cache".into(),
                badge: None,
                modified: false,
                widget: ControlWidget::ActionButton {
                    label: "Clear Cache".into(),
                    action: Action::OpenShaderCacheModal,
                    danger: true,
                },
                insp_desc: "Opens the safe Shader Cache reset dialog to clear compiled shader caches (never deletes streaming cache or saves).".into(),
                sync_badge: "Maintenance",
                storage: "cache\\",
                applies: "Immediate",
                default_label: "—".into(),
            }));

            if cfg.admin_tools_enabled() {
                items.push(SettingItem::Group("DEVELOPER DIAGNOSTICS (ADMIN BUILD ONLY)"));
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::DiagnosticsMode,
                    title: "Detailed perf log (card-times)".into(),
                    badge: Some(("ADMIN".into(), WARN_BG, WARN_RED)),
                    modified: cfg.diagnostics_mode,
                    widget: ControlWidget::Toggle(cfg.diagnostics_mode),
                    insp_desc: "Developer-only feature: logs per-pass GPU card-times & submit profiling to logs\\play.log.".into(),
                    sync_badge: "Admin Only",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }));
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::DredMode,
                    title: "GPU crash breadcrumbs (DRED)".into(),
                    badge: Some(("ADMIN".into(), WARN_BG, WARN_RED)),
                    modified: cfg.dred_mode,
                    widget: ControlWidget::Toggle(cfg.dred_mode),
                    insp_desc: "Developer-only feature: enables D3D12 DRED breadcrumbs on GPU hangs (small perf cost).".into(),
                    sync_badge: "Admin Only",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }));
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::PgoGenMode,
                    title: "PGO capture mode (pgo-gen)".into(),
                    badge: Some(("ADMIN".into(), WARN_BG, WARN_RED)),
                    modified: cfg.pgo_gen_mode,
                    widget: ControlWidget::Toggle(cfg.pgo_gen_mode),
                    insp_desc: "Developer-only feature: launches the instrumented profiling build to record .profraw and auto-restores on exit.".into(),
                    sync_badge: "Admin Only",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }));
            }

            items
        }
    }
}

fn collect_visible_items(cfg: &LauncherConfig, hw: &HardwareInfo, ui: &UiState) -> Vec<SettingItem> {
    let q = ui.settings_search.trim().to_ascii_lowercase();
    if q.is_empty() && !ui.filter_modified_only {
        return build_subtab_items(ui.sub_tab, cfg, hw);
    }
    let mut out = Vec::new();
    for sub in SettingsSubTab::ALL {
        for item in build_subtab_items(sub, cfg, hw) {
            if let SettingItem::Row(spec) = item {
                if ui.filter_modified_only && !spec.modified {
                    continue;
                }
                if !q.is_empty()
                    && !spec.title.to_ascii_lowercase().contains(&q)
                    && !spec.insp_desc.to_ascii_lowercase().contains(&q)
                    && !sub.label().to_ascii_lowercase().contains(&q)
                {
                    continue;
                }
                out.push(SettingItem::Row(spec));
            }
        }
    }
    out
}

fn find_row_spec(id: RowId, cfg: &LauncherConfig, hw: &HardwareInfo) -> Option<SettingRowSpec> {
    for sub in SettingsSubTab::ALL {
        for item in build_subtab_items(sub, cfg, hw) {
            if let SettingItem::Row(spec) = item
                && spec.id == id
            {
                return Some(spec);
            }
        }
    }
    None
}

fn compact_gpu_short(hw: &HardwareInfo) -> String {
    let mut s = hw.gpu_name.clone();
    for strip in [
        "NVIDIA GeForce ",
        "NVIDIA ",
        "AMD Radeon(TM) ",
        "AMD Radeon ",
        "Intel(R) Arc(TM) ",
        "Intel Arc ",
    ] {
        if let Some(rest) = s.strip_prefix(strip) {
            s = rest.to_owned();
            break;
        }
    }
    if s.len() > 16 {
        s.truncate(16);
    }
    s.trim().to_owned()
}

fn footer_config_summary(cfg: &LauncherConfig, hw: &HardwareInfo) -> String {
    let p = preset_short_name(cfg.graphics_preset);
    let c = match cfg.graphics_mode {
        GraphicsMode::SeriesS => "Series S",
        GraphicsMode::SeriesX => "Series X",
        GraphicsMode::Custom => "Custom PC",
    };
    let is_nv = hw.vendor == GpuVendor::Nvidia;
    let up = match cfg.upscaler.as_str() {
        "dlss" if is_nv => "DLSS",
        "fsr" => "FSR",
        "xess" => "XeSS",
        _ => "Native",
    };
    let upm = match cfg.upscaler_mode.as_str() {
        "native" => "Native AA",
        "ultra quality" => "Ultra Quality",
        "quality" => "Quality",
        "balanced" => "Balanced",
        "performance" => "Perf",
        "ultra performance" => "Ultra Perf",
        _ => "Quality",
    };
    let up_str = if up == "Native" {
        "Native TAA".to_owned()
    } else {
        format!("{up} {upm}")
    };
    let fg = if cfg.frame_generation.eq_ignore_ascii_case("off") {
        "FG Off".to_owned()
    } else {
        format!("{} FG", cfg.frame_generation.to_ascii_lowercase())
    };
    let res = if cfg.resolution == "default" {
        format!("{}×{}", hw.monitor_w, hw.monitor_h)
    } else {
        cfg.resolution.replace('x', "×")
    };
    let cap = if cfg.frame_rate == "default" {
        "Unlimited FPS".to_owned()
    } else {
        format!("{} FPS cap", cfg.frame_rate)
    };
    format!("{p}, {c}, {up_str}, {fg}, {res}, {cap}")
}

impl Canvas {
    // =========================================================================
    // SLANTED VICE PARALLELOGRAM & CRISP VECTOR ICON PRIMITIVES
    // =========================================================================

    #[allow(clippy::too_many_arguments)]
    fn slanted_rounded_rect_grad_diag(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        skew_deg: f32,
        tl: Rgb,
        br: Rgb,
        a: f32,
    ) {
        if a <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let rad = skew_deg.to_radians();
        let tan_s = rad.tan();
        let aa_scale = rad.cos().max(0.5);
        let extra_x = tan_s.abs() * (y1 - y0) * 0.5 + 2.0;
        let ix0 = ((x0 - extra_x).floor() as i32).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = ((x1 + extra_x).ceil() as i32).min(w);
        let iy1 = (y1.ceil() as i32 + 1).min(h);
        let span_x = (x1 - x0).max(1.0);
        let span_y = (y1 - y0).max(1.0);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let dy = py - cy;
            let qy = dy.abs() - hy;
            let shift = dy * tan_s;
            let ty = ((py - y0) / span_y).clamp(0.0, 1.0);
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let lx = (x as f32 + 0.5) - shift;
                let qx = (lx - cx).abs() - hx;
                let d = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r) * aa_scale;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    let tx = ((lx - x0) / span_x).clamp(0.0, 1.0);
                    let t = (tx * 0.65 + ty * 0.35).clamp(0.0, 1.0);
                    let rgb = lerp_rgb(tl, br, t);
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn slanted_rounded_rect_grad_y(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        skew_deg: f32,
        top: Rgb,
        bot: Rgb,
        a: f32,
    ) {
        if a <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let rad = skew_deg.to_radians();
        let tan_s = rad.tan();
        let aa_scale = rad.cos().max(0.5);
        let extra_x = tan_s.abs() * (y1 - y0) * 0.5 + 2.0;
        let ix0 = ((x0 - extra_x).floor() as i32).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = ((x1 + extra_x).ceil() as i32).min(w);
        let iy1 = (y1.ceil() as i32 + 1).min(h);
        let span_y = (y1 - y0).max(1.0);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let dy = py - cy;
            let qy = dy.abs() - hy;
            let shift = dy * tan_s;
            let ty = ((py - y0) / span_y).clamp(0.0, 1.0);
            let rgb = lerp_rgb(top, bot, ty);
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let lx = (x as f32 + 0.5) - shift;
                let qx = (lx - cx).abs() - hx;
                let d = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r) * aa_scale;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn slanted_rounded_outline(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        skew_deg: f32,
        t: f32,
        rgb: Rgb,
        a: f32,
    ) {
        if a <= 0.0 || x1 <= x0 || y1 <= y0 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let rad = skew_deg.to_radians();
        let tan_s = rad.tan();
        let aa_scale = rad.cos().max(0.5);
        let extra_x = tan_s.abs() * (y1 - y0) * 0.5 + t + 2.0;
        let ix0 = ((x0 - extra_x).floor() as i32).max(0);
        let iy0 = (y0.floor() as i32 - 2).max(0);
        let ix1 = ((x1 + extra_x).ceil() as i32).min(w);
        let iy1 = (y1.ceil() as i32 + 2).min(h);
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let dy = py - cy;
            let qy = dy.abs() - hy;
            let shift = dy * tan_s;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let lx = (x as f32 + 0.5) - shift;
                let qx = (lx - cx).abs() - hx;
                let d = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r) * aa_scale;
                let cov = (0.5 - d).clamp(0.0, 1.0).min((d + t + 0.5).clamp(0.0, 1.0));
                if cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn slanted_glow(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        skew_deg: f32,
        spread: f32,
        rgb: Rgb,
        a: f32,
    ) {
        if a <= 0.0 || spread <= 0.5 {
            return;
        }
        let (w, h) = (self.w, self.h);
        let r = r.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5 + spread * 0.18;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);
        let rad = skew_deg.to_radians();
        let tan_s = rad.tan();
        let extra_x = tan_s.abs() * (y1 - y0) * 0.5 + spread + 2.0;
        let ix0 = ((x0 - extra_x).floor() as i32).max(0);
        let iy0 = ((y0 - spread).floor() as i32).max(0);
        let ix1 = ((x1 + extra_x).ceil() as i32).min(w);
        let iy1 = ((y1 + spread * 1.25).ceil() as i32).min(h);
        let px = self.px();
        let skip_x0 = ((x0 + r + 1.0).ceil() as i32).clamp(ix0, ix1);
        let skip_x1 = ((x1 - r - 1.0).floor() as i32).clamp(ix0, ix1);
        let can_skip_interior = skew_deg.abs() < 0.001 && skip_x0 < skip_x1;
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let dy = py - cy;
            let qy = dy.abs() - hy;
            let shift = dy * tan_s;
            let row = (y * w) as usize;
            if can_skip_interior && qy < 0.0 && py >= y0 + 1.0 && py <= y1 - 1.0 {
                for x in (ix0..skip_x0).chain(skip_x1..ix1) {
                    let qx = ((x as f32 + 0.5) - cx).abs() - hx;
                    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    if d > 0.0 && d < spread {
                        let g = (1.0 - d / spread).powi(2) * a;
                        if g > 0.002 {
                            blend_px(&mut px[(row + x as usize) * 4..], rgb, g);
                        }
                    }
                }
            } else {
                for x in ix0..ix1 {
                    let lx = (x as f32 + 0.5) - shift;
                    let qx = (lx - cx).abs() - hx;
                    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                    if d > 0.0 && d < spread {
                        let g = (1.0 - d / spread).powi(2) * a;
                        if g > 0.002 {
                            blend_px(&mut px[(row + x as usize) * 4..], rgb, g);
                        }
                    }
                }
            }
        }
    }

    /// Subtle 5-petal monochrome watermark matching the original Hurricane swirl icon.
    fn draw_swirl_watermark(&mut self, cx: f32, cy: f32, r: f32, col: Rgb, alpha: f32) {
        for petal in 0..5 {
            let base_a = petal as f32 * std::f32::consts::TAU / 5.0 - 0.35;
            for step in 0..7 {
                let t = step as f32 / 6.0;
                let ang = base_a + t * 1.12;
                let rad = r * (0.24 + 0.72 * t);
                let px = cx + ang.cos() * rad;
                let py = cy + ang.sin() * rad;
                let dot_r = r * (0.22 - 0.12 * t).max(0.08);
                self.circle(px, py, dot_r, col, alpha);
            }
        }
        self.circle(cx, cy, r * 0.19, col, alpha * 1.15);
    }

    /// Crisp anti-aliased filled right-pointing play triangle (never misses a font glyph).
    fn filled_play_triangle(&mut self, cx: f32, cy: f32, sz: f32, rgb: Rgb, a: f32) {
        let ax = cx - sz * 0.36;
        let ay = cy - sz * 0.48;
        let bx = cx - sz * 0.36;
        let by = cy + sz * 0.48;
        let tx = cx + sz * 0.52;
        let ty = cy;
        let (w, h) = (self.w, self.h);
        let ix0 = (ax.floor() as i32 - 1).max(0);
        let iy0 = (ay.floor() as i32 - 1).max(0);
        let ix1 = (tx.ceil() as i32 + 1).min(w);
        let iy1 = (by.ceil() as i32 + 1).min(h);
        let edge_sd = |px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32| -> f32 {
            let ex = x1 - x0;
            let ey = y1 - y0;
            let len = ex.hypot(ey).max(1e-5);
            ((py - y0) * ex - (px - x0) * ey) / len
        };
        let px = self.px();
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let pxc = x as f32 + 0.5;
                let d1 = edge_sd(pxc, py, ax, ay, bx, by);
                let d2 = edge_sd(pxc, py, bx, by, tx, ty);
                let d3 = edge_sd(pxc, py, tx, ty, ax, ay);
                let d = d1.max(d2).max(d3);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, a * cov);
                }
            }
        }
    }

    fn draw_search_icon(&mut self, cx: f32, cy: f32, r: f32, col: Rgb) {
        let t = (r * 0.28).max(1.2);
        self.rounded_outline(cx - r, cy - r, cx + r, cy + r, r, t, col, 0.9);
        let s = r * 0.72;
        self.aa_seg((cx + s, cy + s), (cx + r * 1.48, cy + r * 1.48), t * 0.55, col, 0.9);
    }

    fn draw_check_mark(&mut self, cx: f32, cy: f32, sz: f32, col: Rgb) {
        let r = (sz * 0.14).max(1.1);
        let p0 = (cx - sz * 0.36, cy + sz * 0.02);
        let p1 = (cx - sz * 0.08, cy + sz * 0.30);
        let p2 = (cx + sz * 0.38, cy - sz * 0.28);
        self.aa_seg(p0, p1, r, col, 0.96);
        self.aa_seg(p1, p2, r, col, 0.96);
    }

    fn h_card(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, one: f32) {
        let rad = if r > 0.5 { r } else { 10.0 };
        self.rounded_rect(x0, y0, x1, y1, rad, H_PANEL, 1.0);
        self.rounded_outline(x0, y0, x1, y1, rad, one, H_CARD_BDR, 1.0);
    }

    fn sample_sunset(t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.48 {
            lerp_rgb(H_GOLD, H_CORAL, t / 0.48)
        } else {
            lerp_rgb(H_CORAL, H_PINK_MID, (t - 0.48) / 0.52)
        }
    }

    fn fill_sunset_h(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, a: f32) {
        let (w, h) = (self.w, self.h);
        let ix0 = (x0.round() as i32).max(0);
        let iy0 = (y0.round() as i32).max(0);
        let ix1 = (x1.round() as i32).min(w);
        let iy1 = (y1.round() as i32).min(h);
        if ix0 >= ix1 || iy0 >= iy1 || a <= 0.001 {
            return;
        }
        let span = (x1 - x0).max(1.0);
        let px = self.px();
        for y in iy0..iy1 {
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
                let rgb = Self::sample_sunset(t);
                blend_px(&mut px[(row + x as usize) * 4..], rgb, a);
            }
        }
    }

    fn fill_sunset_v(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, a: f32) {
        let (w, h) = (self.w, self.h);
        let ix0 = (x0.round() as i32).max(0);
        let iy0 = (y0.round() as i32).max(0);
        let ix1 = (x1.round() as i32).min(w);
        let iy1 = (y1.round() as i32).min(h);
        if ix0 >= ix1 || iy0 >= iy1 || a <= 0.001 {
            return;
        }
        let span = (y1 - y0).max(1.0);
        let px = self.px();
        for y in iy0..iy1 {
            let t = ((y as f32 + 0.5 - y0) / span).clamp(0.0, 1.0);
            let rgb = Self::sample_sunset(t);
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                blend_px(&mut px[(row + x as usize) * 4..], rgb, a);
            }
        }
    }

    /// Anti-aliased circular progress ring gauge starting at 12 o'clock with rounded caps.
    #[allow(clippy::too_many_arguments)]
    fn draw_ring_gauge(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        stroke: f32,
        pct: f32,
        track: Rgb,
        c0: Rgb,
        c1: Rgb,
        c2: Rgb,
    ) {
        let half = (stroke * 0.5).max(1.5);
        let pad = r + half + 2.0;
        let (w, h) = (self.w, self.h);
        let ix0 = ((cx - pad).floor() as i32).max(0);
        let iy0 = ((cy - pad).floor() as i32).max(0);
        let ix1 = ((cx + pad).ceil() as i32).min(w);
        let iy1 = ((cy + pad).ceil() as i32).min(h);
        let frac = pct.clamp(0.0, 1.0);
        let tau = std::f32::consts::TAU;
        let sweep = frac * tau;
        let start_cap = (cx, cy - r);
        let end_ang = sweep - std::f32::consts::FRAC_PI_2;
        let end_cap = (cx + end_ang.cos() * r, cy + end_ang.sin() * r);
        let px = self.px();

        for y in iy0..iy1 {
            let dy = (y as f32 + 0.5) - cy;
            let row = (y * w) as usize;
            for x in ix0..ix1 {
                let dx = (x as f32 + 0.5) - cx;
                let dist = dx.hypot(dy);
                let dr = (dist - r).abs() - half;
                let track_cov = (0.5 - dr).clamp(0.0, 1.0);
                if track_cov > 0.001 {
                    blend_px(&mut px[(row + x as usize) * 4..], track, 0.22 * track_cov);
                }
                if frac <= 0.002 {
                    continue;
                }
                let ang = (dy.atan2(dx) + std::f32::consts::FRAC_PI_2).rem_euclid(tau);
                let arc_cov = if frac >= 0.999 {
                    track_cov
                } else if ang <= sweep {
                    track_cov
                } else {
                    let d_start = (x as f32 + 0.5 - start_cap.0).hypot(y as f32 + 0.5 - start_cap.1) - half;
                    let d_end = (x as f32 + 0.5 - end_cap.0).hypot(y as f32 + 0.5 - end_cap.1) - half;
                    (0.5 - d_start.min(d_end)).clamp(0.0, 1.0)
                };
                if arc_cov > 0.001 {
                    let t = if frac >= 0.999 {
                        (ang / tau).clamp(0.0, 1.0)
                    } else {
                        (ang / sweep.max(0.001)).clamp(0.0, 1.0)
                    };
                    let rgb = if t <= 0.5 {
                        lerp_rgb(c0, c1, t * 2.0)
                    } else {
                        lerp_rgb(c1, c2, (t - 0.5) * 2.0)
                    };
                    blend_px(&mut px[(row + x as usize) * 4..], rgb, arc_cov);
                }
            }
        }
    }

    /// Native Canvas Vice Sunset-Horizon Artwork (sun disc + dusk cuts + distant skyline + coastal palms).
    fn draw_vice_horizon_art(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        let aw = (x1 - x0).max(1.0);
        let ah = (y1 - y0).max(1.0);
        let (cw, ch) = (self.w, self.h);
        let ix0 = (x0.floor() as i32).max(0);
        let iy0 = (y0.floor() as i32).max(0);
        let ix1 = (x1.ceil() as i32).min(cw);
        let iy1 = (y1.ceil() as i32).min(ch);
        if ix0 >= ix1 || iy0 >= iy1 {
            return;
        }

        let sun_cx = x0 + aw * 0.745;
        let sun_cy = y0 + ah * 0.34;
        let sun_r = (aw.min(ah) * 0.175).max(36.0);
        let halo_rx = aw * 0.44;
        let halo_ry = ah * 0.42;
        let vio_cx = x0 + aw * 0.24;
        let vio_cy = y0 + ah * 0.80;
        let vio_rx = aw * 0.40;
        let vio_ry = ah * 0.36;

        // 1. Twilight sky gradient + warm sunset radial bloom + lower-left violet bloom + glowing sun disc
        {
            let px = self.px();
            for y in iy0..iy1 {
                let fy = y as f32 + 0.5;
                let ty = ((fy - y0) / ah).clamp(0.0, 1.0);
                let base_sky = if ty < 0.40 {
                    lerp_rgb((0x19, 0x0B, 0x2C), (0x2B, 0x11, 0x36), ty / 0.40)
                } else if ty < 0.72 {
                    lerp_rgb((0x2B, 0x11, 0x36), (0x15, 0x0A, 0x22), (ty - 0.40) / 0.32)
                } else {
                    lerp_rgb((0x15, 0x0A, 0x22), H_BG, (ty - 0.72) / 0.28)
                };
                let dy_s = fy - sun_cy;
                let dy_h = dy_s / halo_ry;
                let dy_v = (fy - vio_cy) / vio_ry;
                let sun_t = ((fy - (sun_cy - sun_r)) / (sun_r * 2.0)).clamp(0.0, 1.0);
                let sun_rgb = if sun_t <= 0.5 {
                    lerp_rgb((0xFF, 0xE0, 0x9C), (0xFF, 0x8E, 0x6E), sun_t * 2.0)
                } else {
                    lerp_rgb((0xFF, 0x8E, 0x6E), H_PINK_MID, (sun_t - 0.5) * 2.0)
                };
                let row = (y * cw) as usize;
                for x in ix0..ix1 {
                    let fx = x as f32 + 0.5;
                    let idx = (row + x as usize) * 4;
                    px[idx] = base_sky.2;
                    px[idx + 1] = base_sky.1;
                    px[idx + 2] = base_sky.0;
                    px[idx + 3] = 255;

                    let dx_h = (fx - sun_cx) / halo_rx;
                    let dh = (dx_h * dx_h + dy_h * dy_h).sqrt();
                    if dh < 1.0 {
                        let g = (1.0 - dh).powi(2);
                        let col = lerp_rgb((0xFF, 0xA8, 0x66), H_PINK, (dh * 1.15).clamp(0.0, 1.0));
                        blend_px(&mut px[idx..], col, g * 0.30);
                    }
                    let dx_v = (fx - vio_cx) / vio_rx;
                    let dv = (dx_v * dx_v + dy_v * dy_v).sqrt();
                    if dv < 1.0 {
                        blend_px(&mut px[idx..], (0x8B, 0x5C, 0xF6), (1.0 - dv).powi(2) * 0.16);
                    }

                    // Sun outer ring halo + disc
                    let ds = (fx - sun_cx).hypot(dy_s);
                    if ds < sun_r * 1.48 {
                        if ds >= sun_r {
                            let h_a = (1.0 - (ds - sun_r) / (sun_r * 0.48)).powi(2) * 0.16;
                            blend_px(&mut px[idx..], (0xFF, 0x6B, 0x8A), h_a);
                        }
                        let cov = (0.5 - (ds - sun_r)).clamp(0.0, 1.0);
                        if cov > 0.001 {
                            blend_px(&mut px[idx..], sun_rgb, 0.86 * cov);
                        }
                    }
                }
            }
        }

        // 2. Subtle horizon stripe cuts across lower sun disc
        for &(frac_y, h_frac, col, a) in &[
            (0.41, 0.036, (0x24, 0x0F, 0x34), 0.55f32),
            (0.55, 0.052, (0x21, 0x0E, 0x31), 0.70),
            (0.71, 0.068, (0x1D, 0x0C, 0x2B), 0.85),
        ] {
            let sy = sun_cy + sun_r * frac_y;
            let sh = (sun_r * h_frac).max(2.0);
            self.fill((sun_cx - sun_r * 1.08).max(x0), sy, (sun_cx + sun_r * 1.08).min(x1), sy + sh, col, a);
        }

        // 3. Distant skyline silhouette blocks along the horizon
        let horizon_y = y0 + ah * 0.555;
        let skyline_col: Rgb = (0x13, 0x08, 0x20);
        self.fill(x0, horizon_y, x1, y1, skyline_col, 0.80);
        let buildings: [(f32, f32, f32); 9] = [
            (0.09, 0.13, 0.060),
            (0.17, 0.21, 0.088),
            (0.27, 0.30, 0.072),
            (0.42, 0.46, 0.105),
            (0.51, 0.55, 0.130),
            (0.60, 0.64, 0.072),
            (0.69, 0.72, 0.054),
            (0.77, 0.82, 0.044),
            (0.86, 0.90, 0.058),
        ];
        for (bx0_f, bx1_f, bh_f) in buildings {
            let bx0 = x0 + aw * bx0_f;
            let bx1 = x0 + aw * bx1_f;
            let by0 = horizon_y - ah * bh_f;
            self.fill(bx0, by0, bx1, horizon_y, skyline_col, 0.82);
        }

        // 4. Water horizon sunset sheen line
        self.fill_sunset_h(x0, horizon_y, x1, horizon_y + 1.5, 0.50);

        // 5. Coastal palm silhouettes on right side (2 curved palms with smooth tapered fronds)
        let palm_col: Rgb = (0x0A, 0x04, 0x12);
        let draw_palm = |cv: &mut Canvas, base: (f32, f32), top: (f32, f32), ctrl: (f32, f32), scale: f32| {
            let steps = 18;
            let mut prev = base;
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let omt = 1.0 - t;
                let px = omt * omt * base.0 + 2.0 * omt * t * ctrl.0 + t * t * top.0;
                let py = omt * omt * base.1 + 2.0 * omt * t * ctrl.1 + t * t * top.1;
                let rad = (5.8 * (1.0 - t * 0.55) * scale).max(1.6);
                cv.aa_seg(prev, (px, py), rad, palm_col, 0.90);
                prev = (px, py);
            }
            let fronds: [((f32, f32), (f32, f32)); 6] = [
                ((-54.0, -28.0), (-106.0, -8.0)),
                ((-38.0, -52.0), (-88.0, -68.0)),
                ((36.0, -50.0), (96.0, -56.0)),
                ((54.0, -22.0), (114.0, 12.0)),
                ((-44.0, 8.0), (-82.0, 58.0)),
                ((38.0, 14.0), (74.0, 56.0)),
            ];
            for (c_off, e_off) in fronds {
                let fc = (top.0 + c_off.0 * scale, top.1 + c_off.1 * scale);
                let fe = (top.0 + e_off.0 * scale, top.1 + e_off.1 * scale);
                let fsteps = 12;
                let mut fp = top;
                for i in 1..=fsteps {
                    let t = i as f32 / fsteps as f32;
                    let omt = 1.0 - t;
                    let fx = omt * omt * top.0 + 2.0 * omt * t * fc.0 + t * t * fe.0;
                    let fy = omt * omt * top.1 + 2.0 * omt * t * fc.1 + t * t * fe.1;
                    let fr = ((1.0 - t * 0.80) * 5.2 * scale).max(1.0);
                    cv.aa_seg(fp, (fx, fy), fr, palm_col, 0.88);
                    fp = (fx, fy);
                }
            }
        };
        let p_scale = (aw / 960.0).min(ah / 660.0).clamp(0.55, 1.5);
        draw_palm(
            self,
            (x0 + aw * 0.885, y0 + ah * 0.66),
            (x0 + aw * 0.835, y0 + ah * 0.31),
            (x0 + aw * 0.862, y0 + ah * 0.48),
            p_scale,
        );
        draw_palm(
            self,
            (x0 + aw * 0.708, y0 + ah * 0.67),
            (x0 + aw * 0.662, y0 + ah * 0.415),
            (x0 + aw * 0.686, y0 + ah * 0.54),
            p_scale * 0.74,
        );

        // 6. Soft bottom sky-to-shell dark vignette for crystal-clear card legibility
        self.fill_grad_y(x0, y0 + ah * 0.45, x1, y1, (0x11, 0x07, 0x1E), H_BG, 0.86);
    }

    /// 12-segment chunky Sunset VRAM Meter matching hurricane-v26-unified-ui.html.
    #[allow(clippy::too_many_arguments)]
    fn draw_vram_meter(&mut self, x0: f32, y0: f32, w: f32, cfg: &LauncherConfig, hw: &HardwareInfo, k: f32) {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let (used_gb, max_gb) = cfg.estimated_vram_gb(hw);
        let ratio = (used_gb / max_gb.max(1.0)).clamp(0.0, 1.0);
        let filled = (ratio * 12.0).round().clamp(1.0, 12.0) as usize;

        let lbl_f = (BODY_FACE, px(9.6), 700);
        let val_f = (BODY_FACE, px(10.8), 700);
        self.text(x0, y0 + s(7.0), "VIDEO MEMORY", lbl_f, H_TEXT_MUTED);
        let v_txt = format!("{used_gb:.1} / {max_gb:.0} GB");
        self.text_right(x0 + w, y0 + s(7.0), &v_txt, val_f, WHITE);

        let tr_y0 = y0 + s(18.0);
        let tr_h = s(8.0);
        self.rounded_rect(x0, tr_y0, x0 + w, tr_y0 + tr_h, tr_h * 0.5, (0x1E, 0x13, 0x30), 1.0);
        let gap = s(2.0);
        let seg_w = ((w - s(2.0) - gap * 11.0) / 12.0).max(2.0);
        for i in 0..12 {
            let sx0 = x0 + s(1.0) + i as f32 * (seg_w + gap);
            let sx1 = sx0 + seg_w;
            let col = if i < filled {
                if i < 4 {
                    H_GOLD
                } else if i < 7 {
                    (0xFF, 0x8E, 0x6E)
                } else if i < 10 {
                    (0xFF, 0x64, 0x82)
                } else {
                    H_PINK_MID
                }
            } else {
                (0x28, 0x1A, 0x3D)
            };
            self.rounded_rect(sx0, tr_y0 + s(1.0), sx1, tr_y0 + tr_h - s(1.0), s(2.0), col, 1.0);
        }

        let (foot_txt, foot_col) = if ratio > 0.90 {
            (format!("Near limit · {}", compact_gpu_short(hw)), H_AMD_TXT)
        } else if ratio > 0.78 {
            (format!("High usage · {}", compact_gpu_short(hw)), H_WARN_TXT)
        } else {
            (format!("Optimal headroom · {}", compact_gpu_short(hw)), H_MINT)
        };
        let foot_f = (BODY_FACE, px(10.0), 600);
        let f_fit = self.fitted(&foot_txt, foot_f, w);
        self.text_right(x0 + w, tr_y0 + tr_h + s(10.0), &f_fit, foot_f, foot_col);
    }

    /// Reusable 5-tile Quality Preset grid (`FPS Saver` .. `Ultra`) with `REC` badge & sunset bar.
    #[allow(clippy::too_many_arguments)]
    fn draw_preset_grid(
        &mut self,
        x0: f32,
        y0: f32,
        w: f32,
        h: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);
        let (_, rec_preset) = recommended_preset_for_hw(hw);

        let gap = s(8.0);
        let tw = ((w - gap * 4.0) / 5.0).max(s(60.0));
        let name_f = (BODY_FACE, px(11.8), 700);
        let sub_f = (BODY_FACE, px(9.8), 400);
        let rec_f = (BODY_FACE, px(8.4), 700);

        for (i, preset) in GraphicsPreset::SELECTABLE.into_iter().enumerate() {
            let tx0 = x0 + i as f32 * (tw + gap);
            let tx1 = tx0 + tw;
            let act = Action::SetCustomTier(preset);
            let active = cfg.graphics_preset == preset;
            let is_rec = preset == rec_preset;
            let hov = !active && !blocked && ui.hover_action == Some(act);

            if active {
                self.rounded_glow(tx0, y0, tx1, y0 + h, s(9.0), s(7.0), H_PINK_MID, 0.20);
                self.rounded_rect_grad_h(tx0, y0, tx1, y0 + h, s(9.0), (0x3D, 0x16, 0x39), (0x25, 0x17, 0x35), 1.0);
                self.rounded_outline(tx0, y0, tx1, y0 + h, s(9.0), one, H_PINK_RIM, 0.78);
                self.fill_sunset_v(tx0 + one, y0 + s(4.0), tx0 + s(3.8), y0 + h - s(4.0), 1.0);
            } else {
                self.rounded_rect(tx0, y0, tx1, y0 + h, s(9.0), if hov { (0x24, 0x15, 0x3C) } else { (0x18, 0x0E, 0x29) }, 0.92);
                self.rounded_outline(tx0, y0, tx1, y0 + h, s(9.0), one, if hov { H_PINK_RIM } else { H_PRESET_BDR }, if hov { 0.55 } else { 1.0 });
            }

            let name = preset_short_name(preset);
            let rec_w = if is_rec { self.width("REC", rec_f) + s(10.0) } else { 0.0 };
            let name_fit = self.fitted(name, name_f, (tw - s(22.0) - rec_w).max(s(30.0)));
            self.text(tx0 + s(11.0), y0 + h * 0.34, &name_fit, name_f, WHITE);
            if is_rec {
                let rw = self.width("REC", rec_f) + s(9.0);
                let rh = s(14.0);
                let rx1 = tx1 - s(8.0);
                let rx0 = rx1 - rw;
                let ry0 = y0 + h * 0.34 - rh * 0.5;
                self.rounded_rect(rx0, ry0, rx1, ry0 + rh, s(3.5), H_MINT_BG, 1.0);
                self.text_center((rx0 + rx1) * 0.5, y0 + h * 0.34, "REC", rec_f, H_MINT);
            }
            let sub_fit = self.fitted(preset_subtitle(preset), sub_f, (tw - s(18.0)).max(s(30.0)));
            self.text(tx0 + s(11.0), y0 + h * 0.71, &sub_fit, sub_f, if active { H_TEXT_DESC } else { H_TEXT_MUTED });

            if !blocked {
                hits.push(HitRect { x0: tx0, y0, x1: tx1, y1: y0 + h, action: act, row_idx: None });
            }
        }
        // Clean single-line description directly beneath the 5 preset tiles (previews hovered tile).
        let desc_preset = match ui.hover_action {
            Some(Action::SetCustomTier(p)) => p,
            _ => cfg.graphics_preset,
        };
        let cap_f = (BODY_FACE, px(10.0), 400);
        let cap_txt = format!("{}: {}", preset_short_name(desc_preset), preset_description(desc_preset));
        let cap_fit = self.fitted(&cap_txt, cap_f, w.max(s(120.0)));
        self.text(x0 + s(2.0), y0 + h + s(13.0), &cap_fit, cap_f, H_TEXT_MUTED);
    }

    /// Unified `MODS & SYSTEM` sub-nav bar (`MODS` | `SAVES & BUILDS` | `PC SETUP & RUNTIMES`).
    #[allow(clippy::too_many_arguments)]
    fn paint_mods_system_bar(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) -> f32 {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);
        let bar_h = s(46.0);
        let y1 = y0 + bar_h;
        self.fill_grad_y(x0, y0, x1, y1, (0x16, 0x0C, 0x26), (0x10, 0x08, 0x1B), 1.0);
        self.fill(x0, y1 - one, x1, y1, H_TOPBAR_BDR, 1.0);

        let mid = y0 + bar_h * 0.5;
        let tab_f = (BODY_FACE, px(10.8), 700);
        let ph = s(28.0);
        let py0 = mid - ph * 0.5;
        let enabled_mods = cfg.mods.iter().filter(|m| m.enabled).count();
        let mods_lbl = format!("MODS ({enabled_mods})");
        let items: [(&str, Tab); 3] = [
            (&mods_lbl, Tab::Mods),
            ("SAVES & BUILDS", Tab::Saves),
            ("PC SETUP & RUNTIMES", Tab::System),
        ];
        let mut tx = x0 + s(20.0);
        for (lbl, tab) in items {
            let tw = self.width(lbl, tab_f) + s(22.0);
            let active = ui.tab == tab;
            let act = Action::SelectTab(tab);
            let hov = !active && !blocked && ui.hover_action == Some(act);
            if active {
                self.rounded_rect_grad_h(tx, py0, tx + tw, py0 + ph, s(7.0), H_PINK, H_PINK_DEEP, 1.0);
                self.rounded_outline(tx, py0, tx + tw, py0 + ph, s(7.0), one, H_PINK_RIM, 0.8);
            } else {
                self.rounded_rect(tx, py0, tx + tw, py0 + ph, s(7.0), if hov { H_CARD_HOV } else { H_PANEL }, 1.0);
                self.rounded_outline(tx, py0, tx + tw, py0 + ph, s(7.0), one, if hov { H_PRESET_HOV } else { H_CARD_BDR }, 1.0);
            }
            self.text_center(tx + tw * 0.5, mid, lbl, tab_f, if active || hov { WHITE } else { H_TEXT_MUTED });
            if !blocked {
                hits.push(HitRect { x0: tx, y0: py0, x1: tx + tw, y1: py0 + ph, action: act, row_idx: None });
            }
            tx += tw + s(8.0);
        }

        // Right-side PC health badge
        let (lvl, ok_n, tot_n) = ui.setup_report.overall_summary(cfg, hw, ui.heap_status);
        let chk_txt = format!("{ok_n} / {tot_n} CHECKS OK");
        let (c_bg, c_bdr, c_fg) = match lvl {
            crate::setup::CheckLevel::Fix => (H_AMD_BG, H_AMD_BDR, H_AMD_TXT),
            crate::setup::CheckLevel::Warn => (H_WARN_BG, H_WARN_BDR, H_WARN_TXT),
            _ => (H_MINT_BG, H_MINT_BDR, H_MINT),
        };
        let bf = (BODY_FACE, px(9.8), 700);
        let bw = self.width(&chk_txt, bf) + s(18.0);
        let bx1 = x1 - s(20.0);
        let bx0 = bx1 - bw;
        if bx0 > tx + s(12.0) {
            let bh = s(22.0);
            self.rounded_rect(bx0, mid - bh * 0.5, bx1, mid + bh * 0.5, s(6.0), c_bg, 1.0);
            self.rounded_outline(bx0, mid - bh * 0.5, bx1, mid + bh * 0.5, s(6.0), one, c_bdr, 1.0);
            self.text_center((bx0 + bx1) * 0.5, mid, &chk_txt, bf, c_fg);
        }

        y1
    }

    /// Crisp anti-aliased downward caret (`▾`) for picker dropdown buttons.
    fn draw_down_caret(&mut self, cx: f32, cy: f32, sz: f32, col: Rgb, a: f32) {
        let r = (sz * 0.22).max(1.0);
        let p0 = (cx - sz * 0.62, cy - sz * 0.28);
        let p1 = (cx, cy + sz * 0.36);
        let p2 = (cx + sz * 0.62, cy - sz * 0.28);
        self.aa_seg(p0, p1, r, col, a);
        self.aa_seg(p1, p2, r, col, a);
    }

    /// Soft rounded pink outer halo behind primary CTA buttons & active cards.
    #[allow(clippy::too_many_arguments)]
    fn rounded_glow(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32, spread: f32, rgb: Rgb, a: f32) {
        self.slanted_glow(x0, y0, x1, y1, r, 0.0, spread, rgb, a);
    }

    // =========================================================================
    // MAIN PAINT ENTRYPOINT — UNIFIED HURRICANE | VICE LAUNCHER
    // =========================================================================

    pub(super) fn paint_v2(&mut self, cfg: &LauncherConfig, hw: &HardwareInfo, ui: &UiState) -> Vec<HitRect> {
        let mut hits = Vec::with_capacity(180);
        self.clear(H_BG);

        let k = (self.w as f32 / BASE_W as f32).min(self.h as f32 / BASE_H as f32);
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);

        let modal_open = ui.picker.is_some()
            || ui.pending_shader_warning.is_some()
            || ui.setup_guide.is_some()
            || ui.shader_cache_modal_open
            || (ui.update_popup_open && matches!(ui.update_state, crate::updater::UpdateState::Available(_)));
        let mod_warn_open = !modal_open && ui.tab == Tab::Mods && !ui.mod_warning_accepted;
        let blocked = modal_open;

        let (setup_lvl, ok_checks, tot_checks) = ui.setup_report.overall_summary(cfg, hw, ui.heap_status);
        let upd_avail = matches!(ui.update_state, crate::updater::UpdateState::Available(_));
        let is_native = cfg.resolved_engine(hw).0 == crate::config::ResolvedEngine::NativeDx12;

        #[cfg(test)]
        let install_ready = (cfg.game_dir_valid() && cfg.larp_exe_valid()) || ui.preview_launch_ready;
        #[cfg(not(test))]
        let install_ready = cfg.game_dir_valid() && cfg.larp_exe_valid();

        #[cfg(test)]
        let can_launch = ui.running_pid.is_none()
            && !ui.shader_prep.is_running()
            && ((cfg.larp_exe_valid() && cfg.game_dir_valid()) || ui.preview_launch_ready);
        #[cfg(not(test))]
        let can_launch = ui.running_pid.is_none()
            && !ui.shader_prep.is_running()
            && cfg.larp_exe_valid()
            && cfg.game_dir_valid();

        // ============================================================ 1. TOP BRAND BAR (46px)
        let top_h = s(46.0);
        let rim_h = s(2.5).max(2.0);
        self.fill_grad_y(0.0, 0.0, fw, top_h, H_TOPBAR_TOP, H_TOPBAR_BOT, 1.0);
        self.fill_sunset_h(0.0, 0.0, fw, rim_h, 1.0);
        self.fill(0.0, top_h - one, fw, top_h, H_TOPBAR_BDR, 1.0);

        let tmid = rim_h + (top_h - rim_h) * 0.5;
        let mut bx = s(18.0);
        self.draw_swirl_icon(bx + s(10.0), tmid, s(10.0));
        bx += s(28.0);

        let brand_f = (HEAD_FACE, px(15.5), 700);
        self.text(bx, tmid, "HURRICANE", brand_f, WHITE);
        bx += self.width("HURRICANE", brand_f) + s(8.0);
        self.fill(bx, tmid - s(7.0), bx + s(1.8).max(1.5), tmid + s(7.0), (0x54, 0x37, 0x78), 1.0);
        bx += s(10.0);
        self.text(bx, tmid, "VICE", brand_f, H_GOLD);
        bx += self.width("VICE", brand_f) + s(10.0);

        let ver_short = short_version_tag(BUILD_TAG);
        let pill_f = (BODY_FACE, px(10.0), 700);
        let vw = self.width(&ver_short, pill_f) + s(14.0);
        let ph = s(19.0);
        self.rounded_rect(bx, tmid - ph * 0.5, bx + vw, tmid + ph * 0.5, s(5.0), H_BADGE_BG, 1.0);
        self.rounded_outline(bx, tmid - ph * 0.5, bx + vw, tmid + ph * 0.5, s(5.0), one, H_BADGE_BDR, 1.0);
        self.text_center(bx + vw * 0.5, tmid, &ver_short, pill_f, H_PINK_TXT);
        bx += vw + s(7.0);

        let (eng_tag, eng_bg, eng_bdr, eng_fg) = if is_native {
            ("DX12", H_SKY_BG, H_SKY_BDR, H_SKY)
        } else {
            ("CLASSIC", H_VIOLET_BG, H_BADGE_BDR, H_VIOLET_TXT)
        };
        let ew = self.width(eng_tag, pill_f) + s(14.0);
        self.rounded_rect(bx, tmid - ph * 0.5, bx + ew, tmid + ph * 0.5, s(5.0), eng_bg, 1.0);
        self.rounded_outline(bx, tmid - ph * 0.5, bx + ew, tmid + ph * 0.5, s(5.0), one, eng_bdr, 1.0);
        self.text_center(bx + ew * 0.5, tmid, eng_tag, pill_f, eng_fg);

        let (rdy_txt, rdy_bg, rdy_bdr, rdy_fg) = if ui.shader_prep.is_running() {
            (format!("WARMING {}%", ui.shader_prep.pct_int()), H_WARN_BG, H_WARN_BDR, H_WARN_TXT)
        } else if !install_ready {
            ("SETUP".to_owned(), H_WARN_BG, H_WARN_BDR, H_WARN_TXT)
        } else {
            match setup_lvl {
                crate::setup::CheckLevel::Fix => ("CHECK PC".to_owned(), H_AMD_BG, H_AMD_BDR, H_AMD_TXT),
                _ => ("READY".to_owned(), H_MINT_BG, H_MINT_BDR, H_MINT),
            }
        };
        let rdy_f = (BODY_FACE, px(10.2), 700);
        let rdy_w = self.width(&rdy_txt, rdy_f) + s(24.0);
        let rdy_x1 = fw - s(18.0);
        let rdy_x0 = rdy_x1 - rdy_w;
        let rdy_h = s(22.0);
        self.rounded_rect(rdy_x0, tmid - rdy_h * 0.5, rdy_x1, tmid + rdy_h * 0.5, s(11.0), rdy_bg, 1.0);
        self.rounded_outline(rdy_x0, tmid - rdy_h * 0.5, rdy_x1, tmid + rdy_h * 0.5, s(11.0), one, rdy_bdr, 1.0);
        self.circle(rdy_x0 + s(10.0), tmid, s(3.0), rdy_fg, 1.0);
        self.text(rdy_x0 + s(17.0), tmid, &rdy_txt, rdy_f, rdy_fg);
        if !blocked {
            hits.push(HitRect {
                x0: rdy_x0,
                y0: tmid - rdy_h * 0.5,
                x1: rdy_x1,
                y1: tmid + rdy_h * 0.5,
                action: Action::SelectTab(Tab::System),
                row_idx: None,
            });
        }

        let res_top = if cfg.resolution == "default" {
            format!("{}×{}", hw.monitor_w, hw.monitor_h)
        } else {
            cfg.resolution.replace('x', "×")
        };
        let hw_line = format!(
            "{} · {:.0} GB · {}",
            compact_gpu_short(hw),
            hw.vram_gb().round(),
            res_top
        );
        let hw_f = (BODY_FACE, px(11.0), 500);
        let hw_max = (rdy_x0 - s(14.0) - (bx + ew + s(16.0))).max(s(80.0));
        let hw_fit = self.fitted(&hw_line, hw_f, hw_max);
        self.text_right(rdy_x0 - s(12.0), tmid, &hw_fit, hw_f, H_TEXT_MUTED);

        // ============================================================ 2. SLIM BOTTOM STATUS BAR (26px)
        let foot_h = s(26.0);
        let foot_y0 = fh - foot_h;
        let fmid = foot_y0 + foot_h * 0.5;
        self.fill(0.0, foot_y0, fw, fh, H_FOOT_BOT, 1.0);
        self.fill(0.0, foot_y0, fw, foot_y0 + one, H_TOPBAR_BDR, 1.0);

        let util_f = (BODY_FACE, px(9.8), 600);
        let upd_act = if upd_avail { Action::OpenUpdateTab } else { Action::CheckUpdates };
        let upd_hov = !blocked && ui.hover_action == Some(upd_act);
        let upd_txt = match &ui.update_state {
            crate::updater::UpdateState::Available(r) => format!("Update {}", short_version_tag(&r.tag)),
            crate::updater::UpdateState::Checking => "Checking updates…".to_owned(),
            crate::updater::UpdateState::UpToDate(_) => "Up to date".to_owned(),
            _ => "Check updates".to_owned(),
        };
        let upd_w = self.width(&upd_txt, util_f);
        let upd_x1 = fw - s(16.0);
        let upd_x0 = upd_x1 - upd_w;
        self.text(upd_x0, fmid, &upd_txt, util_f, if upd_avail { H_MINT } else if upd_hov { WHITE } else { DIM });
        if !blocked {
            hits.push(HitRect { x0: upd_x0 - s(4.0), y0: foot_y0, x1: upd_x1 + s(4.0), y1: fh, action: upd_act, row_idx: None });
        }

        let gh_w = self.width("GitHub", util_f);
        let gh_x1 = upd_x0 - s(14.0);
        let gh_x0 = gh_x1 - gh_w;
        let gh_hov = !blocked && ui.hover_action == Some(Action::OpenHurricaneGitHub);
        self.text(gh_x0, fmid, "GitHub", util_f, if gh_hov { WHITE } else { DIM });
        if !blocked {
            hits.push(HitRect { x0: gh_x0 - s(4.0), y0: foot_y0, x1: gh_x1 + s(4.0), y1: fh, action: Action::OpenHurricaneGitHub, row_idx: None });
        }

        let status_dot = if ui.status_is_error {
            H_AMD_TXT
        } else if ui.shader_prep.is_running() || !install_ready {
            H_WARN_TXT
        } else {
            H_MINT
        };
        let status_msg = if !ui.status_text.trim().is_empty() {
            ui.status_text.clone()
        } else if is_native {
            format!("Native DX12 Core ready · {}", footer_config_summary(cfg, hw))
        } else {
            format!("Classic Core ready · {}", footer_config_summary(cfg, hw))
        };
        self.circle(s(18.0), fmid, s(3.2), status_dot, 1.0);
        let st_f = (BODY_FACE, px(10.2), 500);
        let st_fit = self.fitted(&status_msg, st_f, (gh_x0 - s(42.0)).max(s(80.0)));
        self.text(s(28.0), fmid, &st_fit, st_f, if ui.status_is_error { H_AMD_TXT } else { H_TEXT_MUTED });

        // ============================================================ 3. LEFT NAVIGATION RAIL (214px — 5 CLEAN ITEMS)
        let rail_w = s(214.0).min(fw * 0.24);
        let body_y0 = top_h;
        let body_y1 = foot_y0;
        self.fill_grad_y(0.0, body_y0, rail_w, body_y1, H_RAIL_TOP, H_RAIL_BOT, 1.0);
        self.fill(rail_w - one, body_y0, rail_w, body_y1, H_RAIL_BDR, 1.0);

        let rx0 = s(12.0);
        let rx1 = rail_w - s(12.0);
        self.text(rx0 + s(10.0), body_y0 + s(20.0), "NAVIGATION", (BODY_FACE, px(9.4), 700), (0x65, 0x54, 0x7E));

        let tier_badge = match cfg.graphics_preset {
            GraphicsPreset::Potato => "FPS SAVER",
            GraphicsPreset::Low => "LOW",
            GraphicsPreset::Medium => "MEDIUM",
            GraphicsPreset::High => "HIGH",
            GraphicsPreset::Ultra => "ULTRA",
            GraphicsPreset::Custom => "CUSTOM",
        };
        let enabled_mods = cfg.mods.iter().filter(|m| m.enabled).count();
        let mods_badge = format!("{enabled_mods}");
        let sh_pct = format!("{}%", ui.shader_prep.pct_int());
        let (sh_lbl, sh_bg, sh_fg) = if ui.shader_prep.is_running() {
            (sh_pct.as_str(), H_BADGE_BG, H_PINK_TXT)
        } else if ui.shader_prep.is_warn_state() {
            ("WARM", H_WARN_BG, H_WARN_TXT)
        } else {
            ("READY", H_MINT_BG, H_MINT)
        };

        let nav_items: [(&str, bool, Action, Option<(&str, Rgb, Rgb)>); 5] = [
            ("PLAY", ui.tab == Tab::Play, Action::SelectTab(Tab::Play), None),
            (
                "GRAPHICS",
                ui.tab == Tab::Settings && ui.sub_tab == SettingsSubTab::Graphics,
                Action::SelectSubTab(SettingsSubTab::Graphics),
                Some((tier_badge, (0x2D, 0x20, 0x18), H_GOLD)),
            ),
            (
                "ADVANCED GRAPHICS",
                ui.tab == Tab::Settings && ui.sub_tab != SettingsSubTab::Graphics,
                Action::SelectSubTab(SettingsSubTab::Advanced),
                None,
            ),
            ("SHADERS", ui.tab == Tab::Shaders, Action::SelectTab(Tab::Shaders), Some((sh_lbl, sh_bg, sh_fg))),
            (
                "MODS & SYSTEM",
                matches!(ui.tab, Tab::Mods | Tab::Saves | Tab::System),
                Action::SelectTab(Tab::Mods),
                Some((&mods_badge, (0x22, 0x16, 0x35), H_TEXT_DESC)),
            ),
        ];

        let nav_f = (BODY_FACE, px(11.2), 700);
        let bdg_f = (BODY_FACE, px(9.0), 700);
        let nav_h = s(38.0);
        let nav_gap = s(4.5);
        let mut ny = body_y0 + s(34.0);
        for (lbl, active, act, badge) in nav_items {
            let hov = !active && !blocked && ui.hover_action == Some(act);
            if active {
                self.rounded_rect_grad_h(rx0, ny, rx1, ny + nav_h, s(9.0), (0x3D, 0x15, 0x39), (0x1B, 0x0C, 0x26), 1.0);
                self.rounded_outline(rx0, ny, rx1, ny + nav_h, s(9.0), one, H_PINK, 0.45);
                self.fill_sunset_v(rx0 + one, ny + s(6.0), rx0 + s(3.8), ny + nav_h - s(6.0), 1.0);
            } else if hov {
                self.rounded_rect(rx0, ny, rx1, ny + nav_h, s(9.0), H_ROW_HOV_BG, 0.85);
            }
            let badge_w = badge.map(|(txt, _, _)| self.width(txt, bdg_f) + s(14.0)).unwrap_or(0.0);
            let lbl_room = ((rx1 - rx0) - s(22.0) - badge_w).max(s(40.0));
            let lbl_fit = self.fitted(lbl, nav_f, lbl_room);
            let fg = if active { WHITE } else if hov { H_TEXT_ROW } else { H_TEXT_MUTED };
            self.text(rx0 + s(12.0), ny + nav_h * 0.5, &lbl_fit, nav_f, fg);
            if let Some((txt, bbg, bfg)) = badge {
                let bw = self.width(txt, bdg_f) + s(11.0);
                let bh = s(17.0);
                let bx1 = rx1 - s(8.0);
                let bx0 = bx1 - bw;
                let by0 = ny + (nav_h - bh) * 0.5;
                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(5.0), bbg, 1.0);
                self.text_center((bx0 + bx1) * 0.5, ny + nav_h * 0.5, txt, bdg_f, bfg);
            }
            if !blocked {
                hits.push(HitRect { x0: rx0, y0: ny, x1: rx1, y1: ny + nav_h, action: act, row_idx: None });
            }
            ny += nav_h + nav_gap;
        }

        // Rail Footer: Optional Sunset `▶ PLAY` (on non-Play tabs) + `FOLDER`/`PLAY.LOG` + Hardware Card
        let mut foot_cur_y = body_y1 - s(12.0);
        if ui.tab != Tab::Play {
            let pb_h = s(40.0);
            let pb_y0 = foot_cur_y - pb_h;
            let pmid = pb_y0 + pb_h * 0.5;
            let play_hov = !blocked && can_launch && ui.hover_action == Some(Action::Launch);
            if ui.running_pid.is_some() {
                self.rounded_rect(rx0, pb_y0, rx1, foot_cur_y, s(10.0), H_INPUT_BG, 1.0);
                self.rounded_outline(rx0, pb_y0, rx1, foot_cur_y, s(10.0), one, H_PINK, 0.85);
                self.text_center((rx0 + rx1) * 0.5, pmid, "RUNNING…", (HEAD_FACE, px(13.5), 700), WHITE);
            } else if ui.shader_prep.is_running() {
                self.rounded_rect(rx0, pb_y0, rx1, foot_cur_y, s(10.0), H_INPUT_BG, 1.0);
                self.rounded_outline(rx0, pb_y0, rx1, foot_cur_y, s(10.0), one, H_WARN_TXT, 0.85);
                self.text_center((rx0 + rx1) * 0.5, pmid, "WARMING…", (HEAD_FACE, px(13.5), 700), H_WARN_TXT);
            } else if !can_launch {
                self.rounded_rect(rx0, pb_y0, rx1, foot_cur_y, s(10.0), H_WARN_BG, 1.0);
                self.rounded_outline(rx0, pb_y0, rx1, foot_cur_y, s(10.0), one, H_WARN_TXT, 0.85);
                self.text_center((rx0 + rx1) * 0.5, pmid, "SET FOLDER", (HEAD_FACE, px(13.5), 700), H_WARN_TXT);
                if !blocked {
                    hits.push(HitRect { x0: rx0, y0: pb_y0, x1: rx1, y1: foot_cur_y, action: Action::BrowseGameDir, row_idx: None });
                }
            } else {
                self.rounded_glow(rx0, pb_y0, rx1, foot_cur_y, s(10.0), s(9.0), H_PINK_MID, if play_hov { 0.42 } else { 0.28 });
                let (c0, c1) = if play_hov { (H_PINK_TXT, H_GOLD) } else { (H_PINK, (0xFF, 0x8A, 0x65)) };
                self.rounded_rect_grad_h(rx0, pb_y0, rx1, foot_cur_y, s(10.0), c0, c1, 1.0);
                let play_f = (HEAD_FACE, px(15.0), 700);
                let lw = self.width("PLAY", play_f);
                let tri_sz = s(10.0);
                let sx = (rx0 + rx1 - (tri_sz + s(7.0) + lw)) * 0.5;
                self.filled_play_triangle(sx + tri_sz * 0.45, pmid, tri_sz, H_INK, 0.96);
                self.text(sx + tri_sz + s(7.0), pmid, "PLAY", play_f, H_INK);
                if !blocked {
                    hits.push(HitRect { x0: rx0, y0: pb_y0, x1: rx1, y1: foot_cur_y, action: Action::Launch, row_idx: None });
                }
            }
            foot_cur_y = pb_y0 - s(9.0);
        }

        // Compact FOLDER / PLAY.LOG utility buttons
        let btn_h = s(28.0);
        let btn_y0 = foot_cur_y - btn_h;
        let btn_gap = s(6.0);
        let half_w = (rx1 - rx0 - btn_gap) * 0.5;
        for (i, (lbl, act)) in [("FOLDER", Action::OpenRoot), ("PLAY.LOG", Action::ViewPlayLog)].into_iter().enumerate() {
            let ux0 = rx0 + i as f32 * (half_w + btn_gap);
            let ux1 = ux0 + half_w;
            let hov = !blocked && ui.hover_action == Some(act);
            self.rounded_rect(ux0, btn_y0, ux1, foot_cur_y, s(7.0), if hov { H_CARD_HOV } else { H_RECESS_BG }, 1.0);
            self.rounded_outline(ux0, btn_y0, ux1, foot_cur_y, s(7.0), one, if hov { H_PINK } else { H_PRESET_BDR }, 1.0);
            self.text_center((ux0 + ux1) * 0.5, btn_y0 + btn_h * 0.5, lbl, (BODY_FACE, px(9.8), 700), if hov { WHITE } else { H_TEXT_DESC });
            if !blocked {
                hits.push(HitRect { x0: ux0, y0: btn_y0, x1: ux1, y1: foot_cur_y, action: act, row_idx: None });
            }
        }
        foot_cur_y = btn_y0 - s(8.0);

        // Rail Hardware Summary Card (`RTX 4090  NVIDIA` / `DLSS · DLSS FG 2×`)
        let hcard_h = s(48.0);
        let hcard_y0 = foot_cur_y - hcard_h;
        self.fill(rx0, hcard_y0 - s(10.0), rx1, hcard_y0 - s(10.0) + one, H_RAIL_BDR, 1.0);
        self.rounded_rect(rx0, hcard_y0, rx1, foot_cur_y, s(9.0), (0x17, 0x0E, 0x26), 1.0);
        self.rounded_outline(rx0, hcard_y0, rx1, foot_cur_y, s(9.0), one, H_CARD_BDR, 1.0);
        let (_, v_short, _, _, v_fg) = vendor_badge_style(hw);
        let gpu_f = (BODY_FACE, px(10.8), 700);
        let v_f = (BODY_FACE, px(9.4), 700);
        let vw_s = self.width(v_short, v_f);
        let g_fit = self.fitted(&compact_gpu_short(hw), gpu_f, ((rx1 - rx0) - s(24.0) - vw_s).max(s(40.0)));
        self.text(rx0 + s(10.0), hcard_y0 + s(16.0), &g_fit, gpu_f, WHITE);
        self.text_right(rx1 - s(10.0), hcard_y0 + s(16.0), v_short, v_f, v_fg);
        let is_nv = hw.vendor == GpuVendor::Nvidia;
        let up_short = match cfg.upscaler.as_str() {
            "dlss" if is_nv => "DLSS",
            "fsr" => "FSR 3.1",
            "xess" => "XeSS",
            _ => "Native TAA",
        };
        let fg_short = if cfg.frame_generation.eq_ignore_ascii_case("off") {
            "FG Off".to_owned()
        } else {
            let fg_eng = match cfg.frame_generator.as_str() {
                "dlss" if is_nv => "DLSS FG",
                "fsr" => "FSR FG",
                "xess" => "XeSS FG",
                "mvfg" => "MVFG",
                _ if is_nv => "DLSS FG",
                _ => "FSR FG",
            };
            format!("{fg_eng} · {}", cfg.frame_generation.to_ascii_lowercase().replace('x', "×"))
        };
        let sub_hw = format!("{up_short} · {fg_short}");
        let sub_fit = self.fitted(&sub_hw, (BODY_FACE, px(9.8), 500), (rx1 - rx0 - s(20.0)).max(s(40.0)));
        self.text(rx0 + s(10.0), hcard_y0 + s(34.0), &sub_fit, (BODY_FACE, px(9.8), 500), H_TEXT_MUTED);

        // ============================================================ 4. MAIN WORKSPACE
        match ui.tab {
            Tab::Play => {
                self.paint_v2_play_page(rail_w, body_y0, fw, body_y1, cfg, hw, ui, k, blocked, can_launch, &mut hits);
            }
            Tab::Settings => {
                self.paint_v2_settings_page(rail_w, body_y0, fw, body_y1, cfg, hw, ui, k, blocked, &mut hits);
            }
            Tab::Shaders => {
                self.paint_v2_shaders_page(rail_w, body_y0, fw, body_y1, cfg, hw, ui, k, blocked, &mut hits);
            }
            Tab::Saves => {
                let cy0 = self.paint_mods_system_bar(rail_w, body_y0, fw, cfg, hw, ui, k, blocked, &mut hits);
                self.paint_v2_saves_page(rail_w, cy0, fw, body_y1, cfg, ui, k, blocked, &mut hits);
            }
            Tab::Mods => {
                let cy0 = self.paint_mods_system_bar(rail_w, body_y0, fw, cfg, hw, ui, k, blocked, &mut hits);
                let pad = s(16.0);
                self.paint_mod_browser(rail_w + pad, cy0 + s(10.0), fw - pad, body_y1 - s(10.0), cfg, ui, k, blocked || mod_warn_open, &mut hits);
                if mod_warn_open {
                    self.paint_mod_warning_modal(rail_w, cy0, fw, body_y1, ui, k, &mut hits);
                }
            }
            Tab::System => {
                let cy0 = self.paint_mods_system_bar(rail_w, body_y0, fw, cfg, hw, ui, k, blocked, &mut hits);
                self.paint_v2_system_page(rail_w, cy0, fw, body_y1, cfg, hw, ui, k, blocked, &mut hits);
            }
        }

        // ============================================================ 5. MODAL OVERLAYS
        if let Some(picker) = ui.picker
            && let Some(meta) = picker_meta(picker.row_id, cfg, hw)
        {
            hits.clear();
            self.paint_picker_modal(picker, &meta, ui, k, &mut hits);
        } else if ui.update_popup_open
            && let crate::updater::UpdateState::Available(ref rel) = ui.update_state
        {
            hits.clear();
            self.paint_update_modal(rel, ui, k, &mut hits);
        } else if let Some(pending) = ui.pending_shader_warning {
            hits.clear();
            self.paint_shader_warning_modal(pending, ui, k, &mut hits);
        } else if let Some(ref guide) = ui.setup_guide {
            hits.clear();
            self.paint_setup_guide_modal(guide, cfg, hw, ui, k, &mut hits);
        } else if ui.shader_cache_modal_open {
            hits.clear();
            self.paint_shader_cache_modal(hw, ui, k, &mut hits);
        }

        let _ = (ok_checks, tot_checks);
        hits
    }

    // =========================================================================
    // PAGE 0: PLAY HERO — VICE SUNSET HORIZON + PRESET STRIP + LAUNCH DECK
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    fn paint_v2_play_page(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        can_launch: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);

        // Background Vice Sunset-Horizon Artwork
        self.draw_vice_horizon_art(x0, y0, x1, y1);

        let pad_x = s(30.0);
        let pad_y = s(24.0);
        let lx0 = x0 + pad_x;
        let lx1 = x1 - pad_x;
        let mw = (lx1 - lx0).max(s(360.0));
        let is_native = cfg.resolved_engine(hw).0 == crate::config::ResolvedEngine::NativeDx12;

        // ---- TOP ROW: Left Hero Title & Badges + Right Engine Switch Card ----
        let top_y = y0 + pad_y;
        let eng_w = s(248.0).min(mw * 0.34);
        let eng_h = s(108.0);
        let eng_x1 = lx1;
        let eng_x0 = eng_x1 - eng_w;

        // Engine Card (top right)
        self.rounded_rect(eng_x0, top_y, eng_x1, top_y + eng_h, s(12.0), (0x0F, 0x08, 0x1A), 0.84);
        self.rounded_outline(eng_x0, top_y, eng_x1, top_y + eng_h, s(12.0), one, H_CARD_BDR, 1.0);
        self.text(eng_x0 + s(14.0), top_y + s(17.0), "GRAPHICS ENGINE", (BODY_FACE, px(9.5), 700), H_TEXT_MUTED);

        let seg_x0 = eng_x0 + s(12.0);
        let seg_x1 = eng_x1 - s(12.0);
        let seg_y0 = top_y + s(30.0);
        let seg_h = s(30.0);
        self.rounded_rect(seg_x0, seg_y0, seg_x1, seg_y0 + seg_h, s(8.0), (0x08, 0x04, 0x0F), 0.92);
        self.rounded_outline(seg_x0, seg_y0, seg_x1, seg_y0 + seg_h, s(8.0), one, H_CARD_BDR, 1.0);

        let seg_gap = s(3.0);
        let opt_w = (seg_x1 - seg_x0 - s(6.0) - seg_gap) * 0.5;
        let seg_opts: [(&str, bool, Action); 2] = [
            ("Native DX12", is_native, Action::SetEngineMode(crate::config::EngineMode::NativeDx12)),
            ("Classic", !is_native, Action::SetEngineMode(crate::config::EngineMode::Classic)),
        ];
        for (i, (lbl, active, act)) in seg_opts.into_iter().enumerate() {
            let ox0 = seg_x0 + s(3.0) + i as f32 * (opt_w + seg_gap);
            let ox1 = ox0 + opt_w;
            let oy0 = seg_y0 + s(3.0);
            let oy1 = seg_y0 + seg_h - s(3.0);
            let hov = !active && !blocked && ui.hover_action == Some(act);
            if active {
                self.rounded_rect(ox0, oy0, ox1, oy1, s(6.0), (0x3F, 0x16, 0x39), 1.0);
                self.rounded_outline(ox0, oy0, ox1, oy1, s(6.0), one, H_PINK, 0.58);
            } else if hov {
                self.rounded_rect(ox0, oy0, ox1, oy1, s(6.0), H_CARD_HOV, 0.85);
            }
            self.text_center((ox0 + ox1) * 0.5, (oy0 + oy1) * 0.5, lbl, (BODY_FACE, px(10.8), 700), if active || hov { WHITE } else { H_TEXT_MUTED });
            if !blocked {
                hits.push(HitRect { x0: ox0, y0: oy0, x1: ox1, y1: oy1, action: act, row_idx: None });
            }
        }
        let eng_note = if is_native {
            "Direct PC DX12 pipeline — highest FPS and smoothest frametimes."
        } else {
            "Legacy translation core — fallback for older mods or testing."
        };
        let en_f = (BODY_FACE, px(10.2), 400);
        for (li, line) in self.wrap(eng_note, en_f, eng_w - s(26.0)).iter().take(2).enumerate() {
            self.text(eng_x0 + s(13.0), seg_y0 + seg_h + s(14.0) + li as f32 * s(14.0), line, en_f, H_TEXT_MUTED);
        }

        // Top-Left Hero Badges, Title & Tagline
        let (v_tag, _, v_bg, v_bdr, v_fg) = vendor_badge_style(hw);
        let det_lbl = format!("{v_tag} DETECTED");
        let core_lbl = if is_native { "NATIVE DX12 CORE" } else { "CLASSIC CORE" };
        let (sh_lbl, sh_bg, sh_bdr, sh_fg) = if ui.shader_prep.is_running() {
            ("WARMING SHADERS", H_WARN_BG, H_WARN_BDR, H_WARN_TXT)
        } else if ui.shader_prep.is_warn_state() {
            ("WARM SHADERS", H_WARN_BG, H_WARN_BDR, H_WARN_TXT)
        } else {
            ("SHADERS READY", H_MINT_BG, H_MINT_BDR, H_MINT)
        };
        let badges: [(&str, Rgb, Rgb, Rgb); 3] = [
            (&det_lbl, v_bg, v_bdr, v_fg),
            (core_lbl, H_SKY_BG, H_SKY_BDR, H_SKY),
            (sh_lbl, sh_bg, sh_bdr, sh_fg),
        ];
        let bf = (BODY_FACE, px(9.6), 700);
        let bh = s(20.0);
        let mut bx = lx0;
        let max_badge_x = eng_x0 - s(16.0);
        for (txt, bg, bdr, fg) in badges {
            let bw = self.width(txt, bf) + s(14.0);
            if bx + bw > max_badge_x {
                break;
            }
            self.rounded_rect(bx, top_y, bx + bw, top_y + bh, s(5.0), bg, 0.94);
            self.rounded_outline(bx, top_y, bx + bw, top_y + bh, s(5.0), one, bdr, 1.0);
            self.text_center(bx + bw * 0.5, top_y + bh * 0.5, txt, bf, fg);
            bx += bw + s(7.0);
        }

        let hero_f = (HEAD_FACE, px(42.0), 700);
        self.text(lx0, top_y + s(56.0), "HURRICANE", hero_f, WHITE);
        self.text(lx0, top_y + s(100.0), "VICE EDITION", hero_f, H_GOLD);

        let tag_room = (eng_x0 - lx0 - s(28.0)).min(s(440.0)).max(s(220.0));
        let tagline = format!(
            "Tuned automatically for your {}. Pick a quality preset below or hit Play — every setting stays synced with the in-game F10 menu.",
            hw.gpu_name
        );
        let tag_f = (BODY_FACE, px(12.2), 400);
        for (li, line) in self.wrap(&tagline, tag_f, tag_room).iter().take(3).enumerate() {
            self.text(lx0, top_y + s(134.0) + li as f32 * s(18.0), line, tag_f, (0xDF, 0xD1, 0xF0));
        }

        // ---- BOTTOM STACK: Launch Deck + Quality Preset Card ----
        let deck_h = s(76.0);
        let deck_y1 = y1 - pad_y;
        let deck_y0 = deck_y1 - deck_h;

        let preset_card_h = s(126.0);
        let preset_y1 = deck_y0 - s(14.0);
        let preset_y0 = preset_y1 - preset_card_h;

        // Compact clickable Play-page health alert when disk headroom or Windows pagefile is risky
        // (prevents out-of-memory stutters and failed shader cache writes before the user clicks Play).
        let low_disk = ui.setup_report.disk_free_gb < 10;
        let bad_pagefile = ui.setup_report.pagefile_level(hw) != crate::setup::CheckLevel::Ok;
        let alert_h = s(32.0);
        let alert_y1 = preset_y0 - s(10.0);
        let alert_y0 = alert_y1 - alert_h;
        if (low_disk || bad_pagefile) && alert_y0 >= top_y + s(188.0) {
            let alert_msg = match (low_disk, bad_pagefile) {
                (true, true) => format!(
                    "Low game-drive space ({} GB free) & Windows pagefile needs attention — shaders/streaming may stall",
                    ui.setup_report.disk_free_gb
                ),
                (true, false) => format!(
                    "Low free space on game drive ({} GB free) — keep 10+ GB free for shader caches & streaming",
                    ui.setup_report.disk_free_gb
                ),
                (false, true) => format!(
                    "Windows pagefile needs attention ({} GB free on C:) — fix to prevent out-of-memory stutters/crashes",
                    ui.setup_report.os_disk_free_gb
                ),
                (false, false) => String::new(),
            };
            let act = Action::SelectSystemSubTab(SystemSubTab::Health);
            let hov = !blocked && ui.hover_action == Some(act);
            self.rounded_rect(lx0, alert_y0, lx1, alert_y1, s(9.0), H_WARN_BG, if hov { 0.96 } else { 0.88 });
            self.rounded_outline(lx0, alert_y0, lx1, alert_y1, s(9.0), one, H_WARN_BDR, 1.0);
            let af = (BODY_FACE, px(10.8), 600);
            let cta = "Open Health Check →";
            let cta_w = self.width(cta, af);
            let cta_x = lx1 - s(14.0) - cta_w;
            let msg_max = (cta_x - lx0 - s(28.0)).max(s(120.0));
            let fitted = self.fitted(&alert_msg, af, msg_max);
            let mid_y = alert_y0 + alert_h * 0.5;
            self.text(lx0 + s(14.0), mid_y, &fitted, af, H_WARN_TXT);
            self.text(cta_x, mid_y, cta, af, if hov { WHITE } else { H_GOLD });
            if !blocked {
                hits.push(HitRect { x0: lx0, y0: alert_y0, x1: lx1, y1: alert_y1, action: act, row_idx: None });
            }
        }

        // Quality Preset Card
        self.rounded_rect(lx0, preset_y0, lx1, preset_y1, s(13.0), (0x0E, 0x08, 0x19), 0.86);
        self.rounded_outline(lx0, preset_y0, lx1, preset_y1, s(13.0), one, H_CARD_BDR, 1.0);
        self.text(lx0 + s(16.0), preset_y0 + s(20.0), "QUALITY PRESET", (BODY_FACE, px(10.5), 700), H_TEXT_DESC);

        let lnk_f = (BODY_FACE, px(11.0), 600);
        let cust_lbl = "Customize Graphics →";
        let cust_w = self.width(cust_lbl, lnk_f);
        let cust_x1 = lx1 - s(16.0);
        let cust_x0 = cust_x1 - cust_w;
        let cust_hov = !blocked && ui.hover_action == Some(Action::SelectSubTab(SettingsSubTab::Graphics));
        self.text(cust_x0, preset_y0 + s(20.0), cust_lbl, lnk_f, if cust_hov { WHITE } else { H_PINK_TXT });
        if !blocked {
            hits.push(HitRect {
                x0: cust_x0 - s(4.0),
                y0: preset_y0 + s(8.0),
                x1: cust_x1 + s(4.0),
                y1: preset_y0 + s(32.0),
                action: Action::SelectSubTab(SettingsSubTab::Graphics),
                row_idx: None,
            });
        }

        let rec_lbl = "Reset to Recommended";
        let rec_w = self.width(rec_lbl, lnk_f);
        let rec_x1 = cust_x0 - s(18.0);
        let rec_x0 = rec_x1 - rec_w;
        let rec_hov = !blocked && ui.hover_action == Some(Action::ResetRecommendedPreset);
        if rec_x0 > lx0 + s(140.0) {
            self.text(rec_x0, preset_y0 + s(20.0), rec_lbl, lnk_f, if rec_hov { WHITE } else { H_PINK_TXT });
            if !blocked {
                hits.push(HitRect {
                    x0: rec_x0 - s(4.0),
                    y0: preset_y0 + s(8.0),
                    x1: rec_x1 + s(4.0),
                    y1: preset_y0 + s(32.0),
                    action: Action::ResetRecommendedPreset,
                    row_idx: None,
                });
            }
        }

        self.draw_preset_grid(
            lx0 + s(16.0),
            preset_y0 + s(36.0),
            mw - s(32.0),
            s(58.0),
            cfg,
            hw,
            ui,
            k,
            blocked,
            hits,
        );

        // Launch Deck Card (4 Summary Chips + Big Sunset `▶ PLAY` CTA)
        self.rounded_rect(lx0, deck_y0, lx1, deck_y1, s(13.0), (0x0E, 0x08, 0x19), 0.92);
        self.rounded_outline(lx0, deck_y0, lx1, deck_y1, s(13.0), one, H_CARD_BDR, 1.0);

        let pb_w = s(176.0).min(mw * 0.28);
        let pb_h = s(48.0);
        let pb_x1 = lx1 - s(16.0);
        let pb_x0 = pb_x1 - pb_w;
        let dmid = (deck_y0 + deck_y1) * 0.5;
        let pb_y0 = dmid - pb_h * 0.5;
        let pb_y1 = pb_y0 + pb_h;
        let play_hov = !blocked && can_launch && ui.hover_action == Some(Action::Launch);

        if ui.running_pid.is_some() {
            self.rounded_rect(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), H_INPUT_BG, 1.0);
            self.rounded_outline(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), one, H_PINK, 0.85);
            self.text_center((pb_x0 + pb_x1) * 0.5, dmid, "RUNNING…", (HEAD_FACE, px(15.5), 700), WHITE);
        } else if ui.shader_prep.is_running() {
            self.rounded_rect(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), H_INPUT_BG, 1.0);
            self.rounded_outline(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), one, H_WARN_TXT, 0.85);
            self.text_center((pb_x0 + pb_x1) * 0.5, dmid, "WARMING…", (HEAD_FACE, px(15.5), 700), H_WARN_TXT);
        } else if !can_launch {
            self.rounded_rect(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), H_WARN_BG, 1.0);
            self.rounded_outline(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), one, H_WARN_TXT, 0.85);
            self.text_center((pb_x0 + pb_x1) * 0.5, dmid, "SET FOLDER", (HEAD_FACE, px(15.5), 700), H_WARN_TXT);
            if !blocked {
                hits.push(HitRect { x0: pb_x0, y0: pb_y0, x1: pb_x1, y1: pb_y1, action: Action::BrowseGameDir, row_idx: None });
            }
        } else {
            self.rounded_glow(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), s(12.0), H_PINK_MID, if play_hov { 0.48 } else { 0.34 });
            let (c0, c1) = if play_hov { (H_PINK_TXT, H_GOLD) } else { (H_PINK, (0xFF, 0x8A, 0x65)) };
            self.rounded_rect_grad_h(pb_x0, pb_y0, pb_x1, pb_y1, s(11.0), c0, c1, 1.0);
            let play_f = (HEAD_FACE, px(17.5), 700);
            let lw = self.width("PLAY", play_f);
            let tri_sz = s(12.0);
            let sx = (pb_x0 + pb_x1 - (tri_sz + s(9.0) + lw)) * 0.5;
            self.filled_play_triangle(sx + tri_sz * 0.45, dmid, tri_sz, H_INK, 0.96);
            self.text(sx + tri_sz + s(9.0), dmid, "PLAY", play_f, H_INK);
            if !blocked {
                hits.push(HitRect { x0: pb_x0, y0: pb_y0, x1: pb_x1, y1: pb_y1, action: Action::Launch, row_idx: None });
            }
        }

        // 4 Clickable Summary Chips on Left of Launch Deck
        let is_nv = hw.vendor == GpuVendor::Nvidia;
        let res_val = if cfg.resolution == "default" {
            format!("{}×{}", hw.monitor_w, hw.monitor_h)
        } else {
            cfg.resolution.replace('x', "×")
        };
        let dm_str = if cfg.display_mode == "windowed" { "Windowed" } else { "Borderless" };
        let up_str = match cfg.upscaler.as_str() {
            "dlss" if is_nv => format!("DLSS {}", title_case(&cfg.upscaler_mode)),
            "fsr" => format!("FSR {}", title_case(&cfg.upscaler_mode)),
            "xess" => format!("XeSS {}", title_case(&cfg.upscaler_mode)),
            _ => "Native TAA".to_owned(),
        };
        let fg_str = if cfg.frame_generation.eq_ignore_ascii_case("off") {
            "Off".to_owned()
        } else {
            let b = match cfg.frame_generator.as_str() {
                "dlss" if is_nv => "DLSS FG",
                "fsr" => "FSR FG",
                "xess" => "XeSS FG",
                "mvfg" => "MVFG",
                _ if is_nv => "DLSS FG",
                _ => "FSR FG",
            };
            format!("{b} · {}", cfg.frame_generation.to_ascii_lowercase().replace('x', "×"))
        };
        let chips: [(&str, String, Rgb, Action); 4] = [
            ("RESOLUTION", format!("{res_val} {dm_str}"), WHITE, Action::SelectSubTab(SettingsSubTab::Graphics)),
            ("UPSCALING", up_str, H_PINK_TXT, Action::SelectSubTab(SettingsSubTab::Graphics)),
            ("FRAME GENERATION", fg_str, H_MINT, Action::SelectSubTab(SettingsSubTab::Graphics)),
            ("PRESET", preset_short_name(cfg.graphics_preset).to_owned(), H_GOLD, Action::SelectSubTab(SettingsSubTab::Graphics)),
        ];
        let chips_w = (pb_x0 - lx0 - s(32.0)).max(s(160.0));
        let weights = [0.31f32, 0.25, 0.25, 0.19];
        let ck_f = (BODY_FACE, px(9.2), 700);
        let cv_f = (BODY_FACE, px(11.6), 700);
        let mut cx0 = lx0 + s(18.0);
        for (i, (k_lbl, v_lbl, v_col, act)) in chips.iter().enumerate() {
            let col_w = chips_w * weights[i];
            if i > 0 {
                self.fill(cx0 - s(8.0), dmid - s(15.0), cx0 - s(8.0) + one, dmid + s(15.0), H_CARD_BDR, 1.0);
            }
            let k_fit = self.fitted(k_lbl, ck_f, (col_w - s(14.0)).max(s(30.0)));
            let v_fit = self.fitted(v_lbl, cv_f, (col_w - s(14.0)).max(s(30.0)));
            self.text(cx0, dmid - s(10.0), &k_fit, ck_f, H_TEXT_MUTED);
            self.text(cx0, dmid + s(10.0), &v_fit, cv_f, *v_col);
            if !blocked {
                hits.push(HitRect {
                    x0: cx0 - s(4.0),
                    y0: deck_y0 + s(10.0),
                    x1: cx0 + col_w - s(10.0),
                    y1: deck_y1 - s(10.0),
                    action: *act,
                    row_idx: None,
                });
            }
            cx0 += col_w;
        }
    }

    // =========================================================================
    // PAGE 1: GRAPHICS & ADVANCED GRAPHICS — AAA LAYOUT + VRAM METER + INSPECTOR
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    fn paint_v2_settings_page(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);

        let is_advanced = ui.sub_tab != SettingsSubTab::Graphics;
        let searching = !ui.settings_search.trim().is_empty() || ui.filter_modified_only;

        // ---- 1. PAGE HEADER WITH VENDOR BADGE + 12-SEGMENT SUNSET VRAM METER ----
        let head_h = s(52.0);
        let head_y1 = y0 + head_h;
        self.fill_grad_y(x0, y0, x1, head_y1, (0x1B, 0x0C, 0x29), H_BG, 1.0);
        self.fill(x0, head_y1 - one, x1, head_y1, H_TOPBAR_BDR, 1.0);

        let pad_x = s(22.0);
        let mx = x0 + pad_x;
        let mw_x1 = x1 - pad_x;
        let mw = (mw_x1 - mx).max(s(400.0));

        let vram_w = s(238.0).min(mw * 0.34);
        self.draw_vram_meter(mw_x1 - vram_w, y0 + s(7.0), vram_w, cfg, hw, k);

        let h1 = if is_advanced { "ADVANCED GRAPHICS" } else { "GRAPHICS" };
        let h1_f = (HEAD_FACE, px(19.0), 700);
        self.text(mx, y0 + s(18.0), h1, h1_f, WHITE);
        let h1_w = self.width(h1, h1_f);
        let (v_tag, _, v_bg, v_bdr, v_fg) = vendor_badge_style(hw);
        let vt_f = (BODY_FACE, px(9.2), 700);
        let vt_w = self.width(v_tag, vt_f) + s(14.0);
        let vt_x0 = mx + h1_w + s(10.0);
        if vt_x0 + vt_w < mw_x1 - vram_w - s(12.0) {
            let vt_h = s(17.0);
            let vt_y0 = y0 + s(18.0) - vt_h * 0.5;
            self.rounded_rect(vt_x0, vt_y0, vt_x0 + vt_w, vt_y0 + vt_h, s(5.0), v_bg, 1.0);
            self.rounded_outline(vt_x0, vt_y0, vt_x0 + vt_w, vt_y0 + vt_h, s(5.0), one, v_bdr, 1.0);
            self.text_center(vt_x0 + vt_w * 0.5, y0 + s(18.0), v_tag, vt_f, v_fg);
        }
        let sub_desc = if is_advanced {
            "Fine-grained post-processing, world detail, and engine tuning. Safe to leave at defaults."
        } else {
            "Core Hurricane visual and performance settings. Syncs live with the in-game F10 menu."
        };
        let sd_f = (BODY_FACE, px(10.6), 400);
        let sd_fit = self.fitted(sub_desc, sd_f, (mw - vram_w - s(18.0)).max(s(120.0)));
        self.text(mx, y0 + s(38.0), &sd_fit, sd_f, H_TEXT_MUTED);

        let mut cy = head_y1;

        // ---- 2. 5-TILE QUALITY PRESET STRIP (on Graphics tab) ----
        if !is_advanced && !searching {
            let strip_h = s(76.0);
            self.fill(x0, cy, x1, cy + strip_h, (0x10, 0x08, 0x1B), 0.72);
            self.fill(x0, cy + strip_h - one, x1, cy + strip_h, H_TOPBAR_BDR, 1.0);
            self.draw_preset_grid(mx, cy + s(6.0), mw, s(46.0), cfg, hw, ui, k, blocked, hits);
            cy += strip_h;
        }

        cy += s(8.0);
        let content_y1 = y1 - s(10.0);

        // ---- 3. SPLIT BODY: Left Settings Card + Right Inspector Column (292px) ----
        let split_gap = s(14.0);
        let right_w = s(292.0).min(mw * 0.36).max(s(210.0));
        let left_w = (mw - split_gap - right_w).max(s(320.0));
        let lx0 = mx;
        let lx1 = mx + left_w;
        let rx_col0 = lx1 + split_gap;
        let rx_col1 = mw_x1;

        // LEFT BORDERED SETTINGS CARD
        self.rounded_rect(lx0, cy, lx1, content_y1, s(10.0), H_PANEL, 1.0);
        self.rounded_outline(lx0, cy, lx1, content_y1, s(10.0), one, H_CARD_BDR, 1.0);

        let hdr_h = s(28.0);
        let hdr_y1 = cy + hdr_h;
        self.fill(lx0 + one, cy + one, lx1 - one, hdr_y1, H_PANEL_HDR, 1.0);
        self.fill(lx0 + one, hdr_y1 - one, lx1 - one, hdr_y1, H_SUBBAR_BDR, 1.0);

        let items = collect_visible_items(cfg, hw, ui);
        let row_specs: Vec<RowId> = items
            .iter()
            .filter_map(|it| if let SettingItem::Row(sp) = it { Some(sp.id) } else { None })
            .collect();
        let active_id = ui.hover_inspect.or(ui.selected_inspect).or_else(|| row_specs.first().copied());
        let sel_pos = active_id
            .and_then(|id| row_specs.iter().position(|&r| r == id))
            .unwrap_or(0);
        let counter_txt = format!("{:02} / {:02}", if row_specs.is_empty() { 0 } else { sel_pos + 1 }, row_specs.len());
        let cnt_f = (BODY_FACE, px(10.0), 700);
        let cnt_w = self.width(&counter_txt, cnt_f);
        self.text_right(lx1 - s(12.0), cy + hdr_h * 0.5, &counter_txt, cnt_f, H_TEXT_MUTED);

        // Compact Search Box left of counter
        let srch_w = s(88.0);
        let srch_x1 = lx1 - s(12.0) - cnt_w - s(8.0);
        let srch_x0 = srch_x1 - srch_w;
        let srch_h = s(21.0);
        let srch_y0 = cy + (hdr_h - srch_h) * 0.5;
        let sub_f = (BODY_FACE, px(9.4), 700);
        let mut sx = lx0 + s(12.0);
        if is_advanced {
            let adv_subs = [
                SettingsSubTab::Advanced,
                SettingsSubTab::Display,
                SettingsSubTab::Controls,
                SettingsSubTab::Game,
                SettingsSubTab::Launcher,
            ];
            for sub in adv_subs {
                let lbl = sub.label().to_ascii_uppercase();
                let tw = self.width(&lbl, sub_f);
                if sx + tw > srch_x0 - s(6.0) {
                    break;
                }
                let active = ui.sub_tab == sub && !searching;
                let hov = !active && !blocked && ui.hover_action == Some(Action::SelectSubTab(sub));
                let fg = if active { WHITE } else if hov { H_TEXT_ROW } else { (0x8A, 0x76, 0xA3) };
                self.text(sx, cy + hdr_h * 0.5, &lbl, sub_f, fg);
                if active {
                    self.fill(sx, hdr_y1 - s(2.5).max(2.0), sx + tw, hdr_y1, H_PINK, 1.0);
                }
                if !blocked {
                    hits.push(HitRect { x0: sx - s(3.0), y0: cy, x1: sx + tw + s(4.0), y1: hdr_y1, action: Action::SelectSubTab(sub), row_idx: None });
                }
                sx += tw + s(11.0);
            }
        } else {
            let lbl = if searching { "SEARCH RESULTS" } else { "CORE GRAPHICS" };
            self.text(sx, cy + hdr_h * 0.5, lbl, sub_f, H_PINK_TXT);
            sx += self.width(lbl, sub_f) + s(10.0);
        }

        if srch_x0 > sx + s(2.0) {
            self.rounded_rect(srch_x0, srch_y0, srch_x1, srch_y0 + srch_h, s(5.0), H_INPUT_BG, 1.0);
            self.rounded_outline(
                srch_x0,
                srch_y0,
                srch_x1,
                srch_y0 + srch_h,
                s(5.0),
                one,
                if ui.settings_search_focused { H_PINK } else { H_INPUT_BDR },
                1.0,
            );
            let s_f = (BODY_FACE, px(9.8), 400);
            let has_text = !ui.settings_search.is_empty();
            let clear_w = if has_text { s(16.0) } else { 0.0 };
            let disp = if has_text {
                if ui.settings_search_focused { format!("{}|", ui.settings_search) } else { ui.settings_search.clone() }
            } else if ui.settings_search_focused {
                "|".to_owned()
            } else {
                "Find…".to_owned()
            };
            let fit = self.fitted(&disp, s_f, (srch_w - s(12.0) - clear_w).max(s(24.0)));
            self.text(srch_x0 + s(7.0), cy + hdr_h * 0.5, &fit, s_f, if has_text || ui.settings_search_focused { WHITE } else { DIM });
            if has_text && !blocked {
                self.text_center(srch_x1 - s(8.0), cy + hdr_h * 0.5, "×", (BODY_FACE, px(11.5), 700), H_TEXT_MUTED);
                hits.push(HitRect { x0: srch_x1 - s(16.0), y0: srch_y0, x1: srch_x1, y1: srch_y0 + srch_h, action: Action::ClearSettingsSearch, row_idx: None });
            }
            if !blocked {
                hits.push(HitRect { x0: srch_x0, y0: srch_y0, x1: srch_x1 - clear_w, y1: srch_y0 + srch_h, action: Action::FocusSettingsSearch, row_idx: None });
            }
        }

        // Card Bottom Footer Strip
        let card_foot_h = s(24.0);
        let list_y0 = hdr_y1 + s(4.0);
        let list_y1 = content_y1 - card_foot_h - s(2.0);
        self.fill(lx0 + one, content_y1 - card_foot_h, lx1 - one, content_y1 - card_foot_h + one, H_SUBBAR_BDR, 1.0);
        let cf_f = (BODY_FACE, px(9.8), 400);
        let cf_left = "Changes save automatically to settings.ini";
        let cf_right = "Click Row · ‹/› Quick-Step · ▾ Picker";
        let cf_avail = (lx1 - lx0) - s(24.0);
        let rw = self.width(cf_right, cf_f);
        if self.width(cf_left, cf_f) + rw + s(14.0) <= cf_avail {
            self.text(lx0 + s(12.0), content_y1 - card_foot_h * 0.5, cf_left, cf_f, DIM);
            self.text_right(lx1 - s(12.0), content_y1 - card_foot_h * 0.5, cf_right, cf_f, DIM);
        } else {
            let lfit = self.fitted(cf_left, cf_f, cf_avail.max(s(40.0)));
            self.text(lx0 + s(12.0), content_y1 - card_foot_h * 0.5, &lfit, cf_f, DIM);
        }

        // Scrollable Settings Rows inside Left Card
        let item_height = |it: &SettingItem| -> f32 {
            match it {
                SettingItem::Group(_) => s(18.0),
                SettingItem::Row(_) => s(29.0),
                SettingItem::KeybindsGrid => s(172.0),
            }
        };
        let avail_h = (list_y1 - list_y0).max(s(80.0));
        let total_h: f32 = items.iter().map(|it| item_height(it)).sum();
        let needs_scroll = total_h > avail_h + 2.0;

        let mut max_scroll = 0usize;
        if needs_scroll {
            let mut rem = total_h;
            for (idx, it) in items.iter().enumerate() {
                if rem <= avail_h {
                    break;
                }
                rem -= item_height(it);
                max_scroll = idx + 1;
            }
        }
        let scroll = ui.list_scroll.min(max_scroll);
        self.list_max_scroll = max_scroll;
        self.list_visible_rows = items.len().saturating_sub(max_scroll).max(1);

        let row_x0 = lx0 + s(8.0);
        let row_x1 = lx1 - if needs_scroll { s(15.0) } else { s(8.0) };
        let grp_f = (BODY_FACE, px(9.6), 700);
        let title_f = (BODY_FACE, px(11.8), 500);
        let title_sel_f = (BODY_FACE, px(11.8), 700);
        let bdg_row_f = (BODY_FACE, px(8.8), 700);
        let val_f = (BODY_FACE, px(11.5), 700);

        if items.is_empty() {
            self.text_center((row_x0 + row_x1) * 0.5, (list_y0 + list_y1) * 0.5, "No settings match your current filter.", (BODY_FACE, px(12.0), 400), H_TEXT_MUTED);
        } else {
            let mut y = list_y0;
            for item in items.iter().skip(scroll) {
                let ih = item_height(item);
                if y + ih > list_y1 + s(3.0) {
                    break;
                }
                match item {
                    SettingItem::Group(lbl) => {
                        self.text(row_x0 + s(8.0), y + ih * 0.62, lbl, grp_f, H_PINK_TXT);
                    }
                    SettingItem::KeybindsGrid => {
                        let cols = 2usize;
                        let col_gap = s(8.0);
                        let row_gap = s(5.0);
                        let cw = (row_x1 - row_x0 - col_gap) / cols as f32;
                        let ch = s(27.0);
                        let kfont = (BODY_FACE, px(11.0), 400);
                        let cap_font = (BODY_FACE, px(10.2), 700);
                        for (idx, (action_name, keys_str)) in cfg.keybinds_preview.iter().take(10).enumerate() {
                            let c = idx % cols;
                            let r = idx / cols;
                            let bx0 = row_x0 + c as f32 * (cw + col_gap);
                            let bx1 = bx0 + cw;
                            let by0 = y + r as f32 * (ch + row_gap);
                            let by1 = by0 + ch;
                            let bmid = (by0 + by1) * 0.5;
                            self.rounded_rect(bx0, by0, bx1, by1, s(6.0), H_RECESS_BG, 1.0);
                            self.rounded_outline(bx0, by0, bx1, by1, s(6.0), one, H_CARD_BDR, 1.0);
                            let cap_w = (self.width(keys_str, cap_font) + s(12.0)).min(cw * 0.50);
                            let kx1 = bx1 - s(5.0);
                            let kx0 = kx1 - cap_w;
                            self.rounded_rect(kx0, by0 + s(4.0), kx1, by1 - s(4.0), s(4.0), H_INPUT_BG, 1.0);
                            self.rounded_outline(kx0, by0 + s(4.0), kx1, by1 - s(4.0), s(4.0), one, H_INPUT_BDR, 1.0);
                            let kfit = self.fitted(keys_str, cap_font, cap_w - s(6.0));
                            self.text_center((kx0 + kx1) * 0.5, bmid, &kfit, cap_font, WHITE);
                            let afit = self.fitted(action_name, kfont, (kx0 - bx0 - s(12.0)).max(s(36.0)));
                            self.text(bx0 + s(9.0), bmid, &afit, kfont, H_TEXT_ROW);
                        }
                        let btn_y0 = y + 5.0 * (ch + row_gap) + s(3.0);
                        let btn_h = s(24.0);
                        if btn_y0 + btn_h <= list_y1 + s(2.0) {
                            let bw = s(146.0);
                            let bhov = !blocked && ui.hover_action == Some(Action::OpenBindingsIni);
                            self.rounded_rect(row_x0, btn_y0, row_x0 + bw, btn_y0 + btn_h, s(6.0), if bhov { H_CARD_HOV } else { H_INPUT_BG }, 1.0);
                            self.rounded_outline(row_x0, btn_y0, row_x0 + bw, btn_y0 + btn_h, s(6.0), one, if bhov { H_PINK } else { H_INPUT_BDR }, 1.0);
                            self.text_center(row_x0 + bw * 0.5, btn_y0 + btn_h * 0.5, "Open bindings.ini", (BODY_FACE, px(10.5), 600), if bhov { WHITE } else { H_PINK_TXT });
                            if !blocked {
                                hits.push(HitRect { x0: row_x0, y0: btn_y0, x1: row_x0 + bw, y1: btn_y0 + btn_h, action: Action::OpenBindingsIni, row_idx: None });
                            }
                        }
                    }
                    SettingItem::Row(spec) => {
                        let hovered = ui.hover_inspect == Some(spec.id);
                        let selected = active_id == Some(spec.id);
                        let ry0 = y + s(1.0);
                        let ry1 = y + ih - s(1.0);
                        let rmid = (ry0 + ry1) * 0.5;

                        if selected {
                            self.rounded_rect_grad_h(row_x0, ry0, row_x1, ry1, s(7.0), H_ROW_SEL_L, H_ROW_SEL_R, 1.0);
                            self.rounded_outline(row_x0, ry0, row_x1, ry1, s(7.0), one, H_ROW_SEL_BDR, 1.0);
                            self.rounded_rect(row_x0 + s(1.0), ry0 + s(4.0), row_x0 + s(4.0), ry1 - s(4.0), s(1.5), H_PINK, 1.0);
                        } else if hovered {
                            self.rounded_rect(row_x0, ry0, row_x1, ry1, s(7.0), H_ROW_HOV_BG, 0.72);
                        }

                        // Right-side Controls (exact Boosted v94 steppers with `< > [▾]` & glowing pink pill switches!)
                        let ctrl_x0 = match &spec.widget {
                            ControlWidget::Stepper { value, index, count, has_picker } => {
                                let act_l = Action::CycleSetting(spec.id, -1);
                                let act_r = Action::CycleSetting(spec.id, 1);
                                let act_c = if *has_picker {
                                    Action::OpenPicker(spec.id, 0)
                                } else {
                                    Action::CycleSetting(spec.id, 1)
                                };
                                let h_l = !blocked && ui.hover_action == Some(act_l);
                                let h_r = !blocked && ui.hover_action == Some(act_r);
                                let h_c = !blocked && ui.hover_action == Some(act_c);

                                let mut rx_cur = row_x1 - s(8.0);
                                // Optional `▾` Picker square button on far right
                                if *has_picker {
                                    let pw_b = s(20.0);
                                    let px0 = rx_cur - pw_b;
                                    let py0 = rmid - pw_b * 0.5;
                                    self.rounded_rect(px0, py0, rx_cur, py0 + pw_b, s(4.5), if h_c { H_CARD_HOV } else { H_INPUT_BG }, 1.0);
                                    self.rounded_outline(px0, py0, rx_cur, py0 + pw_b, s(4.5), one, if h_c { H_PINK } else { H_INPUT_BDR }, 1.0);
                                    self.draw_down_caret((px0 + rx_cur) * 0.5, rmid, s(4.5), if h_c { WHITE } else { LILAC }, 0.95);
                                    if !blocked {
                                        hits.push(HitRect { x0: px0 - s(2.0), y0: ry0, x1: rx_cur + s(4.0), y1: ry1, action: act_c, row_idx: None });
                                    }
                                    rx_cur = px0 - s(5.0);
                                }

                                // `< >` Quick-Step Chevrons
                                let ch_w = s(17.0);
                                let r_x0 = rx_cur - ch_w;
                                let l_x0 = r_x0 - ch_w;
                                let can_prev = *index > 0;
                                let can_next = *index + 1 < *count;
                                if h_r {
                                    self.rounded_rect(r_x0, ry0 + s(5.0), rx_cur, ry1 - s(5.0), s(4.0), H_CARD_HOV, 0.9);
                                }
                                if h_l {
                                    self.rounded_rect(l_x0, ry0 + s(5.0), r_x0, ry1 - s(5.0), s(4.0), H_CARD_HOV, 0.9);
                                }
                                self.chevron(l_x0 + ch_w * 0.5, rmid, s(5.2), -1.0, if h_l { WHITE } else if can_prev { (0x8E, 0x7A, 0xA8) } else { DIM }, if can_prev || h_l { 0.95 } else { 0.35 });
                                self.chevron(r_x0 + ch_w * 0.5, rmid, s(5.2), 1.0, if h_r { WHITE } else if can_next { (0x8E, 0x7A, 0xA8) } else { DIM }, if can_next || h_r { 0.95 } else { 0.35 });
                                if !blocked {
                                    hits.push(HitRect { x0: l_x0, y0: ry0, x1: r_x0, y1: ry1, action: act_l, row_idx: None });
                                    hits.push(HitRect { x0: r_x0, y0: ry0, x1: rx_cur, y1: ry1, action: act_r, row_idx: None });
                                }

                                // Bold Crisp Value text directly left of `< >` (clickable to open picker or step!)
                                let max_val_w = ((row_x1 - row_x0) * 0.36).clamp(s(86.0), s(156.0));
                                let vfit = self.fitted(value, val_f, max_val_w);
                                let vw = self.width(&vfit, val_f);
                                let vx1 = l_x0 - s(6.0);
                                let vx0 = vx1 - vw;
                                self.text(vx0, rmid, &vfit, val_f, WHITE);
                                if !blocked {
                                    hits.push(HitRect { x0: vx0 - s(6.0), y0: ry0, x1: l_x0, y1: ry1, action: act_c, row_idx: None });
                                }
                                vx0 - s(10.0)
                            }
                            ControlWidget::Toggle(on) => {
                                // Emerald `On` / muted `Off` + glowing rounded pink pill switch (`40x20px`)
                                let sw_w = s(38.0);
                                let sw_h = s(19.0);
                                let sw_x1 = row_x1 - s(8.0);
                                let sw_x0 = sw_x1 - sw_w;
                                let sw_y0 = rmid - sw_h * 0.5;
                                let sw_r = sw_h * 0.5;
                                if *on {
                                    self.rounded_rect_grad_h(sw_x0, sw_y0, sw_x1, sw_y0 + sw_h, sw_r, H_PINK, H_PINK_TXT, 1.0);
                                    self.circle(sw_x1 - sw_r, rmid, (sw_r - s(2.5)).max(s(4.0)), WHITE, 1.0);
                                } else {
                                    self.rounded_rect(sw_x0, sw_y0, sw_x1, sw_y0 + sw_h, sw_r, (0x24, 0x15, 0x38), 1.0);
                                    self.rounded_outline(sw_x0, sw_y0, sw_x1, sw_y0 + sw_h, sw_r, one, (0x3C, 0x24, 0x5B), 1.0);
                                    self.circle(sw_x0 + sw_r, rmid, (sw_r - s(2.5)).max(s(4.0)), WHITE, 0.85);
                                }
                                let lbl = if *on { "On" } else { "Off" };
                                let lw = self.width(lbl, val_f);
                                self.text(sw_x0 - s(9.0) - lw, rmid, lbl, val_f, if *on { H_MINT } else { (0x8A, 0x76, 0xA3) });
                                if !blocked {
                                    hits.push(HitRect { x0: sw_x0 - s(14.0) - lw, y0: ry0, x1: row_x1, y1: ry1, action: Action::ToggleSetting(spec.id), row_idx: None });
                                }
                                sw_x0 - s(18.0) - lw
                            }
                            ControlWidget::PathButton { value, valid, action } => {
                                let bw = s(176.0).min((row_x1 - row_x0) * 0.42);
                                let bx1 = row_x1 - s(8.0);
                                let bx0 = bx1 - bw;
                                let bh = s(24.0);
                                let by0 = rmid - bh * 0.5;
                                let phov = !blocked && ui.hover_action == Some(*action);
                                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(6.0), H_INPUT_BG, 1.0);
                                self.rounded_outline(bx0, by0, bx1, by0 + bh, s(6.0), one, if phov { H_PINK } else if *valid { H_MINT } else { H_WARN_TXT }, 0.85);
                                let vfit = self.fitted(value, (BODY_FACE, px(10.5), 600), bw - s(14.0));
                                self.text(bx0 + s(7.0), rmid, &vfit, (BODY_FACE, px(10.5), 600), if *valid { H_TEXT_ROW } else { H_WARN_TXT });
                                if !blocked {
                                    hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: *action, row_idx: None });
                                }
                                bx0 - s(10.0)
                            }
                            ControlWidget::ActionButton { label, action, danger } => {
                                let bf = (BODY_FACE, px(10.5), 700);
                                let bw = (self.width(label, bf) + s(20.0)).max(s(96.0));
                                let bx1 = row_x1 - s(8.0);
                                let bx0 = bx1 - bw;
                                let bh = s(24.0);
                                let by0 = rmid - bh * 0.5;
                                let hov = !blocked && ui.hover_action == Some(*action);
                                let (bg, bdr, fg) = if *danger {
                                    (if hov { (0x3D, 0x16, 0x29) } else { H_AMD_BG }, H_AMD_TXT, H_AMD_TXT)
                                } else {
                                    (if hov { H_CARD_HOV } else { H_INPUT_BG }, if hov { H_PINK } else { H_INPUT_BDR }, WHITE)
                                };
                                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(6.0), bg, 1.0);
                                self.rounded_outline(bx0, by0, bx1, by0 + bh, s(6.0), one, bdr, 1.0);
                                self.text_center((bx0 + bx1) * 0.5, rmid, label, bf, fg);
                                if !blocked {
                                    hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: *action, row_idx: None });
                                }
                                bx0 - s(10.0)
                            }
                        };

                        // Left side: Label + Badge + Peach modified dot
                        let tx = row_x0 + s(12.0);
                        let avail_tx = (ctrl_x0 - tx).max(s(64.0));
                        let bdg_w = spec.badge.as_ref().map(|(b, _, _)| self.width(&b.to_ascii_uppercase(), bdg_row_f) + s(14.0)).unwrap_or(0.0);
                        let dot_w = if spec.modified { s(11.0) } else { 0.0 };
                        let lf = if selected { title_sel_f } else { title_f };
                        let tfit = self.fitted(&spec.title, lf, (avail_tx - bdg_w - dot_w).max(s(50.0)));
                        let tw = self.width(&tfit, lf);
                        self.text(tx, rmid, &tfit, lf, if selected { WHITE } else { H_TEXT_ROW });
                        let mut cur_x = tx + tw + s(7.0);
                        if let Some((b_txt, b_bg, b_fg)) = &spec.badge {
                            let bup = b_txt.to_ascii_uppercase();
                            let bw = self.width(&bup, bdg_row_f) + s(11.0);
                            if cur_x + bw <= ctrl_x0 {
                                let bh = s(15.0);
                                let by0 = rmid - bh * 0.5;
                                self.rounded_rect(cur_x, by0, cur_x + bw, by0 + bh, s(3.5), *b_bg, 1.0);
                                self.text_center(cur_x + bw * 0.5, rmid, &bup, bdg_row_f, *b_fg);
                                cur_x += bw + s(6.0);
                            }
                        }
                        if spec.modified && cur_x + s(6.0) <= ctrl_x0 {
                            self.circle(cur_x + s(3.0), rmid, s(2.8), H_PEACH, 1.0);
                        }

                        if !blocked {
                            let row_act = match &spec.widget {
                                ControlWidget::Toggle(_) => Action::ToggleSetting(spec.id),
                                ControlWidget::PathButton { action, .. } | ControlWidget::ActionButton { action, .. } => *action,
                                ControlWidget::Stepper { .. } => Action::InspectSetting(spec.id),
                            };
                            hits.push(HitRect { x0: row_x0, y0: ry0, x1: row_x1, y1: ry1, action: row_act, row_idx: None });
                        }
                    }
                }
                y += ih;
            }
        }

        // Rounded plum scrollbar when list overflows
        if needs_scroll && max_scroll > 0 {
            let sb_x0 = lx1 - s(9.0);
            let sb_x1 = lx1 - s(4.0);
            self.rounded_rect(sb_x0, list_y0, sb_x1, list_y1, s(2.5), (0x1B, 0x0F, 0x2B), 0.9);
            let frac = (items.len().saturating_sub(max_scroll) as f32 / items.len().max(1) as f32).clamp(0.18, 0.85);
            let thumb_h = ((list_y1 - list_y0) * frac).max(s(26.0));
            let pos = scroll as f32 / max_scroll as f32;
            let ty0 = list_y0 + pos * ((list_y1 - list_y0) - thumb_h);
            self.rounded_rect(sb_x0, ty0, sb_x1, ty0 + thumb_h, s(2.5), (0x56, 0x34, 0x78), 1.0);
        }

        // 2. RIGHT INSPECTOR COLUMN (Card 1: SETTING DETAILS + GPU/VRAM/CPU Grid; Card 2: AUTO HARDWARE PROFILE; Bottom Quick Buttons)
        let bot_btn_h = s(30.0);
        let bot_gap = s(7.0);
        let bot_area_h = bot_btn_h * 2.0 + bot_gap;
        let bot_y0 = content_y1 - bot_area_h;

        let hw_card_h = s(106.0);
        let hw_card_y1 = bot_y0 - s(10.0);
        let hw_card_y0 = hw_card_y1 - hw_card_h;

        let insp_y1 = (hw_card_y0 - s(10.0)).max(cy + s(130.0));

        // ---- CARD 1: SETTING DETAILS ----
        self.rounded_rect(rx_col0, cy, rx_col1, insp_y1, s(11.0), H_PANEL, 1.0);
        self.rounded_outline(rx_col0, cy, rx_col1, insp_y1, s(11.0), one, H_CARD_BDR, 1.0);

        let ipx = rx_col0 + s(15.0);
        let ipw = (right_w - s(30.0)).max(s(120.0));
        let active_spec = active_id.and_then(|id| find_row_spec(id, cfg, hw));
        let (insp_title, insp_desc, reset_spec) = if let Some(ref sp) = active_spec {
            (sp.title.clone(), sp.insp_desc.clone(), Some(sp.id))
        } else {
            (
                format!("{} Preset", preset_short_name(cfg.graphics_preset)),
                preset_description(cfg.graphics_preset).to_owned(),
                None,
            )
        };
        self.text(ipx, cy + s(18.0), "SETTING DETAILS", (BODY_FACE, px(9.4), 700), H_GOLD);
        let it_fit = self.fitted(&insp_title, (BODY_FACE, px(13.8), 700), ipw);
        self.text(ipx, cy + s(38.0), &it_fit, (BODY_FACE, px(13.8), 700), WHITE);

        let impact_h = s(44.0);
        let impact_y1 = insp_y1 - s(12.0);
        let impact_y0 = impact_y1 - impact_h;
        let pill_row_y = impact_y0 - s(18.0);

        let desc_f = (BODY_FACE, px(11.0), 400);
        let dlines = self.wrap(&insp_desc, desc_f, ipw);
        let mut dy = cy + s(58.0);
        let max_desc_y = pill_row_y - s(16.0);
        for line in dlines.iter().take(5) {
            if dy > max_desc_y {
                break;
            }
            self.text(ipx, dy, line, desc_f, H_TEXT_DESC);
            dy += s(16.5);
        }

        // Timing Badge (`Live` / `Quick Refresh` / `Next Launch`) + Reset button
        let (t_lbl, t_bg, t_fg) = reset_spec.map(row_timing).unwrap_or(("Live", H_MINT_BG, H_MINT));
        let tf = (BODY_FACE, px(9.6), 700);
        let tw = self.width(t_lbl, tf) + s(14.0);
        let th = s(19.0);
        self.rounded_rect(ipx, pill_row_y - th * 0.5, ipx + tw, pill_row_y + th * 0.5, s(5.0), t_bg, 1.0);
        self.text_center(ipx + tw * 0.5, pill_row_y, t_lbl, tf, t_fg);

        if let Some(rid) = reset_spec {
            let rbw = s(52.0);
            let rbh = s(20.0);
            let rbx1 = rx_col1 - s(15.0);
            let rbx0 = rbx1 - rbw;
            let rby0 = pill_row_y - rbh * 0.5;
            let ract = Action::ResetSingleSetting(rid);
            let rhov = !blocked && ui.hover_action == Some(ract);
            self.rounded_rect(rbx0, rby0, rbx1, rby0 + rbh, s(5.0), if rhov { H_CARD_HOV } else { H_INPUT_BG }, 1.0);
            self.rounded_outline(rbx0, rby0, rbx1, rby0 + rbh, s(5.0), one, if rhov { H_PINK } else { H_INPUT_BDR }, 1.0);
            self.text_center((rbx0 + rbx1) * 0.5, pill_row_y, "Reset", (BODY_FACE, px(9.8), 700), if rhov { WHITE } else { LILAC });
            if !blocked {
                hits.push(HitRect { x0: rbx0, y0: rby0, x1: rbx1, y1: rby0 + rbh, action: ract, row_idx: None });
            }
        }

        // 3-Cell GPU / VRAM / CPU Impact Grid
        let (g_imp, v_imp, c_imp) = reset_spec.map(row_impact).unwrap_or(("Balanced", "Safe", "Low"));
        let cell_gap = s(6.0);
        let cell_w = (ipw - cell_gap * 2.0) / 3.0;
        let ck_f = (BODY_FACE, px(8.8), 700);
        let cv_f = (BODY_FACE, px(10.2), 700);
        for (i, (k_lbl, v_lbl, v_col)) in [("GPU", g_imp, H_GOLD), ("VRAM", v_imp, H_SKY), ("CPU", c_imp, H_MINT)].into_iter().enumerate() {
            let cx0 = ipx + i as f32 * (cell_w + cell_gap);
            let cx1 = cx0 + cell_w;
            self.rounded_rect(cx0, impact_y0, cx1, impact_y1, s(7.0), (0x0B, 0x06, 0x13), 0.92);
            self.rounded_outline(cx0, impact_y0, cx1, impact_y1, s(7.0), one, H_CARD_BDR, 1.0);
            self.text_center((cx0 + cx1) * 0.5, impact_y0 + s(13.0), k_lbl, ck_f, H_TEXT_MUTED);
            let vfit = self.fitted(v_lbl, cv_f, (cell_w - s(6.0)).max(s(24.0)));
            self.text_center((cx0 + cx1) * 0.5, impact_y0 + s(30.0), &vfit, cv_f, v_col);
        }

        // ---- CARD 2: AUTO HARDWARE PROFILE + Utility Row ----
        self.rounded_rect(rx_col0, hw_card_y0, rx_col1, hw_card_y1, s(11.0), H_PANEL, 1.0);
        self.rounded_outline(rx_col0, hw_card_y0, rx_col1, hw_card_y1, s(11.0), one, H_CARD_BDR, 1.0);
        self.text(ipx, hw_card_y0 + s(16.0), "AUTO HARDWARE PROFILE", (BODY_FACE, px(9.2), 700), H_GOLD);
        let hw_msg = match hw.vendor {
            GpuVendor::Nvidia => format!("Detected {}. Showing DLSS, Reflex & Ray Reconstruction; AMD-only options are hidden.", hw.gpu_name),
            GpuVendor::Amd => format!("Detected {}. Showing FSR 3.1/4, FSR FG & Anti-Lag 2; NVIDIA-only options are hidden.", hw.gpu_name),
            GpuVendor::Intel => format!("Detected {}. Showing XeSS and FSR controls automatically.", hw.gpu_name),
            GpuVendor::Other => format!("Detected {}. Showing universal DirectX 12 graphics options.", hw.gpu_name),
        };
        let hw_f = (BODY_FACE, px(10.4), 400);
        for (li, line) in self.wrap(&hw_msg, hw_f, ipw).iter().take(3).enumerate() {
            self.text(ipx, hw_card_y0 + s(34.0) + li as f32 * s(15.0), line, hw_f, H_TEXT_DESC);
        }

        let util_y = hw_card_y1 - s(13.0);
        self.fill(ipx, util_y - s(10.0), rx_col1 - s(15.0), util_y - s(10.0) + one, H_SUBBAR_BDR, 1.0);
        let mod_n = cfg.modified_setting_count(hw);
        let sc_txt = format!("Show changed ({mod_n})");
        let sc_f = (BODY_FACE, px(9.8), 600);
        let sc_w = self.width(&sc_txt, sc_f) + s(6.0);
        let sc_hov = !blocked && ui.hover_action == Some(Action::ToggleModifiedFilter);
        self.text(ipx, util_y, &sc_txt, sc_f, if ui.filter_modified_only { H_GOLD } else if sc_hov { WHITE } else { H_TEXT_MUTED });
        if !blocked {
            hits.push(HitRect { x0: ipx - s(2.0), y0: util_y - s(8.0), x1: ipx + sc_w, y1: util_y + s(8.0), action: Action::ToggleModifiedFilter, row_idx: None });
        }
        let rs_lbl = "Reset section";
        let rs_w = self.width(rs_lbl, sc_f) + s(6.0);
        let rs_hov = !blocked && ui.hover_action == Some(Action::ResetSection);
        self.text_right(rx_col1 - s(15.0), util_y, rs_lbl, sc_f, if rs_hov { WHITE } else { H_TEXT_MUTED });
        if !blocked {
            hits.push(HitRect { x0: rx_col1 - s(15.0) - rs_w, y0: util_y - s(8.0), x1: rx_col1 - s(12.0), y1: util_y + s(8.0), action: Action::ResetSection, row_idx: None });
        }

        // ---- BOTTOM QUICK BUTTONS ----
        let (rec_name, _) = recommended_preset_for_hw(hw);
        let rec_btn_lbl = format!("Reset to Recommended ({rec_name})");
        let nav_btn = if is_advanced {
            ("← Back to Graphics", Action::SelectSubTab(SettingsSubTab::Graphics))
        } else {
            ("Open Advanced Graphics →", Action::SelectSubTab(SettingsSubTab::Advanced))
        };
        let qbtns: [(String, Action); 2] = [
            (rec_btn_lbl, Action::ResetRecommendedPreset),
            (nav_btn.0.to_owned(), nav_btn.1),
        ];
        let qbf = (BODY_FACE, px(10.8), 700);
        for (i, (lbl, act)) in qbtns.into_iter().enumerate() {
            let by0 = bot_y0 + i as f32 * (bot_btn_h + bot_gap);
            let by1 = by0 + bot_btn_h;
            let hov = !blocked && ui.hover_action == Some(act);
            self.rounded_rect(rx_col0, by0, rx_col1, by1, s(8.0), if hov { (0x2D, 0x16, 0x3C) } else { (0x17, 0x0E, 0x26) }, 1.0);
            self.rounded_outline(rx_col0, by0, rx_col1, by1, s(8.0), one, if hov { H_PINK } else { H_CARD_BDR }, if hov { 0.65 } else { 1.0 });
            let fit = self.fitted(&lbl, qbf, (right_w - s(16.0)).max(s(80.0)));
            self.text_center((rx_col0 + rx_col1) * 0.5, (by0 + by1) * 0.5, &fit, qbf, if hov { WHITE } else { H_TEXT_DESC });
            if !blocked {
                hits.push(HitRect { x0: rx_col0, y0: by0, x1: rx_col1, y1: by1, action: act, row_idx: None });
            }
        }
    }

    // =========================================================================
    // PAGE 2: SHADERS — SOULFUL CIRCULAR RING STUDIO (ZERO CLI JARGON)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    fn paint_v2_shaders_page(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);
        let pad_x = s(26.0);
        let lx0 = x0 + pad_x;
        let lx1 = x1 - pad_x;
        let w = (lx1 - lx0).max(s(360.0));
        let sp = &ui.shader_prep;
        let running = sp.is_running();
        let warn = sp.is_warn_state();

        // Subtle atmospheric corner warmth
        self.fill_grad_y(x0, y0, x1, y1, (0x14, 0x0A, 0x22), H_BG, 1.0);

        // ---- 1. PAGE HEADER ----
        let hy = y0 + s(18.0);
        self.text(lx0, hy + s(10.0), "SHADERS", (HEAD_FACE, px(21.0), 700), WHITE);
        self.text(
            lx0,
            hy + s(32.0),
            "Pre-compiled GPU graphics pipelines so driving, interiors, and weather stay stutter-free.",
            (BODY_FACE, px(11.4), 400),
            H_TEXT_MUTED,
        );

        // ---- 2. HERO SHADER STUDIO CARD (Circular Progress Ring + Plain-English Actions) ----
        let hero_y0 = hy + s(50.0);
        let hero_h = s(204.0);
        let hero_y1 = hero_y0 + hero_h;
        self.rounded_rect_grad_h(lx0, hero_y0, lx1, hero_y1, s(14.0), (0x1C, 0x0F, 0x30), (0x11, 0x09, 0x1E), 0.96);
        self.rounded_outline(
            lx0,
            hero_y0,
            lx1,
            hero_y1,
            s(14.0),
            one,
            if running { H_PINK } else if warn { H_WARN_TXT } else { (0x4D, 0x29, 0x66) },
            0.72,
        );

        let ring_col_w = s(184.0).min(w * 0.30);
        let ring_cx = lx0 + s(16.0) + ring_col_w * 0.5;
        let ring_cy = (hero_y0 + hero_y1) * 0.5;
        let ring_r = (ring_col_w * 0.37).min(hero_h * 0.36).max(s(36.0));
        let ratio = if !running && !warn && (sp.has_pipelines_cache || sp.cached_estimate > 0) {
            1.0
        } else {
            sp.progress_ratio()
        };
        let pct_display = (ratio * 100.0).round().clamp(0.0, 100.0) as u32;
        let (rc0, rc1, rc2, pct_col, ring_lbl, ring_lbl_col) = if running {
            (H_GOLD, H_PINK, H_PINK_MID, WHITE, "WARMING", H_PINK_TXT)
        } else if sp.run_state == PrepRunState::Paused {
            (H_GOLD, H_CORAL, H_PINK, H_WARN_TXT, "PAUSED", H_WARN_TXT)
        } else if sp.run_state == PrepRunState::Failed {
            (H_AMD_TXT, H_CORAL, H_PINK, H_AMD_TXT, "ERROR", H_AMD_TXT)
        } else if warn {
            (H_GOLD, H_CORAL, H_PINK_MID, H_WARN_TXT, "RE-WARM", H_WARN_TXT)
        } else {
            (H_MINT, H_SKY, H_MINT, H_MINT, "READY", H_MINT)
        };
        self.draw_ring_gauge(ring_cx, ring_cy, ring_r, s(9.5).max(5.0), ratio, WHITE, rc0, rc1, rc2);
        let pct_str = format!("{pct_display}%");
        self.text_center(ring_cx, ring_cy - s(7.0), &pct_str, (HEAD_FACE, px(26.0), 700), pct_col);
        self.text_center(ring_cx, ring_cy + s(16.0), ring_lbl, (BODY_FACE, px(9.5), 700), ring_lbl_col);

        // Hero Right Content
        let info_x0 = lx0 + ring_col_w + s(32.0);
        let info_x1 = lx1 - s(22.0);
        let info_w = (info_x1 - info_x0).max(s(200.0));

        let (_, _, v_bg, v_bdr, v_fg) = vendor_badge_style(hw);
        let gpu_badge = compact_gpu_short(hw);
        let is_native = cfg.resolved_engine(hw).0 == crate::config::ResolvedEngine::NativeDx12;
        let cache_tag = if is_native { "NATIVE DX12 CACHE" } else { "CLASSIC CACHE" };
        let status_tag_owned = if running {
            format!("Elapsed {:02}:{:02}", sp.elapsed_secs / 60, sp.elapsed_secs % 60)
        } else if warn {
            "Re-warm recommended".to_owned()
        } else {
            "Up to date".to_owned()
        };
        let (st_bg, st_bdr, st_fg) = if running || warn {
            (H_WARN_BG, H_WARN_BDR, H_WARN_TXT)
        } else {
            (H_MINT_BG, H_MINT_BDR, H_MINT)
        };
        let bf = (BODY_FACE, px(9.4), 700);
        let bh = s(19.0);
        let mut bx = info_x0;
        let by = hero_y0 + s(22.0);
        for (txt, bg, bdr, fg) in [
            (gpu_badge.as_str(), v_bg, v_bdr, v_fg),
            (cache_tag, H_SKY_BG, H_SKY_BDR, H_SKY),
            (status_tag_owned.as_str(), st_bg, st_bdr, st_fg),
        ] {
            let bw = self.width(txt, bf) + s(14.0);
            if bx + bw > info_x1 {
                break;
            }
            self.rounded_rect(bx, by, bx + bw, by + bh, s(5.0), bg, 1.0);
            self.rounded_outline(bx, by, bx + bw, by + bh, s(5.0), one, bdr, 1.0);
            self.text_center(bx + bw * 0.5, by + bh * 0.5, txt, bf, fg);
            bx += bw + s(7.0);
        }

        let hero_title = if running {
            "Warming GPU Pipelines in Background"
        } else if sp.run_state == PrepRunState::Paused {
            "Shader Warmup Paused"
        } else if warn {
            "Warm Shaders Before Launching"
        } else {
            "Your Shaders Are Ready to Play"
        };
        let ht_fit = self.fitted(hero_title, (BODY_FACE, px(18.5), 700), info_w);
        self.text(info_x0, hero_y0 + s(60.0), &ht_fit, (BODY_FACE, px(18.5), 700), WHITE);

        let hero_desc = if running {
            "Compiling remaining exterior and reflection pipelines for your graphics driver. Safe to pause anytime — progress is saved automatically."
        } else if let Some(ref reason) = sp.rewarm_reason && warn {
            reason.as_str()
        } else if warn {
            "Warming your shader cache once removes stutter when driving into new neighborhoods or weather. Safe to pause and resume anytime."
        } else {
            "All core world, character, and ray-tracing shaders are cached for your current graphics driver. You only need to re-warm after a driver update."
        };
        let hd_f = (BODY_FACE, px(11.6), 400);
        for (li, line) in self.wrap(hero_desc, hd_f, info_w).iter().take(3).enumerate() {
            self.text(info_x0, hero_y0 + s(86.0) + li as f32 * s(17.5), line, hd_f, H_TEXT_DESC);
        }

        // Hero Action Buttons Row
        let act_h = s(36.0);
        let act_y1 = hero_y1 - s(20.0);
        let act_y0 = act_y1 - act_h;
        let act_mid = (act_y0 + act_y1) * 0.5;
        let ab_f = (BODY_FACE, px(11.6), 700);
        if running {
            let pw = s(188.0);
            let hov = !blocked && ui.hover_action == Some(Action::PauseShaderPrep);
            self.rounded_rect(info_x0, act_y0, info_x0 + pw, act_y1, s(9.0), if hov { H_CARD_HOV } else { H_RECESS_BG }, 1.0);
            self.rounded_outline(info_x0, act_y0, info_x0 + pw, act_y1, s(9.0), one, H_WARN_TXT, 0.85);
            self.text_center(info_x0 + pw * 0.5, act_mid, "Pause & Save Progress", ab_f, H_WARN_TXT);
            if !blocked {
                hits.push(HitRect { x0: info_x0, y0: act_y0, x1: info_x0 + pw, y1: act_y1, action: Action::PauseShaderPrep, row_idx: None });
            }
        } else {
            let primary_lbl = match sp.run_state {
                PrepRunState::Paused => "RESUME WARMUP",
                _ => "WARM SHADERS",
            };
            let pw = (self.width(primary_lbl, ab_f) + s(38.0)).max(s(148.0));
            let hov = !blocked && ui.hover_action == Some(Action::StartShaderPrep);
            self.rounded_glow(info_x0, act_y0, info_x0 + pw, act_y1, s(9.0), s(8.0), H_PINK_MID, if hov { 0.42 } else { 0.28 });
            let (c0, c1) = if hov { (H_PINK_TXT, H_GOLD) } else { (H_PINK, (0xFF, 0x8A, 0x65)) };
            self.rounded_rect_grad_h(info_x0, act_y0, info_x0 + pw, act_y1, s(9.0), c0, c1, 1.0);
            self.text_center(info_x0 + pw * 0.5, act_mid, primary_lbl, ab_f, H_INK);
            if !blocked {
                hits.push(HitRect { x0: info_x0, y0: act_y0, x1: info_x0 + pw, y1: act_y1, action: Action::StartShaderPrep, row_idx: None });
            }

            let mut gx = info_x0 + pw + s(10.0);
            for (lbl, act) in [
                ("Clear & Rebuild", Action::OpenShaderCacheModal),
                ("Open Folder", Action::OpenShadersFolder),
            ] {
                let gw = self.width(lbl, ab_f) + s(28.0);
                if gx + gw > info_x1 + s(4.0) {
                    break;
                }
                let ghov = !blocked && ui.hover_action == Some(act);
                self.rounded_rect(gx, act_y0, gx + gw, act_y1, s(9.0), if ghov { H_CARD_HOV } else { (0x1B, 0x10, 0x2E) }, 1.0);
                self.rounded_outline(gx, act_y0, gx + gw, act_y1, s(9.0), one, if ghov { H_PINK } else { H_CARD_BDR }, 1.0);
                self.text_center(gx + gw * 0.5, act_mid, lbl, (BODY_FACE, px(11.2), 600), if ghov { WHITE } else { H_TEXT_DESC });
                if !blocked {
                    hits.push(HitRect { x0: gx, y0: act_y0, x1: gx + gw, y1: act_y1, action: act, row_idx: None });
                }
                gx += gw + s(8.0);
            }
        }

        // ---- 3. BOTTOM TWO-COLUMN STUDIO DETAIL ----
        let grid_y0 = hero_y1 + s(16.0);
        let grid_y1 = (y1 - s(16.0)).max(grid_y0 + s(190.0));
        let col_gap = s(16.0);
        let left_cw = (w - col_gap) * 0.53;
        let lc_x0 = lx0;
        let lc_x1 = lc_x0 + left_cw;
        let rc_x0 = lc_x1 + col_gap;
        let rc_x1 = lx1;

        // LEFT CARD: SHADER PIPELINE STATUS
        self.h_card(lc_x0, grid_y0, lc_x1, grid_y1, s(13.0), one);
        let lp = lc_x0 + s(18.0);
        let lp_x1 = lc_x1 - s(18.0);
        self.text(lp, grid_y0 + s(20.0), "SHADER PIPELINE STATUS", (BODY_FACE, px(10.2), 700), H_PINK_TXT);

        let cached_n = sp.done.max(sp.cached_estimate);
        let step1_val = if cached_n > 0 {
            format!("{} verified", fmt_commas(cached_n))
        } else if ui.setup_report.shader_dxil_count > 0 {
            format!("{} modules ready", ui.setup_report.shader_dxil_count)
        } else {
            "Ready to scan".to_owned()
        };
        let step1_done = cached_n > 0 || ui.setup_report.shader_dxil_count > 0;

        let step2_val = if running && sp.total > 0 {
            format!("{} / {}", fmt_commas(sp.done), fmt_commas(sp.total))
        } else if sp.pipelines > 0 {
            format!("{} warmed", fmt_commas(sp.pipelines))
        } else if sp.has_pipelines_cache && !warn {
            "Warmed & ready".to_owned()
        } else {
            "Pending warmup".to_owned()
        };
        let step2_done = !running && !warn && (sp.has_pipelines_cache || sp.pipelines > 0 || cached_n > 0);

        let step1_sub = if cfg.cache_shaders_mb > 0 {
            format!("Native DX12 shader library built from your game install ({} MB on disk).", cfg.cache_shaders_mb)
        } else {
            "Native DX12 shader library built directly from your game install.".to_owned()
        };
        let step2_sub = format!(
            "Compiled specifically for your {} driver ({} worker threads). Safe to pause anytime.",
            compact_gpu_short(hw),
            cfg.effective_preload_threads(hw)
        );

        let step_h = s(64.0);
        let step_gap = s(10.0);
        let mut sy = grid_y0 + s(38.0);
        for (num, done, title, val, sub) in [
            ("1", step1_done, "1. Game Shader Library", step1_val, step1_sub),
            ("2", step2_done, "2. GPU Driver Pipeline Cache", step2_val, step2_sub),
        ] {
            if sy + step_h > grid_y1 - s(36.0) {
                break;
            }
            self.rounded_rect(lp, sy, lp_x1, sy + step_h, s(10.0), (0x0B, 0x06, 0x13), 0.78);
            self.rounded_outline(lp, sy, lp_x1, sy + step_h, s(10.0), one, H_CARD_BDR, 1.0);

            let sq = s(26.0);
            let sq_x0 = lp + s(12.0);
            let sq_y0 = sy + s(12.0);
            let (sbg, sbdr, sfg) = if done {
                (H_MINT_BG, H_MINT_BDR, H_MINT)
            } else {
                (H_BADGE_BG, H_PINK, H_PINK_TXT)
            };
            self.rounded_rect(sq_x0, sq_y0, sq_x0 + sq, sq_y0 + sq, s(7.0), sbg, 1.0);
            self.rounded_outline(sq_x0, sq_y0, sq_x0 + sq, sq_y0 + sq, s(7.0), one, sbdr, 0.8);
            if done {
                self.draw_check_mark(sq_x0 + sq * 0.5, sq_y0 + sq * 0.5, s(12.0), sfg);
            } else {
                self.text_center(sq_x0 + sq * 0.5, sq_y0 + sq * 0.5, num, (BODY_FACE, px(11.0), 700), sfg);
            }

            let tx = sq_x0 + sq + s(12.0);
            let vf = (BODY_FACE, px(10.8), 700);
            let vw_s = self.width(&val, vf);
            self.text_right(lp_x1 - s(12.0), sy + s(21.0), &val, vf, if done { H_MINT } else { H_PINK_TXT });
            let tf = (BODY_FACE, px(12.0), 700);
            let tfit = self.fitted(title, tf, ((lp_x1 - s(18.0) - vw_s) - tx).max(s(60.0)));
            self.text(tx, sy + s(21.0), &tfit, tf, WHITE);

            let sf = (BODY_FACE, px(10.4), 400);
            for (li, line) in self.wrap(&sub, sf, (lp_x1 - tx - s(12.0)).max(s(80.0))).iter().take(2).enumerate() {
                self.text(tx, sy + s(39.0) + li as f32 * s(13.5), line, sf, H_TEXT_MUTED);
            }
            sy += step_h + step_gap;
        }

        let foot_y = grid_y1 - s(18.0);
        self.fill(lp, foot_y - s(13.0), lp_x1, foot_y - s(13.0) + one, H_SUBBAR_BDR, 1.0);
        let ff = (BODY_FACE, px(10.2), 500);
        self.text(lp, foot_y, "Streaming cache: Protected", ff, H_TEXT_MUTED);
        self.text_right(lp_x1, foot_y, "Resume journal: Active", ff, H_MINT);

        // RIGHT CARD: WARMUP COVERAGE
        self.h_card(rc_x0, grid_y0, rc_x1, grid_y1, s(13.0), one);
        let rp = rc_x0 + s(18.0);
        let rp_x1 = rc_x1 - s(18.0);
        self.text(rp, grid_y0 + s(20.0), "WARMUP COVERAGE", (BODY_FACE, px(10.2), 700), H_PINK_TXT);
        self.text(rp, grid_y0 + s(37.0), "Pick how thoroughly to pre-compile before launching.", (BODY_FACE, px(10.4), 400), H_TEXT_MUTED);

        let opts: [(PrepareModeChoice, &str, bool, &str, &str); 3] = [
            (PrepareModeChoice::Fast, "Quick Warmup", false, "~1–2 min", "Core gameplay, UI, and common street materials."),
            (PrepareModeChoice::Balanced, "Recommended", true, "~4–7 min", "Downtown, interiors, weather & ray tracing."),
            (PrepareModeChoice::Full, "Complete World", false, "~10–18 min", "Every discovered map region for zero hitches."),
        ];
        let avail_oh = (grid_y1 - (grid_y0 + s(52.0)) - s(14.0)).max(s(120.0));
        let ogap = s(8.0);
        let oh = ((avail_oh - ogap * 2.0) / 3.0).clamp(s(44.0), s(60.0));
        let mut oy = grid_y0 + s(52.0);
        for (mode, title, is_best, eta, desc) in opts {
            let active = sp.mode == mode;
            let act = Action::SelectPrepareMode(mode);
            let hov = !blocked && !running && !active && ui.hover_action == Some(act);
            if active {
                self.rounded_rect_grad_h(rp, oy, rp_x1, oy + oh, s(10.0), (0x3D, 0x16, 0x3A), (0x1A, 0x0F, 0x2B), 1.0);
                self.rounded_outline(rp, oy, rp_x1, oy + oh, s(10.0), one, H_PINK_RIM, 0.72);
            } else {
                self.rounded_rect(rp, oy, rp_x1, oy + oh, s(10.0), if hov { H_CARD_HOV } else { (0x0B, 0x06, 0x13) }, 0.80);
                self.rounded_outline(rp, oy, rp_x1, oy + oh, s(10.0), one, if hov { H_PINK } else { H_CARD_BDR }, if hov { 0.55 } else { 1.0 });
            }

            let ef = (BODY_FACE, px(10.8), 700);
            let ew_s = self.width(eta, ef);
            self.text_right(rp_x1 - s(12.0), oy + oh * 0.5, eta, ef, H_GOLD);

            let tf = (BODY_FACE, px(11.8), 700);
            let tw = self.width(title, tf);
            self.text(rp + s(13.0), oy + oh * 0.34, title, tf, WHITE);
            if is_best {
                let bf_s = (BODY_FACE, px(8.4), 700);
                let bw = self.width("BEST", bf_s) + s(9.0);
                let bh_s = s(14.0);
                let bx0 = rp + s(13.0) + tw + s(7.0);
                let by0 = oy + oh * 0.34 - bh_s * 0.5;
                if bx0 + bw < rp_x1 - ew_s - s(18.0) {
                    self.rounded_rect(bx0, by0, bx0 + bw, by0 + bh_s, s(3.5), H_MINT_BG, 1.0);
                    self.text_center(bx0 + bw * 0.5, oy + oh * 0.34, "BEST", bf_s, H_MINT);
                }
            }
            let droom = (rp_x1 - rp - ew_s - s(32.0)).max(s(80.0));
            let dfit = self.fitted(desc, (BODY_FACE, px(10.2), 400), droom);
            self.text(rp + s(13.0), oy + oh * 0.69, &dfit, (BODY_FACE, px(10.2), 400), if active { H_TEXT_DESC } else { H_TEXT_MUTED });

            if !blocked && !running {
                hits.push(HitRect { x0: rp, y0: oy, x1: rp_x1, y1: oy + oh, action: act, row_idx: None });
            }
            oy += oh + ogap;
        }
    }

    // =========================================================================
    // PAGE 3: SAVES (Matches HTML Redesign)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    fn paint_v2_saves_page(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);
        let pad = s(24.0);
        let lx0 = x0 + pad;
        let lx1 = x1 - pad;
        let mut cy = y0 + s(18.0);

        self.text(lx0, cy + s(10.0), "Save Manager & Automatic Backups", (BODY_FACE, px(18.5), 700), WHITE);
        let (xml_ok, xml_note) = match cfg.xml_clock_status {
            (Some(d), Some(l)) if d >= 60 && l >= 120 => (true, format!("settings.xml OK ({d}/{l})")),
            (Some(d), Some(l)) => (false, format!("Old settings.xml ({d}/{l}) — click Verify XML")),
            _ => (true, "settings.xml auto-managed".to_owned()),
        };
        let sub_txt = format!("Profile 7952987A  ·  {} save file(s) detected  ·  {xml_note}", cfg.save_file_count);
        self.text(lx0, cy + s(34.0), &sub_txt, (BODY_FACE, px(12.0), 400), if xml_ok { H_TEXT_MUTED } else { AMBER });

        let bh = s(34.0);
        let by0 = cy + s(4.0);
        let bf = (BODY_FACE, px(12.0), 600);
        let top_btns: [(&str, Action, bool); 4] = [
            ("Backup Now", Action::BackupSavesNow, true),
            ("Auto-Find Saves", Action::SnatchSavesAuto, false),
            ("Export ZIP", Action::ExportSavesZip, false),
            ("Verify XML", Action::VerifySettingsXml, false),
        ];
        let mut bx1 = lx1;
        for &(lbl, act, primary) in top_btns.iter().rev() {
            let bw = self.width(lbl, bf) + s(26.0);
            let bx0 = bx1 - bw;
            let hov = !blocked && ui.hover_action == Some(act);
            if primary {
                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(8.0), if hov { PINK_HOVER } else { PINK }, 1.0);
                self.text_center((bx0 + bx1) * 0.5, by0 + bh * 0.5, lbl, (BODY_FACE, px(12.0), 700), SELECT_INK);
            } else {
                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(8.0), if hov { H_CARD_HOV } else { (0x20, 0x15, 0x30) }, 1.0);
                self.rounded_outline(bx0, by0, bx1, by0 + bh, s(8.0), one, if hov { H_PRESET_HOV } else { (0x3B, 0x26, 0x54) }, 1.0);
                self.text_center((bx0 + bx1) * 0.5, by0 + bh * 0.5, lbl, bf, WHITE);
            }
            if !blocked {
                hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: act, row_idx: None });
            }
            bx1 = bx0 - s(8.0);
        }
        cy += s(54.0);

        let foot_strip_h = s(46.0);
        let list_y1 = (y1 - s(16.0) - foot_strip_h - s(12.0)).max(cy + s(120.0));
        self.h_card(lx0, cy, lx1, list_y1, s(12.0), one);

        if cfg.save_backups.is_empty() {
            self.text_center((lx0 + lx1) * 0.5, (cy + list_y1) * 0.5 - s(10.0), "No save backups yet.", (BODY_FACE, px(14.0), 600), WHITE);
            self.text_center((lx0 + lx1) * 0.5, (cy + list_y1) * 0.5 + s(14.0), "Click Backup Now above to create a timestamped snapshot of your progress.", (BODY_FACE, px(12.0), 400), H_TEXT_MUTED);
        } else {
            let row_h = s(60.0);
            let mut ry = cy + s(4.0);
            for (idx, b) in cfg.save_backups.iter().enumerate() {
                if ry + row_h > list_y1 - s(4.0) {
                    break;
                }
                if idx > 0 {
                    self.fill(lx0 + s(16.0), ry, lx1 - s(16.0), ry + one, H_SUBBAR_BDR, 1.0);
                }
                let rmid = ry + row_h * 0.5;
                let lfit = self.fitted(&b.label, (BODY_FACE, px(13.5), 600), (lx1 - lx0) - s(160.0));
                self.text(lx0 + s(18.0), rmid - s(10.0), &lfit, (BODY_FACE, px(13.5), 600), WHITE);
                self.text(lx0 + s(18.0), rmid + s(11.0), "Saved in Hurricane\\save-backups\\ · restores cleanly without touching settings.ini", (BODY_FACE, px(11.5), 400), H_TEXT_MUTED);

                let act = Action::RestoreBackupIndex(idx);
                let rhov = !blocked && ui.hover_action == Some(act);
                let rbw = s(92.0);
                let rbh = s(30.0);
                let rbx1 = lx1 - s(18.0);
                let rbx0 = rbx1 - rbw;
                let rby0 = rmid - rbh * 0.5;
                self.rounded_rect(rbx0, rby0, rbx1, rby0 + rbh, s(7.0), if rhov { (0x32, 0x1E, 0x4D) } else { H_BADGE_BG }, 1.0);
                self.rounded_outline(rbx0, rby0, rbx1, rby0 + rbh, s(7.0), one, (0x4D, 0x2A, 0x6E), 1.0);
                self.text_center((rbx0 + rbx1) * 0.5, rmid, "Restore", (BODY_FACE, px(12.0), 600), PEACH);
                if !blocked {
                    hits.push(HitRect { x0: rbx0, y0: rby0, x1: rbx1, y1: rby0 + rbh, action: act, row_idx: None });
                }
                ry += row_h;
            }
        }

        let sy0 = list_y1 + s(12.0);
        self.h_card(lx0, sy0, lx1, sy0 + foot_strip_h, s(10.0), one);
        let smid = sy0 + foot_strip_h * 0.5;
        self.text(lx0 + s(16.0), smid, "Updating Hurricane never overwrites data\\7952987A\\saves\\.", (BODY_FACE, px(12.0), 400), LILAC);
        let u_btns = [
            ("Import Folder...", Action::ImportSavesFolder),
            ("Open Saves Folder", Action::OpenSavesFolder),
        ];
        let mut ux1 = lx1 - s(12.0);
        for &(lbl, act) in u_btns.iter().rev() {
            let uw = self.width(lbl, bf) + s(24.0);
            let ux0 = ux1 - uw;
            let uh = s(30.0);
            let uy0 = smid - uh * 0.5;
            let hov = !blocked && ui.hover_action == Some(act);
            self.rounded_rect(ux0, uy0, ux1, uy0 + uh, s(7.0), if hov { H_CARD_HOV } else { (0x18, 0x10, 0x26) }, 1.0);
            self.rounded_outline(ux0, uy0, ux1, uy0 + uh, s(7.0), one, if hov { H_PRESET_HOV } else { H_INPUT_BDR }, 1.0);
            self.text_center((ux0 + ux1) * 0.5, smid, lbl, bf, BODY_TEXT);
            if !blocked {
                hits.push(HitRect { x0: ux0, y0: uy0, x1: ux1, y1: uy0 + uh, action: act, row_idx: None });
            }
            ux1 = ux0 - s(8.0);
        }
    }

    // =========================================================================
    // PAGE 5: SYSTEM (Health / Runtimes / Updates & Logs)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    fn paint_v2_system_page(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        cfg: &LauncherConfig,
        hw: &HardwareInfo,
        ui: &UiState,
        k: f32,
        blocked: bool,
        hits: &mut Vec<HitRect>,
    ) {
        let s = |v: f32| v * k;
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);
        let pad = s(20.0);
        let lx0 = x0 + pad;
        let rx1 = x1 - pad;
        let cy1 = y1 - s(14.0);

        // Clean Rounded Sub-Tab Pill Bar (`PC SETUP & HEALTH`, `RUNTIMES`, `UPDATES & LOGS`)
        let tab_y0 = y0 + s(14.0);
        let tab_h = s(30.0);
        let tab_f = (BODY_FACE, px(10.8), 700);
        let mut tx = lx0;
        for sub in SystemSubTab::ALL {
            let lbl = sub.label().to_ascii_uppercase();
            let tw = self.width(&lbl, tab_f) + s(24.0);
            let active = ui.system_sub_tab == sub;
            let act = Action::SelectSystemSubTab(sub);
            let hov = !active && !blocked && ui.hover_action == Some(act);
            if active {
                self.rounded_rect_grad_h(tx, tab_y0, tx + tw, tab_y0 + tab_h, s(7.0), H_PINK, H_PINK_DEEP, 1.0);
                self.rounded_outline(tx, tab_y0, tx + tw, tab_y0 + tab_h, s(7.0), one, H_PINK_RIM, 0.8);
            } else {
                self.rounded_rect(tx, tab_y0, tx + tw, tab_y0 + tab_h, s(7.0), if hov { H_CARD_HOV } else { H_PANEL }, 1.0);
                self.rounded_outline(tx, tab_y0, tx + tw, tab_y0 + tab_h, s(7.0), one, if hov { H_PRESET_HOV } else { H_CARD_BDR }, 1.0);
            }
            self.text_center(tx + tw * 0.5, tab_y0 + tab_h * 0.5, &lbl, tab_f, if active || hov { WHITE } else { H_TEXT_MUTED });
            if !blocked {
                hits.push(HitRect { x0: tx, y0: tab_y0, x1: tx + tw, y1: tab_y0 + tab_h, action: act, row_idx: None });
            }
            tx += tw + s(8.0);
        }
        let cy0 = tab_y0 + tab_h + s(14.0);

        match ui.system_sub_tab {
            SystemSubTab::Health => {
                let (lvl, ok_n, tot_n) = ui.setup_report.overall_summary(cfg, hw, ui.heap_status);
                let title = match lvl {
                    crate::setup::CheckLevel::Ok => "Ready to play",
                    crate::setup::CheckLevel::Warn => "Ready with warnings",
                    crate::setup::CheckLevel::Fix => "Action needed before launch",
                    crate::setup::CheckLevel::Checking => "Scanning PC setup...",
                };
                self.text(lx0, cy0 + s(10.0), title, (BODY_FACE, px(19.0), 700), WHITE);
                let sub = format!("{ok_n}/{tot_n} PC setup checks passed. Preparing shaders once removes traversal stutter in new areas.");
                self.text(lx0, cy0 + s(34.0), &sub, (BODY_FACE, px(12.0), 400), H_TEXT_MUTED);

                let rb_w = s(118.0);
                let rb_h = s(34.0);
                let rb_x0 = rx1 - rb_w;
                let rb_y0 = cy0 + s(4.0);
                let rb_hov = !blocked && ui.hover_action == Some(Action::RescanPcSetup);
                self.rounded_rect(rb_x0, rb_y0, rx1, rb_y0 + rb_h, s(8.0), if rb_hov { (0x27, 0x18, 0x3B) } else { (0x1B, 0x11, 0x29) }, 1.0);
                self.rounded_outline(rb_x0, rb_y0, rx1, rb_y0 + rb_h, s(8.0), one, if rb_hov { H_PRESET_HOV } else { (0x3B, 0x26, 0x54) }, 1.0);
                self.text_center((rb_x0 + rx1) * 0.5, rb_y0 + rb_h * 0.5, "Recheck all", (BODY_FACE, px(12.0), 600), WHITE);
                if !blocked {
                    hits.push(HitRect { x0: rb_x0, y0: rb_y0, x1: rx1, y1: rb_y0 + rb_h, action: Action::RescanPcSetup, row_idx: None });
                }

                // 5-Column Hardware Spec Bar Card
                let spec_y0 = cy0 + s(52.0);
                let spec_h = s(58.0);
                self.h_card(lx0, spec_y0, rx1, spec_y0 + spec_h, s(12.0), one);
                let drv = ui.setup_report.driver_version.as_deref().unwrap_or("Detected");
                let specs = [
                    ("Graphics", compact_gpu_short(hw)),
                    ("VRAM", format!("{:.0} GB", hw.vram_gb().round())),
                    ("Driver", drv.to_owned()),
                    ("CPU / RAM", format!("{}T · {} GB", hw.cpu_threads, hw.ram_gb)),
                    ("Display", format!("{}×{}", hw.monitor_w, hw.monitor_h)),
                ];
                let col_w = (rx1 - lx0 - s(32.0)) / 5.0;
                for (i, (k_lbl, v_lbl)) in specs.iter().enumerate() {
                    let sx = lx0 + s(16.0) + i as f32 * col_w;
                    self.text(sx, spec_y0 + s(19.0), k_lbl, (BODY_FACE, px(11.0), 400), DIM);
                    let vfit = self.fitted(v_lbl, (BODY_FACE, px(12.8), 700), col_w - s(10.0));
                    self.text(sx, spec_y0 + s(40.0), &vfit, (BODY_FACE, px(12.8), 700), WHITE);
                }

                // Bottom Split: Divided Checklist Card (left) + Need help? Card (right 300px)
                let body_y0 = spec_y0 + spec_h + s(14.0);
                let help_w = s(300.0);
                let help_x0 = rx1 - help_w;
                let list_x1 = help_x0 - s(16.0);
                self.h_card(lx0, body_y0, list_x1, cy1, s(12.0), one);

                let setup_rows = build_setup_rows(cfg, hw, ui.heap_status, &ui.setup_report);
                let row_h = s(48.0);
                let inner_y0 = body_y0 + s(6.0);
                let inner_y1 = cy1 - s(6.0);
                let max_vis = (((inner_y1 - inner_y0) / row_h).floor() as usize).max(1);
                let max_scroll = setup_rows.len().saturating_sub(max_vis);
                let scroll = ui.list_scroll.min(max_scroll);
                self.list_max_scroll = max_scroll;
                self.list_visible_rows = max_vis;

                let mut ry = inner_y0;
                for (vis_i, row) in setup_rows.iter().skip(scroll).take(max_vis).enumerate() {
                    if ry + row_h > inner_y1 + 2.0 {
                        break;
                    }
                    if vis_i > 0 {
                        self.fill(lx0 + s(16.0), ry, list_x1 - s(16.0), ry + one, H_SUBBAR_BDR, 1.0);
                    }
                    if let RowKind::HealthCheck { status, badge, value, action } = &row.kind {
                        let click_act = action.as_ref().map(|(_, a)| *a).unwrap_or(Action::OpenSetupGuide(row.id));
                        let hov = !blocked && ui.hover_action == Some(click_act);
                        let rmid = ry + row_h * 0.5;
                        if hov {
                            self.rounded_rect(lx0 + s(6.0), ry + s(2.0), list_x1 - s(6.0), ry + row_h - s(2.0), s(8.0), H_ROW_HOV_BG, 0.55);
                        }
                        let sq = s(26.0);
                        let sq_x0 = lx0 + s(16.0);
                        let sq_y0 = rmid - sq * 0.5;
                        let (s_bg, s_bdr, s_fg) = match status {
                            crate::setup::CheckLevel::Ok => (MINT_BG, H_MINT_BDR, MINT),
                            crate::setup::CheckLevel::Warn => (AMBER_BG, (0x54, 0x3D, 0x1E), AMBER),
                            crate::setup::CheckLevel::Fix => (WARN_BG, (0x54, 0x24, 0x3B), WARN_RED),
                            crate::setup::CheckLevel::Checking => (PILL_BG, H_CARD_BDR, LILAC),
                        };
                        self.rounded_rect(sq_x0, sq_y0, sq_x0 + sq, sq_y0 + sq, s(6.0), s_bg, 1.0);
                        self.rounded_outline(sq_x0, sq_y0, sq_x0 + sq, sq_y0 + sq, s(6.0), one, s_bdr, 1.0);
                        match status {
                            crate::setup::CheckLevel::Ok => self.draw_check_mark(sq_x0 + sq * 0.5, rmid, s(13.0), s_fg),
                            crate::setup::CheckLevel::Warn => self.text_center(sq_x0 + sq * 0.5, rmid, "!", (BODY_FACE, px(12.5), 800), s_fg),
                            crate::setup::CheckLevel::Fix => self.text_center(sq_x0 + sq * 0.5, rmid, "×", (BODY_FACE, px(13.5), 800), s_fg),
                            crate::setup::CheckLevel::Checking => self.text_center(sq_x0 + sq * 0.5, rmid, "…", (BODY_FACE, px(11.5), 700), s_fg),
                        }

                        let right_lbl = action.as_ref().map(|(b, _)| b.as_str()).unwrap_or(badge.as_str());
                        let rf = (BODY_FACE, px(11.5), 600);
                        let bw = (self.width(right_lbl, rf) + s(22.0)).max(s(64.0));
                        let bx1 = list_x1 - s(16.0) - if max_scroll > 0 { s(8.0) } else { 0.0 };
                        let bx0 = bx1 - bw;
                        let bh = s(28.0);
                        let by0 = rmid - bh * 0.5;
                        let is_fix = action.is_some();
                        self.rounded_rect(bx0, by0, bx1, by0 + bh, s(7.0), if is_fix { H_BADGE_BG } else { (0x20, 0x15, 0x30) }, 1.0);
                        self.rounded_outline(bx0, by0, bx1, by0 + bh, s(7.0), one, if is_fix { PINK } else { (0x3B, 0x26, 0x54) }, if is_fix { 0.72 } else { 1.0 });
                        self.text_center((bx0 + bx1) * 0.5, rmid, right_lbl, rf, if is_fix { PEACH } else { BODY_TEXT });

                        let tx = sq_x0 + sq + s(13.0);
                        let troom = (bx0 - tx - s(12.0)).max(s(80.0));
                        let lfit = self.fitted(&row.label, (BODY_FACE, px(13.0), 600), troom);
                        let vfit = self.fitted(value, (BODY_FACE, px(11.2), 400), troom);
                        self.text(tx, rmid - s(8.5), &lfit, (BODY_FACE, px(13.0), 600), WHITE);
                        self.text(tx, rmid + s(9.5), &vfit, (BODY_FACE, px(11.2), 400), H_TEXT_MUTED);

                        if !blocked {
                            hits.push(HitRect { x0: lx0 + s(6.0), y0: ry, x1: list_x1 - s(6.0), y1: ry + row_h, action: click_act, row_idx: None });
                        }
                    }
                    ry += row_h;
                }

                if max_scroll > 0 {
                    let sb_x0 = list_x1 - s(9.0);
                    let sb_x1 = list_x1 - s(3.5);
                    self.rounded_rect(sb_x0, inner_y0, sb_x1, inner_y1, s(2.7), (0x16, 0x0E, 0x22), 0.9);
                    let frac = (max_vis as f32 / setup_rows.len().max(1) as f32).clamp(0.22, 0.85);
                    let th = ((inner_y1 - inner_y0) * frac).max(s(24.0));
                    let pos = scroll as f32 / max_scroll as f32;
                    let ty = inner_y0 + pos * ((inner_y1 - inner_y0) - th);
                    self.rounded_rect(sb_x0, ty, sb_x1, ty + th, s(2.7), (0x4E, 0x2F, 0x6F), 0.9);
                }

                // Right "Need help?" Card (clean — no Fluxer/Discord button!)
                self.h_card(help_x0, body_y0, rx1, cy1, s(12.0), one);
                self.text(help_x0 + s(16.0), body_y0 + s(24.0), "Need help?", (BODY_FACE, px(14.2), 700), WHITE);
                let hlines = self.wrap(
                    "Run automatic install repair, inspect your latest play.log, or reset shader caches cleanly.",
                    (BODY_FACE, px(11.8), 400),
                    help_w - s(32.0),
                );
                let mut hy = body_y0 + s(48.0);
                for line in hlines.iter().take(3) {
                    self.text(help_x0 + s(16.0), hy, line, (BODY_FACE, px(11.8), 400), H_TEXT_MUTED);
                    hy += s(17.5);
                }
                hy += s(10.0);
                let help_btns: [(&str, Action, u8); 4] = [
                    ("Run Local Auto-Repair", Action::RunAutoRepair, 1),
                    ("Open Latest play.log", Action::ViewPlayLog, 0),
                    ("Open Hurricane Folder", Action::OpenRoot, 0),
                    ("Reset Shader Cache", Action::OpenShaderCacheModal, 2),
                ];
                let hbh = s(34.0);
                for (lbl, act, tone) in help_btns {
                    if hy + hbh > cy1 - s(10.0) {
                        break;
                    }
                    let hov = !blocked && ui.hover_action == Some(act);
                    let (bg, bdr, fg) = match tone {
                        1 => (if hov { (0x32, 0x1E, 0x4D) } else { H_BADGE_BG }, (0x4D, 0x2A, 0x6E), PEACH),
                        2 => (if hov { (0x33, 0x18, 0x2B) } else { (0x25, 0x12, 0x20) }, (0x54, 0x24, 0x3B), WARN_RED),
                        _ => (if hov { (0x23, 0x17, 0x38) } else { (0x18, 0x10, 0x26) }, H_INPUT_BDR, BODY_TEXT),
                    };
                    self.rounded_rect(help_x0 + s(16.0), hy, rx1 - s(16.0), hy + hbh, s(8.0), bg, 1.0);
                    self.rounded_outline(help_x0 + s(16.0), hy, rx1 - s(16.0), hy + hbh, s(8.0), one, bdr, 1.0);
                    self.text_center((help_x0 + rx1) * 0.5, hy + hbh * 0.5, lbl, (BODY_FACE, px(12.0), 600), fg);
                    if !blocked {
                        hits.push(HitRect { x0: help_x0 + s(16.0), y0: hy, x1: rx1 - s(16.0), y1: hy + hbh, action: act, row_idx: None });
                    }
                    hy += hbh + s(8.0);
                }
            }

            SystemSubTab::Runtimes => {
                self.text(lx0, cy0 + s(10.0), "Upscaler & Engine Runtimes", (BODY_FACE, px(18.5), 700), WHITE);
                self.text(lx0, cy0 + s(34.0), "Verified local runtime DLLs inside Hurricane\\bin\\ — refreshed automatically by the updater.", (BODY_FACE, px(12.0), 400), H_TEXT_MUTED);

                let bin = cfg.root_dir.join("bin");
                let has_fsr = bin.join("amd_fidelityfx_loader_dx12.dll").is_file() || bin.join("fsr").join("amd_fidelityfx_loader_dx12.dll").is_file();
                let has_xess = bin.join("xess").join("libxess.dll").is_file();
                let has_sdl = bin.join("SDL3.dll").is_file();
                let has_sl = (bin.join("dlss").join("nvngx_dlss.dll").is_file() || bin.join("nvngx_dlss.dll").is_file())
                    && (bin.join("sl.interposer.dll").is_file() || bin.join("streamline").join("sl.interposer.dll").is_file());

                let mut cards: Vec<(&str, &str, bool)> = Vec::new();
                if hw.vendor != GpuVendor::Amd {
                    cards.push(("NVIDIA DLSS & Streamline", "nvngx_dlss.dll + sl.interposer.dll · Preset M & MFG", has_sl));
                }
                cards.push(("AMD FidelityFX FSR 3.1 / 4", "amd_fidelityfx_loader_dx12.dll · Upscaler + Frame Gen", has_fsr));
                cards.push(("Intel XeSS 2.0 / XeFG", "bin\\xess\\libxess.dll + libxess_fg.dll", has_xess));
                cards.push(("SDL3 Controller Runtime", "SDL3.dll · Native DualSense, DualShock & Xbox HID", has_sdl));
                if hw.vendor == GpuVendor::Amd {
                    cards.push(("AMD Radeon Anti-Lag 2", "bin\\amd_ags_x64.dll / Anti-Lag 2 SDK", ui.setup_report.amd_antilag2_dll));
                }

                let gap = s(12.0);
                let cw = (rx1 - lx0 - gap) * 0.5;
                let ch = s(82.0);
                let start_y = cy0 + s(56.0);
                for (i, (title, sub, ok)) in cards.iter().enumerate() {
                    let col = i % 2;
                    let row = i / 2;
                    let cx0 = lx0 + col as f32 * (cw + gap);
                    let cx1 = cx0 + cw;
                    let ry0 = start_y + row as f32 * (ch + gap);
                    self.h_card(cx0, ry0, cx1, ry0 + ch, s(12.0), one);
                    let b_lbl = if *ok { "Verified" } else { "Missing" };
                    let bf = (BODY_FACE, px(11.5), 600);
                    let bw = self.width(b_lbl, bf) + s(20.0);
                    let bx1 = cx1 - s(16.0);
                    let bx0 = bx1 - bw;
                    let bh = s(26.0);
                    let by0 = ry0 + (ch - bh) * 0.5;
                    self.rounded_rect(bx0, by0, bx1, by0 + bh, s(6.0), if *ok { MINT_BG } else { AMBER_BG }, 1.0);
                    self.rounded_outline(bx0, by0, bx1, by0 + bh, s(6.0), one, if *ok { H_MINT_BDR } else { (0x54, 0x3D, 0x1E) }, 1.0);
                    self.text_center((bx0 + bx1) * 0.5, ry0 + ch * 0.5, b_lbl, bf, if *ok { MINT } else { AMBER });

                    let troom = (bx0 - cx0 - s(28.0)).max(s(80.0));
                    let tfit = self.fitted(title, (BODY_FACE, px(13.8), 600), troom);
                    let sfit = self.fitted(sub, (BODY_FACE, px(11.5), 400), troom);
                    self.text(cx0 + s(16.0), ry0 + ch * 0.36, &tfit, (BODY_FACE, px(13.8), 600), WHITE);
                    self.text(cx0 + s(16.0), ry0 + ch * 0.68, &sfit, (BODY_FACE, px(11.5), 400), H_TEXT_MUTED);
                }
            }

            SystemSubTab::Updates => {
                self.text(lx0, cy0 + s(10.0), "Updates, Builds & Drag-and-Drop Updater", (BODY_FACE, px(18.5), 700), WHITE);
                self.text(lx0, cy0 + s(34.0), "Drop any Hurricane .zip directly onto this window to update cleanly (stale shaders auto-cleaned).", (BODY_FACE, px(12.0), 400), H_TEXT_MUTED);

                let bf = (BODY_FACE, px(12.0), 700);
                let bh = s(34.0);
                let by0 = cy0 + s(4.0);
                let (upd_lbl, upd_act) = match &ui.update_state {
                    crate::updater::UpdateState::Available(r) => (format!("Install {}", r.tag), Action::InstallUpdate),
                    _ => ("Check GitHub".to_owned(), Action::CheckUpdates),
                };
                let imp_w = self.width("Import Update .ZIP", bf) + s(26.0);
                let imp_x0 = rx1 - imp_w;
                let imp_hov = !blocked && ui.hover_action == Some(Action::ImportBuildFile);
                self.rounded_rect(imp_x0, by0, rx1, by0 + bh, s(8.0), if imp_hov { PINK_HOVER } else { PINK }, 1.0);
                self.text_center((imp_x0 + rx1) * 0.5, by0 + bh * 0.5, "Import Update .ZIP", bf, SELECT_INK);
                if !blocked {
                    hits.push(HitRect { x0: imp_x0, y0: by0, x1: rx1, y1: by0 + bh, action: Action::ImportBuildFile, row_idx: None });
                }

                let chk_w = self.width(&upd_lbl, bf) + s(26.0);
                let chk_x1 = imp_x0 - s(8.0);
                let chk_x0 = chk_x1 - chk_w;
                let chk_hov = !blocked && ui.hover_action == Some(upd_act);
                self.rounded_rect(chk_x0, by0, chk_x1, by0 + bh, s(8.0), if chk_hov { H_CARD_HOV } else { (0x20, 0x15, 0x30) }, 1.0);
                self.rounded_outline(chk_x0, by0, chk_x1, by0 + bh, s(8.0), one, if chk_hov { PINK } else { (0x3B, 0x26, 0x54) }, 1.0);
                self.text_center((chk_x0 + chk_x1) * 0.5, by0 + bh * 0.5, &upd_lbl, bf, WHITE);
                if !blocked {
                    hits.push(HitRect { x0: chk_x0, y0: by0, x1: chk_x1, y1: by0 + bh, action: upd_act, row_idx: None });
                }

                let card_y0 = cy0 + s(56.0);
                let card_y1 = cy1 - s(50.0);
                self.h_card(lx0, card_y0, rx1, card_y1, s(12.0), one);
                let row_h = s(60.0);
                let mut ry = card_y0 + s(6.0);

                self.text(lx0 + s(18.0), ry + s(20.0), BUILD_TAG, (BODY_FACE, px(14.0), 700), WHITE);
                let bw_tag = self.width(BUILD_TAG, (BODY_FACE, px(14.0), 700));
                self.text(lx0 + s(18.0) + bw_tag + s(10.0), ry + s(20.0), "Active", (BODY_FACE, px(11.5), 700), MINT);
                let arch_subtitle = format!(
                    "ThinLTO {} · Native DX12 Core · Unified F9 & F10 · Offline Shader Pre-Loader",
                    crate::hw::cpu_arch_label()
                );
                self.text(lx0 + s(18.0), ry + s(40.0), &arch_subtitle, (BODY_FACE, px(11.6), 400), H_TEXT_MUTED);
                ry += row_h;

                for b in cfg.archived_builds.iter().filter(|b| !b.is_active).take(5) {
                    if ry + row_h > card_y1 - s(4.0) {
                        break;
                    }
                    self.fill(lx0 + s(16.0), ry, rx1 - s(16.0), ry + one, H_SUBBAR_BDR, 1.0);
                    let rmid = ry + row_h * 0.5;
                    self.text(lx0 + s(18.0), rmid - s(9.0), &b.label, (BODY_FACE, px(13.5), 600), LILAC);
                    let mb = format!("{:.1} MB · Archived backup", b.size_bytes as f64 / (1024.0 * 1024.0));
                    self.text(lx0 + s(18.0), rmid + s(11.0), &mb, (BODY_FACE, px(11.5), 400), DIM);
                    let sw_w = s(88.0);
                    let sw_h = s(30.0);
                    let sw_x1 = rx1 - s(16.0);
                    let sw_x0 = sw_x1 - sw_w;
                    let sw_y0 = rmid - sw_h * 0.5;
                    let act = Action::OpenPicker(RowId::SelectArchivedBuild, 0);
                    let hov = !blocked && ui.hover_action == Some(act);
                    self.rounded_rect(sw_x0, sw_y0, sw_x1, sw_y0 + sw_h, s(7.0), if hov { H_CARD_HOV } else { (0x20, 0x15, 0x30) }, 1.0);
                    self.rounded_outline(sw_x0, sw_y0, sw_x1, sw_y0 + sw_h, s(7.0), one, if hov { PINK } else { (0x3B, 0x26, 0x54) }, 1.0);
                    self.text_center((sw_x0 + sw_x1) * 0.5, rmid, "Switch", (BODY_FACE, px(12.0), 600), BODY_TEXT);
                    if !blocked {
                        hits.push(HitRect { x0: sw_x0, y0: sw_y0, x1: sw_x1, y1: sw_y0 + sw_h, action: act, row_idx: None });
                    }
                    ry += row_h;
                }

                let by_bot = card_y1 + s(12.0);
                let btns = [
                    ("View Latest play.log", Action::ViewPlayLog),
                    ("Open Hurricane Folder", Action::OpenRoot),
                ];
                let mut bx = lx0;
                for (lbl, act) in btns {
                    let bw = self.width(lbl, (BODY_FACE, px(12.0), 600)) + s(26.0);
                    let hov = !blocked && ui.hover_action == Some(act);
                    self.rounded_rect(bx, by_bot, bx + bw, by_bot + s(34.0), s(8.0), if hov { H_CARD_HOV } else { H_CARD_TOP }, 1.0);
                    self.rounded_outline(bx, by_bot, bx + bw, by_bot + s(34.0), s(8.0), one, if hov { PINK } else { H_CARD_BDR }, 1.0);
                    self.text_center(bx + bw * 0.5, by_bot + s(17.0), lbl, (BODY_FACE, px(12.0), 600), BODY_TEXT);
                    if !blocked {
                        hits.push(HitRect { x0: bx, y0: by_bot, x1: bx + bw, y1: by_bot + s(34.0), action: act, row_idx: None });
                    }
                    bx += bw + s(10.0);
                }
            }
        }
    }
}
