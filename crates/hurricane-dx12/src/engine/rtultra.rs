//! Native RT tuning, Q3 safety guards, and automatic Ray Reconstruction spatial-blur bypass.
//!
//! Three independent layers:
//! - Always-on Q3 guards: patches degenerate `[1, 1, 1, 1]` roughness/remap vectors (`1 / (e1 - e0) = NaN`),
//!   keeps `+0x6B4DF58` (`SR_UPSCALE`) synchronized with the active GI tier, and clears aliased reflection
//!   tile-list pointers before `SR_DESTROY` (`+0x358D170`) to prevent double-free crashes.
//! - Optional Ultra GI (`ultra_gi` / `LARP_RT_EXPERIMENTAL=on`): Q2+ 32 SSR / 32 probes + full-res Q3.
//! - Live RT denoiser preset (`rt_ultra`: `Off` / `Crisp` / `Max`, all OFF by default) + automatic
//!   Ray Reconstruction spatial-blur bypass (`SR_DENOISE=1`, `SR_SPATIAL=0`) while DLSS-RR has stable
//!   history: strips the redundant 2-pass console spatial blur without killing `TemporalResolve2`
//!   (`0x7188_3e40_620a_567a`, which supplies reflection hit distances to `rr_hit.rs`) and without
//!   silently inflating stock ray roughness/trace/GI budgets when `rt_ultra = off`.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};

// Retail build ray-tracing quality table (stride 0x100): High (Q2) and Ultra (Q3) rows.
const Q2: usize = 0x06B4_D960;
const Q3: usize = 0x06B4_DA60;
const Q3_PROBE_SPACING: usize = Q3;
const Q3_PROBE_MULT: usize = Q3 + 0x04;
const Q3_PROBE_SCALE: usize = Q3 + 0x0C;
const Q3_CAPS: [usize; 3] = [Q3 + 0x2C, Q3 + 0x30, Q3 + 0x38];
const Q3_ROUGH: [usize; 2] = [Q3 + 0x60, Q3 + 0x70];
const Q3_REMAP: [usize; 3] = [Q3 + 0x80, Q3 + 0x90, Q3 + 0xA0];
const LIVE_ROUGH: [usize; 3] = [0x06B4_DF70, 0x06B4_DF80, 0x06B4_DF90];
const LIVE_REMAP: [usize; 3] = [0x0876_E160, 0x0876_E170, 0x0876_E180];
const GI_TIER: usize = 0x06B4_DEF4;
const Q2_REFL_SHIFTS: [usize; 3] = [Q2 + 0x20, Q2 + 0x24, Q2 + 0x28];
const SR_UPSCALE: usize = 0x06B4_DF58;
const PROBE_CLAMP: usize = 0x06B4_DC88;
const TILE_BUF_A: usize = 0x0876_E640;
const TILE_VIEW_A: usize = 0x0876_E660;
const TILE_BUF_B: usize = 0x0876_E680;
const TILE_VIEW_B: usize = 0x0876_E6A0;
const SR_DESTROY: usize = 0x0358_D170;
const SR_DESTROY_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
];

// Stochastic reflections.
const SR_MIN_ALPHA2: usize = 0x06B4_DF00;
const SR_CAP1: usize = 0x06B4_DF18;
const SR_CAP2: usize = 0x06B4_DF1C;
const SR_DENOISE: usize = 0x06B4_DF28;
const SR_MIN_BLEND: usize = 0x06B4_DF40;
const SR_RAMP: usize = 0x06B4_DF48;
const SR_TRACE4: usize = 0x06B4_E010;
const SR_SPATIAL: usize = 0x06B4_E030;
// RT global illumination.
const GI_SCREEN_WEIGHT: usize = 0x06B4_DC94;
const GI_SCREEN_HYST: usize = 0x06B4_DC98;
const GI_HYST1: usize = 0x06B4_DD94;
const GI_HYST2: usize = 0x06B4_DD9C;
const GI_ITERS: usize = 0x06B4_DE20;
const GI_BATCH: usize = 0x06B4_DE24;
const GI_HYST3: usize = 0x06B4_DE28;
// RT local shadows.
const LS_BLEND: usize = 0x06B5_31DC;
const LS_BASE1: usize = 0x06B5_321C;
const LS_BASE2: usize = 0x06B5_3224;

