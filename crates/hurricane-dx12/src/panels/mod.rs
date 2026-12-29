//! Panels of ours over the picture (`docs/PC_RENDER.md`, "Panels"): how the game runs (F9) and the player's settings (F10).
//!
//! A thread of its own has them. It hears the keys from the window, reads the pads while the menu is open, does what the player wants, and paints a
//! panel anew when something on it has changed. The renderer asks with every picture what lies over it: a look at one number as long as nothing does.
mod controls;
mod figures;
mod load;
mod menu;
mod page;
mod paint;
mod studio;
pub(crate) mod waiting;

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use hurricane_input::{mnk, pad};
use larp_overlay::settings::{SettingsView, Target};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ClipCursor, ShowCursor, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::{render, settings};
use figures::Figures;
use load::Load;
use menu::{Act, Do, Is, Item, Leaf, Menu};
use studio::StudioFit;

/// A panel as it lies over a picture.
pub(crate) struct Pane {
    /// Its upper left corner in the picture.
    pub(crate) at: [u32; 2],
    pub(crate) size: [u32; 2],
    /// Row by row: blue in the lowest byte, green, red, and how much it covers. The colours are multiplied by that.
    pub(crate) texels: Vec<u32>,
}

/// The menu is open.
static OPEN: AtomicBool = AtomicBool::new(false);
/// How much there is of the figures: none, how fast the game runs, all.
static FIGURES: AtomicU8 = AtomicU8::new(0);
/// The size of the pictures the panels lie over: width, height.
static PICTURE: AtomicU64 = AtomicU64::new(0);
/// Something lies over them.
static ANY: AtomicBool = AtomicBool::new(false);
static PANES: Mutex<Vec<Arc<Pane>>> = Mutex::new(Vec::new());
static THREAD: OnceLock<Sender<Event>> = OnceLock::new();

/// What the thread hears of.
enum Event {
    /// The menu was opened or closed, there are more or fewer figures, or the picture has another size.
    Changed,
    /// A key went down while the menu is open; again and again as long as it is held.
    Key { vk: u8, again: bool },
    /// Mouse pointer moved inside the game window while F10 is open.
    PointerMove { x: i32, y: i32 },
    /// Left mouse button pressed/released while F10 is open.
    PointerButton { x: i32, y: i32, down: bool },
    /// Mouse wheel scrolled while F10 is open.
    Wheel { delta: i16 },
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

fn tell(event: Event) {
    if let Some(thread) = THREAD.get() {
        let _ = thread.send(event);
    }
}

/// Begins the thread that has the panels. Without it there are none, and the game runs as well.
pub fn install() {
    let (say, heard) = channel();
    match std::thread::Builder::new().name("pc-panels".into()).spawn(move || Panels::default().run(&heard)) {
        Ok(_) => _ = THREAD.set(say),
        Err(e) => tracing::warn!("panels: there are none: {e}"),
    }
    let begins = std::env::var("LARP_PERF_OVERLAY").unwrap_or_default();
    let figures = match begins.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" => 0,
        "mini" | "small" | "simple" => 1,
        _ => 2,
    };
    FIGURES.store(figures, Relaxed);
    if figures > 0 {
        tell(Event::Changed);
    }
}

/// The menu is open: pads, keys and the mouse are its own.
pub fn open() -> bool {
    OPEN.load(Relaxed)
}

/// What lies over a picture of this size.
pub(crate) fn over(size: [u32; 2]) -> Vec<Arc<Pane>> {
    let picture = u64::from(size[0]) << 32 | u64::from(size[1]);
    if PICTURE.load(Relaxed) != picture {
        PICTURE.store(picture, Relaxed);
        tell(Event::Changed);
    }
    if ANY.load(Acquire) { lock(&PANES).clone() } else { Vec::new() }
}

/// A message for the game's window. True: it was for a panel, and Windows has nothing more to do with it.
pub(crate) fn message(message: u32, wparam: usize, lparam: isize) -> bool {
    const F9: usize = 0x78;
    const F10: usize = 0x79;
    const STILL_DOWN: isize = 1 << 30;
    if THREAD.get().is_none() {
        return false;
    }
    let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
    let again = lparam & STILL_DOWN != 0;
    match (wparam, message) {
        (F9 | F10, WM_KEYUP | WM_SYSKEYUP) => true,
        (F9, _) if down => {
            if !again {
                FIGURES.store((FIGURES.load(Relaxed) + 1) % 3, Relaxed);
                tell(Event::Changed);
            }
            true
        }
        (F10, _) if down => {
            if !again {
                let was = OPEN.fetch_xor(true, Relaxed);
                if !was {
                    // Release any cursor clip and reveal cursor for Hurricane Studio F10 mouse use.
                    // SAFETY: plain Win32 UI calls on the window thread.
                    unsafe {
                        let _ = ClipCursor(std::ptr::null());
                        while ShowCursor(1) < 0 {}
                    }
                }
                tell(Event::Changed);
            }
            true
        }
        (_, WM_MOUSEMOVE) if open() => {
            let x = (lparam as u32 & 0xFFFF) as i16 as i32;
            let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
            // Keep cursor free while F10 is open even if a background mod or TrueKeys re-clips.
            // SAFETY: plain Win32 call on the window thread.
            unsafe { let _ = ClipCursor(std::ptr::null()); }
            tell(Event::PointerMove { x, y });
            true
        }
        (_, WM_LBUTTONDOWN | WM_LBUTTONUP) if open() => {
            let x = (lparam as u32 & 0xFFFF) as i16 as i32;
            let y = ((lparam as u32 >> 16) & 0xFFFF) as i16 as i32;
            tell(Event::PointerButton { x, y, down: message == WM_LBUTTONDOWN });
            true
        }
        (_, WM_MOUSEWHEEL) if open() => {
            let delta = ((wparam >> 16) & 0xFFFF) as i16;
            tell(Event::Wheel { delta });
            true
        }
        (_, WM_KEYUP | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR) => open(),
        _ if down && open() => {
            tell(Event::Key { vk: which(wparam, lparam), again });
            true
        }
        _ => false,
    }
}

