//! Longer tree imposter-to-3D dither crossfade (`LARP_TREE_FADE`).
//!
//! In retail build 1.0.2.1, tree batch culling crossfades each tree between its
//! flat imposter and 3D mesh over a fixed 5 m band read from `[r15 + 0x334]` at
//! `0x035A_40D8`. At driving speed (~20 m/s), 5 m finishes in ~0.25 s and reads
//! like sudden pop-in.
//!
//! Replacing that single 9-byte load with a RIP-relative load of the binary's
//! own `10.0` (`0x0615_9BD0`, default) or `15.0` (`0x0615_B980`) float constant
//! doubles or triples the smooth crossfade without touching CPU LOD masks.
//! Set `LARP_TREE_FADE=0` (or `5` / `off` / `stock`) for the stock 5 m fade, or
//! `LARP_TREE_FADE=15` for 15 m.

/// The title build these offsets belong to (retail 1.0.2.1).
const BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Tree-only fade-length load: `vmovss xmm0, dword ptr [r15 + 0x334]`.
const LOAD: usize = 0x035A_40D8;
const STOCK: [u8; 9] = [0xC4, 0xC1, 0x7A, 0x10, 0x87, 0x34, 0x03, 0x00, 0x00];

/// Retail `f32` constants in `.rdata`: `10.0` and `15.0`.
const TEN: usize = 0x0615_9BD0;
const FIFTEEN: usize = 0x0615_B980;

/// Imposter handoff multipliers by tree quality (`[low, medium, high, ultra]`):
/// stock `[1.0, 1.0, 1.5, 2.0]` pushes billboards past the 3D mesh end on High/Ultra,
/// causing distant trees to pop out before their stand-in appears.
const FACTORS: usize = 0x0620_34B8;
const FACTORS_STOCK: [f32; 4] = [1.0, 1.0, 1.5, 2.0];
const FACTORS_STAY: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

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

/// `vmovss xmm0, dword ptr [rip + (TEN - (LOAD + 8))]; nop`
const PATCH_10M: [u8; 9] = [0xC5, 0xFA, 0x10, 0x05, 0xF0, 0x5A, 0xBB, 0x02, 0x90];
/// `vmovss xmm0, dword ptr [rip + (FIFTEEN - (LOAD + 8))]; nop`
const PATCH_15M: [u8; 9] = [0xC5, 0xFA, 0x10, 0x05, 0xA0, 0x78, 0xBB, 0x02, 0x90];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fade {
    Ten,
    Fifteen,
}

impl Fade {
    const fn meters(self) -> f32 {
        match self {
            Fade::Ten => 10.0,
            Fade::Fifteen => 15.0,
        }
    }

    const fn constant_rva(self) -> usize {
        match self {
            Fade::Ten => TEN,
            Fade::Fifteen => FIFTEEN,
        }
    }

    const fn bytes(self) -> &'static [u8; 9] {
        match self {
            Fade::Ten => &PATCH_10M,
            Fade::Fifteen => &PATCH_15M,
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
        _ => {
            tracing::warn!("trees: ignoring unknown LARP_TREE_FADE={raw:?}; using 10 m");
            Some(Fade::Ten)
        }
    }
}

fn supported(hash: &str) -> bool {
    hash.eq_ignore_ascii_case(BUILD)
}

unsafe fn matches(at: usize, expected: &[u8]) -> bool {
    // SAFETY: caller guarantees `at..at + expected.len()` lies inside the mapped image.
    unsafe { std::slice::from_raw_parts(at as *const u8, expected.len()) == expected }
}

/// Lengthens the tree imposter-to-3D crossfade band from 5 m to 10 m (or 15 m)
/// unless `LARP_TREE_FADE=0` / `5` / `off` / `stock`.
///
/// # Safety
/// `base` must be the mapped image of the build `hash`, with no title code
/// running yet.
pub(super) unsafe fn install(hash: &str, base: usize) -> Result<(), String> {
    if !supported(hash) {
        return Err("unsupported title build".into());
    }
    if stay_enabled() {
        // SAFETY: verified retail image, no title code running yet.
        match unsafe { install_stay_at(base) } {
            Ok(()) => tracing::info!(
                "the engine: tree imposter handoff factors aligned to 1.0 at all qualities (LARP_TREES_STAY=0 for stock)"
            ),
            Err(e) => tracing::warn!("trees: imposter handoff left stock: {e}"),
        }
    } else {
        tracing::info!("trees: imposter handoff kept stock (LARP_TREES_STAY=0)");
    }
    let Some(fade) = choice(std::env::var("LARP_TREE_FADE").ok().as_deref()) else {
        tracing::info!("trees: imposter fade kept at stock 5 m (LARP_TREE_FADE)");
        return Ok(());
    };
    // SAFETY: by contract.
    unsafe { install_at(base, fade) }?;
    tracing::info!(
        meters = fade.meters(),
        "the engine: tree imposter-to-3D crossfade lengthened from 5 m to {:.0} m (LARP_TREE_FADE=0 for stock)",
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

unsafe fn install_at(base: usize, fade: Fade) -> Result<(), String> {
    let want_const = fade.meters().to_le_bytes();
    // SAFETY: caller guarantees `base` is the mapped retail image.
    if unsafe { !matches(base + LOAD, &STOCK) || !matches(base + fade.constant_rva(), &want_const) } {
        return Err(format!("unexpected fade bytes at +{LOAD:#x} or constant at +{:#x}", fade.constant_rva()));
    }
    // SAFETY: verified retail bytes; no title code is running yet.
    unsafe { larp_loader::patch(base + LOAD, &STOCK, fade.bytes()) }
        .map_err(|e| format!("fade patch at +{LOAD:#x}: {e}"))?;
    if !unsafe { matches(base + LOAD, fade.bytes()) } {
        return Err("fade patch did not stick".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn rip_relative_loads_point_to_the_game_constants() {
        for fade in [Fade::Ten, Fade::Fifteen] {
            let b = fade.bytes();
            assert_eq!(&b[..4], &[0xC5, 0xFA, 0x10, 0x05]);
            assert_eq!(b[8], 0x90);
            let disp = i32::from_le_bytes(b[4..8].try_into().unwrap()) as isize;
            let target = (LOAD as isize + 8 + disp) as usize;
            assert_eq!(target, fade.constant_rva());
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
            let mut image = vec![0u8; FIFTEEN + 16];
            image[LOAD..LOAD + 9].copy_from_slice(&STOCK);
            image[fade.constant_rva()..fade.constant_rva() + 4]
                .copy_from_slice(&fade.meters().to_le_bytes());
            assert!(unsafe { install_at(image.as_ptr() as usize, fade) }.is_ok());
            assert_eq!(&image[LOAD..LOAD + 9], fade.bytes());
            assert_eq!(
                &image[fade.constant_rva()..fade.constant_rva() + 4],
                &fade.meters().to_le_bytes()
            );
        }
    }
}