const STOCK_MIN_ALPHA2: [f32; 2] = [0.025, 0.05];
const STOCK_TRACE4: [f32; 4] = [75.0, 150.0, 75.0, 75.0];
const STOCK_LS: [f32; 3] = [1.0, 0.25, 0.75];
const SAFE_ROUGH: [f32; 4] = [1.0, 2.0, 1.0, 1.0];
const SAFE_REMAP: [f32; 4] = [0.0, 0.25, 0.0, 0.0];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tune {
    denoise: bool,
    spatial: i32,
    cap: i32,
    ramp: f32,
    min_blend: f32,
    min_alpha_scale: f32,
    trace_scale: f32,
    screen_hyst: f32,
    screen_weight: f32,
    hyst: [f32; 3],
    iters: i32,
    batch: u32,
    ls: [f32; 3],
}

/// Retail baseline values used when `rt_ultra = off` with RR spatial-blur bypass active.
const STOCK: Tune = Tune {
    denoise: true,
    spatial: 2,
    cap: 2,
    ramp: 8.0,
    min_blend: 0.05,
    min_alpha_scale: 1.0,
    trace_scale: 1.0,
    screen_hyst: 0.995,
    screen_weight: 8.0,
    hyst: [0.995, 0.95, 0.95],
    iters: 1,
    batch: 8,
    ls: STOCK_LS,
};

/// Crisp: 2-pass reflection denoiser, 1.5x trace distance, retail GI probe stability.
const CRISP: Tune = Tune {
    denoise: true,
    spatial: 2,
    cap: 2,
    ramp: 3.0,
    min_blend: 0.15,
    min_alpha_scale: 2.0,
    trace_scale: 1.5,
    screen_hyst: 0.995,
    screen_weight: 8.0,
    hyst: [0.995, 0.95, 0.95],
    iters: 1,
    batch: 12,
    ls: STOCK_LS,
};

/// Max: aggressive denoiser + 3x reflection trace distance + faster GI probe updates.
const MAX: Tune = Tune {
    denoise: true,
    spatial: 1,
    cap: 1,
    ramp: 2.0,
    min_blend: 0.25,
    min_alpha_scale: 3.0,
    trace_scale: 3.0,
    screen_hyst: 0.86,
    screen_weight: 3.5,
    hyst: [0.90, 0.82, 0.85],
    iters: 3,
    batch: 24,
    ls: [0.88, 0.35, 0.82],
};

/// Explicit raw bypass (`LARP_RT_ULTRA=raw` or `LARP_RR_REFLECTION_BYPASS=raw`): disables
/// `SR_DENOISE` and `SR_SPATIAL` completely.
const RAW: Tune = Tune {
    denoise: false,
    spatial: 0,
    cap: 1,
    ramp: 1.5,
    min_blend: 0.30,
    min_alpha_scale: 4.0,
    trace_scale: 1.5,
    screen_hyst: 0.995,
    screen_weight: 8.0,
    hyst: [0.995, 0.95, 0.95],
    iters: 1,
    batch: 12,
    ls: STOCK_LS,
};

const NAMES: [&str; 5] = ["off", "crisp", "max", "raw", "auto"];

static MODE: AtomicU32 = AtomicU32::new(0);
/// Automatic RR reflection-denoiser bypass mode:
/// - `0`: off
/// - `1`: spatial-only bypass (`SR_DENOISE=1, SR_SPATIAL=0`, preserves `TemporalResolve2` + `rr_hit` and stock RT budgets)
/// - `2`: legacy raw bypass (`SR_DENOISE=0, SR_SPATIAL=0`, opt-in via `LARP_RR_REFLECTION_BYPASS=raw`)
static RR_BYPASS: AtomicU32 = AtomicU32::new(0);
static ULTRA_GI_WANTED: AtomicBool = AtomicBool::new(false);
static HIGH_FULL: AtomicBool = AtomicBool::new(false);
static FULL_RES_NOW: AtomicBool = AtomicBool::new(false);
static EXPERIMENTAL: AtomicBool = AtomicBool::new(false);
static Q3_READY: AtomicBool = AtomicBool::new(false);
static UPSCALE_OK: AtomicBool = AtomicBool::new(false);
static STOCK_OK: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static WROTE: AtomicU32 = AtomicU32::new(0);
static LIVE_FIXES: AtomicU32 = AtomicU32::new(0);
static DOUBLE_FREES: AtomicU32 = AtomicU32::new(0);

