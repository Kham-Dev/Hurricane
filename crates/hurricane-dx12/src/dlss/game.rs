//! DLSS as the game meets it: the functions it calls for FidelityFX, and which of its two upscalers it takes.
//!
//! The wiring follows Hurricane Classic (`apps/larp` and `larp-gpu`, GPL-3.0-or-later; Hurricane Classic and those it credits).
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use larp_game::settings::Target;

use super::ffx::{self, Create, Dispatch};
use super::fsr::{Fsr, FsrFeature, FsrPicture};
use super::ngx::{Feature as NgxFeature, Ngx, PRESET_E, Picture, RR_PRESET_E};
use super::xess::{Xess, XessFeature, XessPicture};
use crate::render::{self, Recorder, rr};
use crate::streamline::{self, Scene};

const ERROR: u32 = 1;
const NVIDIA_VENDOR_ID: u32 = 0x10DE;
/// The engine's upscalers: its own temporal one, and FidelityFX.
const OWN: u32 = 6;
const FIDELITY: u32 = 7;
/// Of the engine's caps: the card can do what FidelityFX wants.
const CAPABLE: u8 = 0x40;
/// "quality": the part of the output's width and height that is drawn if nothing is asked for.
const QUALITY: f64 = 2.0 / 3.0;
/// Render-dimension step granularity: multiples of 8 give exact 2:1 `1920x1080` at 4K Performance
/// instead of `1920x1088` (cleaner thin wires/hair). Set `LARP_PC_RENDER_STEP=16` to revert.
fn render_grid() -> i32 {
    static STEP: OnceLock<i32> = OnceLock::new();
    *STEP.get_or_init(|| {
        if std::env::var("LARP_PC_RENDER_STEP").is_ok_and(|v| v.trim() == "16") { 16 } else { 8 }
    })
}

enum Upscaler {
    Dlss(Arc<Ngx>),
    Fsr(Arc<Fsr>),
    Xess(Arc<Xess>),
}

impl Upscaler {
    fn name(&self) -> &'static str {
        match self {
            Upscaler::Dlss(_) => "DLSS",
            Upscaler::Fsr(_) => "FSR",
            Upscaler::Xess(_) => "XeSS",
        }
    }
}

static BACKEND: OnceLock<Upscaler> = OnceLock::new();
/// Live display label of the active upscaler (e.g. `"FSR 4.1.2"`, `"DLSS"`, `"DLSS RR"`, `"XeSS"`).
static ACTIVE_LABEL: Mutex<Option<String>> = Mutex::new(None);
/// Cached DLSS sub-mode for `ACTIVE_LABEL` updates without per-frame mutex locking (`0`=unset, `1`=SR, `2`=RR).
static LAST_DLSS_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn set_active_label(label: impl Into<String>) {
    *lock(&ACTIVE_LABEL) = Some(label.into());
}

/// Active upscaler display label for the F9 HUD and logs (`None` when using built-in TAA).
pub(crate) fn active_label() -> Option<String> {
    lock(&ACTIVE_LABEL).clone()
}

/// Whether an external PC upscaler (DLSS, FSR, or XeSS) answers in this run.
pub(crate) fn ready() -> bool {
    BACKEND.get().is_some()
}

/// Active render-to-output width ratio while DLSS/FSR/XeSS is running (`None` when using native TAA).
pub(crate) fn active_scale() -> Option<f32> {
    ready().then(|| scale_now() as f32)
}

#[cfg(test)]
fn asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("dlss"))
}

/// The part that an `upscaler_mode` name asks for, by the names the settings have for it ("native" is DLAA); `None`: there is no such name.
#[cfg(test)]
fn scale(value: Option<&str>) -> Option<f64> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else { return Some(QUALITY) };
    let mode = larp_game::settings::SETTINGS.iter().find(|s| s.key == "upscaler_mode")?;
    // (The settings' numbers are cut short.)
    let choice = mode.choices.iter().find(|c| c.text.eq_ignore_ascii_case(value))?;
    Some(choice.value as f64)
}

/// Requested upscaler scale (written from settings/F10 UI thread at any time).
static SCALE: AtomicU64 = AtomicU64::new(0);
/// Latched upscaler scale seen by the title's render_size queries (`0` until first query,
/// updated only inside the title's synchronized frame-reset callback `latch_scale`).
static TAKEN_SCALE: AtomicU64 = AtomicU64::new(0);
/// `0` = Auto (fast CNN Preset E across all modes; Transformer K/J/L/M remain selectable).
static PRESET: AtomicU32 = AtomicU32::new(0);
/// Upscaler sharpening strength (`0.0` = off, `0.0..=1.0`, default `0.2` matching `larp-game`).
static SHARPNESS: AtomicU32 = AtomicU32::new(0.2f32.to_bits());

