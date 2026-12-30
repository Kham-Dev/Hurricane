//! Longer tree imposter-to-3D dither crossfade (`LARP_TREE_FADE`) and far imposter-to-SLOD
//! crossfade (`LARP_TREE_FAR_FADE`).
//!
//! In retail build 1.0.2.1, tree batch culling crossfades each tree between its flat imposter
//! and 3D mesh over a fixed 5 m band read from `[r15 + 0x334]` at `0x035A_40D8`. Replacing that
//! 9-byte load with a RIP-relative load of retail `10.0` (`0x0615_9BD0`, default), `15.0`
//! (`0x0615_B980`), or a nearby custom float up to `100.0` m lengthens the smooth crossfade
//! without touching CPU LOD masks.
//!
//! Behind that transition, `imposter.trees.SLODFadeLength` (`0xA810_0A50`) controls the fade from
//! flat imposters to far SLOD tree groups; `LARP_TREE_FAR_FADE` scales it (default 2x, `4`, or
//! `0`/`1`/`off` for stock).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// The title build these offsets belong to (retail 1.0.2.1).
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Tree-only fade-length load: `vmovss xmm0, dword ptr [r15 + 0x334]`.
const LOAD: usize = 0x035A_40D8;
const STOCK: [u8; 9] = [0xC4, 0xC1, 0x7A, 0x10, 0x87, 0x34, 0x03, 0x00, 0x00];

/// Retail `f32` constants in `.rdata`: `10.0` and `15.0`.
const TEN: usize = 0x0615_9BD0;
const FIFTEEN: usize = 0x0615_B980;
/// Maximum custom imposter-to-3D crossfade band in metres.
const MOST: f32 = 100.0;

/// Imposter handoff multipliers by tree quality (`[low, medium, high, ultra]`):
/// fallback alignment when `tree_quality` is inactive (e.g. `tree_lod_scale > 1.0`).
const FACTORS: usize = 0x0620_34B8;
const FACTORS_STOCK: [f32; 4] = [1.0, 1.0, 1.5, 2.0];
const FACTORS_STAY: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

/// `vmovss xmm0, dword ptr [rip + (TEN - (LOAD + 8))]; nop`
const PATCH_10M: [u8; 9] = [0xC5, 0xFA, 0x10, 0x05, 0xF0, 0x5A, 0xBB, 0x02, 0x90];
/// `vmovss xmm0, dword ptr [rip + (FIFTEEN - (LOAD + 8))]; nop`
const PATCH_15M: [u8; 9] = [0xC5, 0xFA, 0x10, 0x05, 0xA0, 0x78, 0xBB, 0x02, 0x90];

/// Title float-setting getter by name hash.
const GET: usize = 0x0501_ACA0;
const GET_HEAD: [u8; 13] = [0x56, 0x48, 0x83, 0xEC, 0x30, 0x89, 0xCE, 0xC5, 0xFA, 0x11, 0x4C, 0x24, 0x2C];
const GET_DISPLACED: usize = 5;
/// Hash of `imposter.trees.SLODFadeLength`.
const FAR_FADE_LENGTH: u32 = 0xA810_0A50;

static GET_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FAR_TIMES: AtomicU32 = AtomicU32::new(1f32.to_bits());

fn factor_bytes(v: [f32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, f) in v.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&f.to_le_bytes());
    }
    out
}

fn stay_enabled() -> bool {
    !std::env::var("LARP_TREES_STAY")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no" | "stock"))
}

fn load_from(at: usize, number: usize) -> Option<[u8; 9]> {
    let far = i32::try_from(number as i64 - (at + 8) as i64).ok()?;
    let [a, b, c, d] = far.to_le_bytes();
    Some([0xC5, 0xFA, 0x10, 0x05, a, b, c, d, 0x90])
}

fn far_times(raw: Option<&str>) -> f32 {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "1" | "off" | "false" | "no" | "stock") => 1.0,
        Some("4") => 4.0,
        _ => 2.0,
    }
}