/// Sets the live RT denoiser preset (`0` off, `1` crisp, `2` max, `3` raw, `4` auto).
pub(crate) fn set_mode(mode: u32) {
    MODE.store(if mode <= 4 { mode } else { 0 }, Relaxed);
}

/// Requests Ultra GI (Q2+ 32 SSR/32 probes + full-res Q3) at next startup.
pub(crate) fn set_ultra_gi(enabled: bool) {
    ULTRA_GI_WANTED.store(enabled, Relaxed);
}

/// Sets automatic reflection-denoiser bypass level while DLSS Ray Reconstruction is active:
/// `0` = off, `1` = spatial-blur off (`SR_DENOISE=1, SR_SPATIAL=0`), `2` = full raw (`SR_DENOISE=0`).
pub(crate) fn set_rr_bypass(level: u32) {
    let level = level.min(2);
    if RR_BYPASS.swap(level, Relaxed) != level {
        tracing::info!(
            level,
            mode = ["off", "spatial-only (TemporalResolve2 + rr_hit preserved)", "raw (SR_DENOISE=0)"][level as usize],
            "RT Ultra: Ray Reconstruction reflection-denoiser bypass changed"
        );
    }
}

/// Resolves the active live tune ID and parameters for `(user_mode, rr_bypass)`.
/// Under default RR bypass (`1`), preserves `SR_DENOISE = 1` (keeping `TemporalResolve2` and
/// `rr_hit.rs` active) and disables only the redundant console spatial blur (`SR_SPATIAL = 0`)
/// without inflating stock roughness/trace/GI budgets when `user_mode == 0`.
fn resolved_tune(user_mode: u32, rr_bypass: u32) -> (u32, Option<Tune>) {
    match (user_mode, rr_bypass) {
        (0, 0) => (0, None),
        (1 | 4, 0) => (1, Some(CRISP)),
        (2, 0) => (2, Some(MAX)),
        (3, _) => (3, Some(RAW)),
        // Safe RR spatial-only bypass: preserves TemporalResolve2 + rr_hit + user's chosen RT ray budget.
        (0, 1) => (4, Some(Tune { spatial: 0, ..STOCK })),
        (1 | 4, 1) => (5, Some(Tune { spatial: 0, ..CRISP })),
        (2, 1) => (6, Some(Tune { spatial: 0, ..MAX })),
        // Explicit opt-in legacy RAW bypass (`LARP_RR_REFLECTION_BYPASS=raw`).
        (0 | 1 | 4, 2) => (3, Some(RAW)),
        (2, 2) => (2, Some(MAX)),
        _ => (0, None),
    }
}

/// Whether raw reflection bypass (`SR_DENOISE = 0`) is currently effective.
#[allow(dead_code)]
#[inline]
pub(crate) fn rr_raw_enabled() -> bool {
    resolved_tune(MODE.load(Relaxed), RR_BYPASS.load(Relaxed)).0 == 3
}

/// Parses `LARP_RT_ULTRA`: 0 off (default), 1 crisp, 2 max, 3 raw/rr, 4 auto.
pub(crate) fn parse_mode(value: Option<&str>) -> u32 {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("off" | "0" | "false") => 0,
        Some("auto") => 4,
        Some("crisp") => 1,
        Some("max") => 2,
        Some("raw" | "rr") => 3,
        Some(other) => {
            tracing::warn!("RT Ultra: unrecognized preset `{other}`; leaving off");
            0
        }
    }
}