/// The key that went down: of those there are two of, which one.
fn which(wparam: usize, lparam: isize) -> u8 {
    const EXTENDED: isize = 1 << 24;
    const SHIFT: usize = 0x10;
    const CONTROL: usize = 0x11;
    const ALT: usize = 0x12;
    let right = lparam & EXTENDED != 0;
    match wparam {
        // SAFETY: a plain question.
        SHIFT => match unsafe { MapVirtualKeyW((lparam >> 16 & 0xff) as u32, MAPVK_VSC_TO_VK_EX) } {
            0xa1 => 0xa1,
            _ => 0xa0,
        },
        CONTROL => 0xa2 + u8::from(right),
        ALT => 0xa4 + u8::from(right),
        other => other as u8,
    }
}

/// What a key wants of the menu. (Held down, only the ones that go somewhere do it again.)
fn wanted(vk: u8, again: bool) -> Option<Do> {
    let what = match vk {
        0x26 => Do::Up,
        0x28 => Do::Down,
        0x25 => Do::Left,
        0x27 => Do::Right,
        0x0d => Do::Enter,
        0x1b => Do::Back,
        0x21 => Do::LeafBefore,
        0x22 | 0x09 => Do::LeafAfter,
        _ => return None,
    };
    (!again || matches!(what, Do::Up | Do::Down | Do::Left | Do::Right)).then_some(what)
}

/// The pads as the menu uses them: what goes down counts, and a direction that is held counts again and again.
#[derive(Default)]
struct Pads {
    held: Option<u32>,
    again: Option<(u32, Instant)>,
}

impl Pads {
    const DIRECTIONS: u32 = pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT;
    const FIRST: Duration = Duration::from_millis(350);
    const EVERY: Duration = Duration::from_millis(90);

    /// The buttons that are pressed; the left stick is the four of the cross as well.
    fn buttons(now: &pad::PadState) -> u32 {
        let far = |v: f32, less: u32, more: u32| match v {
            ..=-0.6 => less,
            0.6.. => more,
            _ => 0,
        };
        now.buttons | far(now.left_y, pad::DOWN, pad::UP) | far(now.left_x, pad::LEFT, pad::RIGHT)
    }

    fn read(&mut self, buttons: u32, now: Instant) -> Option<Do> {
        // (What is held while the menu opens was meant for the game.)
        let before = self.held.replace(buttons).unwrap_or(buttons);
        let new = buttons & !before;
        let mut what = new;
        if new & Self::DIRECTIONS != 0 {
            self.again = Some((new & Self::DIRECTIONS, now + Self::FIRST));
        } else if let Some((which, at)) = self.again {
            if buttons & which == 0 {
                self.again = None;
            } else if now >= at {
                self.again = Some((which, now + Self::EVERY));
                what |= which;
            }
        }
        let all = [
            (pad::UP, Do::Up),
            (pad::DOWN, Do::Down),
            (pad::LEFT, Do::Left),
            (pad::RIGHT, Do::Right),
            (pad::A, Do::Enter),
            (pad::B, Do::Back),
            (pad::LEFT_SHOULDER, Do::LeafBefore),
            (pad::RIGHT_SHOULDER, Do::LeafAfter),
        ];
        all.iter().find(|(button, _)| what & button != 0).map(|&(_, what)| what)
    }
}

/// Whether the active GPU is non-NVIDIA (AMD/Intel), used to hide NVIDIA-only F10 options.
fn is_non_nvidia_gpu() -> bool {
    render::card_vendor_device().is_some_and(|(vendor, _)| vendor != 0x10DE)
}

fn is_nvidia_only_key(key: &str) -> bool {
    matches!(key, "reflex" | "ray_reconstruction" | "dlss_preset" | "frame_warp" | "frame_warp_reach")
}

/// Maps setting keys into Hurricane's 4 AAA F10 categories (`Graphics`, `Display`, `Advanced Graphics`, `Controls`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum F10Tab {
    Graphics,
    Display,
    Advanced,
    Controls,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum F10Section {
    // Graphics
    Upscaling,
    RayTracing,
    ShadowsWorld,
    // Display
    WindowPacing,
    Hdr,
    HudOverlay,
    // Advanced Graphics
    Environment,
    PostProcess,
    EngineAz,
    // Controls
    Camera,
}

impl F10Section {
    const fn title(self) -> &'static str {
        match self {
            Self::Upscaling => "Upscaling & Frame Generation",
            Self::RayTracing => "Ray Tracing & Lighting",
            Self::ShadowsWorld => "Shadows, Textures & World",
            Self::WindowPacing => "Window & Pacing",
            Self::Hdr => "HDR Calibration",
            Self::HudOverlay => "HUD & Overlay",
            Self::Environment => "Environment & Population",
            Self::PostProcess => "Post-Processing & Effects",
            Self::EngineAz => "Engine Settings (A–Z)",
            Self::Camera => "Camera",
        }
    }

    const fn sort_alpha(self) -> bool {
        matches!(
            self,
            Self::RayTracing
                | Self::ShadowsWorld
                | Self::Environment
                | Self::PostProcess
                | Self::EngineAz
        )
    }
}