extern "system" fn get(name: u32, default: f32) -> f32 {
    // SAFETY: verified title function stored before detour activation.
    let original: extern "system" fn(u32, f32) -> f32 = unsafe { std::mem::transmute(GET_ORIGINAL.load(Ordering::Acquire)) };
    let value = original(name, default);
    if name != FAR_FADE_LENGTH {
        return value;
    }
    let given = value * f32::from_bits(FAR_TIMES.load(Ordering::Relaxed));
    tracing::info!("trees: far imposter-to-SLOD fade lengthened to {given} m (stock {value} m; LARP_TREE_FAR_FADE=0 for stock)");
    given
}

unsafe fn install_far(base: usize) {
    let times = far_times(std::env::var("LARP_TREE_FAR_FADE").ok().as_deref());
    if times == 1.0 {
        tracing::info!("trees: far imposter-to-SLOD fade kept stock (LARP_TREE_FAR_FADE)");
        return;
    }
    // SAFETY: verified mapped retail image.
    if unsafe { !matches(base + GET, &GET_HEAD) } {
        tracing::warn!("trees: unexpected bytes at +{GET:#x}; far imposter fade kept stock");
        return;
    }
    FAR_TIMES.store(times.to_bits(), Ordering::Relaxed);
    // SAFETY: idle retail image with verified prologue bytes.
    if let Err(why) = unsafe { larp_loader::detour(base + GET, &GET_HEAD[..GET_DISPLACED], &[], get as *const () as usize, &GET_ORIGINAL) } {
        tracing::warn!("trees: far imposter fade kept stock: {why}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fade {
    Ten,
    Fifteen,
    Longer(f32),
}

impl Fade {
    const fn meters(self) -> f32 {
        match self {
            Fade::Ten => 10.0,
            Fade::Fifteen => 15.0,
            Fade::Longer(m) => m,
        }
    }

    const fn title_s(self) -> Option<(usize, &'static [u8; 9])> {
        match self {
            Fade::Ten => Some((TEN, &PATCH_10M)),
            Fade::Fifteen => Some((FIFTEEN, &PATCH_15M)),
            Fade::Longer(_) => None,
        }
    }
}

fn choice(raw: Option<&str>) -> Option<Fade> {
    let Some(raw) = raw else {
        return Some(Fade::Ten);
    };
    let s = raw.trim().to_ascii_lowercase();
    match s.as_str() {
        "" | "1" | "on" | "true" | "yes" | "10" | "10m" => Some(Fade::Ten),
        "15" | "15m" => Some(Fade::Fifteen),
        "0" | "5" | "5m" | "off" | "false" | "no" | "stock" => None,
        _ => match s.strip_suffix('m').unwrap_or(&s).parse::<f32>() {
            Ok(meters) if meters.is_finite() && meters > 15.0 => Some(Fade::Longer(meters.min(MOST))),
            _ => {
                tracing::warn!("trees: ignoring unknown LARP_TREE_FADE={raw:?}; using 10 m");
                Some(Fade::Ten)
            }
        },
    }
}

fn supported(hash: &str) -> bool {
    hash.eq_ignore_ascii_case(BUILD)
}

unsafe fn matches(at: usize, expected: &[u8]) -> bool {
    // SAFETY: caller guarantees `at..at + expected.len()` lies inside the mapped image.
    unsafe { std::slice::from_raw_parts(at as *const u8, expected.len()) == expected }
}

/// Lengthens the tree imposter-to-3D crossfade band and far imposter-to-SLOD fade.
/// When `trees_quality_ok` is `true`, leaves `0x0620_34B8` intact for `tree_quality`;
/// otherwise aligns the quality handoff table to `1.0` as fallback.
///
/// # Safety
/// `base` must be the mapped image of build `hash`, with no title code running yet.
pub(super) unsafe fn install(hash: &str, base: usize, trees_quality_ok: bool) -> Result<(), String> {
    if !supported(hash) {
        return Err("unsupported title build".into());
    }
    // SAFETY: verified idle retail image.
    unsafe { install_far(base) };
    if !trees_quality_ok {
        if stay_enabled() {
            // SAFETY: verified idle retail image; `tree_quality` did not take ownership of `FACTORS`.
            match unsafe { install_stay_at(base) } {
                Ok(()) => tracing::info!(
                    "the engine: tree imposter handoff factors aligned to 1.0 (fallback; LARP_TREES_STAY=0 for stock)"
                ),
                Err(e) => tracing::warn!("trees: imposter handoff left stock: {e}"),
            }
        } else {
            tracing::info!("trees: imposter handoff kept stock (LARP_TREES_STAY=0)");
        }
    }
    let Some(fade) = choice(std::env::var("LARP_TREE_FADE").ok().as_deref()) else {
        tracing::info!("trees: imposter fade kept at stock 5 m (LARP_TREE_FADE)");
        return Ok(());
    };
    // SAFETY: by contract.
    unsafe { install_at(base, fade) }?;
    tracing::info!(
        meters = fade.meters(),
        "the engine: tree imposter-to-3D crossfade lengthened from 5 m to {} m (LARP_TREE_FADE=0 for stock)",
        fade.meters()
    );
    Ok(())
}

unsafe fn install_stay_at(base: usize) -> Result<(), String> {
    let stock = factor_bytes(FACTORS_STOCK);
    let stay = factor_bytes(FACTORS_STAY);
    // SAFETY: caller guarantees `base` is the mapped retail image.
    if unsafe { matches(base + FACTORS, &stay) } {
        return Ok(());
    }
    if unsafe { !matches(base + FACTORS, &stock) } {
        return Err(format!("unexpected tree handoff factors at +{FACTORS:#x}"));
    }
    // SAFETY: verified retail bytes; no title code is running yet.
    unsafe { larp_loader::patch(base + FACTORS, &stock, &stay) }
        .map_err(|e| format!("tree stay patch at +{FACTORS:#x}: {e}"))?;
    Ok(())
}

fn ours(at: usize, meters: f32) -> Option<[u8; 9]> {
    let number = larp_loader::near_data(at, 4).ok()?;
    // SAFETY: freshly allocated 4-byte float slot owned by us, never freed.
    unsafe { (number as *mut f32).write(meters) };
    load_from(at, number)
}

unsafe fn install_at(base: usize, fade: Fade) -> Result<(), String> {
    // SAFETY: caller guarantees `base` is the mapped retail image.
    if unsafe { !matches(base + LOAD, &STOCK) } {
        return Err(format!("unexpected fade bytes at +{LOAD:#x}"));
    }
    let new = match fade.title_s() {
        Some((constant, patch)) => {
            if unsafe { !matches(base + constant, &fade.meters().to_le_bytes()) } {
                return Err(format!("unexpected fade constant at +{constant:#x}"));
            }
            *patch
        }
        None => ours(base + LOAD, fade.meters()).ok_or_else(|| "no room for custom fade float near image".to_owned())?,
    };
    // SAFETY: verified retail bytes; no title code is running yet.
    unsafe { larp_loader::patch(base + LOAD, &STOCK, &new) }
        .map_err(|e| format!("fade patch at +{LOAD:#x}: {e}"))?;
    if !unsafe { matches(base + LOAD, &new) } {
        return Err("fade patch did not stick".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_no_leaves_the_far_change_alone() {
        for (raw, times) in [
            (None, 2.0),
            (Some(""), 2.0),
            (Some("2"), 2.0),
            (Some(" 4 "), 4.0),
            (Some("0"), 1.0),
            (Some("off"), 1.0),
            (Some("1"), 1.0),
        ] {
            assert_eq!(far_times(raw), times, "{raw:?}");
        }
    }

    #[test]
    fn choice_parses_default_and_overrides() {
        assert_eq!(choice(None), Some(Fade::Ten));
        assert_eq!(choice(Some("")), Some(Fade::Ten));
        assert_eq!(choice(Some("1")), Some(Fade::Ten));
        assert_eq!(choice(Some("10")), Some(Fade::Ten));
        assert_eq!(choice(Some(" 15 ")), Some(Fade::Fifteen));
        assert_eq!(choice(Some("15m")), Some(Fade::Fifteen));
        assert_eq!(choice(Some("0")), None);
        assert_eq!(choice(Some("5")), None);
        assert_eq!(choice(Some("off")), None);
        assert_eq!(choice(Some("false")), None);
        assert_eq!(choice(Some("stock")), None);
        assert_eq!(choice(Some("bogus")), Some(Fade::Ten));
    }

    #[test]
    fn only_a_number_above_15_asks_for_a_longer_band() {
        for (raw, meters) in [("16", 16.0), ("22.5", 22.5), (" 40M ", 40.0), ("100", 100.0), ("101", 100.0), ("1e30", 100.0)] {
            assert_eq!(choice(Some(raw)), Some(Fade::Longer(meters)), "{raw:?}");
        }
        for raw in ["12", "14.9", "-40", "inf", "nan", "40mm", "15.0"] {
            assert_eq!(choice(Some(raw)), Some(Fade::Ten), "{raw:?}");
        }
    }

    #[test]
    fn rip_relative_loads_point_to_the_game_constants() {
        for fade in [Fade::Ten, Fade::Fifteen] {
            let (constant, b) = fade.title_s().unwrap();
            assert_eq!(load_from(LOAD, constant), Some(*b), "{fade:?}");
        }
    }

    #[test]
    fn only_the_retail_build_is_supported() {
        assert!(supported(BUILD));
        assert!(supported(&BUILD.to_ascii_uppercase()));
        assert!(!supported(&"0".repeat(64)));
        assert!(!supported(""));
    }

    #[test]
    fn non_retail_image_is_left_untouched() {
        let image = vec![0u8; FIFTEEN + 16];
        assert!(unsafe { install_at(image.as_ptr() as usize, Fade::Ten) }.is_err());
        assert!(image.iter().all(|&b| b == 0));
    }

    #[test]
    fn matching_image_is_patched_for_both_lengths() {
        for fade in [Fade::Ten, Fade::Fifteen] {
            let (constant, patch) = fade.title_s().unwrap();
            let mut image = vec![0u8; FIFTEEN + 16];
            image[LOAD..LOAD + 9].copy_from_slice(&STOCK);
            image[constant..constant + 4].copy_from_slice(&fade.meters().to_le_bytes());
            assert!(unsafe { install_at(image.as_ptr() as usize, fade) }.is_ok());
            assert_eq!(&image[LOAD..LOAD + 9], patch);
            assert_eq!(&image[constant..constant + 4], &fade.meters().to_le_bytes());
        }
    }

    #[test]
    fn a_longer_band_is_read_from_a_float_of_ours() {
        let mut image = vec![0u8; LOAD + 16];
        image[LOAD..LOAD + 9].copy_from_slice(&STOCK);
        let base = image.as_ptr() as usize;
        assert!(unsafe { install_at(base, Fade::Longer(40.0)) }.is_ok());
        let code = &image[LOAD..LOAD + 9];
        assert_eq!(&code[..4], &PATCH_10M[..4]);
        assert_eq!(code[8], 0x90);
        let far = i32::from_le_bytes(code[4..8].try_into().unwrap());
        let number = (base + LOAD + 8).wrapping_add_signed(far as isize);
        // SAFETY: float written by `ours`, never freed.
        assert_eq!(unsafe { (number as *const f32).read() }, 40.0);
    }
}