fn q3_probes() -> (i32, i32, f32) {
    static P: OnceLock<(i32, i32, f32)> = OnceLock::new();
    *P.get_or_init(|| match std::env::var("LARP_RT_Q3_PROBES").as_deref().map(str::trim) {
        Ok("16") => (16, 2, 2.0),
        Ok("8") => (8, 1, 4.0),
        _ => (32, 4, 2.0),
    })
}

fn experimental_for(env: Option<&str>) -> bool {
    match env.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        _ => ULTRA_GI_WANTED.load(Relaxed),
    }
}

pub(crate) fn full_size_for(tier: i32, high_full: bool) -> bool {
    tier == 3 || (tier == 2 && high_full)
}

fn at<T: Copy>(base: usize, rva: usize) -> *mut T {
    (base + rva) as *mut T
}

unsafe fn read<T: Copy>(base: usize, rva: usize) -> T {
    // SAFETY: mapped title image at `base` with verified offsets.
    unsafe { at::<T>(base, rva).read_volatile() }
}

unsafe fn write<T: Copy + PartialEq>(base: usize, rva: usize, v: T) {
    // SAFETY: mapped title image at `base` with verified offsets.
    unsafe {
        if at::<T>(base, rva).read_volatile() != v {
            at::<T>(base, rva).write_volatile(v);
        }
    }
}

fn degenerate(v: [f32; 4]) -> bool {
    (v[1] - v[0]).abs() < 1e-4 && v[0] > 0.5
}

unsafe fn stock_mismatches(base: usize) -> Vec<&'static str> {
    let mut bad = Vec::new();
    let f = |rva| unsafe { read::<f32>(base, rva) };
    let i = |rva| unsafe { read::<i32>(base, rva) };
    let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
    if i(Q2 + 0x40) != 24 { bad.push("Q2 SSR steps"); }
    if i(Q2 + 0xF0) != 16 { bad.push("Q2 probe atlas"); }
    if !near(f(Q2 + 0x70), 0.5) || !near(f(Q2 + 0x74), 0.75) { bad.push("Q2 roughness"); }
    if !near(f(SR_RAMP), 8.0) { bad.push("SR ramp"); }
    if !near(f(SR_MIN_BLEND), 0.05) { bad.push("SR min blend"); }
    if !near(f(SR_MIN_ALPHA2), 0.025) || !near(f(SR_MIN_ALPHA2 + 4), 0.05) { bad.push("SR min alpha"); }
    if !near(f(SR_TRACE4), 75.0) || !near(f(SR_TRACE4 + 4), 150.0) { bad.push("SR trace distance"); }
    if !near(f(GI_SCREEN_HYST), 0.995) || !near(f(GI_SCREEN_WEIGHT), 8.0) { bad.push("screen probes"); }
    if !near(f(GI_HYST1), 0.995) || !near(f(GI_HYST2), 0.95) || !near(f(GI_HYST3), 0.95) { bad.push("radiance cache"); }
    if i(GI_ITERS) != 1 || i(GI_BATCH) != 8 { bad.push("radiance cache rate"); }
    if !near(f(LS_BLEND), 1.0) || !near(f(LS_BASE1), 0.25) || !near(f(LS_BASE2), 0.75) { bad.push("local shadows"); }
    bad
}

unsafe fn q3_mismatches(base: usize) -> Vec<&'static str> {
    let mut bad = Vec::new();
    let i = |rva| unsafe { read::<i32>(base, rva) };
    let scale = unsafe { read::<f32>(base, Q3_PROBE_SCALE) };
    if i(Q3_PROBE_SPACING) != 8 || i(Q3_PROBE_MULT) != 1 || (scale - 4.0).abs() > 1e-4 {
        bad.push("Q3 screen probes");
    }
    if Q3_CAPS.iter().any(|&c| i(c) != 16) {
        bad.push("Q3 reflection passes");
    }
    if i(PROBE_CLAMP) != 32 {
        bad.push("probe spacing clamp");
    }
    bad
}

