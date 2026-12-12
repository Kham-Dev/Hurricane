// Ported from the author's own panels for VIctory and Darner (their `hud.rs`): the palette.
//! What a painted panel is drawn from: the figures of the moment ([`Snapshot`]) and the palette.

/// The figures a painted panel is drawn from, taken every half second.
#[derive(Clone)]
pub(super) struct Snapshot {
    /// The title's frame rate, its frame time and the 1 % low's rate.
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) low1_fps: f64,
    /// Frame generation: frames shown for each of the title's (0: off), and whether it is AMD's.
    pub(super) generation: (u32, bool),
    /// The frames a second the screen shows (generated ones included).
    pub(super) screen_fps: f64,
    /// Whether any frame counts yet (until then the figures show "--").
    pub(super) counted: bool,
    /// GPU busy share (%) from the last second, if known.
    pub(super) gpu_busy: Option<f32>,
    pub(super) height: u32,
}

/// Extended telemetry figures for the compact top-right 2nd F9 card, gathered
/// on the background `larp-perf-panel` thread so the frame thread pays zero cost.
#[derive(Clone)]
pub(super) struct MediumSnapshot {
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) generation: (u32, bool),
    pub(super) screen_fps: f64,
    /// `[1% low ms, 0.1% low ms, longest ms]` over the last 60 s, once >=100 frames.
    pub(super) lows_ms: Option<[f32; 3]>,
    /// Last ~90 title frame times in milliseconds (oldest first) for the sparkline.
    pub(super) history: Vec<f32>,
    pub(super) gpu_name: String,
    pub(super) gpu_busy: Option<f32>,
    pub(super) copied_mb: Option<f32>,
    pub(super) cpu_name: String,
    /// Process (game) CPU utilization % (`0..=100`).
    pub(super) cpu_proc_pct: Option<f32>,
    /// System-wide PC CPU utilization % (`0..=100`).
    pub(super) cpu_sys_pct: Option<f32>,
    pub(super) vram_used_gb: f64,
    pub(super) vram_budget_gb: f64,
    pub(super) shared_used_gb: f64,
    pub(super) shared_budget_gb: f64,
    /// Stacked pool fractions (`0..=1` of bar scale) + RGB color.
    pub(super) vram_pools: Vec<(f32, [u8; 3])>,
    /// Top 4 named VRAM pools `(label, gb, color)` for the compact 2x2 breakdown.
    pub(super) vram_top: Vec<(&'static str, f64, [u8; 3])>,
    pub(super) vram_budget_mark: f32,
    pub(super) ram_gb: f64,
    pub(super) pipelines_total: u64,
    pub(super) pipelines_waiting: u64,
    pub(super) height: u32,
}

// Palette (sRGB 0..255), matching the Hurricane dusk-plum settings menu and progress card.
pub(super) const O_WHITE: [u8; 3] = [255, 255, 255];
pub(super) const O_LABEL: [u8; 3] = [218, 178, 224];
pub(super) const O_CYAN: [u8; 3] = [253, 116, 175];