fn asked_scale_now() -> f64 {
    let bits = SCALE.load(Relaxed);
    if bits == 0 { QUALITY } else { f64::from_bits(bits) }
}

fn scale_now() -> f64 {
    let taken = TAKEN_SCALE.load(Relaxed);
    if taken != 0 {
        return f64::from_bits(taken);
    }
    asked_scale_now()
}

fn preset_now() -> u32 {
    let asked = PRESET.load(Relaxed);
    if asked != 0 {
        return asked.clamp(1, 15);
    }
    PRESET_E
}

/// Applies a changed `upscaler_mode` choice. The new scale is latched inside the title's
/// synchronized frame-reset callback (`latch_scale`) so mid-frame queries never observe a torn size.
pub(crate) fn set_scale(scale: f64) {
    SCALE.store(scale.to_bits(), Relaxed);
}

/// True when `set_scale()` asked for a scale different from the one the title last latched.
pub(crate) fn scale_pending() -> bool {
    let taken = TAKEN_SCALE.load(Relaxed);
    taken != 0 && taken != asked_scale_now().to_bits()
}

/// Latches the requested scale into the active title render scale inside the frame-reset callback.
pub(crate) fn latch_scale() {
    TAKEN_SCALE.store(asked_scale_now().to_bits(), Relaxed);
}

/// Applies a changed `dlss_preset` choice without restarting (`0` = Auto Transformer K/M/L).
pub(crate) fn set_preset(preset: u32) {
    PRESET.store(if preset == 0 { 0 } else { preset.clamp(1, 15) }, Relaxed);
}

/// Applies a changed `upscaler_sharpening` choice without restarting (`0.0` = off, `0.0..=1.0`).
pub(crate) fn set_sharpening(strength: f32) {
    let clamped = if strength.is_finite() { strength.clamp(0.0, 1.0) } else { 0.0 };
    SHARPNESS.store(clamped.to_bits(), Relaxed);
}

fn sharpening_now() -> f32 {
    f32::from_bits(SHARPNESS.load(Relaxed)).clamp(0.0, 1.0)
}

/// Most recent `(render, output)` resolution pair passed through DLSS, for the F9 HUD.
pub(crate) fn last_sizes() -> Option<([u32; 2], [u32; 2])> {
    let (output, drawn) = (*lock(&SHOWN_SIZE))?;
    Some(([drawn[0].max(0) as u32, drawn[1].max(0) as u32], [output[0].max(0) as u32, output[1].max(0) as u32]))
}

fn preset_letter(preset: u32) -> char {
    char::from(b'A' + (preset.clamp(1, 15) as u8 - 1))
}

fn parse_rr_preset(text: &str) -> Option<u32> {
    let s = text.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("default") || s.eq_ignore_ascii_case("auto") {
        return None;
    }
    if s.len() == 1 {
        let b = s.as_bytes()[0].to_ascii_uppercase();
        if (b'A'..=b'F').contains(&b) {
            return Some(u32::from(b - b'A' + 1));
        }
    }
    s.parse::<u32>().ok().filter(|n| (1..=6).contains(n))
}

fn rr_preset_now() -> u32 {
    static ENV_PRESET: OnceLock<Option<u32>> = OnceLock::new();
    if let Some(p) = *ENV_PRESET.get_or_init(|| std::env::var("LARP_RR_PRESET").ok().and_then(|v| parse_rr_preset(&v))) {
        return p;
    }
    let m = rr::model();
    if m != 0 { m.clamp(1, 6) } else { RR_PRESET_E }
}

/// Starts the chosen PC upscaler (`upscaler = dlss | fsr | xess | default` in `settings.ini` or
/// `LARP_UPSCALER`). `default` auto-selects DLSS on NVIDIA, else AMD FSR 3.1/4, else Intel XeSS.
/// Falls back cleanly to the game's built-in TAA if unavailable.
pub(crate) fn start(program: &Path, data: &Path) {
    let choice = crate::settings::wanted(Target::Upscaler).map(|v| v.round() as i32);
    if choice == Some(0) {
        tracing::info!("Upscaler: off (using the game's built-in TAA)");
        return;
    }
    let Some(device) = render::device() else {
        tracing::warn!("Upscaler: no D3D12 device available; game TAA stays");
        return;
    };
    let is_nvidia = render::card_vendor_device().is_some_and(|(v, _)| v == NVIDIA_VENDOR_ID);
    let try_dlss = || Ngx::start(&device, &program.join("dlss"), data).map(|n| Upscaler::Dlss(Arc::new(n)));
    let try_fsr = || Fsr::start(&device, program).map(|f| Upscaler::Fsr(Arc::new(f)));
    let try_xess = || Xess::start(&device, program).map(|x| Upscaler::Xess(Arc::new(x)));

    let started = match choice {
        Some(1) => try_dlss(),
        Some(2) => try_fsr(),
        Some(3) => try_xess(),
        _ => {
            if is_nvidia {
                try_dlss().or_else(|e_dlss| {
                    tracing::warn!("Upscaler: DLSS unavailable ({e_dlss}); trying AMD FSR");
                    try_fsr().or_else(|_| try_xess())
                })
            } else {
                try_fsr().or_else(|e_fsr| {
                    tracing::warn!("Upscaler: AMD FSR unavailable ({e_fsr}); trying Intel XeSS");
                    try_xess()
                })
            }
        }
    };
    match started {
        Ok(backend) => {
            let name = backend.name();
            set_active_label(name);
            let _ = BACKEND.set(backend);
            tracing::info!(
                backend = name,
                scale = format_args!("{:.3}", scale_now()),
                preset = if name == "DLSS" { preset_letter(preset_now()).to_string() } else { "auto".into() },
                "Upscaler: {name} active (1.000 = Native AA)"
            );
        }
        Err(why) => tracing::warn!("Upscaler: not active in this run, game TAA stays: {why}"),
    }
}