unsafe fn guard_q3(base: usize) -> u32 {
    let mut n = 0;
    unsafe {
        for (rvas, safe) in [
            (&Q3_ROUGH[..], SAFE_ROUGH),
            (&Q3_REMAP[..], SAFE_REMAP),
            (&LIVE_ROUGH[..], SAFE_ROUGH),
            (&LIVE_REMAP[..], SAFE_REMAP),
        ] {
            for &rva in rvas {
                if degenerate(read(base, rva)) {
                    write(base, rva, safe);
                    n += 1;
                }
            }
        }
    }
    n
}

unsafe fn sync_upscale(base: usize) {
    if UPSCALE_OK.load(Relaxed) {
        unsafe {
            let tier: i32 = read(base, GI_TIER);
            let full = full_size_for(tier, HIGH_FULL.load(Relaxed));
            FULL_RES_NOW.store(full, Relaxed);
            static LAST: AtomicU32 = AtomicU32::new(u32::MAX);
            if LAST.swap(tier as u32, Relaxed) != tier as u32 {
                let shifts = Q2_REFL_SHIFTS.map(|rva| read::<i32>(base, rva));
                tracing::info!(tier, full, ?shifts, "RT reflections: selected GI tier and High size shifts");
            }
            // Only force SR_UPSCALE when full_reflections did not already manage half-res Q2 solid layer.
            if full || !crate::settings::full_reflections() {
                write(base, SR_UPSCALE, u8::from(!full));
            }
        }
    }
}

unsafe fn write_q3_row(base: usize, reset_clamp: bool) {
    let (spacing, mult, scale) = q3_probes();
    let tune = resolved_tune(MODE.load(Relaxed), RR_BYPASS.load(Relaxed)).1.unwrap_or(STOCK);
    let (cap, passes) = if tune.denoise { (tune.cap, tune.spatial) } else { (1, 0) };
    unsafe {
        write(base, Q3_PROBE_SPACING, spacing);
        write(base, Q3_PROBE_MULT, mult);
        write(base, Q3_PROBE_SCALE, scale);
        write(base, Q3_CAPS[0], cap);
        write(base, Q3_CAPS[1], cap);
        write(base, Q3_CAPS[2], passes);
        if reset_clamp {
            write(base, PROBE_CLAMP, spacing.max(8));
        }
    }
}

/// Composed on [`super::reflection_tiles`]'s single detour at `+0x01EE_A9E0` (`SR_RESET`).
pub(super) fn on_sr_reset() {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: validated mapped retail image at `SR_RESET` entry.
    unsafe {
        guard_q3(base);
        if Q3_READY.load(Relaxed) {
            write_q3_row(base, true);
        }
        sync_upscale(base);
    }
}

unsafe extern "C" fn on_sr_destroy(_regs: *mut larp_loader::callhook::Regs) {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    let mut cleared = 0;
    // SAFETY: validated `SR_DESTROY` entry on mapped retail image.
    unsafe {
        for (a, b) in [(TILE_BUF_A, TILE_BUF_B), (TILE_VIEW_A, TILE_VIEW_B)] {
            for k in 0..3 {
                let x: u64 = read(base, a + k * 8);
                if x != 0 && x == read::<u64>(base, b + k * 8) {
                    at::<u64>(base, a + k * 8).write_volatile(0);
                    cleared += 1;
                }
            }
        }
    }
    if cleared > 0 && DOUBLE_FREES.fetch_add(1, Relaxed) < 4 {
        tracing::info!(cleared, "RT Ultra: cleared aliased reflection tile pointers before SR_DESTROY");
    }
}

