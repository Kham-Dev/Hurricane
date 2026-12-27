//! Hurricane Launcher v2 — Native Win32 HURRICANE | VICE Studio UI.
//!
//! Matched 1:1 to the approved obsidian-plum & slanted Vice-Rose studio design:
//! - Original 5-petal Hurricane swirl icon + bold `HURRICANE | VICE` wordmark
//! - Slanted `-10°` primary nav (`SETTINGS · SHADERS · SAVES · MODS · SYSTEM`) + `GitHub`
//! - Full-width pink-underline sub-tab bar with live `Find a setting...` & GPU chip
//! - Dynamic GPU preset headline + 5 slanted `-9°` preset cards (`Max FPS`, `Performance`, `Balanced`, `Quality`, `Custom`)
//! - Spacious `50px` borderless rows with `246px` `‹ Value ›` tick-dot steppers & `46×25px` switches
//! - Clean floating right-hand Inspector (`VRAM` card + Context/Preset card + `Show changed` / `Reset section`)
//! - Integrated offline Shader Pre-Loader (`bin\larp-hurricane.exe prepare-shaders`)
//! - Quick maintenance tools inside `Settings -> Advanced` + clean slanted `▶ PLAY` footer.

use super::*;
use crate::config::{GraphicsMode, GraphicsPreset, LauncherConfig};
use crate::hw::{GpuVendor, HardwareInfo};
use crate::shaders::{PrepRunState, PrepareModeChoice, fmt_commas};

// Exact HURRICANE | VICE palette tokens matched to the approved HTML redesign
const H_TOPBAR_TOP: Rgb = (0x11, 0x09, 0x1B);
const H_TOPBAR_BOT: Rgb = (0x0D, 0x07, 0x15);
const H_TOPBAR_BDR: Rgb = (0x26, 0x18, 0x38);
const H_SUBBAR_BG: Rgb = (0x0E, 0x08, 0x17);
const H_SUBBAR_BDR: Rgb = (0x22, 0x15, 0x33);
const H_FOOTER_TOP: Rgb = (0x10, 0x08, 0x1A);
const H_FOOTER_BOT: Rgb = (0x0A, 0x05, 0x10);
const H_FOOTER_BDR: Rgb = (0x29, 0x1B, 0x3C);

const H_CARD_TOP: Rgb = (0x17, 0x0F, 0x23);
const H_CARD_BOT: Rgb = (0x13, 0x0B, 0x1D);
const H_CARD_BDR: Rgb = (0x2B, 0x1D, 0x3E);
const H_CARD_HOV: Rgb = (0x21, 0x15, 0x33);
const H_RECESS_BG: Rgb = (0x0F, 0x09, 0x18);
const H_INPUT_BG: Rgb = (0x14, 0x0C, 0x1F);
const H_INPUT_BDR: Rgb = (0x2D, 0x1E, 0x42);
const H_INPUT_HOV: Rgb = (0x56, 0x32, 0x74);
const H_PRESET_TOP: Rgb = (0x1A, 0x11, 0x28);
const H_PRESET_BOT: Rgb = (0x14, 0x0C, 0x1F);
const H_PRESET_BDR: Rgb = (0x2E, 0x1F, 0x44);
const H_PRESET_HOV: Rgb = (0x6B, 0x3A, 0x82);

const H_ROSE_ACT_R: Rgb = (0xD6, 0x33, 0x84);
const H_ROSE_PRESET_R: Rgb = (0xC7, 0x33, 0x7F);
const H_ROSE_SW_R: Rgb = (0xD9, 0x38, 0x87);
const H_TEXT_ROW: Rgb = (0xE8, 0xDF, 0xF2);
const H_TEXT_MUTED: Rgb = (0x9E, 0x8A, 0xB5);
const H_TICK_OFF: Rgb = (0x36, 0x24, 0x4F);
const H_ROW_SEL_BDR: Rgb = (0x5C, 0x2B, 0x70);
const H_ROW_HOV_BG: Rgb = (0x22, 0x15, 0x33);
const H_ROW_HOV_BDR: Rgb = (0x2E, 0x1F, 0x42);

const H_BADGE_BG: Rgb = (0x24, 0x16, 0x38);
const H_BADGE_BDR: Rgb = (0x43, 0x26, 0x63);
const H_MINT_BDR: Rgb = (0x1E, 0x47, 0x39);
const H_SKY: Rgb = (0x38, 0xBD, 0xF8);
const H_SKY_BG: Rgb = (0x10, 0x22, 0x32);
const H_WARN_BG: Rgb = (0x2D, 0x20, 0x0E);
const H_WARN_TXT: Rgb = (0xFB, 0xBF, 0x24);
const H_AMD_BG: Rgb = (0x2E, 0x13, 0x1A);
const H_AMD_TXT: Rgb = (0xFF, 0x8C, 0x8C);
const H_VIOLET_BG: Rgb = (0x1D, 0x14, 0x34);
const H_VIOLET_TXT: Rgb = (0xD6, 0xC5, 0xFF);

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

fn recommended_preset_for_hw(hw: &HardwareInfo) -> (&'static str, GraphicsPreset) {
    let vram = hw.vram_gb();
    if vram >= 18.0 {
        ("Quality", GraphicsPreset::High)
    } else if vram >= 11.0 {
        ("Balanced", GraphicsPreset::Medium)
    } else {
        ("Performance", GraphicsPreset::Low)
    }
}

fn preset_short_name(p: GraphicsPreset) -> &'static str {
    match p {
        GraphicsPreset::Potato => "Max FPS",
        GraphicsPreset::Low => "Performance",
        GraphicsPreset::Medium => "Balanced",
        GraphicsPreset::High => "Quality",
        GraphicsPreset::Ultra => "PS5 Pro",
        GraphicsPreset::Custom => "Custom",
    }
}

fn preset_description(p: GraphicsPreset) -> &'static str {
    match p {
        GraphicsPreset::Potato => "Low graphics tier on Series S baseline — maximum headroom on 8 GB GPUs & handhelds while keeping safe console reflections & RT.",
        GraphicsPreset::Low => "Medium graphics tier on Series S baseline — drops heavy shadow/mirror/tessellation passes to Medium with 1.0× LOD and safe console reflections.",
        GraphicsPreset::Medium => "Authentic Xbox Series X console standard — full level-4 water & volumetrics, safe console reflections, 1.0× LOD, and fast streaming.",
        GraphicsPreset::High => "Enhanced High PC tier on Series X — 1.5× draw/grass LOD and 1024×512 water reflections while keeping level-4 water/volumetrics & safe reflections.",
        GraphicsPreset::Ultra => "PS5 Pro detail profile on Series X — Ultra RT BVH, full-detail reflections, RT moving/distant shadows, Ultra character/vehicle textures, and VRS off at 100% density.",
        GraphicsPreset::Custom => "Custom mix of in-game F10 and launcher settings. Pick any preset card above to return to a curated tier.",
    }
}