/// Which upscaler the engine takes, of what it picked.
pub(crate) fn pick(picked: u32, caps: u8, ready: bool) -> u32 {
    let answer = match (picked, ready) {
        (OWN, true) if caps & CAPABLE != 0 => FIDELITY,
        // (Of the smaller console's there is only the console's program.)
        (FIDELITY, false) => OWN,
        (other, _) => other,
    };
    if ready {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            let active = active_label().unwrap_or_else(|| "PC upscaler".into());
            tracing::info!("Upscaler: the engine picked upscaler {picked} (caps {caps:#x}) and gets {answer} (7: {active}, 6: built-in TAA)");
        }
    }
    answer
}

/// How large the engine draws for an output of this size.
pub(crate) fn render_size(output: [i32; 2]) -> [i32; 2] {
    let asked_bits = asked_scale_now().to_bits();
    let taken_bits = match TAKEN_SCALE.compare_exchange(0, asked_bits, Relaxed, Relaxed) {
        Ok(_) => asked_bits,
        Err(existing) => existing,
    };
    let scale = f64::from_bits(taken_bits);
    let drawn = size(output, scale);
    let mut last = lock(&SHOWN_SIZE);
    if *last != Some((output, drawn)) {
        *last = Some((output, drawn));
        let active = active_label().unwrap_or_else(|| "Upscaler".into());
        tracing::info!("Upscaler ({active}): output {output:?} is drawn at {drawn:?} (scale {scale:.3})");
    }
    drawn
}

static SHOWN_SIZE: Mutex<Option<([i32; 2], [i32; 2])>> = Mutex::new(None);

/// Maximum internal render width supported by the precompiled `render.pack` tiled-lighting grid.
const MAX_NATIVE_RENDER_WIDTH: i32 = 4096;

fn size(output: [i32; 2], scale: f64) -> [i32; 2] {
    // Clamp effective scale when output width > 4096 (e.g. 5120x1440 switched to Native AA live in F10)
    // so internal render width never exceeds the precompiled tiled-lighting 4096-px ceiling.
    let eff_scale = if output[0] > MAX_NATIVE_RENDER_WIDTH && f64::from(output[0]) * scale > f64::from(MAX_NATIVE_RENDER_WIDTH) {
        f64::from(MAX_NATIVE_RENDER_WIDTH) / f64::from(output[0])
    } else {
        scale
    };
    // (Without scaling it is every line, also of an output that is no whole number of squares.)
    let grid = if eff_scale == 1.0 { 1 } else { render_grid() };
    let mut drawn = output.map(|side| (((f64::from(side) * eff_scale / f64::from(grid)).round() as i32).min(side / grid)).max(1) * grid);
    if drawn[0] > MAX_NATIVE_RENDER_WIDTH {
        drawn[0] = (MAX_NATIVE_RENDER_WIDTH / grid) * grid;
    }
    drawn
}

/// Ours in the place of a function of the FidelityFX library.
pub(crate) fn function(name: &str) -> Option<usize> {
    match name {
        "ffxCreateContext" => Some(create as *const () as usize),
        "ffxDestroyContext" => Some(destroy as *const () as usize),
        "ffxQuery" => Some(query as *const () as usize),
        "ffxDispatch" => Some(dispatch as *const () as usize),
        "ffxConfigure" => Some(configure as *const () as usize),
        _ => None,
    }
}

extern "C" fn configure(_context: *mut c_void, _desc: *const u8) -> u32 {
    ffx::OK
}

enum ActiveFeature {
    Dlss(NgxFeature),
    Fsr(FsrFeature),
    Xess(XessFeature),
}

#[derive(Default)]
struct Features {
    sr: Option<ActiveFeature>,
    rr: Option<NgxFeature>,
    last_rr: bool,
}