fn is_unused_console_field(key: &str) -> bool {
    matches!(key, "desired_fps" | "graphics_quality_preset" | "texture_quality" | "sharpen_intensity")
}

fn classify_f10_tab_and_section(key: &str) -> (F10Tab, F10Section) {
    match key {
        // Graphics -> Upscaling & Frame Generation
        "upscaler"
        | "upscaler_mode"
        | "dlss_preset"
        | "upscaler_sharpening"
        | "frame_generation"
        | "frame_generator"
        | "reflex"
        | "ray_reconstruction" => (F10Tab::Graphics, F10Section::Upscaling),
        // Graphics -> Ray Tracing & Lighting
        "global_illumination_quality"
        | "lighting_quality"
        | "full_reflections"
        | "reflection_quality"
        | "rt_ultra"
        | "ultra_gi" => (F10Tab::Graphics, F10Section::RayTracing),
        // Graphics -> Shadows, Textures & World
        "directional_shadow_quality"
        | "shadow_smoothing"
        | "sharper_textures"
        | "sun_shadow_distance"
        | "texture_detail"
        | "volumetrics_quality"
        | "water_quality" => (F10Tab::Graphics, F10Section::ShadowsWorld),
        // Display -> Window & Pacing
        "resolution"
        | "display_mode"
        | "frame_rate"
        | "frame_pacing"
        | "gamma"
        | "exposure" => (F10Tab::Display, F10Section::WindowPacing),
        // Display -> HDR Calibration
        "hdr"
        | "hdr_peak_brightness"
        | "hdr_brightness"
        | "hdr_black_level"
        | "hdr_paper_white" => (F10Tab::Display, F10Section::Hdr),
        // Display -> HUD & Overlay
        "panel_scale"
        | "panel_position"
        | "menu_scale"
        | "overlay_opacity" => (F10Tab::Display, F10Section::HudOverlay),
        // Advanced Graphics -> Environment & Population
        "crowd_density"
        | "fast_simulation"
        | "rain_fix"
        | "traffic_density"
        | "tree_lod_scale"
        | "draw_scale" => (F10Tab::Advanced, F10Section::Environment),
        // Advanced Graphics -> Post-Processing & Effects
        "aim_vignette"
        | "dark_edges"
        | "depth_of_field"
        | "heat_haze"
        | "lens_flares_screen_res_div_exponent"
        | "motion_blur"
        | "motion_blur_limit"
        | "motion_blur_scale"
        | "taa"
        | "vignette" => (F10Tab::Advanced, F10Section::PostProcess),
        // Controls -> Camera
        "first_person" | "first_person_fov" => (F10Tab::Controls, F10Section::Camera),
        // Advanced Graphics -> Engine Settings (A–Z)
        _ => (F10Tab::Advanced, F10Section::EngineAz),
    }
}

fn f10_manual_rank(key: &str) -> usize {
    const ORDER: &[&str] = &[
        // Graphics -> Upscaling & Frame Generation
        "upscaler",
        "upscaler_mode",
        "dlss_preset",
        "upscaler_sharpening",
        "frame_generation",
        "frame_generator",
        "reflex",
        "ray_reconstruction",
        // Display -> Window & Pacing
        "resolution",
        "display_mode",
        "frame_rate",
        "frame_pacing",
        "gamma",
        "exposure",
        // Display -> HDR Calibration
        "hdr",
        "hdr_peak_brightness",
        "hdr_brightness",
        "hdr_black_level",
        "hdr_paper_white",
        // Display -> HUD & Overlay
        "panel_scale",
        "panel_position",
        "menu_scale",
        "overlay_opacity",
        // Controls -> Camera
        "first_person",
        "first_person_fov",
    ];
    ORDER.iter().position(|&k| k == key).unwrap_or(ORDER.len())
}