fn preset_tier_label(p: GraphicsPreset) -> &'static str {
    match p {
        GraphicsPreset::Potato => "Low (Series S)",
        GraphicsPreset::Low => "Medium (Series S)",
        GraphicsPreset::Medium => "Xbox Series X Standard",
        GraphicsPreset::High => "High PC (Series X)",
        GraphicsPreset::Ultra => "PS5 Pro (Series X)",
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
            let mut items = vec![SettingItem::Group("IMAGE QUALITY & UPSCALING")];

            // Upscaler
            let upsc_keys: &[&str] = if is_nv { &["dlss", "fsr", "xess", "off"] } else { &["fsr", "xess", "off"] };
            let upsc_val = match cfg.upscaler.as_str() {
                "dlss" if is_nv => "DLSS",
                "fsr" => if is_amd { "FSR 4 / 3.1" } else { "FSR 3.1" },
                "xess" => "Intel XeSS",
                _ => "Off (TAAU)",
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
                    "Renders internally at a lower resolution and reconstructs crisp native detail. DLSS is recommended on RTX cards; FSR 3.1 & XeSS are also available."
                } else {
                    "Renders internally at a lower resolution and reconstructs crisp native detail. FSR 4 / 3.1 is recommended on AMD GPUs (NVIDIA options hidden automatically)."
                }
                .into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: if is_nv { "DLSS".into() } else { "FSR 4 / 3.1".into() },
            }));

            // Upscaler Quality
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
                title: "Upscaling mode".into(),
                badge: None,
                modified: cfg.upscaler_mode != "quality",
                widget: ControlWidget::Stepper {
                    value: q_val.into(),
                    index: opt_index(&cfg.upscaler_mode, q_keys),
                    count: q_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Internal render resolution before upscaling (100% Native AA down to 33% Ultra Performance). Quality (67%) is the sweet spot for sharp detail and high FPS.".into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: "Quality".into(),
            }));

            // Frame Generation (NV 2x-6x, MVFG/Auto 2x-6x on any GPU, FSR Off/2x)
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
                format!("{} FG", cfg.frame_generation.to_ascii_uppercase())
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FrameGeneration,
                title: "Frame generation".into(),
                badge: if is_mvfg || (is_auto_fg && is_amd && !matches!(cfg.frame_generation.as_str(), "off" | "2x")) {
                    Some(("MVFG 6x".into(), H_AMD_BG, H_AMD_TXT))
                } else {
                    is_amd.then(|| ("AMD 2x".into(), H_AMD_BG, H_AMD_TXT))
                },
                modified: !cfg.frame_generation.eq_ignore_ascii_case("2x"),
                widget: ControlWidget::Stepper {
                    value: fg_val,
                    index: opt_index(&cfg.frame_generation, fg_keys),
                    count: fg_keys.len(),
                    has_picker: true,
                },
                insp_desc: if is_mvfg {
                    "Generates 1 to 5 intermediate frames (2x–6x) on any GPU using Hurricane's built-in MVFG motion-vector frame generator (no external DLLs required)."
                } else if is_auto_fg && !is_nv {
                    "Auto mode uses AMD FSR 3.1 at 2x and Hurricane's built-in MVFG at 3x–6x (no external DLLs required)."
                } else if is_nv {
                    "Generates smooth intermediate frames between real rendered frames. RTX 40 supports 2x; RTX 50 supports 2x–6x Multi Frame Gen. Works cleanly with Hurricane's FG-aware FPS cap."
                } else {
                    "Generates smooth intermediate frames with AMD FSR 3.1 Frame Gen (Off / 2x). Switch Frame generator to Auto or MVFG for 3x–6x on AMD."
                }
                .into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: "2X FG".into(),
            }));

            // Frame Generator Backend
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
                "mvfg" => "MVFG (2x–6x)",
                "auto" if is_nv => "Auto (DLSS)",
                "auto" => "Auto (FSR 2x / MVFG 3x–6x)",
                _ => "FSR 3.1 FG",
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FrameGenerator,
                title: "Frame generator".into(),
                badge: None,
                modified: (is_nv && cfg.frame_generator != "dlss") || (!is_nv && cfg.frame_generator != "fsr"),
                widget: ControlWidget::Stepper {
                    value: fgb_val.into(),
                    index: opt_index(&cfg.frame_generator, fgb_keys),
                    count: fgb_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Chooses which frame-generation engine runs when Frame Generation is enabled. Never forces an incompatible vendor backend.".into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: if is_nv { "DLSS FG".into() } else { "FSR 3.1 FG".into() },
            }));

            // Vendor-specific RT / Latency rows
            if is_nv {
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::RayReconstruction,
                    title: "Ray Reconstruction".into(),
                    badge: Some(("Beta".into(), H_BADGE_BG, PEACH)),
                    modified: cfg.ray_reconstruction,
                    widget: ControlWidget::Toggle(cfg.ray_reconstruction),
                    insp_desc: "NVIDIA DLSS Ray Reconstruction denoiser (Preset E default) for reflections and RT lighting. Active on Native DX12 & Classic Core; requires RTX GPU + nvngx_dlssd.dll.".into(),
                    sync_badge: "Beta",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "Off".into(),
                }));
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::FrameWarp,
                    title: "Reflex 2 Frame Warp".into(),
                    badge: Some(("Classic".into(), H_BADGE_BG, PEACH)),
                    modified: cfg.frame_warp,
                    widget: ControlWidget::Toggle(cfg.frame_warp),
                    insp_desc: "Reprojects camera frames using latest mouse/stick input right before present to cut latency (works alongside DLSS Frame Generation on RTX 40/50). Active on Classic Core; harmlessly ignored on Native DX12.".into(),
                    sync_badge: "Classic",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "Off".into(),
                }));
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
                    insp_desc: "Minimizes render-queue latency so mouse and controller inputs respond faster, especially with Frame Generation enabled. Boost keeps GPU clocks up in lighter scenes.".into(),
                    sync_badge: "Live in F10",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "On + Boost".into(),
                }));
            } else if is_amd {
                items.push(SettingItem::Row(SettingRowSpec {
                    id: RowId::AntiLag2,
                    title: "AMD Radeon Anti-Lag 2".into(),
                    badge: None,
                    modified: !cfg.amd_anti_lag2,
                    widget: ControlWidget::Toggle(cfg.amd_anti_lag2),
                    insp_desc: "Driver-level frame pacing & latency reduction for Radeon GPUs, especially smooth with FSR Frame Generation.".into(),
                    sync_badge: "AMD Native",
                    storage: "settings.ini + AMD flag",
                    applies: "Next Launch",
                    default_label: "On".into(),
                }));
            }

            items.push(SettingItem::Group("DETAIL & POST-PROCESSING"));

            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::AdaptiveVrs,
                title: "Adaptive VRS (Tier 2)".into(),
                badge: Some(("RTX / RDNA".into(), H_SKY_BG, H_SKY)),
                modified: cfg.adaptive_vrs,
                widget: ControlWidget::Toggle(cfg.adaptive_vrs),
                insp_desc: "Dynamically lowers shading rate on low-contrast background tiles while keeping HUD, characters, and sharp edges at full 1×1 rate. Works on both NVIDIA RTX and AMD RDNA 2/3/4 with zero shader rebuilds.".into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: "Off".into(),
            }));

            let t_keys = &["full", "1 level down", "2 levels down"];
            let t_val = match cfg.texture_detail.as_str() {
                "1 level down" => "High (-1 mip)",
                "2 levels down" => "Medium (-2 mip)",
                _ => "Full",
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::TextureDetail,
                title: "Texture detail".into(),
                badge: None,
                modified: cfg.texture_detail != "full",
                widget: ControlWidget::Stepper {
                    value: t_val.into(),
                    index: opt_index(&cfg.texture_detail, t_keys),
                    count: t_keys.len(),
                    has_picker: false,
                },
                insp_desc: "Limits maximum streamed texture mip level. Keep at Full on 16–24 GB cards; drop 1 level on 8–12 GB GPUs to save 35–60% texture VRAM cleanly.".into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: "Full".into(),
            }));

            let sh_keys = &["off", "0.1", "0.2", "0.3", "0.5", "0.7", "1"];
            let sh_val = if cfg.upscaler_sharpening == "off" {
                "Off".to_owned()
            } else {
                cfg.upscaler_sharpening.clone()
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::UpscalerSharpening,
                title: "Sharpness".into(),
                badge: None,
                modified: cfg.upscaler_sharpening != "0.2",
                widget: ControlWidget::Stepper {
                    value: sh_val,
                    index: opt_index(&cfg.upscaler_sharpening, sh_keys),
                    count: sh_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Post-upscale sharpening strength (Off to 1.0, default 0.2). Drives built-in FSR RCAS in Native DX12 and CAS / RCAS / NIS in Classic Core.".into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: "0.2".into(),
            }));

            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FastSimulation,
                title: "Fast simulation".into(),
                badge: Some(("CPU Boost".into(), H_SKY_BG, H_SKY)),
                modified: !cfg.fast_simulation,
                widget: ControlWidget::Toggle(cfg.fast_simulation),
                insp_desc: "Throttles distant and off-screen pedestrians, traffic, parked cars, objects, and sound to dramatically reduce CPU bottlenecks in busy streets. Nearby, aimed-at, and fighting entities stay at full rate.".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "On".into(),
            }));

            let tree_keys = &["1x", "2x", "3x", "4x", "5x", "6x", "7x", "8x", "9x", "10x"];
            let tree_lbl = if cfg.tree_lod_scale.eq_ignore_ascii_case("1x") {
                "1x (Default)".to_owned()
            } else {
                cfg.tree_lod_scale.clone()
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::TreeLodScale,
                title: "Tree LOD distance".into(),
                badge: None,
                modified: !cfg.tree_lod_scale.eq_ignore_ascii_case("1x"),
                widget: ControlWidget::Stepper {
                    value: tree_lbl,
                    index: opt_index(&cfg.tree_lod_scale, tree_keys),
                    count: tree_keys.len(),
                    has_picker: true,
                },
                insp_desc: "Keeps full 3D tree models farther out (up to 500 m) before flat billboards stand in for them. Default 1x keeps original distances; higher values use more GPU.".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "1x (Default)".into(),
            }));

            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::FullReflections,
                title: "Full-detail reflections".into(),
                badge: None,
                modified: cfg.full_reflections,
                widget: ControlWidget::Toggle(cfg.full_reflections),
                insp_desc: "Traces car-paint reflections at full internal resolution instead of half resolution (oversized 4K/ultrawide dispatches are split automatically).".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));

            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::ShadowSmoothing,
                title: "Smooth lamp shadows".into(),
                badge: Some(("49-tap".into(), H_SKY_BG, H_SKY)),
                modified: cfg.shadow_smoothing,
                widget: ControlWidget::Toggle(cfg.shadow_smoothing),
                insp_desc: "Replaces the grainy 3-pixel dither pattern on ray-traced local lamp shadows above Low with a smoother 49-tap plane-aware filter (~0.2 FPS impact).".into(),
                sync_badge: "Next Launch",
                storage: "settings.ini [picture]",
                applies: "Next Launch",
                default_label: "Off".into(),
            }));

            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::DepthOfField,
                title: "Depth of field".into(),
                badge: Some(("Re-warms".into(), H_BADGE_BG, PEACH)),
                modified: !cfg.depth_of_field,
                widget: ControlWidget::Toggle(cfg.depth_of_field),
                insp_desc: "Cinematic background blur in gameplay and cutscenes. Because DoF is baked at shader translation time, toggling it updates your shader cache signature.".into(),
                sync_badge: "Shader-baked",
                storage: "settings.ini [picture]",
                applies: "Next Launch (Shader Cache)",
                default_label: "On".into(),
            }));

            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::MotionBlur,
                title: "Motion blur".into(),
                badge: None,
                modified: !cfg.motion_blur,
                widget: ControlWidget::Toggle(cfg.motion_blur),
                insp_desc: "Controls the title's camera and high-speed driving motion blur. Applies live without invalidating shaders.".into(),
                sync_badge: "Live in F10",
                storage: "settings.ini [picture]",
                applies: "Instant (Live in F10)",
                default_label: "On".into(),
            }));

            let weather_keys = &["varied", "fix", "off"];
            let weather_val = match cfg.weather_mode.as_str() {
                "fix" => "Seasonal Fix",
                "off" => "Game Default",
                _ => "Varied (Recommended)",
            };
            items.push(SettingItem::Row(SettingRowSpec {
                id: RowId::WeatherMode,
                title: "Dynamic weather".into(),
                badge: if cfg.weather_mode == "varied" {
                    Some(("Varied".into(), H_SKY_BG, H_SKY))
                } else {
                    None
                },
                modified: cfg.weather_mode != "varied",
                widget: ControlWidget::Stepper {
                    value: weather_val.into(),
                    index: opt_index(&cfg.weather_mode, weather_keys),
                    count: weather_keys.len(),
                    has_picker: false,
                },
                insp_desc: "Varied Weather runs dynamic sun, overcast, rain, and storm cycles timed on the in-game clock (missions keep their own weather). Seasonal Fix restores standard chapter progression; Game Default leaves weather untouched.".into(),
                sync_badge: "Next Launch",
                storage: "hurricane.ini",
                applies: "Next Launch",
                default_label: "Varied (Recommended)".into(),
            }));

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
                    title: "Weather variance".into(),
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

            items
        }

        SettingsSubTab::Display => {
            let res_choices = crate::config::resolution_choices(hw);
            let res_idx = res_choices
                .iter()
                .position(|r| r.eq_ignore_ascii_case(&cfg.resolution))
                .unwrap_or(0);
            let fps_keys = &["default", "240", "165", "144", "120", "90", "60", "40", "30"];
            let fps_val = if cfg.frame_rate == "default" {
                "Unlimited".to_owned()
            } else {
                format!("{} FPS", cfg.frame_rate)
            };
            let dm_keys = &["borderless", "windowed"];
            let hud_s_keys = &["default", "75%", "100%", "125%", "150%", "200%"];
            let hud_s_val = if cfg.hud_scale == "default" { "Auto" } else { cfg.hud_scale.as_str() };
            let exp_keys = &["default", "10", "12", "14", "15", "16", "18", "20", "22", "25"];
            let exp_val = match cfg.exposure.as_str() {
                "default" => "Default (15)".to_owned(),
                other => other.to_owned(),
            };

            let (resolved_eng, engine_note) = cfg.resolved_engine(hw);
            let eng_idx = match cfg.engine_mode {
                crate::config::EngineMode::Auto => 0,
                crate::config::EngineMode::NativeDx12 => 1,
                crate::config::EngineMode::Classic => 2,
            };
            let eng_label = match (cfg.engine_mode, resolved_eng) {
                (crate::config::EngineMode::Auto, crate::config::ResolvedEngine::NativeDx12) => "Auto (Native DX12)",
                (crate::config::EngineMode::Auto, crate::config::ResolvedEngine::Classic) => "Auto (Classic)",
                (crate::config::EngineMode::NativeDx12, crate::config::ResolvedEngine::NativeDx12) => "Native DX12",
                (crate::config::EngineMode::NativeDx12, crate::config::ResolvedEngine::Classic) => "Native DX12 (Unsupported)",
                (crate::config::EngineMode::Classic, _) => "Classic Core",
            };
            let eng_badge = match resolved_eng {
                crate::config::ResolvedEngine::NativeDx12 => Some(("Native DX12".into(), MINT_BG, MINT)),
                crate::config::ResolvedEngine::Classic if engine_note.is_some() => {
                    Some(("Classic Fallback".into(), H_WARN_BG, H_WARN_TXT))
                }
                crate::config::ResolvedEngine::Classic => Some(("Classic Core".into(), H_BADGE_BG, LILAC)),
            };
            let eng_desc = match (resolved_eng, engine_note) {
                (crate::config::ResolvedEngine::NativeDx12, Some(note)) => format!(
                    "{note}. Includes AMD FSR 3.1/4 Super Resolution, AMD FSR Frame Generation, and Intel XeSS."
                ),
                (_, Some(reason)) => format!(
                    "Currently using Classic Core ({reason}). Native DX12 Core runs native PC D3D12 shaders directly for higher FPS and smoother frame pacing."
                ),
                _ => "Native DX12 Core runs native PC D3D12 shaders directly (built automatically on your PC on PLAY) for significantly higher FPS and smoother frame pacing. Classic Core remains available anytime in 1 click.".into(),
            };
            let eng_default_label = if hw.native_dx12.supported { "Auto (Native DX12)" } else { "Auto (Classic Core)" };

            vec![
                SettingItem::Group("ENGINE & MONITOR"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::EngineMode,
                    title: "Render engine".into(),
                    badge: eng_badge,
                    modified: cfg.engine_mode != crate::config::EngineMode::Auto,
                    widget: ControlWidget::Stepper {
                        value: eng_label.into(),
                        index: eng_idx,
                        count: 3,
                        has_picker: true,
                    },
                    insp_desc: eng_desc,
                    sync_badge: "Hurricane v2",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: eng_default_label.into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::Resolution,
                    title: "Resolution".into(),
                    badge: Some(("Auto UW".into(), H_BADGE_BG, PEACH)),
                    modified: cfg.resolution != "default" && !cfg.resolution.eq_ignore_ascii_case(&hw.monitor_res_str()),
                    widget: ControlWidget::Stepper {
                        value: cfg.resolution_display_label(hw),
                        index: res_idx,
                        count: res_choices.len().max(1),
                        has_picker: true,
                    },
                    insp_desc: "Output back-buffer resolution. Picking 21:9 or 32:9 (e.g. 3440×1440) enables native Ultrawide automatically with zero frame-warping or minimap conflicts.".into(),
                    sync_badge: "Auto Ultrawide",
                    storage: "settings.ini [picture]",
                    applies: "Next Launch",
                    default_label: format!("Native ({})", hw.monitor_res_str().replace('x', "×")),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::DisplayMode,
                    title: "Window mode".into(),
                    badge: None,
                    modified: cfg.display_mode != "borderless",
                    widget: ControlWidget::Stepper {
                        value: if cfg.display_mode == "windowed" { "Windowed" } else { "Borderless" }.into(),
                        index: opt_index(&cfg.display_mode, dm_keys),
                        count: dm_keys.len(),
                        has_picker: true,
                    },
                    insp_desc: "Borderless uses DXGI Independent Flip for fast Alt+Tab, VRR/G-SYNC, and F10 overlay. Press Alt+Enter anytime in-game to toggle.".into(),
                    sync_badge: "Live in F10",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Alt+Enter / F10)",
                    default_label: "Borderless".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::FrameRate,
                    title: "Display FPS cap".into(),
                    badge: None,
                    modified: cfg.frame_rate != "default",
                    widget: ControlWidget::Stepper {
                        value: fps_val,
                        index: opt_index(&cfg.frame_rate, fps_keys),
                        count: fps_keys.len(),
                        has_picker: true,
                    },
                    insp_desc: "Starts Unlimited. Optional display FPS cap (30–240 FPS) that accounts for 2x–6x Frame Generation automatically and never breaks game speed.".into(),
                    sync_badge: "FG-Aware",
                    storage: "settings.ini [picture]",
                    applies: "Instant (Live in F10)",
                    default_label: "Unlimited".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::Hdr,
                    title: "HDR10 output".into(),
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
                SettingItem::Group("ENGINE STREAMING & THREADING"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::PreloadThreads,
                    title: "Shader preload threads".into(),
                    badge: is_amd.then(|| ("AMD Safe".into(), H_AMD_BG, H_AMD_TXT)),
                    modified: cfg.preload_threads != "medium",
                    widget: ControlWidget::Stepper {
                        value: th_val.into(),
                        index: opt_index(&cfg.preload_threads, th_keys),
                        count: th_keys.len(),
                        has_picker: true,
                    },
                    insp_desc: "Controls CPU concurrency for startup shader warmup and the offline Shader Pre-Loader. Auto enforces safe caps on AMD RDNA drivers.".into(),
                    sync_badge: "Pre-Loader",
                    storage: "hurricane.ini -> --jobs",
                    applies: "Next Launch / Pre-Load",
                    default_label: "Auto (Safe)".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::KeptMips,
                    title: "Texture mip cache budget".into(),
                    badge: None,
                    modified: cfg.kept_mips_override != "auto",
                    widget: ControlWidget::Stepper {
                        value: mip_val.into(),
                        index: opt_index(&cfg.kept_mips_override, mip_keys),
                        count: mip_keys.len(),
                        has_picker: false,
                    },
                    insp_desc: "VRAM pool reserved for recently streamed texture mips. Auto dynamically scales to your GPU's DXGI budget.".into(),
                    sync_badge: "VRAM-Aware",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Auto (VRAM)".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::FgDrivingPause,
                    title: "Pause FG on high-speed blur".into(),
                    badge: None,
                    modified: cfg.fg_driving_pause,
                    widget: ControlWidget::Toggle(cfg.fg_driving_pause),
                    insp_desc: "Optional guard that suspends Frame Generation during extreme high-speed driving whips. Leave Off for continuous FG smoothness.".into(),
                    sync_badge: "Optional",
                    storage: "hurricane.ini",
                    applies: "Next Launch",
                    default_label: "Off".into(),
                }),
                SettingItem::Group("TOOLS & MAINTENANCE"),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::SetupGameFiles,
                    title: "Open Hurricane folder".into(),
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
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::SetupDriver,
                    title: "View latest play.log".into(),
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
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::SetupShaders,
                    title: "Prepare shaders offline".into(),
                    badge: None,
                    modified: false,
                    widget: ControlWidget::ActionButton {
                        label: "Open Shaders".into(),
                        action: Action::SelectTab(Tab::Shaders),
                        danger: false,
                    },
                    insp_desc: "Jumps to the Offline Shader Pre-Loader to pre-compile shaders & pipelines before launching.".into(),
                    sync_badge: "Pre-Loader",
                    storage: "cache\\",
                    applies: "Immediate",
                    default_label: "—".into(),
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::ResetConsoleDefaults,
                    title: "Reset console defaults".into(),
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
                }),
                SettingItem::Row(SettingRowSpec {
                    id: RowId::ClearCache,
                    title: "Clear shader cache".into(),
                    badge: None,
                    modified: false,
                    widget: ControlWidget::ActionButton {
                        label: "Clear Cache".into(),
                        action: Action::OpenShaderCacheModal,
                        danger: true,
                    },
                    insp_desc: "Opens the safe Shader Cache reset dialog to clear translated shader caches (never deletes cache\\dstorage or saves).".into(),
                    sync_badge: "Maintenance",
                    storage: "cache\\",
                    applies: "Immediate",
                    default_label: "—".into(),
                }),
            ];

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
                    insp_desc: "Developer-only feature: launches bin\\larp.pgo-gen.exe to record .profraw and auto-restores larp-hurricane.exe on exit.".into(),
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
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            let dy = py - cy;
            let qy = dy.abs() - hy;
            let shift = dy * tan_s;
            let row = (y * w) as usize;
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
        self.rounded_rect_grad_y(x0, y0, x1, y1, r, H_CARD_TOP, H_CARD_BOT, 0.98);
        self.rounded_outline(x0, y0, x1, y1, r, one, H_CARD_BDR, 1.0);
    }

    // =========================================================================
    // MAIN PAINT ENTRYPOINT
    // =========================================================================

    pub(super) fn paint_v2(&mut self, cfg: &LauncherConfig, hw: &HardwareInfo, ui: &UiState) -> Vec<HitRect> {
        let mut hits = Vec::with_capacity(160);
        let bg = self.cached_bg.clone();
        self.px().copy_from_slice(&bg);

        let k = (self.w as f32 / BASE_W as f32).min(self.h as f32 / BASE_H as f32);
        let fw = self.w as f32;
        let fh = self.h as f32;
        let s = |v: f32| v * k;
        // GDI CreateFontW(-h) includes internal leading, so scale ~1.28x over CSS px for exact visual parity!
        let px = |css_px: f32| (css_px * 1.28 * k).round().max(11.0) as u32;
        let one = s(1.0).max(1.0);

        let modal_open = ui.picker.is_some()
            || ui.pending_shader_warning.is_some()
            || ui.setup_guide.is_some()
            || ui.shader_cache_modal_open
            || (ui.update_popup_open && matches!(ui.update_state, crate::updater::UpdateState::Available(_)));
        let mod_warn_open = !modal_open && ui.tab == Tab::Mods && !ui.mod_warning_accepted;
        let blocked = modal_open;

        // ============================================================ 1. PRIMARY TOP BAR (52px compact)
        let top_h = s(52.0);
        self.fill_grad_y(0.0, 0.0, fw, top_h, H_TOPBAR_TOP, H_TOPBAR_BOT, 0.99);
        self.fill(0.0, top_h - one, fw, top_h, H_TOPBAR_BDR, 1.0);
        let top_mid = top_h * 0.5;

        // Left: Original 5-petal Hurricane Swirl Icon + HURRICANE | VICE
        let lx0 = s(18.0);
        let logo_r = s(13.0);
        self.draw_swirl_icon(lx0 + logo_r, top_mid, logo_r);

        let bx = lx0 + logo_r * 2.0 + s(9.0);
        let brand_font = (HEAD_FACE, px(16.5), 700);
        self.text(bx, top_mid, "HURRICANE", brand_font, WHITE);
        let w_hur = self.width("HURRICANE", brand_font);
        self.text(bx + w_hur + s(5.0), top_mid, "|", brand_font, PINK);
        let w_bar = self.width("|", brand_font);
        self.text(bx + w_hur + w_bar + s(10.0), top_mid, "VICE", brand_font, PEACH);
        let w_vice = self.width("VICE", brand_font);
        let brand_x1 = bx + w_hur + w_bar + w_vice + s(10.0);

        // Right utility button: GitHub ONLY
        let util_h = s(27.0);
        let util_y0 = top_mid - util_h * 0.5;
        let util_font = (BODY_FACE, px(12.0), 600);
        let gh_w = self.width("GitHub", util_font) + s(24.0);
        let gh_x1 = fw - s(18.0);
        let gh_x0 = gh_x1 - gh_w;
        let gh_hov = !blocked && ui.hover_action == Some(Action::OpenHurricaneGitHub);
        self.rounded_rect(gh_x0, util_y0, gh_x1, util_y0 + util_h, s(7.0), if gh_hov { (0x26, 0x18, 0x3A) } else { (0x1B, 0x11, 0x29) }, 1.0);
        self.rounded_outline(gh_x0, util_y0, gh_x1, util_y0 + util_h, s(7.0), one, if gh_hov { H_PRESET_HOV } else { (0x3A, 0x26, 0x54) }, 1.0);
        self.text_center((gh_x0 + gh_x1) * 0.5, top_mid, "GitHub", util_font, (0xD4, 0xC4, 0xE6));
        if !blocked {
            hits.push(HitRect { x0: gh_x0, y0: util_y0, x1: gh_x1, y1: util_y0 + util_h, action: Action::OpenHurricaneGitHub, row_idx: None });
        }

        // Left-adjacent Slanted (-10deg) Uppercase Primary Navigation Pills
        let nav_font = (BODY_FACE, px(12.2), 700);
        let nav_h = s(28.0);
        let nav_y0 = top_mid - nav_h * 0.5;
        let nav_y1 = nav_y0 + nav_h;
        let mut nx = brand_x1 + s(20.0);
        let (setup_lvl, ok_checks, tot_checks) = ui.setup_report.overall_summary(cfg, hw, ui.heap_status);
        let upd_avail = matches!(ui.update_state, crate::updater::UpdateState::Available(_));

        for t in Tab::TOP_NAV {
            let lbl = match t {
                Tab::Settings => "SETTINGS",
                Tab::Shaders => "SHADERS",
                Tab::Saves => "SAVES",
                Tab::Mods => "MODS",
                Tab::System => "SYSTEM",
            };
            let show_dot = (t == Tab::Shaders && (ui.shader_prep.is_running() || ui.shader_prep.is_warn_state()))
                || (t == Tab::System && (upd_avail || setup_lvl != crate::setup::CheckLevel::Ok));
            let pw = self.width(lbl, nav_font) + s(32.0) + if show_dot { s(9.0) } else { 0.0 };
            if nx + pw > gh_x0 - s(14.0) {
                break;
            }
            let active = ui.tab == t;
            let hov = !blocked && ui.hover_action == Some(Action::SelectTab(t));
            if active {
                self.slanted_glow(nx, nav_y0, nx + pw, nav_y1, s(8.0), -10.0, s(11.0), PINK, 0.30);
                self.slanted_rounded_rect_grad_diag(nx, nav_y0, nx + pw, nav_y1, s(8.0), -10.0, PINK, H_ROSE_ACT_R, 1.0);
            } else if hov {
                self.slanted_rounded_rect_grad_y(nx, nav_y0, nx + pw, nav_y1, s(8.0), -10.0, PINK, PINK, 0.13);
            }
            let fg = if active { SELECT_INK } else if hov { WHITE } else { LILAC };
            let text_cx = nx + pw * 0.5 - if show_dot { s(4.5) } else { 0.0 };
            self.text_center(text_cx, top_mid, lbl, nav_font, fg);
            if show_dot {
                let tw = self.width(lbl, nav_font);
                let dcol = if t == Tab::Shaders {
                    if ui.shader_prep.is_running() { WHITE } else { AMBER }
                } else if upd_avail {
                    MINT
                } else if setup_lvl == crate::setup::CheckLevel::Fix {
                    WARN_RED
                } else {
                    AMBER
                };
                self.circle(text_cx + tw * 0.5 + s(8.0), top_mid, s(3.4), if active { SELECT_INK } else { dcol }, 1.0);
            }
            if !blocked {
                hits.push(HitRect { x0: nx, y0: nav_y0, x1: nx + pw, y1: nav_y1, action: Action::SelectTab(t), row_idx: None });
            }
            nx += pw + s(9.0);
        }

        // ============================================================ 2. SECONDARY FULL-WIDTH SUB-BAR (40px compact)
        let foot_h = s(54.0);
        let foot_y0 = fh - foot_h;
        let show_subbar = !matches!(ui.tab, Tab::Mods);
        let sub_h = if show_subbar { s(40.0) } else { 0.0 };
        if show_subbar {
            self.paint_v2_subbar(0.0, top_h, fw, top_h + sub_h, cfg, hw, ui, k, blocked, &mut hits);
        }

        // ============================================================ 3. MAIN WORKSPACE
        let ws_y0 = top_h + sub_h;
        let ws_y1 = foot_y0;

        match ui.tab {
            Tab::Settings => {
                self.paint_v2_settings_page(0.0, ws_y0, fw, ws_y1, cfg, hw, ui, k, blocked, &mut hits);
            }
            Tab::Shaders => {
                self.paint_v2_shaders_page(0.0, ws_y0, fw, ws_y1, cfg, hw, ui, k, blocked, &mut hits);
            }
            Tab::Saves => {
                self.paint_v2_saves_page(0.0, ws_y0, fw, ws_y1, cfg, ui, k, blocked, &mut hits);
            }
            Tab::Mods => {
                let pad = s(22.0);
                self.paint_mod_browser(pad, ws_y0 + s(12.0), fw - pad, ws_y1 - s(10.0), cfg, ui, k, blocked || mod_warn_open, &mut hits);
                if mod_warn_open {
                    self.paint_mod_warning_modal(0.0, ws_y0, fw, ws_y1, ui, k, &mut hits);
                }
            }
            Tab::System => {
                self.paint_v2_system_page(0.0, ws_y0, fw, ws_y1, cfg, hw, ui, k, blocked, &mut hits);
            }
        }

        // ============================================================ 4. PERSISTENT PLAY FOOTER (54px compact)
        self.fill_grad_y(0.0, foot_y0, fw, fh, H_FOOTER_TOP, H_FOOTER_BOT, 0.99);
        self.fill(0.0, foot_y0, fw, foot_y0 + one, H_FOOTER_BDR, 1.0);
        let fmid = (foot_y0 + fh) * 0.5;
        let fpad = s(18.0);

        // Footer Left Block 1: Hurricane v1.1.2 [ZEN 5 | x64-v3] + Check for updates
        let ver_txt = format!("Hurricane {}", short_version_tag(BUILD_TAG));
        let v_font = (BODY_FACE, px(13.0), 700);
        let vw = self.width(&ver_txt, v_font);
        static ARCH_BADGE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
        let arch_badge = *ARCH_BADGE.get_or_init(|| {
            if crate::updater::read_engine_cpu_arch(&cfg.bin_larp_exe()).as_deref() == Some("znver5") {
                "ZEN 5"
            } else {
                "x64-v3"
            }
        });
        let pgo_font = (BODY_FACE, px(10.0), 700);
        let pgo_w = self.width(arch_badge, pgo_font) + s(12.0);
        let upd_sub = match &ui.update_state {
            crate::updater::UpdateState::Available(r) => format!("Update ready: {}", r.tag),
            crate::updater::UpdateState::Checking => "Checking GitHub...".to_owned(),
            crate::updater::UpdateState::UpToDate(_) => "Up to date".to_owned(),
            _ => "Check for updates".to_owned(),
        };
        let sub_font = (BODY_FACE, px(11.5), 400);
        let v_block_w = (vw + s(8.0) + pgo_w).max(self.width(&upd_sub, sub_font));
        let upd_act = if upd_avail { Action::OpenUpdateTab } else { Action::CheckUpdates };
        let upd_hov = !blocked && ui.hover_action == Some(upd_act);
        self.text(fpad, fmid - s(8.5), &ver_txt, v_font, WHITE);
        let pgo_x0 = fpad + vw + s(7.0);
        self.rounded_rect(pgo_x0, fmid - s(16.0), pgo_x0 + pgo_w, fmid - s(1.0), s(5.0), MINT_BG, 1.0);
        self.rounded_outline(pgo_x0, fmid - s(16.0), pgo_x0 + pgo_w, fmid - s(1.0), s(5.0), one, H_MINT_BDR, 1.0);
        self.text_center(pgo_x0 + pgo_w * 0.5, fmid - s(8.5), arch_badge, pgo_font, MINT);
        let upd_col = if upd_avail { MINT } else if upd_hov { PEACH } else { H_TEXT_MUTED };
        self.text(fpad, fmid + s(9.0), &upd_sub, sub_font, upd_col);
        if !blocked {
            hits.push(HitRect { x0: fpad, y0: foot_y0 + s(5.0), x1: fpad + v_block_w + s(6.0), y1: fh - s(5.0), action: upd_act, row_idx: None });
        }

        // Vertical divider
        let div_x = fpad + v_block_w + s(16.0);
        self.fill(div_x, fmid - s(13.0), div_x + one, fmid + s(13.0), H_TOPBAR_BDR, 1.0);

        // Right CTA: Clean Single Slanted (-10deg) ▶ PLAY Button
        let play_w = s(154.0);
        let play_h = s(36.0);
        let play_y0 = fmid - play_h * 0.5;
        let play_y1 = play_y0 + play_h;
        let play_x1 = fw - fpad - s(4.0);
        let play_x0 = play_x1 - play_w;

        // Footer Left Block 2: ● Ready to play · 10/10 PC checks OK + Live Config Summary
        let stat_x0 = div_x + s(20.0);
        let stat_room = (play_x0 - stat_x0 - s(24.0)).max(s(120.0));
        #[cfg(test)]
        let install_ready = (cfg.game_dir_valid() && cfg.larp_exe_valid()) || ui.preview_launch_ready;
        #[cfg(not(test))]
        let install_ready = cfg.game_dir_valid() && cfg.larp_exe_valid();
        let (dot_col, ready_lbl, checks_lbl, checks_col) = if ui.shader_prep.is_running() {
            (PINK_HOVER, "Pre-loading shaders", format!("· {}% complete", ui.shader_prep.pct_int()), PEACH)
        } else if !install_ready {
            (AMBER, "Setup needed", "· Set game folder to play".to_owned(), AMBER)
        } else {
            let (c_col, c_txt) = match setup_lvl {
                crate::setup::CheckLevel::Ok => (MINT, format!("· {ok_checks}/{tot_checks} PC checks OK")),
                crate::setup::CheckLevel::Warn => (AMBER, format!("· {ok_checks}/{tot_checks} checks (warnings)")),
                crate::setup::CheckLevel::Fix => (WARN_RED, format!("· {ok_checks}/{tot_checks} checks (action needed)")),
                crate::setup::CheckLevel::Checking => (LILAC, "· Scanning PC setup...".to_owned()),
            };
            (c_col, "Ready to play", c_txt, c_col)
        };
        self.circle(stat_x0 + s(4.5), fmid - s(8.5), s(3.8), dot_col, 1.0);
        let r_font = (BODY_FACE, px(12.5), 600);
        self.text(stat_x0 + s(14.0), fmid - s(8.5), ready_lbl, r_font, WHITE);
        let rw = self.width(ready_lbl, r_font);
        let c_fit = self.fitted(&checks_lbl, sub_font, (stat_room - rw - s(20.0)).max(s(40.0)));
        self.text(stat_x0 + s(14.0) + rw + s(6.0), fmid - s(8.5), &c_fit, sub_font, checks_col);

        let sum_line = if ui.status_is_error && !ui.status_text.is_empty() {
            ui.status_text.clone()
        } else {
            footer_config_summary(cfg, hw)
        };
        let sum_fit = self.fitted(&sum_line, sub_font, stat_room);
        self.text(stat_x0, fmid + s(9.0), &sum_fit, sub_font, if ui.status_is_error { WARN_RED } else { H_TEXT_MUTED });
        if !blocked {
            hits.push(HitRect {
                x0: stat_x0,
                y0: foot_y0 + s(8.0),
                x1: stat_x0 + (rw + s(200.0)).min(stat_room),
                y1: fmid + s(2.0),
                action: Action::SelectTab(Tab::System),
                row_idx: None,
            });
        }

        // Slanted (-10deg) PLAY Button
        #[cfg(test)]
        let can_launch = ui.running_pid.is_none()
            && !ui.shader_prep.is_running()
            && ((cfg.larp_exe_valid() && cfg.game_dir_valid()) || ui.preview_launch_ready);
        #[cfg(not(test))]
        let can_launch = ui.running_pid.is_none()
            && !ui.shader_prep.is_running()
            && cfg.larp_exe_valid()
            && cfg.game_dir_valid();

        let play_hov = !blocked && can_launch && ui.hover_action == Some(Action::Launch);
        let play_font = (BODY_FACE, px(15.5), 800);
        if ui.running_pid.is_some() {
            self.slanted_rounded_rect_grad_y(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, TAB_ACTIVE, H_CARD_BOT, 1.0);
            self.slanted_rounded_outline(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, one, PINK, 0.72);
            self.text_center((play_x0 + play_x1) * 0.5, fmid, "RUNNING…", (BODY_FACE, px(13.5), 700), WHITE);
        } else if ui.shader_prep.is_running() {
            self.slanted_rounded_rect_grad_y(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, H_CARD_TOP, H_CARD_BOT, 1.0);
            self.slanted_rounded_outline(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, one, PINK, 0.60);
            self.text_center((play_x0 + play_x1) * 0.5, fmid, "WARMING…", (BODY_FACE, px(13.5), 700), PEACH);
        } else if !can_launch {
            self.slanted_rounded_rect_grad_y(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, H_CARD_TOP, H_CARD_BOT, 1.0);
            self.slanted_rounded_outline(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, one, AMBER, 0.75);
            self.text_center((play_x0 + play_x1) * 0.5, fmid, "SET FOLDER", (BODY_FACE, px(13.5), 700), AMBER);
            if !blocked {
                hits.push(HitRect { x0: play_x0, y0: play_y0, x1: play_x1, y1: play_y1, action: Action::BrowseGameDir, row_idx: None });
            }
        } else {
            let (c0, c1) = if play_hov { (PINK_HOVER, PEACH_HI) } else { (PINK, PINK_HOVER) };
            self.slanted_glow(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, s(14.0), PINK, 0.38);
            self.slanted_rounded_rect_grad_diag(play_x0, play_y0, play_x1, play_y1, s(10.0), -10.0, c0, c1, 1.0);
            let lbl = "PLAY";
            let lw = self.width(lbl, play_font);
            let tri_sz = s(12.5);
            let total_w = tri_sz + s(8.0) + lw;
            let sx = (play_x0 + play_x1 - total_w) * 0.5;
            self.filled_play_triangle(sx + tri_sz * 0.45, fmid, tri_sz, SELECT_INK, 0.98);
            self.text(sx + tri_sz + s(8.0), fmid, lbl, play_font, SELECT_INK);
            if !blocked {
                hits.push(HitRect { x0: play_x0, y0: play_y0, x1: play_x1, y1: play_y1, action: Action::Launch, row_idx: None });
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

        hits
    }

    // =========================================================================
    // SECONDARY FULL-WIDTH UNDERLINE SUB-NAV BAR (50px)
    // =========================================================================
    #[allow(clippy::too_many_arguments)]
    fn paint_v2_subbar(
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
        let mid = (y0 + y1) * 0.5;
        let pad = s(22.0);

        self.fill(x0, y0, x1, y1, H_SUBBAR_BG, 0.99);
        self.fill(x0, y1 - one, x1, y1, H_SUBBAR_BDR, 1.0);

        // Right-hand hardware chip: ● Series X · RTX 4090
        let console_lbl = match cfg.graphics_mode {
            GraphicsMode::SeriesS => "Series S",
            GraphicsMode::SeriesX => "Series X",
            GraphicsMode::Custom => "Custom PC",
        };
        let chip_txt = match ui.tab {
            Tab::Shaders => format!("Shaders · {}", ui.shader_prep.footer_pill_text()),
            Tab::Saves => match cfg.xml_clock_status {
                (Some(d), Some(l)) if d >= 60 && l >= 120 => format!("Clock OK · {d}/{l}"),
                (Some(d), Some(l)) => format!("Old XML · {d}/{l}"),
                _ => "Profile 7952987A".to_owned(),
            },
            _ => format!("{console_lbl} · {}", compact_gpu_short(hw)),
        };
        let chip_font = (BODY_FACE, px(11.6), 600);
        let chip_w = self.width(&chip_txt, chip_font) + s(28.0);
        let cx1 = x1 - s(18.0);
        let cx0 = cx1 - chip_w;
        let ch = s(26.0);
        let cy0 = mid - ch * 0.5;
        self.rounded_rect(cx0, cy0, cx1, cy0 + ch, s(8.0), (0x16, 0x0E, 0x22), 1.0);
        self.rounded_outline(cx0, cy0, cx1, cy0 + ch, s(8.0), one, H_INPUT_BDR, 1.0);
        let dot_col = if ui.tab == Tab::Shaders && ui.shader_prep.is_warn_state() {
            AMBER
        } else if ui.tab == Tab::Saves && matches!(cfg.xml_clock_status, (Some(d), Some(l)) if d < 60 || l < 120) {
            AMBER
        } else {
            MINT
        };
        self.circle(cx0 + s(12.5), mid, s(3.8), dot_col, 1.0);
        self.text(cx0 + s(22.0), mid, &chip_txt, chip_font, (0xD7, 0xC7, 0xEA));

        // Left underline sub-tabs + (on Settings) live search input
        let tab_font = (BODY_FACE, px(13.2), 600);
        let mut sx = x0 + pad - s(8.0);
        let bar_h = s(2.8).max(2.0);

        match ui.tab {
            Tab::Settings => {
                for sub in SettingsSubTab::ALL {
                    let sw = self.width(sub.label(), tab_font) + s(26.0);
                    let active = ui.sub_tab == sub && ui.settings_search.is_empty() && !ui.filter_modified_only;
                    let hov = !blocked && ui.hover_action == Some(Action::SelectSubTab(sub));
                    let fg = if active { WHITE } else if hov { BODY_TEXT } else { H_TEXT_MUTED };
                    self.text_center(sx + sw * 0.5, mid, sub.label(), tab_font, fg);
                    if active {
                        self.rounded_rect(sx + s(11.0), y1 - bar_h - one, sx + sw - s(11.0), y1 - one, s(1.5), PINK, 1.0);
                    }
                    if !blocked {
                        hits.push(HitRect { x0: sx, y0, x1: sx + sw, y1, action: Action::SelectSubTab(sub), row_idx: None });
                    }
                    sx += sw + s(2.0);
                }

                // Search Input Box (230px, left of hardware chip)
                let search_x1 = cx0 - s(12.0);
                let search_w = (search_x1 - sx - s(14.0)).clamp(s(140.0), s(230.0));
                let search_x0 = search_x1 - search_w;
                if search_x0 > sx + s(6.0) {
                    self.rounded_rect(search_x0, cy0, search_x1, cy0 + ch, s(8.0), H_INPUT_BG, 1.0);
                    self.rounded_outline(
                        search_x0,
                        cy0,
                        search_x1,
                        cy0 + ch,
                        s(8.0),
                        one,
                        if ui.settings_search_focused { PINK } else { H_CARD_BDR },
                        if ui.settings_search_focused { 0.85 } else { 1.0 },
                    );
                    self.draw_search_icon(search_x0 + s(14.0), mid - s(0.5), s(4.8), DIM);
                    let s_font = (BODY_FACE, px(12.2), 400);
                    let has_text = !ui.settings_search.is_empty();
                    let clear_w = if has_text { s(24.0) } else { 0.0 };
                    let disp = if has_text {
                        if ui.settings_search_focused {
                            format!("{}|", ui.settings_search)
                        } else {
                            ui.settings_search.clone()
                        }
                    } else if ui.settings_search_focused {
                        "|".to_owned()
                    } else {
                        "Find a setting...".to_owned()
                    };
                    let fit = self.fitted(&disp, s_font, (search_w - s(32.0) - clear_w).max(s(40.0)));
                    self.text(search_x0 + s(28.0), mid, &fit, s_font, if has_text || ui.settings_search_focused { WHITE } else { DIM });
                    if has_text && !blocked {
                        let kx0 = search_x1 - s(24.0);
                        self.text_center(kx0 + s(11.0), mid, "×", (BODY_FACE, px(14.0), 700), H_TEXT_MUTED);
                        hits.push(HitRect { x0: kx0, y0: cy0, x1: search_x1, y1: cy0 + ch, action: Action::ClearSettingsSearch, row_idx: None });
                    }
                    if !blocked {
                        hits.push(HitRect { x0: search_x0, y0: cy0, x1: search_x1 - clear_w, y1: cy0 + ch, action: Action::FocusSettingsSearch, row_idx: None });
                    }
                }
            }
            Tab::System => {
                for sub in SystemSubTab::ALL {
                    let sw = self.width(sub.label(), tab_font) + s(26.0);
                    let active = ui.system_sub_tab == sub;
                    let hov = !blocked && ui.hover_action == Some(Action::SelectSystemSubTab(sub));
                    let fg = if active { WHITE } else if hov { BODY_TEXT } else { H_TEXT_MUTED };
                    self.text_center(sx + sw * 0.5, mid, sub.label(), tab_font, fg);
                    if active {
                        self.rounded_rect(sx + s(11.0), y1 - bar_h - one, sx + sw - s(11.0), y1 - one, s(1.5), PINK, 1.0);
                    }
                    if !blocked {
                        hits.push(HitRect { x0: sx, y0, x1: sx + sw, y1, action: Action::SelectSystemSubTab(sub), row_idx: None });
                    }
                    sx += sw + s(4.0);
                }
            }
            Tab::Shaders => {
                let lbl = "Offline Shader Pre-Loader";
                let sw = self.width(lbl, tab_font) + s(26.0);
                self.text_center(sx + sw * 0.5, mid, lbl, tab_font, WHITE);
                self.rounded_rect(sx + s(11.0), y1 - bar_h - one, sx + sw - s(11.0), y1 - one, s(1.5), PINK, 1.0);
            }
            Tab::Saves => {
                let lbl = "Save Backups & Clock Guard";
                let sw = self.width(lbl, tab_font) + s(26.0);
                self.text_center(sx + sw * 0.5, mid, lbl, tab_font, WHITE);
                self.rounded_rect(sx + s(11.0), y1 - bar_h - one, sx + sw - s(11.0), y1 - one, s(1.5), PINK, 1.0);
            }
            _ => {}
        }
    }

    // =========================================================================
    // PAGE 1: SETTINGS (Spacious Left Column + Clean 336px Floating Inspector)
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

        let pad_x = s(18.0);
        let pad_y = s(10.0);
        let col_gap = s(18.0);
        let insp_w = s(316.0).clamp(s(250.0), (x1 - x0) * 0.31);
        let insp_x1 = x1 - pad_x;
        let insp_x0 = insp_x1 - insp_w;
        let lx0 = x0 + pad_x;
        let lx1 = insp_x0 - col_gap;

        let mut cy = y0 + pad_y;
        let content_y1 = y1 - s(10.0);
        let searching = !ui.settings_search.trim().is_empty() || ui.filter_modified_only;

        // ---- Compact Graphics Preset Header + 6 Slanted (-9deg) Preset Cards + Console Strip
        if ui.sub_tab == SettingsSubTab::Graphics && !searching {
            let (rec_name, _) = recommended_preset_for_hw(hw);
            let h_font = (BODY_FACE, px(15.5), 700);
            let prefix = format!("{rec_name} fits your ");
            let pw_pre = self.width(&prefix, h_font);
            let gpu_fit = self.fitted(&hw.gpu_name, h_font, (lx1 - lx0 - pw_pre - s(8.0)).max(s(60.0)));
            self.text(lx0 + s(2.0), cy + s(9.0), &prefix, h_font, WHITE);
            self.text(lx0 + s(2.0) + pw_pre, cy + s(9.0), &gpu_fit, h_font, PEACH);
            cy += s(24.0);

            // 6 Slanted (-9deg) Vice Preset Cards: Max FPS | Performance | Balanced | Quality | PS5 Pro | Custom
            let gap = s(7.0);
            let p_h = s(44.0);
            let presets: [(&str, &str, bool, Action); 6] = [
                (
                    "Max FPS",
                    "Low · Series S",
                    cfg.graphics_preset == GraphicsPreset::Potato,
                    Action::SetCustomTier(GraphicsPreset::Potato),
                ),
                (
                    "Performance",
                    "Med · Series S",
                    cfg.graphics_preset == GraphicsPreset::Low && cfg.graphics_mode != GraphicsMode::Custom,
                    Action::SetGraphicsMode(GraphicsMode::SeriesS),
                ),
                (
                    "Balanced",
                    "Series X Std",
                    cfg.graphics_preset == GraphicsPreset::Medium && cfg.graphics_mode != GraphicsMode::Custom,
                    Action::SetGraphicsMode(GraphicsMode::SeriesX),
                ),
                (
                    "Quality",
                    "High · Series X",
                    cfg.graphics_preset == GraphicsPreset::High,
                    Action::SetCustomTier(GraphicsPreset::High),
                ),
                (
                    "PS5 Pro",
                    "Pro · Series X",
                    cfg.graphics_preset == GraphicsPreset::Ultra,
                    Action::SetCustomTier(GraphicsPreset::Ultra),
                ),
                (
                    "Custom",
                    "Custom F10",
                    cfg.graphics_preset == GraphicsPreset::Custom
                        || (cfg.graphics_mode == GraphicsMode::Custom
                            && matches!(cfg.graphics_preset, GraphicsPreset::Low | GraphicsPreset::Medium)),
                    Action::SetGraphicsMode(GraphicsMode::Custom),
                ),
            ];
            let card_pad = s(4.0);
            let pw = (lx1 - lx0 - card_pad * 2.0 - gap * 5.0) / 6.0;
            let pt_font = (BODY_FACE, px(11.4), 700);
            let ps_font = (BODY_FACE, px(9.0), 500);
            for (i, &(label, sub, active, act)) in presets.iter().enumerate() {
                let px0 = lx0 + card_pad + i as f32 * (pw + gap);
                let px1 = px0 + pw;
                let hov = !blocked && ui.hover_action == Some(act);
                if active {
                    self.slanted_glow(px0, cy, px1, cy + p_h, s(8.0), -9.0, s(10.0), PINK, 0.34);
                    self.slanted_rounded_rect_grad_diag(px0, cy, px1, cy + p_h, s(8.0), -9.0, PINK, H_ROSE_PRESET_R, 1.0);
                    self.slanted_rounded_outline(px0, cy, px1, cy + p_h, s(8.0), -9.0, one, PEACH, 0.95);
                } else {
                    let (t_c, b_c) = if hov { (H_CARD_HOV, (0x18, 0x0E, 0x26)) } else { (H_PRESET_TOP, H_PRESET_BOT) };
                    self.slanted_rounded_rect_grad_y(px0, cy, px1, cy + p_h, s(8.0), -9.0, t_c, b_c, 0.99);
                    self.slanted_rounded_outline(px0, cy, px1, cy + p_h, s(8.0), -9.0, one, if hov { H_PRESET_HOV } else { H_PRESET_BDR }, 1.0);
                }
                // Delicate 5-petal Hurricane swirl watermark on right side
                let wm_col = if active { SELECT_INK } else { LILAC };
                let wm_a = if active { 0.14 } else { 0.08 };
                self.draw_swirl_watermark(px1 - s(14.0), cy + p_h * 0.5, s(10.5), wm_col, wm_a);

                let text_w = (pw - s(18.0)).max(s(36.0));
                let lfit = self.fitted(label, pt_font, text_w);
                let sfit = self.fitted(sub, ps_font, text_w);
                self.text(px0 + s(11.0), cy + p_h * 0.35, &lfit, pt_font, if active { SELECT_INK } else { H_TEXT_ROW });
                self.text(px0 + s(11.0), cy + p_h * 0.70, &sfit, ps_font, if active { SELECT_INK } else { H_TEXT_MUTED });
                if !blocked {
                    hits.push(HitRect { x0: px0, y0: cy, x1: px1, y1: cy + p_h, action: act, row_idx: None });
                }
            }
            cy += p_h + s(8.0);

            // Compact Console Baseline Strip (34px)
            let strip_h = s(34.0);
            self.rounded_rect(lx0, cy, lx1, cy + strip_h, s(9.0), H_CARD_BOT, 0.98);
            self.rounded_outline(lx0, cy, lx1, cy + strip_h, s(9.0), one, H_TOPBAR_BDR, 1.0);
            let smid = cy + strip_h * 0.5;

            // Right 3-pill toggle: Series S | Series X | Custom PC
            let modes: [(GraphicsMode, &str); 3] = [
                (GraphicsMode::SeriesS, "Series S"),
                (GraphicsMode::SeriesX, "Series X"),
                (GraphicsMode::Custom, "Custom PC"),
            ];
            let m_font = (BODY_FACE, px(11.5), 600);
            let m_widths: Vec<f32> = modes.iter().map(|(_, l)| self.width(l, m_font) + s(20.0)).collect();
            let track_w: f32 = m_widths.iter().sum::<f32>() + s(10.0);
            let track_h = s(26.0);
            let tx1 = lx1 - s(7.0);
            let tx0 = tx1 - track_w;
            let ty0 = smid - track_h * 0.5;
            self.rounded_rect(tx0, ty0, tx1, ty0 + track_h, s(8.0), (0x0D, 0x07, 0x16), 1.0);
            self.rounded_outline(tx0, ty0, tx1, ty0 + track_h, s(8.0), one, H_TOPBAR_BDR, 1.0);
            let mut mx = tx0 + s(3.0);
            for (idx, &(gm, lbl)) in modes.iter().enumerate() {
                let mw = m_widths[idx];
                let on = cfg.graphics_mode == gm;
                let act = Action::SetGraphicsMode(gm);
                let hov = !blocked && ui.hover_action == Some(act);
                if on {
                    self.rounded_rect(mx, ty0 + s(2.5), mx + mw, ty0 + track_h - s(2.5), s(6.0), PINK, 1.0);
                } else if hov {
                    self.rounded_rect(mx, ty0 + s(2.5), mx + mw, ty0 + track_h - s(2.5), s(6.0), WHITE, 0.06);
                }
                self.text_center(mx + mw * 0.5, smid, lbl, m_font, if on { SELECT_INK } else if hov { WHITE } else { LILAC });
                if !blocked {
                    hits.push(HitRect { x0: mx, y0: ty0, x1: mx + mw, y1: ty0 + track_h, action: act, row_idx: None });
                }
                mx += mw + s(2.0);
            }

            let left_room = (tx0 - lx0 - s(22.0)).max(s(100.0));
            let cb_lbl = "Console baseline";
            let cb_font = (BODY_FACE, px(13.0), 600);
            let cb_w = self.width(cb_lbl, cb_font);
            self.text(lx0 + s(14.0), smid, cb_lbl, cb_font, BODY_TEXT);
            let sub_note = if cfg.graphics_preset == GraphicsPreset::Custom {
                "· Custom F10 overrides active"
            } else {
                "· Hurricane RT Medium standard active"
            };
            let sn_fit = self.fitted(sub_note, (BODY_FACE, px(11.5), 400), (left_room - cb_w - s(8.0)).max(s(20.0)));
            if !sn_fit.is_empty() {
                self.text(lx0 + s(14.0) + cb_w + s(8.0), smid, &sn_fit, (BODY_FACE, px(11.5), 400), DIM);
            }
            cy += strip_h + s(10.0);
        } else if searching {
            let hdr_txt = if !ui.settings_search.trim().is_empty() {
                format!("Search results for \"{}\"", ui.settings_search.trim())
            } else {
                "Modified settings".to_owned()
            };
            self.text(lx0 + s(4.0), cy + s(9.0), &hdr_txt, (BODY_FACE, px(12.8), 600), PEACH);
            let clr_lbl = "Clear filter";
            let clr_f = (BODY_FACE, px(12.2), 600);
            let clr_w = self.width(clr_lbl, clr_f) + s(12.0);
            let clr_act = if !ui.settings_search.trim().is_empty() {
                Action::ClearSettingsSearch
            } else {
                Action::ToggleModifiedFilter
            };
            let clr_hov = !blocked && ui.hover_action == Some(clr_act);
            self.text_right(lx1 - s(4.0), cy + s(9.0), clr_lbl, clr_f, if clr_hov { WHITE } else { H_TEXT_MUTED });
            if !blocked {
                hits.push(HitRect { x0: lx1 - clr_w - s(4.0), y0: cy - s(2.0), x1: lx1, y1: cy + s(22.0), action: clr_act, row_idx: None });
            }
            cy += s(24.0);
        }

        // ---- Compact Borderless Setting Rows (38px rows, 2.5px gap — fits ~8-9 rows cleanly!)
        let items = collect_visible_items(cfg, hw, ui);
        let item_height = |it: &SettingItem| -> f32 {
            match it {
                SettingItem::Group(_) => s(20.0),
                SettingItem::Row(_) => s(38.0),
                SettingItem::KeybindsGrid => s(176.0),
            }
        };
        let gap_y = s(2.5);
        let avail_h = (content_y1 - cy).max(s(120.0));
        let total_h: f32 = items.iter().map(|it| item_height(it) + gap_y).sum();
        let needs_scroll = total_h > avail_h + 2.0;

        let mut max_scroll = 0usize;
        if needs_scroll {
            let mut rem = total_h;
            for (idx, it) in items.iter().enumerate() {
                if rem <= avail_h {
                    break;
                }
                rem -= item_height(it) + gap_y;
                max_scroll = idx + 1;
            }
        }
        let scroll = ui.list_scroll.min(max_scroll);
        self.list_max_scroll = max_scroll;
        self.list_visible_rows = items.len().saturating_sub(max_scroll).max(1);

        let rx1 = if needs_scroll { lx1 - s(14.0) } else { lx1 };
        let grp_font = (BODY_FACE, px(10.5), 700);
        let title_font = (BODY_FACE, px(12.8), 500);
        let bdg_font = (BODY_FACE, px(9.8), 600);
        let val_font = (BODY_FACE, px(12.0), 600);

        if items.is_empty() {
            let eh = s(84.0);
            self.h_card(lx0, cy, rx1, cy + eh, s(12.0), one);
            self.text_center((lx0 + rx1) * 0.5, cy + eh * 0.5, "No settings match your current filter.", (BODY_FACE, px(12.8), 400), H_TEXT_MUTED);
        } else {
            let mut y = cy;
            for item in items.iter().skip(scroll) {
                let ih = item_height(item);
                if y + ih > content_y1 + s(6.0) {
                    break;
                }
                match item {
                    SettingItem::Group(lbl) => {
                        self.text(lx0 + s(12.0), y + ih * 0.62, lbl, grp_font, H_TEXT_MUTED);
                    }
                    SettingItem::KeybindsGrid => {
                        let cols = 2usize;
                        let col_gap = s(10.0);
                        let row_gap = s(7.0);
                        let cw = (rx1 - lx0 - col_gap) / cols as f32;
                        let ch = s(30.0);
                        let kfont = (BODY_FACE, px(12.0), 400);
                        let cap_font = (BODY_FACE, px(11.2), 700);
                        for (idx, (action_name, keys_str)) in cfg.keybinds_preview.iter().take(10).enumerate() {
                            let c = idx % cols;
                            let r = idx / cols;
                            let bx0 = lx0 + c as f32 * (cw + col_gap);
                            let bx1 = bx0 + cw;
                            let by0 = y + r as f32 * (ch + row_gap);
                            let by1 = by0 + ch;
                            let bmid = (by0 + by1) * 0.5;
                            self.rounded_rect(bx0, by0, bx1, by1, s(8.0), H_CARD_BOT, 0.96);
                            self.rounded_outline(bx0, by0, bx1, by1, s(8.0), one, H_CARD_BDR, 1.0);
                            let cap_w = (self.width(keys_str, cap_font) + s(16.0)).min(cw * 0.52);
                            let kx1 = bx1 - s(8.0);
                            let kx0 = kx1 - cap_w;
                            self.rounded_rect(kx0, by0 + s(4.0), kx1, by1 - s(4.0), s(5.0), (0x24, 0x19, 0x35), 1.0);
                            self.rounded_outline(kx0, by0 + s(4.0), kx1, by1 - s(4.0), s(5.0), one, H_BADGE_BDR, 1.0);
                            let kfit = self.fitted(keys_str, cap_font, cap_w - s(8.0));
                            self.text_center((kx0 + kx1) * 0.5, bmid, &kfit, cap_font, WHITE);
                            let afit = self.fitted(action_name, kfont, (kx0 - bx0 - s(16.0)).max(s(40.0)));
                            self.text(bx0 + s(12.0), bmid, &afit, kfont, BODY_TEXT);
                        }
                        let btn_y0 = y + 5.0 * (ch + row_gap) + s(4.0);
                        let btn_h = s(28.0);
                        if btn_y0 + btn_h <= content_y1 + s(6.0) {
                            let bw = s(162.0);
                            let bhov = !blocked && ui.hover_action == Some(Action::OpenBindingsIni);
                            self.rounded_rect(lx0, btn_y0, lx0 + bw, btn_y0 + btn_h, s(8.0), if bhov { H_CARD_HOV } else { H_CARD_TOP }, 1.0);
                            self.rounded_outline(lx0, btn_y0, lx0 + bw, btn_y0 + btn_h, s(8.0), one, if bhov { PINK } else { H_CARD_BDR }, 1.0);
                            self.text_center(lx0 + bw * 0.5, btn_y0 + btn_h * 0.5, "Open bindings.ini", (BODY_FACE, px(11.8), 600), WHITE);
                            if !blocked {
                                hits.push(HitRect { x0: lx0, y0: btn_y0, x1: lx0 + bw, y1: btn_y0 + btn_h, action: Action::OpenBindingsIni, row_idx: None });
                            }
                        }
                    }
                    SettingItem::Row(spec) => {
                        let hovered = ui.hover_inspect == Some(spec.id);
                        let selected = ui.selected_inspect == Some(spec.id);
                        let ry0 = y;
                        let ry1 = y + ih;
                        let rmid = (ry0 + ry1) * 0.5;
                        let r = s(10.0);

                        if selected {
                            self.rounded_rect_grad_h(lx0, ry0, rx1, ry1, r, ROW_SEL_L, ROW_SEL_R, 0.78);
                            self.rounded_outline(lx0, ry0, rx1, ry1, r, one, H_ROW_SEL_BDR, 1.0);
                        } else if hovered {
                            self.rounded_rect(lx0, ry0, rx1, ry1, r, H_ROW_HOV_BG, 0.72);
                            self.rounded_outline(lx0, ry0, rx1, ry1, r, one, H_ROW_HOV_BDR, 1.0);
                        }

                        // Right-side Control Widget
                        let ctrl_x0 = match &spec.widget {
                            ControlWidget::Stepper { value, index, count, has_picker } => {
                                let sw = s(226.0).min((rx1 - lx0) * 0.44);
                                let sh = s(31.0);
                                let sx1 = rx1 - s(8.0);
                                let sx0 = sx1 - sw;
                                let sy0 = rmid - sh * 0.5;
                                let sy1 = sy0 + sh;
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
                                let any_h = h_l || h_r || h_c;

                                self.rounded_rect(sx0, sy0, sx1, sy1, s(8.0), H_INPUT_BG, 1.0);
                                self.rounded_outline(sx0, sy0, sx1, sy1, s(8.0), one, if any_h { H_INPUT_HOV } else { H_INPUT_BDR }, 1.0);

                                let arrow_w = s(26.0);
                                if h_l {
                                    self.rounded_rect(sx0 + s(3.0), sy0 + s(3.5), sx0 + arrow_w, sy1 - s(3.5), s(5.0), TAB_ACTIVE, 1.0);
                                }
                                self.chevron(sx0 + arrow_w * 0.5 + s(1.5), rmid, s(7.0), -1.0, if h_l { WHITE } else { LILAC }, 0.92);

                                if h_r {
                                    self.rounded_rect(sx1 - arrow_w, sy0 + s(3.5), sx1 - s(3.0), sy1 - s(3.5), s(5.0), TAB_ACTIVE, 1.0);
                                }
                                self.chevron(sx1 - arrow_w * 0.5 - s(1.5), rmid, s(7.0), 1.0, if h_r { WHITE } else { LILAC }, 0.92);

                                let mid_w = (sw - arrow_w * 2.0 - s(8.0)).max(s(40.0));
                                let vfit = self.fitted(value, val_font, mid_w);
                                let has_ticks = *count >= 2 && *count <= 8;
                                let label_y = if has_ticks { rmid - s(3.2) } else { rmid };
                                self.text_center((sx0 + sx1) * 0.5, label_y, &vfit, val_font, WHITE);

                                if has_ticks {
                                    let tick_h = s(2.4).max(2.0);
                                    let act_w = s(13.0);
                                    let off_w = s(7.5);
                                    let t_gap = s(3.5);
                                    let tot_tw = (*count - 1) as f32 * off_w + act_w + (*count - 1) as f32 * t_gap;
                                    let mut tx = (sx0 + sx1 - tot_tw) * 0.5;
                                    let ty = sy1 - s(6.2);
                                    for ti in 0..*count {
                                        let is_cur = ti == *index;
                                        let tw = if is_cur { act_w } else { off_w };
                                        self.rounded_rect(tx, ty, tx + tw, ty + tick_h, tick_h * 0.5, if is_cur { PINK } else { H_TICK_OFF }, 1.0);
                                        tx += tw + t_gap;
                                    }
                                }

                                if !blocked {
                                    hits.push(HitRect { x0: sx0, y0: sy0, x1: sx0 + arrow_w + s(2.0), y1: sy1, action: act_l, row_idx: None });
                                    hits.push(HitRect { x0: sx1 - arrow_w - s(2.0), y0: sy0, x1: sx1, y1: sy1, action: act_r, row_idx: None });
                                    hits.push(HitRect { x0: sx0 + arrow_w + s(2.0), y0: sy0, x1: sx1 - arrow_w - s(2.0), y1: sy1, action: act_c, row_idx: None });
                                }
                                sx0 - s(12.0)
                            }
                            ControlWidget::Toggle(on) => {
                                let sw_w = s(40.0);
                                let sw_h = s(22.0);
                                let sx1 = rx1 - s(8.0);
                                let sx0 = sx1 - sw_w;
                                let sy0 = rmid - sw_h * 0.5;
                                if *on {
                                    self.rounded_rect_grad_h(sx0, sy0, sx1, sy0 + sw_h, sw_h * 0.5, PINK, H_ROSE_SW_R, 1.0);
                                    self.rounded_outline(sx0, sy0, sx1, sy0 + sw_h, sw_h * 0.5, one, PEACH, 0.85);
                                } else {
                                    self.round_pill(sx0, sy0, sx1, sy0 + sw_h, TRACK_BG, 1.0);
                                    self.rounded_outline(sx0, sy0, sx1, sy0 + sw_h, sw_h * 0.5, one, (0x38, 0x25, 0x52), 1.0);
                                }
                                let kr = s(8.0);
                                let kx = if *on { sx1 - sw_h * 0.5 } else { sx0 + sw_h * 0.5 };
                                self.circle(kx, rmid, kr, WHITE, 0.98);
                                if !blocked {
                                    hits.push(HitRect { x0: sx0 - s(6.0), y0: ry0, x1: rx1, y1: ry1, action: Action::ToggleSetting(spec.id), row_idx: None });
                                }
                                sx0 - s(12.0)
                            }
                            ControlWidget::PathButton { value, valid, action } => {
                                let bw = s(226.0).min((rx1 - lx0) * 0.44);
                                let bx1 = rx1 - s(8.0);
                                let bx0 = bx1 - bw;
                                let bh = s(28.0);
                                let by0 = rmid - bh * 0.5;
                                let phov = !blocked && ui.hover_action == Some(*action);
                                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(7.0), H_INPUT_BG, 1.0);
                                self.rounded_outline(bx0, by0, bx1, by0 + bh, s(7.0), one, if phov { PINK } else if *valid { MINT } else { AMBER }, 0.72);
                                let vfit = self.fitted(value, (BODY_FACE, px(11.4), 600), bw - s(20.0));
                                self.text(bx0 + s(10.0), rmid, &vfit, (BODY_FACE, px(11.4), 600), if *valid { BODY_TEXT } else { AMBER });
                                if !blocked {
                                    hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: *action, row_idx: None });
                                }
                                bx0 - s(12.0)
                            }
                            ControlWidget::ActionButton { label, action, danger } => {
                                let bf = (BODY_FACE, px(11.8), 600);
                                let bw = (self.width(label, bf) + s(24.0)).max(s(118.0));
                                let bx1 = rx1 - s(8.0);
                                let bx0 = bx1 - bw;
                                let bh = s(28.0);
                                let by0 = rmid - bh * 0.5;
                                let hov = !blocked && ui.hover_action == Some(*action);
                                let (bg, bdr, fg) = if *danger {
                                    (if hov { (0x33, 0x18, 0x2B) } else { (0x25, 0x12, 0x20) }, (0x54, 0x24, 0x3B), WARN_RED)
                                } else {
                                    (if hov { H_CARD_HOV } else { (0x20, 0x15, 0x30) }, if hov { PINK } else { (0x3B, 0x26, 0x54) }, WHITE)
                                };
                                self.rounded_rect(bx0, by0, bx1, by0 + bh, s(8.0), bg, 1.0);
                                self.rounded_outline(bx0, by0, bx1, by0 + bh, s(8.0), one, bdr, 1.0);
                                self.text_center((bx0 + bx1) * 0.5, rmid, label, bf, fg);
                                if !blocked {
                                    hits.push(HitRect { x0: bx0, y0: by0, x1: bx1, y1: by0 + bh, action: *action, row_idx: None });
                                }
                                bx0 - s(14.0)
                            }
                        };

                        // Left side: Clean single-line label + optional subtle badge + glowing pink dot when changed
                        let tx = lx0 + s(13.0);
                        let avail_tx = (ctrl_x0 - tx).max(s(80.0));
                        let bdg_w = spec.badge.as_ref().map(|(b, _, _)| self.width(b, bdg_font) + s(20.0)).unwrap_or(0.0);
                        let dot_w = if spec.modified { s(15.0) } else { 0.0 };
                        let tfit = self.fitted(&spec.title, title_font, (avail_tx - bdg_w - dot_w).max(s(60.0)));
                        let tw = self.width(&tfit, title_font);
                        self.text(tx, rmid, &tfit, title_font, H_TEXT_ROW);
                        let mut cur_x = tx + tw + s(9.0);
                        if let Some((b_txt, b_bg, b_fg)) = &spec.badge {
                            let bw = self.width(b_txt, bdg_font) + s(13.0);
                            if cur_x + bw <= ctrl_x0 {
                                let bh = s(19.0);
                                let by0 = rmid - bh * 0.5;
                                self.rounded_rect(cur_x, by0, cur_x + bw, by0 + bh, s(5.0), *b_bg, 1.0);
                                self.rounded_outline(cur_x, by0, cur_x + bw, by0 + bh, s(5.0), one, H_BADGE_BDR, 0.85);
                                self.text_center(cur_x + bw * 0.5, rmid, b_txt, bdg_font, *b_fg);
                                cur_x += bw + s(8.0);
                            }
                        }
                        if spec.modified && cur_x + s(7.0) <= ctrl_x0 {
                            self.circle(cur_x + s(3.5), rmid, s(5.8), PINK, 0.28);
                            self.circle(cur_x + s(3.5), rmid, s(3.2), PINK, 1.0);
                        }

                        if !blocked {
                            let row_act = match &spec.widget {
                                ControlWidget::Toggle(_) => Action::ToggleSetting(spec.id),
                                ControlWidget::PathButton { action, .. } | ControlWidget::ActionButton { action, .. } => *action,
                                ControlWidget::Stepper { .. } => Action::InspectSetting(spec.id),
                            };
                            hits.push(HitRect { x0: lx0, y0: ry0, x1: rx1, y1: ry1, action: row_act, row_idx: None });
                        }
                    }
                }
                y += ih + gap_y;
            }
        }

        // Thin vertical scrollbar when list overflows
        if needs_scroll && max_scroll > 0 {
            let sb_x0 = lx1 - s(6.5);
            let sb_x1 = lx1;
            self.rounded_rect(sb_x0, cy, sb_x1, content_y1, s(3.2), (0x16, 0x0E, 0x22), 0.9);
            let frac = (items.len().saturating_sub(max_scroll) as f32 / items.len().max(1) as f32).clamp(0.18, 0.85);
            let thumb_h = ((content_y1 - cy) * frac).max(s(28.0));
            let pos = scroll as f32 / max_scroll as f32;
            let ty0 = cy + pos * ((content_y1 - cy) - thumb_h);
            self.rounded_rect(sb_x0, ty0, sb_x1, ty0 + thumb_h, s(3.2), (0x4E, 0x2F, 0x6F), 0.92);
        }

        // ============================================================ RIGHT FLOATING INSPECTOR (332px)
        // Clean 2-card floating stack + Show changed / Reset section (matched 1:1 to HTML redesign!)
        let mut iy = y0 + pad_y;
        let iw = insp_x1 - insp_x0;

        // ---- Card 1: Live VRAM Card (78px compact)
        let vram_h = s(78.0);
        self.h_card(insp_x0, iy, insp_x1, iy + vram_h, s(11.0), one);
        let (used_gb, max_gb) = cfg.estimated_vram_gb(hw);
        let lo_gb = (used_gb - 0.35).max(3.5);
        let hi_gb = (used_gb + 0.35).min(max_gb);
        let pct = ((used_gb / max_gb) * 100.0).clamp(6.0, 100.0);

        self.text(insp_x0 + s(14.0), iy + s(19.0), "VRAM", (BODY_FACE, px(11.5), 700), LILAC);
        let of_txt = format!(" of {max_gb:.1} GB");
        let range_txt = format!("{lo_gb:.1}–{hi_gb:.1}");
        let of_w = self.width(&of_txt, (BODY_FACE, px(11.8), 400));
        self.text_right(insp_x1 - s(14.0), iy + s(19.0), &of_txt, (BODY_FACE, px(11.8), 400), H_TEXT_MUTED);
        self.text_right(insp_x1 - s(14.0) - of_w, iy + s(19.0), &range_txt, (BODY_FACE, px(12.2), 700), WHITE);

        let bar_x0 = insp_x0 + s(14.0);
        let bar_x1 = insp_x1 - s(14.0);
        let bar_y0 = iy + s(35.0);
        let bar_y1 = bar_y0 + s(8.0);
        self.round_pill(bar_x0, bar_y0, bar_x1, bar_y1, TRACK_BG, 1.0);
        let fill_x1 = bar_x0 + ((bar_x1 - bar_x0) * (pct / 100.0)).max(s(14.0));
        let end_col = if pct > 90.0 { WARN_RED } else { PINK };
        self.rounded_rect_grad_h(bar_x0, bar_y0, fill_x1, bar_y1, s(4.0), MINT, end_col, 1.0);
        self.fill(bar_x1 - s(11.0), bar_y0, bar_x1 - s(9.0), bar_y1, WHITE, 0.58);

        let (v_msg, v_col) = if pct > 90.0 {
            ("Tight VRAM — drop Texture detail", WARN_RED)
        } else if pct > 76.0 {
            ("Moderate headroom", AMBER)
        } else {
            ("Fits comfortably with headroom", MINT)
        };
        self.text(bar_x0, iy + s(60.0), v_msg, (BODY_FACE, px(11.0), 400), v_col);
        self.text_right(bar_x1, iy + s(60.0), "Calibrated", (BODY_FACE, px(11.0), 400), DIM);
        iy += vram_h + s(10.0);

        // ---- Card 2: Context Inspector (hovered/selected setting OR active Preset Summary)
        let active_id = ui.hover_inspect.or(ui.selected_inspect);
        let active_spec = active_id.and_then(|id| find_row_spec(id, cfg, hw));

        if let Some(spec) = active_spec {
            let desc_font = (BODY_FACE, px(12.2), 400);
            let desc_lines = self.wrap(&spec.insp_desc, desc_font, iw - s(32.0));
            let dl_n = desc_lines.len().min(5);
            let card_h = s(104.0) + dl_n as f32 * s(19.0);
            self.h_card(insp_x0, iy, insp_x1, iy + card_h, s(12.0), one);

            let sb_f = (BODY_FACE, px(10.5), 600);
            let sb_w = self.width(spec.sync_badge, sb_f) + s(14.0);
            let sb_x1 = insp_x1 - s(16.0);
            let sb_x0 = sb_x1 - sb_w;
            self.rounded_rect(sb_x0, iy + s(15.0), sb_x1, iy + s(34.0), s(6.0), H_BADGE_BG, 1.0);
            self.text_center((sb_x0 + sb_x1) * 0.5, iy + s(24.5), spec.sync_badge, sb_f, PEACH);

            let tfit = self.fitted(&spec.title, (BODY_FACE, px(14.2), 700), (sb_x0 - insp_x0 - s(24.0)).max(s(80.0)));
            self.text(insp_x0 + s(16.0), iy + s(24.5), &tfit, (BODY_FACE, px(14.2), 700), WHITE);

            let mut dy = iy + s(54.0);
            for line in desc_lines.iter().take(dl_n) {
                self.text(insp_x0 + s(16.0), dy, line, desc_font, LILAC);
                dy += s(19.0);
            }
            dy += s(10.0);

            if spec.modified {
                let rbw = s(134.0);
                let rbh = s(31.0);
                let ract = Action::ResetSingleSetting(spec.id);
                let rhov = !blocked && ui.hover_action == Some(ract);
                self.rounded_rect(insp_x0 + s(16.0), dy, insp_x0 + s(16.0) + rbw, dy + rbh, s(8.0), if rhov { (0x32, 0x1D, 0x4A) } else { H_BADGE_BG }, 1.0);
                self.rounded_outline(insp_x0 + s(16.0), dy, insp_x0 + s(16.0) + rbw, dy + rbh, s(8.0), one, (0x4D, 0x2A, 0x6E), 1.0);
                self.text_center(insp_x0 + s(16.0) + rbw * 0.5, dy + rbh * 0.5, "Reset to Default", (BODY_FACE, px(12.0), 600), PEACH);
                if !blocked {
                    hits.push(HitRect { x0: insp_x0 + s(16.0), y0: dy, x1: insp_x0 + s(16.0) + rbw, y1: dy + rbh, action: ract, row_idx: None });
                }
            } else {
                let dtxt = format!("At Hurricane recommended default ({})", spec.default_label);
                let dfit = self.fitted(&dtxt, (BODY_FACE, px(11.5), 400), iw - s(32.0));
                self.text(insp_x0 + s(16.0), dy + s(12.0), &dfit, (BODY_FACE, px(11.5), 400), DIM);
            }
            iy += card_h + s(14.0);
        } else {
            // Default Idle State: Active Preset Summary Card
            let p_name = format!("{} Preset", preset_short_name(cfg.graphics_preset));
            let p_desc = preset_description(cfg.graphics_preset);
            let desc_font = (BODY_FACE, px(12.2), 400);
            let dlines = self.wrap(p_desc, desc_font, iw - s(32.0));
            let dl_n = dlines.len().min(3);
            let summary_rows: [(&str, String); 6] = [
                ("Graphics tier", preset_tier_label(cfg.graphics_preset).into()),
                ("Upscaling", format!("{} · {}", cfg.upscaler.to_ascii_uppercase(), title_case(&cfg.upscaler_mode))),
                ("Frame generation", if cfg.frame_generation == "off" { "Off".into() } else { cfg.frame_generation.to_ascii_uppercase() }),
                ("Texture detail", title_case(&cfg.texture_detail)),
                ("Crowds & traffic", format!("{} / {}", cfg.ped_density, cfg.vehicle_density)),
                ("RT baseline", if cfg.graphics_preset == GraphicsPreset::Ultra { "PS5 Pro RT Ultra".into() } else { "Hurricane RT Medium".into() }),
            ];
            let card_h = s(78.0) + dl_n as f32 * s(19.0) + summary_rows.len() as f32 * s(23.0);
            self.h_card(insp_x0, iy, insp_x1, iy + card_h, s(12.0), one);
            self.text(insp_x0 + s(16.0), iy + s(24.0), &p_name, (BODY_FACE, px(14.2), 700), PEACH);
            let mut dy = iy + s(48.0);
            for line in dlines.iter().take(dl_n) {
                self.text(insp_x0 + s(16.0), dy, line, desc_font, LILAC);
                dy += s(19.0);
            }
            dy += s(6.0);
            self.fill(insp_x0 + s(16.0), dy, insp_x1 - s(16.0), dy + one, H_TOPBAR_BDR, 1.0);
            dy += s(16.0);
            for (k_lbl, v_lbl) in summary_rows {
                self.text(insp_x0 + s(16.0), dy, k_lbl, (BODY_FACE, px(12.0), 400), H_TEXT_MUTED);
                let vfit = self.fitted(&v_lbl, (BODY_FACE, px(12.0), 600), iw * 0.56);
                self.text_right(insp_x1 - s(16.0), dy, &vfit, (BODY_FACE, px(12.0), 600), WHITE);
                dy += s(23.0);
            }
            iy += card_h + s(14.0);
        }

        // ---- Action Row: Show changed (N)  +  Reset section
        let act_h = s(34.0);
        let mod_n = cfg.modified_setting_count(hw);
        let sc_lbl = "Show changed ";
        let sc_cnt = format!("({mod_n})");
        let sc_f = (BODY_FACE, px(12.2), 600);
        let sc_w = self.width(sc_lbl, sc_f) + self.width(&sc_cnt, sc_f) + s(26.0);
        let sc_hov = !blocked && ui.hover_action == Some(Action::ToggleModifiedFilter);
        if ui.filter_modified_only {
            self.rounded_rect(insp_x0, iy, insp_x0 + sc_w, iy + act_h, s(8.0), ROW_SEL_L, 1.0);
            self.rounded_outline(insp_x0, iy, insp_x0 + sc_w, iy + act_h, s(8.0), one, PINK, 0.90);
        } else {
            self.rounded_rect(insp_x0, iy, insp_x0 + sc_w, iy + act_h, s(8.0), H_CARD_TOP, 1.0);
            self.rounded_outline(insp_x0, iy, insp_x0 + sc_w, iy + act_h, s(8.0), one, if sc_hov { BORDER_HOVER } else { H_CARD_BDR }, 1.0);
        }
        let sc_lw = self.width(sc_lbl, sc_f);
        self.text(insp_x0 + s(13.0), iy + act_h * 0.5, sc_lbl, sc_f, if ui.filter_modified_only { PEACH } else { (0xD7, 0xC7, 0xEA) });
        self.text(insp_x0 + s(13.0) + sc_lw, iy + act_h * 0.5, &sc_cnt, sc_f, PINK);
        if !blocked {
            hits.push(HitRect { x0: insp_x0, y0: iy, x1: insp_x0 + sc_w, y1: iy + act_h, action: Action::ToggleModifiedFilter, row_idx: None });
        }

        let rs_lbl = "Reset section";
        let rs_f = (BODY_FACE, px(12.2), 500);
        let rs_w = self.width(rs_lbl, rs_f) + s(16.0);
        let rs_hov = !blocked && ui.hover_action == Some(Action::ResetSection);
        self.text_right(insp_x1 - s(6.0), iy + act_h * 0.5, rs_lbl, rs_f, if rs_hov { WHITE } else { H_TEXT_MUTED });
        if !blocked {
            hits.push(HitRect { x0: insp_x1 - rs_w, y0: iy, x1: insp_x1, y1: iy + act_h, action: Action::ResetSection, row_idx: None });
        }
    }

    // =========================================================================
    // PAGE 2: SHADERS (Offline Shader Pre-Loader styled with HURRICANE | VICE)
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
        let pad = s(24.0);
        let lx0 = x0 + pad;
        let lx1 = x1 - pad;
        let w = lx1 - lx0;
        let sp = &ui.shader_prep;
        let warn = sp.is_warn_state();

        // 1. Hero Banner Card
        let hy0 = y0 + s(16.0);
        let hh = s(88.0);
        let hy1 = hy0 + hh;
        if warn {
            self.rounded_rect_grad_h(lx0, hy0, lx1, hy1, s(12.0), (0x2A, 0x1B, 0x1A), H_CARD_BOT, 0.99);
            self.rounded_outline(lx0, hy0, lx1, hy1, s(12.0), one, AMBER, 0.55);
        } else {
            self.h_card(lx0, hy0, lx1, hy1, s(12.0), one);
        }

        let stat_w = s(122.0);
        let stat_gap = s(10.0);
        let stats_total = stat_w * 3.0 + stat_gap * 2.0;
        let sx_start = lx1 - s(16.0) - stats_total;
        let stat_y0 = hy0 + s(14.0);
        let stat_y1 = hy1 - s(14.0);

        let cached_n = sp.done.max(sp.cached_estimate);
        let cached_txt = if cached_n > 0 { fmt_commas(cached_n) } else { "0".into() };
        let repl_txt = format!("{} / 96", ui.setup_report.shader_dxil_count);
        let jobs = cfg.effective_preload_threads(hw);
        let jobs_txt = if hw.vendor == GpuVendor::Amd { format!("AMD {jobs}T") } else { format!("{jobs}T") };

        let stats = [
            ("CACHED SHADERS", cached_txt, if warn { AMBER } else { MINT }),
            ("REPLACEMENTS", repl_txt, if ui.setup_report.shader_dxil_count >= 96 { PEACH } else { AMBER }),
            ("WORKER CAP", jobs_txt, H_SKY),
        ];
        for (i, (lbl, val, col)) in stats.iter().enumerate() {
            let bx0 = sx_start + i as f32 * (stat_w + stat_gap);
            let bx1 = bx0 + stat_w;
            self.rounded_rect(bx0, stat_y0, bx1, stat_y1, s(9.0), H_RECESS_BG, 0.95);
            self.rounded_outline(bx0, stat_y0, bx1, stat_y1, s(9.0), one, H_TOPBAR_BDR, 1.0);
            self.text(bx0 + s(11.0), stat_y0 + s(17.0), lbl, (BODY_FACE, px(9.6), 700), DIM);
            self.text(bx0 + s(11.0), stat_y0 + s(40.0), val, (HEAD_FACE, px(18.0), 700), *col);
        }

        let hero_room = (sx_start - lx0 - s(32.0)).max(s(220.0));
        let hero_title = if warn && !sp.is_running() {
            "Shader Pre-Warm Recommended"
        } else {
            "Offline Shader Pre-Loader"
        };
        let hero_desc = if let Some(ref r) = sp.rewarm_reason && warn && !sp.is_running() {
            r.as_str()
        } else {
            "Pre-compiles Xbox shaders into your GPU's DX12 cache before launch using your settings.ini effects and 96 verified replacements. Safe to pause and resume anytime."
        };
        self.text(lx0 + s(18.0), hy0 + s(25.0), hero_title, (BODY_FACE, px(16.5), 700), WHITE);
        let hlines = self.wrap(hero_desc, (BODY_FACE, px(12.0), 400), hero_room);
        for (li, line) in hlines.iter().take(2).enumerate() {
            self.text(lx0 + s(18.0), hy0 + s(49.0) + li as f32 * s(18.0), line, (BODY_FACE, px(12.0), 400), LILAC);
        }

        // 2. Mode Cards (Fast / Balanced / Full)
        let my_lbl = hy1 + s(16.0);
        self.text(lx0 + s(2.0), my_lbl, "CHOOSE PRE-LOAD DEPTH", (BODY_FACE, px(11.0), 700), H_TEXT_MUTED);
        self.text_right(lx1 - s(2.0), my_lbl, "Runs bin\\larp-hurricane.exe prepare-shaders", (BODY_FACE, px(11.0), 400), DIM);

        let mc_y0 = my_lbl + s(12.0);
        let mc_h = s(126.0);
        let mc_gap = s(12.0);
        let mc_w = (w - mc_gap * 2.0) / 3.0;
        for (i, mode) in PrepareModeChoice::ALL.into_iter().enumerate() {
            let mx0 = lx0 + i as f32 * (mc_w + mc_gap);
            let mx1 = mx0 + mc_w;
            let active = sp.mode == mode;
            let act = Action::SelectPrepareMode(mode);
            let hov = !blocked && !sp.is_running() && ui.hover_action == Some(act);
            if active {
                self.rounded_rect_grad_y(mx0, mc_y0, mx1, mc_y0 + mc_h, s(12.0), (0x2D, 0x14, 0x35), H_CARD_BOT, 0.98);
                self.rounded_outline(mx0, mc_y0, mx1, mc_y0 + mc_h, s(12.0), one, PINK, 0.80);
            } else {
                self.rounded_rect_grad_y(mx0, mc_y0, mx1, mc_y0 + mc_h, s(12.0), if hov { H_CARD_HOV } else { H_CARD_TOP }, H_CARD_BOT, 0.98);
                self.rounded_outline(mx0, mc_y0, mx1, mc_y0 + mc_h, s(12.0), one, if hov { H_PRESET_HOV } else { H_CARD_BDR }, 1.0);
            }
            self.text(mx0 + s(16.0), mc_y0 + s(22.0), mode.label(), (BODY_FACE, px(14.5), 700), if active { PEACH } else { WHITE });
            let (bbg, bfg) = match mode {
                PrepareModeChoice::Fast => (H_SKY_BG, H_SKY),
                PrepareModeChoice::Balanced => (H_BADGE_BG, PEACH),
                PrepareModeChoice::Full => (H_VIOLET_BG, H_VIOLET_TXT),
            };
            let bf = (BODY_FACE, px(9.8), 700);
            let bw = self.width(mode.badge(), bf) + s(14.0);
            self.rounded_rect(mx1 - s(14.0) - bw, mc_y0 + s(12.0), mx1 - s(14.0), mc_y0 + s(31.0), s(6.0), bbg, 1.0);
            self.text_center(mx1 - s(14.0) - bw * 0.5, mc_y0 + s(21.5), mode.badge(), bf, bfg);

            let dlines = self.wrap(mode.description(), (BODY_FACE, px(11.6), 400), mc_w - s(32.0));
            for (li, line) in dlines.iter().take(3).enumerate() {
                self.text(mx0 + s(16.0), mc_y0 + s(46.0) + li as f32 * s(17.0), line, (BODY_FACE, px(11.6), 400), LILAC);
            }

            let fy = mc_y0 + mc_h - s(27.0);
            self.fill(mx0 + s(16.0), fy, mx1 - s(16.0), fy + one, H_TOPBAR_BDR, 1.0);
            let cli = format!("--prepare-mode {}", mode.as_cli_arg());
            self.text(mx0 + s(16.0), fy + s(14.0), &cli, (BODY_FACE, px(10.8), 400), DIM);
            self.text_right(mx1 - s(16.0), fy + s(14.0), mode.eta_hint(), (BODY_FACE, px(10.8), 600), LILAC);

            if !blocked && !sp.is_running() {
                hits.push(HitRect { x0: mx0, y0: mc_y0, x1: mx1, y1: mc_y0 + mc_h, action: act, row_idx: None });
            }
        }

        // 3. Live Progress & Action Card
        let pc_y0 = mc_y0 + mc_h + s(12.0);
        let pc_h = s(144.0);
        let pc_y1 = pc_y0 + pc_h;
        self.h_card(lx0, pc_y0, lx1, pc_y1, s(12.0), one);

        let p_dot = match sp.run_state {
            PrepRunState::Running => PINK_HOVER,
            PrepRunState::Completed => MINT,
            PrepRunState::Failed => WARN_RED,
            PrepRunState::Paused => AMBER,
            PrepRunState::Idle => if warn { AMBER } else { MINT },
        };
        self.circle(lx0 + s(20.0), pc_y0 + s(24.0), s(4.2), p_dot, 1.0);
        let p_fit = self.fitted(&sp.phase_text, (BODY_FACE, px(13.2), 700), w - s(110.0));
        self.text(lx0 + s(32.0), pc_y0 + s(24.0), &p_fit, (BODY_FACE, px(13.2), 700), WHITE);
        let pct_txt = format!("{}%", sp.pct_int());
        self.text_right(lx1 - s(18.0), pc_y0 + s(24.0), &pct_txt, (HEAD_FACE, px(19.5), 700), PEACH);

        let bar_x0 = lx0 + s(18.0);
        let bar_x1 = lx1 - s(18.0);
        let bar_y0 = pc_y0 + s(45.0);
        let bar_y1 = bar_y0 + s(9.5);
        self.round_pill(bar_x0, bar_y0, bar_x1, bar_y1, TRACK_BG, 1.0);
        let ratio = sp.progress_ratio();
        if ratio > 0.005 {
            let fill_x1 = bar_x0 + ((bar_x1 - bar_x0) * ratio).max(s(12.0));
            self.rounded_rect_grad_h(bar_x0, bar_y0, fill_x1, bar_y1, s(4.8), MINT, PINK, 1.0);
        }

        let counts_txt = if sp.total > 0 {
            format!("{} / {} shaders  ·  {} errors", fmt_commas(sp.done), fmt_commas(sp.total), sp.errors)
        } else if sp.scanned_files > 0 {
            format!("{} files scanned  ·  {} unique shaders found", fmt_commas(sp.scanned_files), fmt_commas(sp.unique_shaders))
        } else if sp.cached_estimate > 0 {
            format!("~{} cached shaders on disk  ·  0 errors", fmt_commas(sp.cached_estimate))
        } else {
            "0 cached shaders  ·  Ready to start".to_owned()
        };
        let rate_txt = if sp.is_running() {
            if sp.rate_per_sec > 1.0 {
                format!("{}/s  ·  elapsed {:02}:{:02}", fmt_commas(sp.rate_per_sec.round() as u64), sp.elapsed_secs / 60, sp.elapsed_secs % 60)
            } else {
                format!("Working...  ·  elapsed {:02}:{:02}", sp.elapsed_secs / 60, sp.elapsed_secs % 60)
            }
        } else if sp.pipelines > 0 {
            format!("{} cached · {} translated · {} pipelines warmed", fmt_commas(sp.hits), fmt_commas(sp.misses), fmt_commas(sp.pipelines))
        } else {
            "Crash-safe resume journal active".to_owned()
        };
        self.text(bar_x0, bar_y1 + s(18.0), &counts_txt, (BODY_FACE, px(11.6), 400), H_TEXT_MUTED);
        self.text_right(bar_x1, bar_y1 + s(18.0), &rate_txt, (BODY_FACE, px(11.6), 400), H_TEXT_MUTED);

        let act_y0 = pc_y1 - s(46.0);
        let act_h = s(36.0);
        let act_mid = act_y0 + act_h * 0.5;
        let bf = (BODY_FACE, px(12.6), 700);
        if sp.is_running() {
            let bw = s(220.0);
            let hov = !blocked && ui.hover_action == Some(Action::PauseShaderPrep);
            self.rounded_rect(bar_x0, act_y0, bar_x0 + bw, act_y0 + act_h, s(8.0), if hov { H_CARD_HOV } else { H_RECESS_BG }, 1.0);
            self.rounded_outline(bar_x0, act_y0, bar_x0 + bw, act_y0 + act_h, s(8.0), one, AMBER, 0.80);
            let plbl = "Pause & Save Progress";
            let pw_t = self.width(plbl, bf);
            let px_bar = bar_x0 + (bw - pw_t) * 0.5 - s(7.0);
            self.fill(px_bar, act_mid - s(5.0), px_bar + s(2.5), act_mid + s(5.0), AMBER, 1.0);
            self.fill(px_bar + s(4.5), act_mid - s(5.0), px_bar + s(7.0), act_mid + s(5.0), AMBER, 1.0);
            self.text(px_bar + s(13.0), act_mid, plbl, bf, AMBER);
            if !blocked {
                hits.push(HitRect { x0: bar_x0, y0: act_y0, x1: bar_x0 + bw, y1: act_y0 + act_h, action: Action::PauseShaderPrep, row_idx: None });
            }
        } else {
            let lbl = match sp.run_state {
                PrepRunState::Paused => "RESUME PRE-LOADING",
                PrepRunState::Completed => "RE-VERIFY SHADERS",
                _ => "START PRE-LOADING",
            };
            let bw = s(212.0);
            let hov = !blocked && ui.hover_action == Some(Action::StartShaderPrep);
            let (c0, c1) = if hov { (PINK_HOVER, PEACH_HI) } else { (PINK, PINK_HOVER) };
            self.slanted_glow(bar_x0 + s(3.0), act_y0, bar_x0 + bw, act_y0 + act_h, s(8.0), -10.0, s(9.0), PINK, 0.28);
            self.slanted_rounded_rect_grad_diag(bar_x0 + s(3.0), act_y0, bar_x0 + bw, act_y0 + act_h, s(8.0), -10.0, c0, c1, 1.0);
            let lw = self.width(lbl, bf);
            let tri_sz = s(10.5);
            let sx = bar_x0 + s(3.0) + (bw - s(3.0) - (tri_sz + s(7.0) + lw)) * 0.5;
            self.filled_play_triangle(sx + tri_sz * 0.45, act_mid, tri_sz, SELECT_INK, 0.96);
            self.text(sx + tri_sz + s(7.0), act_mid, lbl, bf, SELECT_INK);
            if !blocked {
                hits.push(HitRect { x0: bar_x0, y0: act_y0, x1: bar_x0 + bw, y1: act_y0 + act_h, action: Action::StartShaderPrep, row_idx: None });
            }

            let ob_x0 = bar_x0 + bw + s(14.0);
            let ob_w = s(168.0);
            let ob_hov = !blocked && ui.hover_action == Some(Action::OpenShadersFolder);
            self.rounded_rect(ob_x0, act_y0, ob_x0 + ob_w, act_y0 + act_h, s(8.0), if ob_hov { H_CARD_HOV } else { (0x20, 0x15, 0x30) }, 1.0);
            self.rounded_outline(ob_x0, act_y0, ob_x0 + ob_w, act_y0 + act_h, s(8.0), one, if ob_hov { H_PRESET_HOV } else { (0x3B, 0x26, 0x54) }, 1.0);
            self.text_center(ob_x0 + ob_w * 0.5, act_mid, "Open Shaders Folder", (BODY_FACE, px(12.0), 600), BODY_TEXT);
            if !blocked {
                hits.push(HitRect { x0: ob_x0, y0: act_y0, x1: ob_x0 + ob_w, y1: act_y0 + act_h, action: Action::OpenShadersFolder, row_idx: None });
            }

            let cb_w = s(168.0);
            let cb_x0 = bar_x1 - cb_w;
            let cb_hov = !blocked && ui.hover_action == Some(Action::OpenShaderCacheModal);
            self.rounded_rect(cb_x0, act_y0, bar_x1, act_y0 + act_h, s(8.0), if cb_hov { (0x33, 0x18, 0x2B) } else { (0x25, 0x12, 0x20) }, 1.0);
            self.rounded_outline(cb_x0, act_y0, bar_x1, act_y0 + act_h, s(8.0), one, (0x54, 0x24, 0x3B), 1.0);
            self.text_center((cb_x0 + bar_x1) * 0.5, act_mid, "Reset Shader Cache", (BODY_FACE, px(12.0), 600), WARN_RED);
            if !blocked {
                hits.push(HitRect { x0: cb_x0, y0: act_y0, x1: bar_x1, y1: act_y0 + act_h, action: Action::OpenShaderCacheModal, row_idx: None });
            }
        }

        // 4. Bottom 3-Column Sync Strip
        let st_y0 = pc_y1 + s(12.0);
        let st_h = (y1 - s(14.0) - st_y0).clamp(s(48.0), s(60.0));
        let st_gap = s(10.0);
        let st_w = (w - st_gap * 2.0) / 3.0;
        let tiles = [
            ("Screen-Effect Signature (settings.ini)", sp.effects_summary.as_str(), WHITE),
            ("Protected Streaming Cache", "cache\\dstorage is NEVER deleted on clear", MINT),
            ("Safe Resume & Crash Journal", "Skips already-warmed pipelines", WHITE),
        ];
        for (i, (k_lbl, v_lbl, v_col)) in tiles.iter().enumerate() {
            let tx0 = lx0 + i as f32 * (st_w + st_gap);
            let tx1 = tx0 + st_w;
            self.h_card(tx0, st_y0, tx1, st_y0 + st_h, s(10.0), one);
            self.text(tx0 + s(14.0), st_y0 + st_h * 0.34, k_lbl, (BODY_FACE, px(10.5), 400), DIM);
            let vfit = self.fitted(v_lbl, (BODY_FACE, px(11.6), 600), st_w - s(28.0));
            self.text(tx0 + s(14.0), st_y0 + st_h * 0.68, &vfit, (BODY_FACE, px(11.6), 600), *v_col);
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
        let pad = s(24.0);
        let lx0 = x0 + pad;
        let rx1 = x1 - pad;
        let cy0 = y0 + s(16.0);
        let cy1 = y1 - s(14.0);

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
                    "Fat-LTO {} · AMD UMA & FSR FG fixes · Native PC controls · Offline Shader Pre-Loader",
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
