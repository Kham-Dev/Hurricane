//! Streams the mip levels active upscaling needs, with VRAM-pressure throttling and smooth
//! quarter-mip/sec transitions (`LARP_TEXTURE_DISTANCE`: `auto` / `1`..`4` / `off`).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

const BRANCH: usize = 0xB1_8F8A;
const CALL: usize = 0xB1_8F96;
const GET: [u8; 5] = [0xE8, 0x45, 0xD0, 0x95, 0x01];
const NUMBER: usize = 0x247_5FE0;
const READ: [u8; 9] = [0xC5, 0xFA, 0x10, 0x05, 0x38, 0xD1, 0x13, 0x05, 0xC3];
const PACE: f32 = 0.25;
const AWAY: Duration = Duration::from_secs(2);
const CALM: Duration = Duration::from_secs(8);

/// Matches `Target::TextureSharpness`: `0.0` = sharp (`MIP_STABLE`), `1.0` = soft (`MIP_AUTO_SOFT`), `2.0` = off.
const BIAS_SHARP: f32 = 1.0;
const BIAS_SOFT: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Distance {
    Menu,
    Auto,
    Fixed(f32),
}

fn configured(value: Option<&str>) -> Option<Distance> {
    let Some(value) = value else { return Some(Distance::Menu) };
    let word = value.trim().to_ascii_lowercase();
    match word.as_str() {
        "0" | "off" | "false" | "no" => None,
        "auto" | "on" => Some(Distance::Auto),
        "game" => Some(Distance::Fixed(1.0)),
        _ => match word.strip_suffix('x').unwrap_or(&word).parse::<f32>() {
            Ok(n) if n.is_finite() && n > 0.0 => Some(Distance::Fixed(n.clamp(1.0, 4.0))),
            _ => {
                tracing::warn!("LARP_TEXTURE_DISTANCE={word:?} ignored, use auto, 1 to 4, or off");
                Some(Distance::Menu)
            }
        },
    }
}

struct Hook {
    mode: Distance,
    number: extern "system" fn() -> f32,
}

impl Hook {
    fn target(&self, enabled: bool, bias: f32) -> f32 {
        match self.mode {
            Distance::Menu if !enabled => 0.0,
            Distance::Fixed(times) => times.log2(),
            Distance::Menu | Distance::Auto => samplers_want((self.number)(), bias),
        }
    }
}

static HOOK: OnceLock<Hook> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(true);
static BIAS: AtomicU32 = AtomicU32::new(BIAS_SHARP.to_bits());
static GLIDE: Mutex<Glide> = Mutex::new(Glide { last: None, tight: None, requested: None });

pub(crate) fn sharper(value: Option<f64>) {
    ENABLED.store(value != Some(0.0), Relaxed);
    super::at_speed::sharper(value);
    super::finer::want(value == Some(1.0));
}

/// Maps `Target::TextureSharpness` (`0.0` = sharp, `1.0` = soft, `2.0` = off) into bias mode.
pub(crate) fn bias(value: Option<f64>) {
    let mode = match value {
        Some(v) if (v - 2.0).abs() < 0.1 => 0.0,
        Some(v) if (v - 1.0).abs() < 0.1 => BIAS_SOFT,
        _ => BIAS_SHARP,
    };
    BIAS.store(mode.to_bits(), Relaxed);
}

pub(crate) fn frame() {
    if HOOK.get().is_none() || !super::at_speed::installed() {
        super::finer::frame();
    }
}

fn samplers_want(number: f32, bias: f32) -> f32 {
    if !number.is_finite() || number >= -1.0 || bias == 0.0 {
        return 0.0;
    }
    let part = (number + 1.0).max(-1.0);
    let scale = part.exp2();
    if scale >= 0.99 {
        return 0.0;
    }
    let extra = if bias == BIAS_SOFT { 0.0 } else { 0.95 * ((0.99 - scale) / (0.99 - 0.85)).clamp(0.0, 1.0) };
    extra - part
}