fn friendly_label(key: &str, fallback: &'static str) -> &'static str {
    match key {
        // Graphics
        "upscaler" => "Upscaling",
        "upscaler_mode" => "Upscaling Quality",
        "dlss_preset" => "DLSS Model Preset",
        "upscaler_sharpening" => "Image Sharpness",
        "frame_generation" => "Frame Generation",
        "frame_generator" => "Frame Generator",
        "reflex" => "NVIDIA Reflex",
        "ray_reconstruction" => "Ray Reconstruction",
        "full_reflections" => "Full-Detail RT Reflections",
        "global_illumination_quality" => "Global Illumination Quality",
        "lighting_quality" => "Lighting Quality",
        "reflection_quality" => "Reflection Quality",
        "rt_ultra" => "RT Reflection Tuning",
        "ultra_gi" => "Ultra Global Illumination",
        "directional_shadow_quality" => "Sun Shadow Quality",
        "shadow_smoothing" => "Soft Lamp Shadows",
        "sharper_textures" => "Sharper Textures",
        "sun_shadow_distance" => "Sun Shadow Distance",
        "texture_detail" => "Texture Detail",
        "volumetrics_quality" => "Volumetrics Quality",
        "water_quality" => "Water Quality",
        // Display
        "resolution" => "Resolution",
        "display_mode" => "Display Mode",
        "frame_rate" => "Frame Rate Cap",
        "frame_pacing" => "Adaptive Frame Pacing",
        "gamma" => "Brightness / Gamma",
        "exposure" => "Exposure Offset",
        "hdr" => "HDR Output",
        "hdr_peak_brightness" => "HDR Peak Brightness",
        "hdr_brightness" => "HDR Brightness",
        "hdr_black_level" => "HDR Black Level",
        "hdr_paper_white" => "HDR UI Brightness",
        "panel_scale" => "Performance HUD Size (F9)",
        "panel_position" => "Performance HUD Corner",
        "menu_scale" => "Menu Size (F10)",
        "overlay_opacity" => "Overlay Opacity",
        // Advanced -> Environment & Population
        "crowd_density" => "Crowd Density",
        "draw_scale" => "World Draw Scale",
        "fast_simulation" => "Fast Background Simulation",
        "rain_fix" => "Rain Fix Override",
        "traffic_density" => "Traffic Density",
        "tree_lod_scale" => "Tree Draw Distance",
        // Advanced -> Post-Processing & Effects
        "aim_vignette" => "Aim & Speed Vignette",
        "dark_edges" => "Dark Screen Edges",
        "depth_of_field" => "Depth of Field",
        "heat_haze" => "Heat Haze",
        "lens_flares_screen_res_div_exponent" => "Lens Flare Resolution Shift",
        "motion_blur" => "Motion Blur",
        "motion_blur_limit" => "Motion Blur Limit",
        "motion_blur_scale" => "Motion Blur Scale",
        "taa" => "Temporal Anti-Aliasing",
        "vignette" => "Vignette",
        // Advanced -> Engine Settings (A–Z)
        "alpha_transmission" => "Alpha Transmission",
        "async_compute_enabled" => "Async Compute",
        "bvh_quality" => "BVH Ray-Tracing Structure Quality",
        "damage_models_enabled" => "Damage Models",
        "decal_quality" => "Decal Quality",
        "decoration_resolution_shift" => "Decoration Texture Shift",
        "deepsurface_quality" => "Deep Surface Quality",
        "directional_screen_space_shadow_quality" => "Sun Screen-Space Shadows",
        "fur_display_quality" => "Fur Display Quality",
        "grass_lod" => "Grass Detail Distance",
        "hair_gpu_memory_budget" => "Hair Memory Budget",
        "hair_simulation_quality" => "Hair Simulation Quality",
        "imposter_quality" => "Imposter Quality",
        "local_shadow_quality" => "Local Shadow Quality",
        "lod_scale" => "Object Detail Distance",
        "manual_mip_bias" => "Texture Level Bias",
        "map_msaa" => "Map Multisampling",
        "max_tex_upgrades_per_frame" => "Texture Upgrades Per Frame",
        "mirror_quality" => "Mirror Quality",
        "particle_quality" => "Particle Quality",
        "ped_max_texture_quality" => "Character Texture Limit",
        "ped_prop_max_texture_quality" => "Character Props Texture Limit",
        "pom_quality" => "Parallax Occlusion Quality",
        "rt_directional_shadows" => "Ray-Traced Sun Shadows",
        "rt_dynamic_shadows" => "Ray-Traced Moving Shadows",
        "rt_local_shadows" => "Ray-Traced Local Shadows",
        "rt_lod_light_shadows" => "Ray-Traced Distant Lights",
        "shadow_alpha_shadow_quality" => "See-Through Shadow Quality",
        "shadow_alpha_tinted_shadows" => "Tinted See-Through Shadows",
        "shadow_grass_shadows" => "Grass Shadows",
        "shadow_long_shadows" => "Long Shadows",
        "shadow_particle_shadows" => "Particle Shadows",
        "shadow_soft_shadows" => "Soft Shadows",
        "small_cull_threshold" => "Small Object Cull Size",
        "ssro_sample_count" => "Screen-Space Reflection Samples",
        "subsurface_scatter_quality" => "Subsurface Scattering",
        "tessellation" => "Tessellation",
        "tex_lod_scale_buildings" => "Texture Distance: Buildings",
        "tex_lod_scale_global" => "Texture Distance: All",
        "tex_lod_scale_hd" => "Texture Distance: HD Models",
        "tex_lod_scale_lod" => "Texture Distance: Distant",
        "tex_lod_scale_mat_high" => "Texture Distance: High Materials",
        "tex_lod_scale_mat_low" => "Texture Distance: Low Materials",
        "tex_lod_scale_mat_med" => "Texture Distance: Medium Materials",
        "tex_lod_scale_objects" => "Texture Distance: Objects",
        "tex_lod_scale_orphan_hd" => "Texture Distance: Lone HD",
        "tex_lod_scale_slod1" => "Texture Distance: Far 1",
        "tex_lod_scale_slod2" => "Texture Distance: Far 2",
        "tex_lod_scale_slod3" => "Texture Distance: Far 3",
        "tex_lod_scale_slod4" => "Texture Distance: Far 4",
        "texture_streaming_quality" => "Texture Streaming Quality",
        "timecycle_quality" => "Time-of-Day Quality",
        "transfer_queues_enabled" => "Transfer Queues",
        "tree_quality" => "Tree Quality",
        "tree_tessellation_enabled" => "Tree Tessellation",
        "vehicle_hd_count" => "High-Detail Vehicles",
        "vehicle_lod_bias" => "Vehicle Detail Bias",
        "vehicle_max_texture_quality" => "Vehicle Texture Limit",
        "volumetrics_lighting_quality" => "Volumetric Lighting Quality",
        "volumetrics_raymarch_resolution_unclamped" => "Volumetric Full Resolution",
        "vrs_enabled" => "Variable-Rate Shading",
        "water_lighting_quality" => "Water Lighting Quality",
        "water_reflection_res_x" => "Water Reflection Width",
        "water_reflection_res_y" => "Water Reflection Height",
        "water_reflection_ssr" => "Water Screen-Space Reflections",
        "water_simulation_quality" => "Water Simulation Quality",
        "water_surface_wave_sim_quality" => "Water Wave Simulation",
        "water_tessellation_quality" => "Water Tessellation",
        "weapon_max_texture_quality" => "Weapon Texture Limit",
        "world_height_shadow_quality" => "Height-Map Shadow Quality",
        // Controls
        "first_person" => "First-Person Camera (F7)",
        "first_person_fov" => "First-Person FOV",
        _ => fallback,
    }
}

/// All settings as the menu shows them: 4 clean AAA categories synced with the Launcher.
fn leaves() -> Vec<Leaf> {
    let hide_nv = is_non_nvidia_gpu();
    let all: Vec<_> = settings::shown()
        .into_iter()
        .filter(|o| !(hide_nv && is_nvidia_only_key(o.def.key)))
        .filter(|o| !(is_unused_console_field(o.def.key) && o.pick.is_none() && o.fixed.is_none()))
        .collect();
    let collect_tab = |tab: F10Tab| -> Vec<Item> {
        let mut subset: Vec<_> = all
            .iter()
            .filter(|o| classify_f10_tab_and_section(o.def.key).0 == tab)
            .map(|o| (classify_f10_tab_and_section(o.def.key).1, o))
            .collect();
        subset.sort_by(|&(sec_a, a), &(sec_b, b)| {
            sec_a.cmp(&sec_b).then_with(|| {
                if sec_a.sort_alpha() {
                    let la = friendly_label(a.def.key, a.def.label).to_ascii_lowercase();
                    let lb = friendly_label(b.def.key, b.def.label).to_ascii_lowercase();
                    la.cmp(&lb)
                } else {
                    f10_manual_rank(a.def.key).cmp(&f10_manual_rank(b.def.key))
                }
            })
        });
        subset
            .into_iter()
            .map(|(sec, o)| item(o, sec.title()))
            .collect()
    };
    let mut ctrl = controls::leaf();
    let mut ctrl_items = collect_tab(F10Tab::Controls);
    ctrl_items.append(&mut ctrl.items);
    ctrl.items = ctrl_items;
    vec![
        Leaf { name: "Graphics", items: collect_tab(F10Tab::Graphics) },
        Leaf { name: "Display", items: collect_tab(F10Tab::Display) },
        Leaf { name: "Advanced Graphics", items: collect_tab(F10Tab::Advanced) },
        ctrl,
    ]
}

fn format_choice(key: &str, text: &str) -> String {
    match (key, text) {
        ("dlss_preset", "auto") => "Auto".into(),
        ("dlss_preset", "e") => "Preset E (CNN)".into(),
        ("dlss_preset", "j") => "Preset J".into(),
        ("dlss_preset", "k") => "Preset K".into(),
        ("dlss_preset", "l") => "Preset L".into(),
        ("dlss_preset", "m") => "Preset M".into(),
        ("resolution", _) => text.replace('x', "×"),
        ("frame_rate", "unlimited") => "Unlimited".into(),
        ("hdr_paper_white", _) | ("hdr_peak_brightness", _) => format!("{text} nits"),
        ("first_person_fov", _) => format!("{text}°"),
        (_, "dlss") => "DLSS".into(),
        (_, "fsr") => "FSR".into(),
        (_, "xess") => "XeSS".into(),
        (_, "mvfg") => "MVFG".into(),
        (_, "off") => "Off".into(),
        (_, "on") => "On".into(),
        (_, "boost") => "Boost".into(),
        (_, "auto") => "Auto".into(),
        (_, "low") => "Low".into(),
        (_, "medium") => "Medium".into(),
        (_, "high") => "High".into(),
        (_, "ultra") => "Ultra".into(),
        (_, "ultra+") => "Ultra+".into(),
        (_, "borderless") => "Borderless".into(),
        (_, "windowed") => "Windowed".into(),
        (_, "crisp") => "Crisp".into(),
        (_, "max") => "Max".into(),
        (_, "sharp") => "Sharp".into(),
        (_, "soft") => "Soft".into(),
        (_, "linear") => "Linear".into(),
        (_, "quadratic") => "Quadratic".into(),
        (_, "launcher") => "Launcher".into(),
        (_, "game") => "Game".into(),
        (_, "full") => "Full".into(),
        (_, "1 level down") => "1 Level Down".into(),
        (_, "2 levels down") => "2 Levels Down".into(),
        (_, "native") => "Native (DLAA)".into(),
        (_, "ultra quality") => "Ultra Quality".into(),
        (_, "quality") => "Quality".into(),
        (_, "balanced") => "Balanced".into(),
        (_, "performance") => "Performance".into(),
        (_, "ultra performance") => "Ultra Performance".into(),
        _ => text.to_owned(),
    }
}

/// Choice indices offered in Native DX12 F10 for `def`.
/// Offers all 16:9 `TITLE_SIZES` plus every non-16:9 / ultrawide preset covered by in-process
/// `larp-ultrawide` hosted pools (keeping `current` visible if saved so indexing never shifts).
fn visible_choice_indices(def: &larp_game::settings::Setting, current: Option<usize>) -> Vec<usize> {
    if matches!(def.key, "upscaler" | "frame_generator") && is_non_nvidia_gpu() {
        let indices: Vec<usize> = def
            .choices
            .iter()
            .enumerate()
            .filter_map(|(i, c)| (!c.text.eq_ignore_ascii_case("dlss") || current == Some(i)).then_some(i))
            .collect();
        if !indices.is_empty() {
            return indices;
        }
    }
    if def.key != "resolution" {
        return (0..def.choices.len()).collect();
    }
    let indices: Vec<usize> = def
        .choices
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let (w, h) = larp_game::settings::size_of(c.value);
            (larp_game::settings::title_lists(w, h)
                || larp_ultrawide::host_covers_size((w, h))
                || current == Some(i))
            .then_some(i)
        })
        .collect();
    if indices.is_empty() { (0..def.choices.len()).collect() } else { indices }
}