/// Installs always-on Q3/SR_DESTROY guards and optional Ultra GI / live denoiser presets.
/// Must run after [`super::reflection_tiles`] and [`super::reflections`].
pub(super) unsafe fn install(base: usize) {
    BASE.store(base, Relaxed);
    // SAFETY: mapped title image at `base`, before title threads start.
    let guarded = unsafe { guard_q3(base) };
    let upscale = unsafe { read::<u8>(base, SR_UPSCALE) };
    UPSCALE_OK.store(upscale == 1, Relaxed);
    // Reflect whether `reflections.rs` already switched High tier to full-res solid reflections,
    // or opt in via `LARP_RT_HIGH_FULL_REFLECTIONS=1`.
    let env_high_full = std::env::var("LARP_RT_HIGH_FULL_REFLECTIONS")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
    if UPSCALE_OK.load(Relaxed) && env_high_full {
        let shifts = Q2_REFL_SHIFTS.map(|rva| unsafe { read::<i32>(base, rva) });
        if shifts == [1, 1, 1] {
            for rva in Q2_REFL_SHIFTS {
                unsafe { write(base, rva, 0i32) };
            }
            HIGH_FULL.store(true, Relaxed);
            tracing::info!("RT Ultra: GI High configured for full-resolution reflections");
        }
    }
    let destroy = unsafe { larp_loader::callhook::hook_entry(base + SR_DESTROY, &SR_DESTROY_ENTRY, on_sr_destroy) };
    if let Err(e) = &destroy {
        tracing::warn!("RT Ultra: SR_DESTROY hook not placed ({e})");
    }

    if let Ok(env_mode) = std::env::var("LARP_RT_ULTRA") {
        set_mode(parse_mode(Some(&env_mode)));
    }
    let m = MODE.load(Relaxed);
    let q2plus = experimental_for(std::env::var("LARP_RT_EXPERIMENTAL").ok().as_deref());

    let bad = unsafe { stock_mismatches(base) };
    if bad.is_empty() {
        STOCK_OK.store(true, Relaxed);
    } else {
        tracing::warn!("RT Ultra: stock globals mismatch ({}); live denoiser tuning unavailable", bad.join(", "));
        return;
    }

    if q2plus {
        unsafe {
            write(base, Q2 + 0x40, 32i32);
            write(base, Q2 + 0xF0, 32i32);
        }
        EXPERIMENTAL.store(true, Relaxed);
        let q3_bad = unsafe { q3_mismatches(base) };
        if !q3_bad.is_empty() {
            tracing::warn!("RT Ultra: full-res Q3 mismatch ({}); Q2+ active only", q3_bad.join(", "));
        } else if destroy.is_ok() && UPSCALE_OK.load(Relaxed) {
            unsafe { write_q3_row(base, true) };
            Q3_READY.store(true, Relaxed);
        }
        let (spacing, ..) = q3_probes();
        tracing::info!(guarded, full_res_q3 = Q3_READY.load(Relaxed), q3_probes = spacing, "RT Ultra: Ultra GI enabled");
    }

    if m != 0 {
        tracing::info!(preset = NAMES[m as usize], "RT Ultra: live denoiser preset enabled");
    } else if !q2plus {
        tracing::info!(guarded, "RT Ultra: always-on Q3/SR_DESTROY guards active; live denoiser preset off");
    }
}