/// What the engine has as its FidelityFX context.
struct Context {
    of: Create,
    features: Mutex<Features>,
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Features nobody wants any more, until the card is through with what was begun before that.
static LEFT: Mutex<Vec<(Instant, ActiveFeature)>> = Mutex::new(Vec::new());

fn device_ok() -> bool {
    render::device().is_none_or(|d| {
        // SAFETY: plain query on a live device; removal signals fences without completing GPU work.
        unsafe { d.GetDeviceRemovedReason() }.is_ok()
    })
}

fn reset_retire_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_PC_DLSS_RESET_RETIRE")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

fn leave(feature: Option<ActiveFeature>) {
    let ok = device_ok();
    let gone: Vec<_> = {
        let mut left = lock(&LEFT);
        left.extend(feature.map(|f| (Instant::now(), f)));
        if ok {
            left.extract_if(.., |(when, _)| render::through(*when)).collect()
        } else {
            Vec::new()
        }
    };
    drop(gone);
}

/// The least and the greatest place within a pixel that pictures were drawn at, across and down. DLSS makes its detail of their being different.
struct Places([f32; 4]);
static PLACES: Mutex<Places> = Mutex::new(Places::NONE);

impl Places {
    const NONE: Places = Places([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);

    fn add(&mut self, [x, y]: [f32; 2]) {
        let [a, b, c, d] = self.0;
        self.0 = [a.min(x), b.max(x), c.min(y), d.max(y)];
    }

    /// Whether they go through a good part of a pixel both ways.
    fn wander(&self) -> bool {
        let [a, b, c, d] = self.0;
        b - a > 0.5 && d - c > 0.5
    }
}

/// Says a thing the first time only.
fn once(said: &AtomicBool, why: impl FnOnce() -> String) {
    if !said.swap(true, Relaxed) {
        tracing::warn!("Upscaler: {}", why());
    }
}

extern "system" fn create(to: *mut *mut c_void, desc: *const u8, _memory: *const c_void) -> u32 {
    if to.is_null() {
        return ffx::PARAMETER;
    }
    if reset_retire_enabled() {
        // Target teardown between destroy and create may have drained the last lists; reclaim old
        // NGX features before allocating the replacement context to avoid mode-switch VRAM spikes.
        leave(None);
    }
    // SAFETY: the engine's call: a description of FidelityFX's, and the place for its context.
    match unsafe { Create::read(desc) } {
        Ok(of) => {
            let active = active_label().unwrap_or_else(|| "Upscaler".into());
            tracing::info!("Upscaler ({active}): the game makes its upscaler: {of:?}");
            let context = Box::new(Context { of, features: Mutex::default() });
            // SAFETY: as above.
            unsafe { to.write(Box::into_raw(context).cast()) };
            ffx::OK
        }
        Err(code) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            once(&SAID, || format!("an upscaler of a kind that is not known here ({code})"));
            code
        }
    }
}

extern "system" fn destroy(at: *mut *mut c_void, _memory: *const c_void) -> u32 {
    // SAFETY: the engine's place for its context, with what `create` put there.
    let context = if at.is_null() { std::ptr::null_mut() } else { unsafe { at.replace(std::ptr::null_mut()) } };
    if context.is_null() {
        return ffx::PARAMETER;
    }
    // SAFETY: as above; the engine is done with it.
    let context = unsafe { Box::from_raw(context.cast::<Context>()) };
    let features = context.features.into_inner().unwrap_or_else(PoisonError::into_inner);
    leave(features.sr);
    if let Some(rr_feat) = features.rr {
        rr::forget_guides();
        leave(Some(ActiveFeature::Dlss(rr_feat)));
    }
    ffx::OK
}

extern "system" fn query(at: *mut *mut c_void, desc: *mut u8) -> u32 {
    // When AMD FSR is active and has a context, forward FidelityFX queries directly to it.
    if !at.is_null() {
        // SAFETY: the engine's context slot populated by `create` and alive until `destroy`.
        if let Some(ctx) = unsafe { at.as_ref().and_then(|c| c.cast::<Context>().as_ref()) } {
            let mut features = lock(&ctx.features);
            if let Some(ActiveFeature::Fsr(fsr)) = features.sr.as_mut()
                && let Some(code) = unsafe { fsr.query(desc) }
            {
                return code;
            }
        }
    }
    let rr_phases = matches!(BACKEND.get(), Some(Upscaler::Dlss(_))) && rr::on();
    // SAFETY: the engine's call: a description with places for the answers.
    let code = unsafe { ffx::answer(desc, rr_phases) };
    if code != ffx::OK {
        static SAID: AtomicBool = AtomicBool::new(false);
        once(&SAID, || format!("a question that is not answered ({code})"));
    }
    code
}

extern "system" fn dispatch(at: *mut *mut c_void, desc: *const u8) -> u32 {
    static MADE: AtomicU64 = AtomicU64::new(0);
    static FAILED: AtomicU64 = AtomicU64::new(0);
    // SAFETY: the engine's place for its context, with what `create` put there; it lives until `destroy`.
    let context = unsafe { at.as_ref().and_then(|c| c.cast::<Context>().as_ref()) };
    let Some(context) = context else { return ffx::PARAMETER };
    // SAFETY: the engine's call.
    let of = match unsafe { Dispatch::read(desc) } {
        Ok(of) => of,
        Err(code) => return code,
    };
    let began = Instant::now();
    let mut done = Err("it stopped in the middle".to_owned());
    if !render::for_list(of.list, |r| done = picture(r, context, &of)) {
        done = Err(format!("the list {:#x} is of no context that is known", of.list));
    }
    leave(None);
    crate::render::slow::spent(crate::render::slow::On::Upscaler, began.elapsed());
    match done {
        Ok(()) => {
            let n = MADE.fetch_add(1, Relaxed) + 1;
            let mut places = lock(&PLACES);
            places.add(of.jitter);
            if n == 1 || n == 200 || n.is_multiple_of(3000) {
                let well = if n == 1 { "only one yet" } else if places.wander() { "they wander as they should" } else { "THEY HARDLY WANDER" };
                let active = active_label().unwrap_or_else(|| "Upscaler".into());
                tracing::info!("Upscaler ({active}): {n} pictures made, {} failed; places within a pixel {:?}: {well}", FAILED.load(Relaxed), places.0);
                *places = Places::NONE;
            }
            ffx::OK
        }
        Err(why) => {
            FAILED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            once(&SAID, || format!("a picture is missing: {why}. What the game said: {of:?}"));
            ERROR
        }
    }
}

fn fsr_masks_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_FSR_MASKS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

fn rr_bypass_mode() -> i32 {
    static MODE: OnceLock<i32> = OnceLock::new();
    *MODE.get_or_init(|| {
        match std::env::var("LARP_RR_REFLECTION_BYPASS").ok().map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("0" | "off" | "false" | "no") => 0,
            Some("raw") => 3,
            Some("1" | "on" | "true" | "yes") => 2,
            _ => 1,
        }
    })
}

