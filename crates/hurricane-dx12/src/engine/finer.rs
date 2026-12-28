//! Sharper texture mip residency (`sharper_textures`, OFF by default):
//! matches streamed mip resolution to output resolution under upscaling (up to 2.0×)
//! and removes the 100 km/h high-speed mip upgrade throttle.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

const SCALE: usize = 0xB1_8F8C;
const CODE: [u8; 8] = [0xc5, 0xfa, 0x10, 0x05, 0x44, 0xdf, 0x4a, 0x05];
const SPEED: usize = 0x4FC_AB68;
const SPEED_CODE: [u8; 8] = [0xc5, 0xf8, 0x2e, 0x05, 0xc0, 0xcc, 0x90, 0x04];
const ITS_SPEED: usize = 0x98D_7830;
const _: () = assert!(SPEED + 8 + 0x490_ccc0 == ITS_SPEED);
const NOBODY_S: f32 = 1.0e9;
const MOST: f32 = 2.0;

static WANTED: AtomicBool = AtomicBool::new(false);
static OURS: AtomicUsize = AtomicUsize::new(0);
static FROM: AtomicUsize = AtomicUsize::new(0);
static ITS: AtomicUsize = AtomicUsize::new(0);

/// Enables or disables sharper texture streaming from the next frame on.
pub(crate) fn want(on: bool) {
    WANTED.store(on, Relaxed);
}

fn scale(on: bool, part: f32) -> f32 {
    if on && part > 0.0 { (1.0 / part).clamp(1.0, MOST) } else { 1.0 }
}

/// Updates the active mip scale and high-speed threshold once per frame.
pub(crate) fn frame() {
    let on = WANTED.load(Relaxed);
    let [ours, from, its] = [&OURS, &FROM, &ITS].map(|a| a.load(Acquire));
    if ours == 0 || from == 0 || its == 0 {
        return;
    }
    // SAFETY: aligned 4-byte float slots allocated near image base and retail speed global.
    let [ours, from, its] = [ours, from, its].map(|at| unsafe { &*(at as *const AtomicU32) });
    let part = crate::dlss::active_scale().unwrap_or(1.0);
    let new = scale(on, part);
    let was = f32::from_bits(ours.swap(new.to_bits(), Relaxed));
    from.store(if on { NOBODY_S.to_bits() } else { its.load(Relaxed) }, Relaxed);
    static WAS: AtomicBool = AtomicBool::new(false);
    if WAS.swap(on, Relaxed) != on || was != new {
        tracing::info!(on, scale = format_args!("{new:.2}"), "sharper textures: updated mip residency scale");
    }
}

unsafe fn read_ours(at: usize, code: &[u8; 8], first: f32) -> Result<usize, larp_loader::DetourError> {
    let number = larp_loader::near_data(at, 4)?;
    unsafe { (number as *mut f32).write(first) };
    let mut new = *code;
    new[4..].copy_from_slice(&(number.wrapping_sub(at + code.len()) as i32).to_le_bytes());
    unsafe { larp_loader::patch(at, code, &new) }?;
    Ok(number)
}

/// # Safety
/// The retail image is mapped at `base` and no title threads run yet.
pub(super) unsafe fn install(base: usize) {
    let done = unsafe { read_ours(base + SCALE, &CODE, 1.0).and_then(|one| Ok((one, read_ours(base + SPEED, &SPEED_CODE, NOBODY_S)?))) };
    match done {
        Ok((ours, from)) => {
            ITS.store(base + ITS_SPEED, Release);
            FROM.store(from, Release);
            OURS.store(ours, Release);
        }
        Err(e) => tracing::warn!("sharper textures: unavailable on this build ({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_clamps_to_one_mip_level() {
        assert!((scale(true, 2.0 / 3.0) - 1.5).abs() < 1e-4);
        assert!((scale(true, 0.5) - 2.0).abs() < 1e-4);
        assert_eq!(scale(true, 0.25), MOST);
        assert_eq!(scale(false, 0.5), 1.0);
    }
}
