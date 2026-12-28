//! Expands the engine's pool of 32-byte GPU records (pool 9 of its 24 small pools) to 40,000
//! entries so crowded scenes never exhaust it.
//!
//! `LARP_RECORD_POOL=0|off` disables expansion; a number `20000..=40000` overrides capacity.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};

use larp_game::hooks::Function;

const LAID_OUT: (usize, [u8; 5], usize) = (0x0247_8E22, [0xE8, 0xD9, 0x70, 0x7E, 0x03], 0x05C5_FF00);
const PARTS: [usize; 2] = [0x0A94_3918, 0x0A94_3920];
const COUNT: Function = Function { rva: 0x050C_EF10, entry: &[0x48, 0x8B, 0x05, 0xD9, 0xFF, 0xAE, 0x05], rip_relative: &[3] };
const POOL: u32 = 9;
const RECORD: u64 = 32;

const MORE_BYTES: u64 = 4 << 20;
const SPARE: u64 = 1 << 20;
const MOST: u32 = 40_000;
const LEAST: u32 = 20_000;

static BASE: OnceLock<usize> = OnceLock::new();
static WANTED: OnceLock<u32> = OnceLock::new();
static LONGER: AtomicBool = AtomicBool::new(false);
static COUNTS: AtomicUsize = AtomicUsize::new(0);

pub(super) fn wanted(value: Option<&str>) -> Option<u32> {
    let value = value.unwrap_or("").trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "1" | "on" | "true" | "auto" | "yes" => Some(MOST),
        "off" | "false" | "no" => None,
        n => match n.parse::<u32>() {
            Ok(0) => None,
            Ok(n) => Some(n.clamp(LEAST, MOST)),
            Err(_) => {
                tracing::warn!("the engine: LARP_RECORD_POOL={n} invalid; using {MOST}");
                Some(MOST)
            }
        },
    }
}

fn larger(has: u32, wanted: u32) -> u32 {
    if has == 0 {
        return 0;
    }
    let fits = has.saturating_add(((MORE_BYTES - SPARE) / RECORD) as u32).min(MOST);
    wanted.min(fits).max(has)
}

unsafe fn with_more(parts: [*mut u64; 2], mut make: impl FnMut() -> u64) -> (u64, bool) {
    let was = parts.map(|part| unsafe { part.read_unaligned() });
    if was.contains(&0) || was[1] >> 30 != 0 {
        return (make(), false);
    }
    unsafe { parts[1].write_unaligned(was[1] + MORE_BYTES) };
    let made = make();
    if made as u8 != 0 {
        return (made, true);
    }
    unsafe {
        parts[0].write_unaligned(was[0]);
        parts[1].write_unaligned(was[1]);
    }
    (make(), false)
}

extern "system" fn laid_out() -> u64 {
    let base = *BASE.get().expect("record32 base initialized");
    // SAFETY: exact retail function called by LAID_OUT.
    let make = unsafe { std::mem::transmute::<usize, extern "system" fn() -> u64>(base + LAID_OUT.2) };
    let (made, longer) = unsafe { with_more(PARTS.map(|part| (base + part) as *mut u64), || make()) };
    if !longer {
        tracing::warn!("the engine: 32-byte record pool block could not grow; keeping title size");
    }
    LONGER.store(longer, Release);
    made
}

extern "system" fn count(pool: u32) -> u32 {
    // SAFETY: original count query function.
    let has = unsafe { std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(COUNTS.load(Acquire)) }(pool);
    if pool != POOL || !LONGER.load(Acquire) {
        return has;
    }
    let gets = larger(has, WANTED.get().copied().unwrap_or(0));
    static SAID: AtomicBool = AtomicBool::new(false);
    if gets > has && !SAID.swap(true, Relaxed) {
        tracing::info!("the engine: {gets} 32-byte GPU records (up from {has})");
    }
    gets
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let Some(wanted) = wanted(std::env::var("LARP_RECORD_POOL").ok().as_deref()) else {
        tracing::info!("the engine: 32-byte record pool unchanged (LARP_RECORD_POOL)");
        return Ok(());
    };
    let _ = (BASE.set(base), WANTED.set(wanted));
    // SAFETY: byte-verified call site and detour before title threads start.
    unsafe {
        larp_loader::call_site(base + LAID_OUT.0, &LAID_OUT.1, laid_out as *const () as usize)
            .map_err(|e| format!("the engine: 32-byte record pool block at +{:#x}: {e}", LAID_OUT.0))?;
        super::before(base, &COUNT, count as *const () as usize, &COUNTS, "32-byte record pool count")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing_and_clamping_work() {
        assert_eq!([None, Some("1"), Some(" AUTO "), Some("")].map(wanted), [Some(40_000); 4]);
        assert_eq!(["0", "off", " No ", "false"].map(|v| wanted(Some(v))), [None; 4]);
        assert_eq!(["32000", "7", "99999"].map(|v| wanted(Some(v))), [Some(32_000), Some(20_000), Some(40_000)]);
        assert_eq!(larger(0, 40_000), 0);
        assert_eq!(larger(8_000, 40_000), 40_000);
        assert!(u64::from(larger(1, 40_000) - 1) * RECORD <= MORE_BYTES - SPARE);
    }
}