/// Arms `rtultra` spatial-blur-only bypass (`SR_DENOISE=1, SR_SPATIAL=0`) once Ray Reconstruction
/// has >=8 consecutive stable non-reset frames (immediately disables when RR stops or resets).
/// Opt-in `LARP_RR_REFLECTION_BYPASS=raw` selects legacy `SR_DENOISE=0` raw mode.
fn note_rr_frame(active: bool, did_reset: bool) {
    static STREAK: AtomicU64 = AtomicU64::new(0);
    if active {
        let s = if did_reset {
            STREAK.store(1, Relaxed);
            1
        } else {
            STREAK.fetch_add(1, Relaxed) + 1
        };
        match rr_bypass_mode() {
            0 => crate::engine::rtultra::set_rr_bypass(0),
            2 => crate::engine::rtultra::set_rr_bypass(1),
            3 if s >= 8 => crate::engine::rtultra::set_rr_bypass(2),
            1 if s >= 8 => crate::engine::rtultra::set_rr_bypass(1),
            _ => {}
        }
    } else {
        STREAK.store(0, Relaxed);
        crate::engine::rtultra::set_rr_bypass(0);
    }
}

/// Records one upscaled picture into the engine's context (DLSS, AMD FSR 3.1/4, or Intel XeSS)
/// and forwards depth/motion/camera inputs to Streamline DLSS-G or AMD FSR FG.
fn picture(r: &mut Recorder, context: &Context, of: &Dispatch) -> Result<(), String> {
    let backend = BACKEND.get().ok_or("upscaler was never started")?;
    let output = if of.upscale.contains(&0) { context.of.most_output } else { of.upscale };
    r.end();
    // SAFETY: the engine's call, on the thread that has the context.
    unsafe { r.barriers() };
    let renderer = r.renderer();
    let texture = |object: usize, written: bool, what: &str| renderer.texture(object, written).ok_or_else(|| format!("no texture for the {what} ({object:#x})"));
    let colour = texture(of.colour, false, "colour")?;
    let depth = texture(of.depth, false, "depth")?;
    let motion = texture(of.motion, false, "motion")?;
    let exposure = (of.exposure != 0).then(|| texture(of.exposure, false, "exposure")).transpose()?;
    let use_fsr_masks = matches!(backend, Upscaler::Fsr(_)) && fsr_masks_enabled();
    let rr_active = matches!(backend, Upscaler::Dlss(_)) && rr::on();
    let rr_wants = rr::Masks::now().wants();
    let reactive = if (use_fsr_masks || (rr_active && rr_wants[0])) && of.reactive != 0 {
        renderer.texture(of.reactive, false)
    } else {
        None
    };
    let mut transparency = if (use_fsr_masks || (rr_active && rr_wants[1])) && of.transparency != 0 {
        renderer.texture(of.transparency, false)
    } else {
        None
    };
    if rr_active
        && transparency.as_ref().is_some_and(|b| {
            reactive.as_ref().is_some_and(|a| a.id == b.id) || rr::mask_format(b, of.render).is_none()
        })
    {
        transparency = None;
    }
    let to = texture(of.output, true, "output")?;
    let mut features = lock(&context.features);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        let formats = [&colour, &depth, &motion, &to].map(|t| t.format);
        tracing::info!(
            backend = backend.name(),
            "Upscaler: first picture: {of:?}; formats of colour, depth, motion and output: {formats:?}, exposure {:?}",
            exposure.as_ref().map(|t| t.format)
        );
    }
    let preset = preset_now();
    let fits = match features.sr.as_ref() {
        Some(ActiveFeature::Dlss(f)) => f.render == of.render && f.output == output && f.preset == preset,
        Some(ActiveFeature::Fsr(f)) => {
            of.render[0] <= f.max_render[0] && of.render[1] <= f.max_render[1] && f.output == output
        }
        Some(ActiveFeature::Xess(f)) => f.render == of.render && f.output == output,
        None => false,
    };
    if !fits {
        leave(features.sr.take());
    }
    let rr_preset = rr_preset_now();
    // Ray Reconstruction never uses NGX auto-exposure; always pass the engine's exposure texture.
    let rr_auto_exposure = false;
    let rr_fits = rr_active
        && features.rr.as_ref().is_some_and(|f| {
            f.render == of.render && f.output == output && f.preset == rr_preset
        });
    if !rr_fits {
        if let Some(old_rr) = features.rr.take() {
            if !rr_active {
                rr::forget_guides();
            }
            leave(Some(ActiveFeature::Dlss(old_rr)));
        }
    }
    let rr_found = if rr_active {
        rr::find(
            &renderer,
            &rr::Wanted {
                render: of.render,
                jitter: of.jitter,
                depth: &depth,
                vectors: &motion,
                hdr: context.of.hdr,
                vectors_at_output: context.of.full_size_motion,
            },
        )
        .ok()
    } else {
        None
    };
    let textures: Vec<_> = [
        Some(&colour),
        Some(&depth),
        Some(&motion),
        exposure.as_ref(),
        reactive.as_ref(),
        transparency.as_ref(),
        Some(&to),
    ]
    .into_iter()
    .flatten()
    .chain(rr_found.iter().flat_map(|f| f.textures()))
    .cloned()
    .collect();
    let mut done = Ok(());
    let reset = of.reset || !fits;
    // Frame generation must only reset on an engine cut or when no active upscaler (SR or RR) fits the current size.
    let fg_reset = of.reset || !(fits || rr_fits);
    // SAFETY: as above.
    let recorded = unsafe {
        r.aside(&textures, |list| {
            done = (|| {
                match backend {
                    Upscaler::Dlss(ngx) => {
                        let was_rr = features.last_rr;
                        let mut rr_done = false;
                        if let Some(found) = rr_found.as_ref() {
                            let rr_try = (|| -> Result<bool, String> {
                                let beside = rr::Beside {
                                    color: &colour,
                                    masks: [reactive.as_ref(), transparency.as_ref()],
                                    planes: of.planes,
                                    inverted: context.of.depth_inverted,
                                };
                                let guides = rr::guides(&renderer.device, list, found, of.render, &beside)?;
                                if features.rr.is_none() {
                                    features.rr = Some(ngx.rr_feature(
                                        list,
                                        &context.of,
                                        of.render,
                                        output,
                                        rr_preset,
                                        rr_auto_exposure,
                                    )?);
                                    tracing::info!(
                                        "Ray Reconstruction: made for {:?} to {output:?} (preset {})",
                                        of.render,
                                        preset_letter(rr_preset)
                                    );
                                }
                                let f = features.rr.as_ref().ok_or("Ray Reconstruction feature missing")?;
                                let rr_reset = of.reset || !rr_fits || !was_rr;
                                let pic = Picture {
                                    colour: guides.color.as_ref().unwrap_or(&colour.resource),
                                    depth: &depth.resource,
                                    motion: &motion.resource,
                                    exposure: exposure.as_ref().map(|t| &t.resource),
                                    output: &to.resource,
                                    jitter: of.jitter,
                                    motion_scale: of.motion_scale,
                                    render: of.render,
                                    pre_exposure: of.pre_exposure,
                                    frame_ms: of.frame_ms,
                                    reset: rr_reset,
                                };
                                f.evaluate_rr(list, &pic, found, &guides)?;
                                Ok(rr_reset)
                            })();
                            match rr_try {
                                Ok(rr_reset) => {
                                    rr::made();
                                    note_rr_frame(true, rr_reset);
                                    features.last_rr = true;
                                    rr_done = true;
                                }
                                Err(why) => {
                                    note_rr_frame(false, true);
                                    rr::refused(&why);
                                }
                            }
                        }
                        if !rr_done {
                            if LAST_DLSS_MODE.swap(1, Relaxed) != 1 {
                                set_active_label("DLSS");
                            }
                            note_rr_frame(false, false);
                            features.last_rr = false;
                            if features.sr.is_none() {
                                features.sr = Some(ActiveFeature::Dlss(ngx.feature(list, &context.of, of.render, output, preset)?));
                                tracing::info!("DLSS: made for {:?} to {output:?} (preset {})", of.render, preset_letter(preset));
                            }
                            let Some(ActiveFeature::Dlss(f)) = features.sr.as_ref() else {
                                return Err("DLSS feature missing".into());
                            };
                            let pic = Picture {
                                colour: &colour.resource,
                                depth: &depth.resource,
                                motion: &motion.resource,
                                exposure: exposure.as_ref().map(|t| &t.resource),
                                output: &to.resource,
                                jitter: of.jitter,
                                motion_scale: of.motion_scale,
                                render: of.render,
                                pre_exposure: of.pre_exposure,
                                frame_ms: of.frame_ms,
                                reset: reset || was_rr,
                            };
                            f.evaluate(list, &pic)?;
                        } else if LAST_DLSS_MODE.swap(2, Relaxed) != 2 {
                            set_active_label("DLSS RR");
                        }
                    }
                    Upscaler::Fsr(fsr) => {
                        if features.sr.is_none() {
                            let max_r = [
                                context.of.most_render[0].max(of.render[0]),
                                context.of.most_render[1].max(of.render[1]),
                            ];
                            let f = fsr.feature(&context.of, max_r, output)?;
                            set_active_label(format!("FSR {}", f.provider));
                            tracing::info!("FSR {}: made for {:?} to {output:?}", f.provider, of.render);
                            features.sr = Some(ActiveFeature::Fsr(f));
                        }
                        let Some(ActiveFeature::Fsr(f)) = features.sr.as_mut() else {
                            return Err("FSR feature missing".into());
                        };
                        let sharpness = sharpening_now();
                        static FSR_SHARP_LOG: AtomicBool = AtomicBool::new(false);
                        if !FSR_SHARP_LOG.swap(true, Relaxed) {
                            tracing::info!(rcas = sharpness > 0.0, sharpness, "FSR: RCAS sharpening wired");
                        }
                        let pic = FsrPicture {
                            colour: &colour.resource,
                            depth: &depth.resource,
                            motion: &motion.resource,
                            exposure: exposure.as_ref().map(|t| &t.resource),
                            reactive: reactive.as_ref().map(|t| &t.resource),
                            transparency: transparency.as_ref().map(|t| &t.resource),
                            output: &to.resource,
                            jitter: of.jitter,
                            motion_scale: of.motion_scale,
                            render: of.render,
                            upscale: output,
                            frame_ms: of.frame_ms,
                            pre_exposure: of.pre_exposure,
                            reset,
                            planes: of.planes,
                            fov: of.angle,
                            sharpness,
                        };
                        f.evaluate(list, &pic)?;
                    }
                    Upscaler::Xess(xess) => {
                        if features.sr.is_none() {
                            let f = xess.feature(&context.of, of.render, output, exposure.is_some())?;
                            tracing::info!("XeSS: made for {:?} to {output:?}", of.render);
                            features.sr = Some(ActiveFeature::Xess(f));
                        }
                        let Some(ActiveFeature::Xess(f)) = features.sr.as_mut() else {
                            return Err("XeSS feature missing".into());
                        };
                        let pic = XessPicture {
                            colour: &colour.resource,
                            depth: &depth.resource,
                            motion: &motion.resource,
                            exposure: exposure.as_ref().map(|t| &t.resource),
                            output: &to.resource,
                            jitter: of.jitter,
                            motion_scale: of.motion_scale,
                            render: of.render,
                            pre_exposure: of.pre_exposure,
                            reset,
                        };
                        f.evaluate(list, &pic)?;
                    }
                }
                let camera = streamline::read_camera();
                let scene = Scene {
                    drawn: of.render,
                    jitter: of.jitter,
                    motion_scale: of.motion_scale,
                    planes: of.planes,
                    angle: of.angle,
                    depth_inverted: context.of.depth_inverted,
                    motion_jittered: context.of.jittered_motion,
                    reset: fg_reset,
                    camera,
                };
                streamline::describe(list, &depth.resource, &motion.resource, &scene);
                crate::fsrfg::capture_inputs(
                    list,
                    &depth.resource,
                    &motion.resource,
                    crate::fsrfg::SceneInfo {
                        render: of.render,
                        jitter: of.jitter,
                        motion_scale: of.motion_scale,
                        planes: of.planes,
                        fov: of.angle,
                        frame_ms: of.frame_ms,
                        depth_inverted: context.of.depth_inverted,
                        motion_jittered: context.of.jittered_motion,
                        full_size_motion: context.of.full_size_motion,
                        reset: fg_reset,
                        camera,
                    },
                );
                Ok(())
            })();
        })
    };
    if recorded { done } else { Err("there is no list for it".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dlss_asks_for_it() {
        assert!(asked(Some("dlss")) && asked(Some(" DLSS ")));
        for other in [None, Some(""), Some("off"), Some("fsr"), Some("1")] {
            assert!(!asked(other), "{other:?}");
        }
    }

    #[test]
    fn the_engine_gets_dlss_only_where_it_is_ready() {
        assert_eq!(pick(6, 0x40, true), 7);
        assert_eq!(pick(7, 0x40, true), 7);
        assert_eq!(pick(6, 0x00, true), 6);
        assert_eq!(pick(6, 0x40, false), 6);
        assert_eq!(pick(7, 0x40, false), 6);
        for other in [0, 1, 5, 8] {
            assert_eq!((pick(other, 0x40, true), pick(other, 0x40, false)), (other, other));
        }
    }

    #[test]
    fn places_that_stay_are_noticed() {
        let mut p = Places::NONE;
        assert!(!p.wander());
        (0..18).for_each(|_| p.add([-0.0, -0.0]));
        assert!(!p.wander());
        p.add([-0.4, -0.45]);
        p.add([0.4, 0.1]);
        assert!(p.wander());
        assert_eq!(p.0, [-0.4, 0.4, -0.45, 0.1]);
    }

    #[test]
    fn each_mode_has_its_size() {
        let of = |mode, output| size(output, scale(mode).unwrap());
        assert_eq!(of(None, [3840, 2160]), [2560, 1440]);
        assert_eq!(of(Some("quality"), [2560, 1440]), [1704, 960]);
        assert_eq!(of(Some(" Native "), [3840, 2160]), [3840, 2160]);
        assert_eq!(of(Some("native"), [1920, 1080]), [1920, 1080]);
        assert_eq!(of(Some("balanced"), [3840, 2160]), [2224, 1256]);
        assert_eq!(of(Some("performance"), [3840, 2160]), [1920, 1080]);
        // Ultrawide <= 4096 stays native; > 4096 clamps render width safely at 4096 px.
        assert_eq!(of(Some("native"), [3440, 1440]), [3440, 1440]);
        assert_eq!(of(Some("quality"), [5120, 1440]), [3416, 960]);
        assert_eq!(of(Some("native"), [5120, 1440]), [4096, 1152]);
        assert_eq!(of(None, [8, 8]), [8, 8]);
        assert_eq!(scale(Some("best")), None);
        set_preset(5);
        assert_eq!(preset_letter(preset_now()), 'E');
        set_preset(0);
    }

    #[test]
    fn scale_latch_waits_for_reset_callback() {
        SCALE.store(0, Relaxed);
        TAKEN_SCALE.store(0, Relaxed);
        set_scale(QUALITY);
        assert!(!scale_pending());
        assert_eq!(render_size([3840, 2160]), [2560, 1440]);
        assert!(!scale_pending());
        // Live UI change must not tear mid-frame render_size() queries before reset_sizes().
        set_scale(1.0);
        assert!(scale_pending());
        assert_eq!(render_size([3840, 2160]), [2560, 1440]);
        // Synchronized reset callback latches the new scale.
        latch_scale();
        assert!(!scale_pending());
        assert_eq!(render_size([3840, 2160]), [3840, 2160]);
        SCALE.store(0, Relaxed);
        TAKEN_SCALE.store(0, Relaxed);
    }

    #[test]
    fn the_game_may_say_nothing_at_all() {
        let nowhere = std::ptr::null_mut();
        assert_eq!(create(nowhere, std::ptr::null(), std::ptr::null()), ffx::PARAMETER);
        assert_eq!(destroy(nowhere, std::ptr::null()), ffx::PARAMETER);
        assert_eq!(dispatch(nowhere, std::ptr::null()), ffx::PARAMETER);
        assert_eq!(query(nowhere, std::ptr::null_mut()), ffx::PARAMETER);
        let mut empty = std::ptr::null_mut();
        assert_eq!(destroy(&mut empty, std::ptr::null()), ffx::PARAMETER);
        assert_eq!(dispatch(&mut empty, std::ptr::null()), ffx::PARAMETER);
        assert!(function("ffxConfigure").is_some());
        assert_eq!(function("ffxUnknown"), None);
    }
}
