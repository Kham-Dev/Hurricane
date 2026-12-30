//! Smooth 15-frame fade-in for newly streamed near geometry and props (`LARP_FADE_IN=0` disables).
//!
//! `+0x2628250` starts newly loaded entities at zero opacity when their level bit is set in the
//! fade mask (`title+0x9df7330`), which retail zeroes every frame. Intermediate levels 1..=4 stay
//! clear so coarse roads/walls do not linger over their replacements.

use super::{image, patch_pair};

const NEAR: u8 = 1 << 0;
const PROPS: u8 = 1 << 5;

const MASK: (usize, &[u8], &[u8]) = (
    0x3E5_7175,
    &[0xC7, 0x05, 0xB1, 0x01, 0xFA, 0x05, 0, 0, 0, 0],
    &[0xC7, 0x05, 0xB1, 0x01, 0xFA, 0x05, NEAR | PROPS, 0, 0, 0],
);
const STEP: (usize, &[u8], &[u8]) = (0x262_865B, &[0x83, 0xC1, 0x33], &[0x83, 0xC1, 0x11]);

fn wanted(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no" | "engine" | "game" | "stock" | ""
        )
    })
}

unsafe fn put_in(base: usize) -> Result<(), String> {
    let sites = [STEP, MASK];
    // SAFETY: compares both instructions first and rolls back on failure.
    unsafe {
        patch_pair::apply(
            base,
            "15-frame streaming fade (LARP_FADE_IN)",
            sites.map(|(at, old, _)| (at, old)),
            |i, at, old| larp_loader::patch(at, old, sites[i].2).map_err(|e| e.to_string()),
        )
    }
}

/// # Safety
/// The verified retail image is idle at `base`.
pub(super) unsafe fn install(hash: &str, base: usize) -> Result<(), String> {
    if hash == image::BUILD && wanted(std::env::var("LARP_FADE_IN").ok().as_deref()) {
        // SAFETY: verified idle retail image.
        unsafe { put_in(base) }?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_in_switch_defaults_on() {
        assert!(wanted(None));
        assert!(wanted(Some("1")));
        assert!(wanted(Some("on")));
        for off in ["0", "off", "false", "no", "stock", ""] {
            assert!(!wanted(Some(off)), "{off}");
        }
    }
}