fn item(o: &settings::Shown, section: &'static str) -> Item {
    use larp_game::settings::When;
    let is = match &o.fixed {
        Some((value, by)) => Is::Fixed { value: format_choice(o.def.key, value), by },
        None => {
            let usual = if o.usual.is_empty() {
                "Default".into()
            } else {
                format!("Default ({})", format_choice(o.def.key, &o.usual))
            };
            let visible = visible_choice_indices(o.def, o.pick);
            let of = std::iter::once(usual)
                .chain(visible.iter().map(|&i| format_choice(o.def.key, o.def.choices[i].text)))
                .collect();
            let at = o
                .pick
                .and_then(|pick| visible.iter().position(|&i| i == pick))
                .map_or(0, |pos| pos + 1);
            Is::One { of, at }
        }
    };
    let when = match (o.def.key, o.def.when) {
        ("frame_generation", _) if larp_core::optiscaler::holds_fg() => Some(larp_core::optiscaler::F10_HOLD_STATUS),
        ("upscaler" | "frame_generator", _) => Some("Next Launch"),
        (_, When::Now) => None,
        (_, When::Reset) => Some("Quick Refresh"),
        (_, When::Start(_)) => Some("Next Launch"),
    };
    Item { key: o.def.key, label: friendly_label(o.def.key, o.def.label), section, about: o.def.about.into(), when, is }
}