fn thrift(dedicated: u64, (small, tight): (bool, bool)) -> f32 {
    if tight || dedicated < 7 << 30 {
        1.0
    } else if small || dedicated < 10 << 30 {
        0.5
    } else {
        0.0
    }
}

pub(super) fn saving() -> f32 {
    thrift(crate::render::card_memory(), crate::render::card_memory_pressure())
}

#[derive(Default)]
struct Glide {
    last: Option<(f32, Instant)>,
    tight: Option<Instant>,
    requested: Option<(f32, f32)>,
}

impl Glide {
    fn step(&mut self, now: Instant, target: f32, saved: f32) -> f32 {
        if saved == 1.0 {
            self.tight = Some(now);
        }
        let recovering = self.tight.is_some();
        let level = if self.tight.is_some_and(|at| now.saturating_duration_since(at) < CALM) {
            0.0
        } else {
            self.tight = None;
            let to = target * (1.0 - saved);
            match self.last {
                Some((was, at)) if now.saturating_duration_since(at) < AWAY => {
                    let limit = PACE * now.saturating_duration_since(at).as_secs_f32();
                    (was + (to - was).clamp(-limit, limit)).min(2.0 * (1.0 - saved))
                }
                _ if recovering || saved > 0.0 => 0.0,
                _ => to,
            }
        };
        self.last = Some((level, now));
        level
    }
}

extern "system" fn levels() -> f32 {
    let Some(hook) = HOOK.get() else { return 0.0 };
    let target = hook.target(ENABLED.load(Relaxed), f32::from_bits(BIAS.load(Relaxed)));
    let saved = saving();
    let mut glide = GLIDE.lock().unwrap_or_else(PoisonError::into_inner);
    let level = glide.step(Instant::now(), target, saved);
    if glide.requested.replace((target, saved)) != Some((target, saved)) {
        drop(glide);
        tracing::info!(
            "texture streaming: {:?}, target {:.2}x, memory allowance {:.2}x, now {:.2}x",
            hook.mode,
            target.exp2(),
            (target * (1.0 - saved)).exp2(),
            level.exp2()
        );
    }
    -level
}

/// # Safety
/// The verified retail program is mapped at `base` and idle.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let Some(mode) = configured(std::env::var("LARP_TEXTURE_DISTANCE").ok().as_deref()) else { return Ok(()) };
    if !super::image::matches(base, NUMBER, &READ) {
        tracing::warn!("texture distance: unexpected upscaler getter, keeping default mip streaming");
        return Ok(());
    }
    // SAFETY: checks both sites and rolls back on failure.
    unsafe {
        super::patch_pair::apply(base, "texture distance", [(CALL, &GET), (BRANCH, &[0x74, 0x0A])], |i, at, old| {
            if i == 0 {
                larp_loader::call_site(at, &GET, levels as *const () as usize).map_err(|e| e.to_string())
            } else {
                larp_loader::patch(at, old, &[0xEB, 0x0A]).map_err(|e| e.to_string())?;
                let number = std::mem::transmute::<usize, extern "system" fn() -> f32>(base + NUMBER);
                let _ = HOOK.set(Hook { mode, number });
                Ok(())
            }
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_and_pressure_shedding_work() {
        assert_eq!(configured(None), Some(Distance::Menu));
        assert_eq!(configured(Some("off")), None);
        assert_eq!(configured(Some("auto")), Some(Distance::Auto));
        assert_eq!(configured(Some("3x")), Some(Distance::Fixed(3.0)));
        assert_eq!(thrift(16 << 30, (false, false)), 0.0);
        assert_eq!(thrift(8 << 30, (false, false)), 0.5);
        assert_eq!(thrift(16 << 30, (false, true)), 1.0);
        let start = Instant::now();
        let mut glide = Glide::default();
        assert_eq!(glide.step(start, 2.0, 0.0).exp2(), 4.0);
        assert_eq!(glide.step(start + Duration::from_secs(1), 2.0, 1.0).exp2(), 1.0);
        assert_eq!(glide.step(start + Duration::from_secs(5), 2.0, 0.0).exp2(), 1.0);
    }
}