/// Per-frame RT guard and live denoiser update.
pub(crate) fn frame() {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: mapped retail image at `base`.
    unsafe {
        let n = guard_q3(base);
        if n > 0 && LIVE_FIXES.fetch_add(1, Relaxed) < 4 {
            tracing::info!(n, "RT Ultra: patched degenerate ultra reflection vector to finite range");
        }
        let tier: i32 = read(base, GI_TIER);
        FULL_RES_NOW.store(full_size_for(tier, HIGH_FULL.load(Relaxed)), Relaxed);
        sync_upscale(base);
    }
    if !STOCK_OK.load(Relaxed) {
        return;
    }
    let (which, tune) = resolved_tune(MODE.load(Relaxed), RR_BYPASS.load(Relaxed));
    let Some(t) = tune else {
        if WROTE.swap(0, Relaxed) != 0 {
            unsafe {
                write(base, SR_DENOISE, 1u8);
                write(base, SR_SPATIAL, 2i32);
                write(base, SR_CAP1, 2i32);
                write(base, SR_CAP2, 2i32);
                write(base, SR_RAMP, 8.0f32);
                write(base, SR_MIN_BLEND, 0.05f32);
                write(base, SR_MIN_ALPHA2, STOCK_MIN_ALPHA2);
                write(base, SR_TRACE4, STOCK_TRACE4);
                write(base, GI_SCREEN_HYST, 0.995f32);
                write(base, GI_SCREEN_WEIGHT, 8.0f32);
                write(base, GI_HYST1, 0.995f32);
                write(base, GI_HYST2, 0.95f32);
                write(base, GI_HYST3, 0.95f32);
                write(base, GI_ITERS, 1i32);
                write(base, GI_BATCH, 8u32);
                write(base, LS_BLEND, STOCK_LS[0]);
                write(base, LS_BASE1, STOCK_LS[1]);
                write(base, LS_BASE2, STOCK_LS[2]);
            }
            tracing::info!("RT Ultra: restored retail denoiser values");
        }
        return;
    };
    unsafe {
        write(base, SR_DENOISE, u8::from(t.denoise));
        write(base, SR_SPATIAL, if t.denoise { t.spatial } else { 0 });
        write(base, SR_CAP1, t.cap);
        write(base, SR_CAP2, t.cap);
        write(base, SR_RAMP, t.ramp);
        write(base, SR_MIN_BLEND, t.min_blend);
        let alpha = STOCK_MIN_ALPHA2.map(|a| (a * t.min_alpha_scale).clamp(0.005, 0.5));
        write(base, SR_MIN_ALPHA2, alpha);
        write(base, SR_TRACE4, STOCK_TRACE4.map(|d| (d * t.trace_scale).clamp(50.0, 600.0)));
        write(base, GI_SCREEN_HYST, t.screen_hyst);
        write(base, GI_SCREEN_WEIGHT, t.screen_weight);
        write(base, GI_HYST1, t.hyst[0]);
        write(base, GI_HYST2, t.hyst[1]);
        write(base, GI_HYST3, t.hyst[2]);
        write(base, GI_ITERS, t.iters);
        write(base, GI_BATCH, t.batch);
        write(base, LS_BLEND, t.ls[0]);
        write(base, LS_BASE1, t.ls[1]);
        write(base, LS_BASE2, t.ls[2]);
    }
    if WROTE.swap(which, Relaxed) != which {
        tracing::info!(
            preset = [
                "",
                "crisp",
                "max",
                "raw (reflection denoisers off)",
                "rr-spatial-off (stock RT, spatial blur off for Ray Reconstruction)",
                "crisp + rr-spatial-off (spatial blur off for Ray Reconstruction)",
                "max + rr-spatial-off (spatial blur off for Ray Reconstruction)",
            ][which as usize],
            "RT Ultra: live denoiser preset applied"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_rr_bypass_preserve_temporal_resolve_and_stock_budgets() {
        assert!(!RAW.denoise && RAW.spatial == 0);
        // Default RR bypass (1): disables console spatial blur while preserving SR_DENOISE=1 and user RT budget.
        let (id_off, t_off) = resolved_tune(0, 1);
        assert_eq!(id_off, 4);
        let t_off = t_off.unwrap();
        assert!(t_off.denoise && t_off.spatial == 0 && t_off.min_alpha_scale == 1.0 && t_off.trace_scale == 1.0 && t_off.batch == 8);

        let (id_crisp, t_crisp) = resolved_tune(1, 1);
        assert_eq!(id_crisp, 5);
        let t_crisp = t_crisp.unwrap();
        assert!(t_crisp.denoise && t_crisp.spatial == 0 && t_crisp.min_alpha_scale == 2.0 && t_crisp.trace_scale == 1.5);

        let (id_max, t_max) = resolved_tune(2, 1);
        assert_eq!(id_max, 6);
        let t_max = t_max.unwrap();
        assert!(t_max.denoise && t_max.spatial == 0 && t_max.trace_scale == 3.0);

        // Legacy opt-in raw bypass (2) still escalates off/crisp/auto to RAW.
        assert_eq!(resolved_tune(0, 2).0, 3);
        assert_eq!(resolved_tune(1, 2).0, 3);
        assert_eq!(resolved_tune(4, 2).0, 3);
        assert_eq!(resolved_tune(2, 2).0, 2);

        // Bypass off (0): exact user preset.
        assert_eq!(resolved_tune(0, 0), (0, None));
        assert_eq!(resolved_tune(1, 0).0, 1);
        assert!(degenerate([1.0; 4]));
        assert!(!degenerate(SAFE_ROUGH) && !degenerate(SAFE_REMAP));
    }
}