/// What the thread has.
#[derive(Default)]
struct Panels {
    menu: Option<Menu>,
    pads: Pads,
    /// Hurricane Studio F10 scroll offset, pointer hover target, scrollbar drag state, and last layout fit.
    scroll: f32,
    hover: Option<Target>,
    dragging_scroll: bool,
    last_view: Option<SettingsView>,
    row_to_item: Vec<Option<usize>>,
    last_fit: Option<StudioFit>,
    /// The figures: how much of them is painted, and when they are painted anew.
    figures: u8,
    load: Option<Load>,
    next: Option<Instant>,
    /// The panels as they were painted last: the menu, the figures.
    painted: [Option<Arc<Pane>>; 2],
    /// The size of the picture they were painted for.
    picture: [u32; 2],
}

impl Panels {
    /// How often the pads are read while the menu is open.
    const PADS: Duration = Duration::from_millis(12);
    /// How often there are new figures.
    const FIGURES: Duration = Duration::from_millis(250);

    fn run(mut self, heard: &Receiver<Event>) {
        loop {
            let event = if self.menu.is_some() {
                heard.recv_timeout(Self::PADS)
            } else if let Some(next) = self.next {
                heard.recv_timeout(next.saturating_duration_since(Instant::now()))
            } else {
                heard.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            let event = match event {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            self.turn(event, Instant::now());
        }
    }

    fn turn(&mut self, event: Option<Event>, now: Instant) {
        let packed = PICTURE.load(Relaxed);
        let picture = [(packed >> 32) as u32, packed as u32];
        let another = std::mem::replace(&mut self.picture, picture) != picture;
        let figures = FIGURES.load(Relaxed);
        let mut menu_changed = another;
        let mut keep_selected_visible = false;
        if open() && self.menu.is_none() {
            let mut menu = Menu::new(leaves());
            if let Some(first) = settings::trouble().or_else(|| mnk::trouble().into_iter().next()) {
                menu.tells(first);
            }
            self.menu = Some(menu);
            self.pads = Pads::default();
            self.scroll = 0.0;
            self.hover = None;
            self.dragging_scroll = false;
            menu_changed = true;
            keep_selected_visible = true;
        }
        if let Some(menu) = &mut self.menu {
            let mut acts = Vec::new();
            if !open() {
                // (The key that closes it ends what was begun.)
                acts.extend(menu.settle());
                acts.push(Act::Close);
            }
            match event {
                Some(Event::Key { vk, again }) if menu.listens() => {
                    if !again {
                        acts.extend(menu.heard(vk));
                    }
                }
                Some(Event::Key { vk, again }) => {
                    if let Some(what) = wanted(vk, again) {
                        let prev_leaf = menu.leaf_index();
                        acts.extend(menu.act(what, now));
                        if menu.leaf_index() != prev_leaf {
                            self.scroll = 0.0;
                        }
                        keep_selected_visible = true;
                        menu_changed = true;
                    }
                }
                Some(Event::PointerMove { x, y }) => {
                    if let (Some(fit), Some(view)) = (self.last_fit, self.last_view.as_ref()) {
                        let pt = fit.to_design(x, y);
                        if self.dragging_scroll {
                            self.scroll = view.scroll_at(pt).clamp(0.0, view.scroll_most());
                            menu_changed = true;
                        } else {
                            let next_hover = view.target(pt);
                            if next_hover != self.hover {
                                self.hover = next_hover;
                                menu_changed = true;
                            }
                        }
                    }
                }
                Some(Event::PointerButton { x, y, down }) => {
                    if !down {
                        self.dragging_scroll = false;
                    } else if let (Some(fit), Some(view)) = (self.last_fit, self.last_view.as_ref()) {
                        let pt = fit.to_design(x, y);
                        match view.target(pt) {
                            Some(Target::Close) => {
                                acts.extend(menu.settle());
                                acts.push(Act::Close);
                                menu_changed = true;
                            }
                            Some(Target::Tab(idx)) => {
                                if let Some(a) = menu.select_leaf(idx) {
                                    acts.push(a);
                                }
                                self.scroll = 0.0;
                                keep_selected_visible = true;
                                menu_changed = true;
                            }
                            Some(Target::Row(idx)) => {
                                if let Some(item_idx) = self.row_to_item.get(idx).copied().flatten() {
                                    if let Some(a) = menu.select_item(item_idx) {
                                        acts.push(a);
                                    }
                                    menu_changed = true;
                                }
                            }
                            Some(Target::Previous(idx)) => {
                                if let Some(item_idx) = self.row_to_item.get(idx).copied().flatten() {
                                    if let Some(a) = menu.select_item(item_idx) {
                                        acts.push(a);
                                    }
                                    acts.extend(menu.act(Do::Left, now));
                                    menu_changed = true;
                                }
                            }
                            Some(Target::Next(idx) | Target::Switch(idx)) => {
                                if let Some(item_idx) = self.row_to_item.get(idx).copied().flatten() {
                                    if let Some(a) = menu.select_item(item_idx) {
                                        acts.push(a);
                                    }
                                    acts.extend(menu.act(Do::Right, now));
                                    menu_changed = true;
                                }
                            }
                            Some(Target::Press(idx)) => {
                                if let Some(item_idx) = self.row_to_item.get(idx).copied().flatten() {
                                    if let Some(a) = menu.select_item(item_idx) {
                                        acts.push(a);
                                    }
                                    acts.extend(menu.act(Do::Enter, now));
                                    menu_changed = true;
                                }
                            }
                            Some(Target::Reset) => {
                                acts.extend(menu.reset_selected());
                                menu_changed = true;
                            }
                            Some(Target::Scrollbar(_)) => {
                                self.dragging_scroll = true;
                                self.scroll = view.scroll_at(pt).clamp(0.0, view.scroll_most());
                                menu_changed = true;
                            }
                            Some(Target::Slider(idx, _)) => {
                                if let Some(item_idx) = self.row_to_item.get(idx).copied().flatten() {
                                    if let Some(a) = menu.select_item(item_idx) {
                                        acts.push(a);
                                    }
                                    acts.extend(menu.act(Do::Right, now));
                                    menu_changed = true;
                                }
                            }
                            None => {}
                        }
                    }
                }
                Some(Event::Wheel { delta }) => {
                    if let Some(view) = self.last_view.as_ref() {
                        let step = -(delta as f32 / 120.0) * 64.0;
                        let next = (self.scroll + step).clamp(0.0, view.scroll_most());
                        if (next - self.scroll).abs() > 0.1 {
                            self.scroll = next;
                            menu_changed = true;
                        }
                    }
                }
                _ => {}
            }
            if menu.listens() {
                acts.extend(mnk::take_rebind_mouse_vk().map(|vk| menu.heard(vk)).unwrap_or_default());
            }
            if let Some(what) = self.pads.read(Pads::buttons(&hurricane_input::pads_now()), now) {
                let prev_leaf = menu.leaf_index();
                // (No button of a pad can be a key.)
                let what = if menu.listens() { menu.heard(0x1b) } else { menu.act(what, now) };
                if menu.leaf_index() != prev_leaf {
                    self.scroll = 0.0;
                }
                acts.extend(what);
                keep_selected_visible = true;
                menu_changed = true;
            }
            acts.extend(menu.due(now));
            menu_changed |= !acts.is_empty();
            let closes = acts.contains(&Act::Close);
            for act in acts {
                done(menu, act);
            }
            if closes {
                mnk::set_capturing_rebind(false);
                OPEN.store(false, Relaxed);
                self.menu = None;
                self.last_view = None;
                self.row_to_item.clear();
                self.last_fit = None;
                self.hover = None;
                self.dragging_scroll = false;
            }
        }
        let figures_due = figures > 0 && (another || figures != self.figures || self.next.is_none_or(|next| now >= next));
        if !menu_changed && !figures_due && figures == self.figures {
            return;
        }
        self.figures = figures;
        if picture[0] == 0 {
            return;
        }
        let opacity = settings::overlay_opacity();
        if menu_changed {
            if let Some(menu) = self.menu.as_ref() {
                let fps = Figures::of_frames(&render::frames::last_minute())
                    .frame
                    .filter(|&ms| ms > 0.01)
                    .map(|ms| 1000.0 / ms);
                let vram = render::card_memory_used();
                let (mut view, row_to_item) = studio::build_settings_view(menu, self.scroll, self.hover, fps, vram);
                if keep_selected_visible {
                    self.scroll = view.scroll_to(view.selected).clamp(0.0, view.scroll_most());
                    view.scroll = self.scroll;
                }
                if let Some((pane, fit)) = studio::paint_settings(&view, picture, settings::menu_scale(), opacity) {
                    self.painted[0] = Some(pane);
                    self.last_fit = Some(fit);
                    self.last_view = Some(view);
                    self.row_to_item = row_to_item;
                }
            } else {
                self.painted[0] = None;
            }
        }
        if figures == 0 {
            (self.painted[1], self.next, self.load) = (None, None, None);
        } else if figures_due {
            self.next = Some(now + Self::FIGURES);
            let all = figures == 2;
            let load = self.load.get_or_insert_with(Load::default);
            let mut numbers = Figures::of_frames(&render::frames::last_minute());
            if all {
                load.fill(&mut numbers, now);
            } else {
                numbers.card = render::card_busy();
            }
            let scale_pct = (settings::panel_scale() * 100.0).round().clamp(50.0, 200.0) as u32;
            self.painted[1] = studio::paint_perf(&numbers, all, picture, scale_pct, settings::panel_corner(), opacity);
        }
        let panes: Vec<_> = if self.menu.is_some() {
            // Hide F9 telemetry behind full-screen see-through F10 so the live world stays clean.
            self.painted[0].iter().cloned().collect()
        } else {
            self.painted.iter().rev().flatten().cloned().collect()
        };
        let any = !panes.is_empty();
        *lock(&PANES) = panes;
        ANY.store(any, Release);
    }
}

/// Does what the player wanted, and lets the menu say how it went.
fn done(menu: &mut Menu, act: Act) {
    let (key, went) = match act {
        Act::Close => return,
        Act::Listen(on) => return mnk::set_capturing_rebind(on),
        Act::Set { key, to } if controls::has(key) => (key, controls::set(key, to)),
        Act::Set { key, to } => {
            let real_pick = to.checked_sub(1).and_then(|vis| {
                let shown = settings::shown().into_iter().find(|s| s.def.key == key);
                if let Some(s) = shown {
                    visible_choice_indices(s.def, s.pick).get(vis).copied()
                } else {
                    Some(vis)
                }
            });
            (key, settings::choose(key, real_pick))
        }
        Act::Bind { key, to } => (key, controls::bind(key, to)),
        Act::Told(key) => (key, controls::told(key)),
    };
    if let Err(why) = &went {
        tracing::warn!("panels: {key}: {why}");
    }
    menu.renew(leaves());
    menu.went(key, went);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_go_to_the_menu_only_while_it_is_open() {
        assert_eq!((wanted(0x26, true), wanted(0x0d, false), wanted(0x0d, true), wanted(b'W', false)), (Some(Do::Up), Some(Do::Enter), None, None));
        const RIGHT: isize = 1 << 24;
        assert_eq!([which(0x11, 0), which(0x11, RIGHT), which(0x12, RIGHT), which(b'Q'.into(), RIGHT)], [0xa2, 0xa3, 0xa5, b'Q']);
        // (The left and the right one have places of their own on every keyboard.)
        assert_eq!([which(0x10, 0x2a << 16), which(0x10, 0x36 << 16)], [0xa0, 0xa1]);
        // Without the thread nobody would close it again.
        assert!(!message(WM_KEYDOWN, 0x79, 0) && !open());
    }

    #[test]
    fn a_pad_goes_through_the_menu() {
        let (mut pads, t) = (Pads::default(), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        assert_eq!(pads.read(pad::A | pad::DOWN, at(0)), None, "held since before the menu");
        assert_eq!(pads.read(pad::A, at(10)), None);
        assert_eq!(pads.read(pad::DOWN, at(20)), Some(Do::Down));
        assert_eq!(pads.read(pad::DOWN, at(300)), None);
        assert_eq!(pads.read(pad::DOWN, at(371)), Some(Do::Down));
        assert_eq!(pads.read(pad::DOWN, at(400)), None);
        assert_eq!(pads.read(pad::DOWN, at(465)), Some(Do::Down));
        assert_eq!(pads.read(pad::DOWN | pad::B, at(470)), Some(Do::Back));
        assert_eq!(pads.read(0, at(480)), None);
        assert_eq!(pads.read(0, at(900)), None);
        let stick = |left_x, left_y| Pads::buttons(&pad::PadState { left_x, left_y, buttons: pad::X, ..Default::default() });
        assert_eq!([stick(0.0, 0.9), stick(-0.7, 0.3), stick(0.5, -0.5)], [pad::X | pad::UP, pad::X | pad::LEFT, pad::X]);
    }

    #[test]
    fn resolution_choices_include_native_and_hosted_ultrawide_sizes() {
        let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == "resolution").unwrap();
        let vis = visible_choice_indices(def, None);
        for want in ["2560x1440", "3440x1440", "5120x1440", "2560x1080", "3840x1600", "2160x1440"] {
            let idx = def.choices.iter().position(|c| c.text == want).unwrap();
            assert!(vis.contains(&idx), "expected {want} in Native DX12 F10 choices");
        }
    }

    #[test]
    fn advanced_sections_are_strictly_alphabetical_and_choices_are_title_case() {
        for raw in ["low", "medium", "high", "ultra", "ultra+", "off", "on", "borderless", "windowed", "crisp", "max"] {
            let formatted = format_choice("test", raw);
            let first = formatted.chars().next().unwrap();
            assert!(first.is_ascii_uppercase(), "expected Title Case for {raw}, got {formatted}");
        }
        let adv = leaves()
            .into_iter()
            .find(|l| l.name == "Advanced Graphics")
            .expect("Advanced Graphics leaf");
        let mut last_section = "";
        let mut prev_label = String::new();
        for it in &adv.items {
            assert!(!it.section.is_empty(), "empty section for {}", it.key);
            let cur = it.label.to_ascii_lowercase();
            if it.section == last_section {
                assert!(prev_label <= cur, "out of order in {}: {prev_label} > {cur}", it.section);
            } else {
                last_section = it.section;
            }
            prev_label = cur;
        }
        // Also verify static table coverage even when `settings::shown()` is empty before `settings::load`.
        for def in larp_game::settings::SETTINGS {
            if def.ini_only() || is_unused_console_field(def.key) {
                continue;
            }
            let (_tab, sec) = classify_f10_tab_and_section(def.key);
            assert!(!sec.title().is_empty(), "empty section for {}", def.key);
        }
        assert!(F10Section::Environment.sort_alpha());
        assert!(F10Section::PostProcess.sort_alpha());
        assert!(F10Section::EngineAz.sort_alpha());
    }
}
