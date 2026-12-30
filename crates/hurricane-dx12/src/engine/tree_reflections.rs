//! Opt-in extension of 3D tree mesh distance inside ray-traced reflections (`LARP_RT_TREE_DISTANCE`).
//!
//! Defaults to stock `1x` (off) to preserve RT BVH build and trace budgets; set
//! `LARP_RT_TREE_DISTANCE=2`, `3`, `4`, or `on` to keep full tree meshes farther into RT reflections
//! before switching to crossed billboard stand-ins.
use super::image;

/// `vmovss xmm2, dword ptr [rip + 0x02d6_2517]` (retail `1.0f` at `0x05fc_6ed8`).
const LOAD: usize = 0x0326_49b9;
const STOCK: [u8; 8] = [0xc5, 0xfa, 0x10, 0x15, 0x17, 0x25, 0xd6, 0x02];
const AFTER: [u8; 16] = [0xc5, 0xf8, 0x28, 0xc3, 0xc5, 0xea, 0x5f, 0xd3, 0xc5, 0xf2, 0x59, 0xca, 0xc5, 0xfa, 0x10, 0x96];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Times {
    Two,
    Three,
    Four,
}

impl Times {
    const fn factor(self) -> f32 {
        match self {
            Times::Two => 2.0,
            Times::Three => 3.0,
            Times::Four => 4.0,
        }
    }

    const fn constant(self) -> usize {
        match self {
            Times::Two => 0x0620_34c4,
            Times::Three => 0x0614_f808,
            Times::Four => 0x05fc_6f88,
        }
    }

    fn load(self) -> [u8; 8] {
        let mut load = STOCK;
        load[4..].copy_from_slice(&((self.constant() - (LOAD + 8)) as u32).to_le_bytes());
        load
    }
}

fn choice(raw: Option<&str>) -> Option<Times> {
    let raw = raw?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "4" => Some(Times::Four),
        "3" => Some(Times::Three),
        "2" => Some(Times::Two),
        "" | "0" | "1" | "off" | "false" | "no" | "stock" => None,
        _ => {
            tracing::warn!("ray tracing: ignoring unknown LARP_RT_TREE_DISTANCE={raw:?}; keeping stock 1x");
            None
        }
    }
}

/// # Safety
/// The program of build `hash` is mapped at `base` and idle.
pub(super) unsafe fn install(hash: &str, base: usize) -> bool {
    let Some(times) = choice(std::env::var("LARP_RT_TREE_DISTANCE").ok().as_deref()) else {
        return false;
    };
    if hash != image::BUILD {
        return false;
    }
    let (load, constant) = (times.load(), times.factor().to_le_bytes());
    if !image::matches(base, LOAD, &STOCK) || !image::matches(base, LOAD + 8, &AFTER) || !image::matches(base, times.constant(), &constant) {
        tracing::warn!("ray tracing: unexpected code at title+{LOAD:#x}, keeping stock RT tree distance");
        return false;
    }
    // SAFETY: verified idle retail bytes.
    match unsafe { larp_loader::patch(base + LOAD, &STOCK, &load) } {
        Ok(()) => {
            tracing::info!(
                "ray tracing: trees keep 3D meshes {}x farther in reflections (LARP_RT_TREE_DISTANCE)",
                times.factor()
            );
            true
        }
        Err(why) => {
            tracing::warn!("ray tracing: failed to patch RT tree distance: {why}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_stock_unless_explicitly_enabled() {
        assert_eq!(choice(None), None);
        assert_eq!(choice(Some("")), None);
        assert_eq!(choice(Some("on")), Some(Times::Four));
        assert_eq!(choice(Some(" 4 ")), Some(Times::Four));
        assert_eq!(choice(Some("3")), Some(Times::Three));
        assert_eq!(choice(Some("2")), Some(Times::Two));
        for off in ["0", "1", "off", "OFF", "false", "no", "stock", "far"] {
            assert_eq!(choice(Some(off)), None, "{off}");
        }
    }

    #[test]
    fn each_load_reads_its_constant() {
        let stock = u32::from_le_bytes(STOCK[4..].try_into().unwrap()) as usize;
        assert_eq!(LOAD + 8 + stock, 0x05fc_6ed8);
        for times in [Times::Two, Times::Three, Times::Four] {
            let load = times.load();
            assert_eq!(load[..4], STOCK[..4]);
            assert_eq!(LOAD + 8 + u32::from_le_bytes(load[4..].try_into().unwrap()) as usize, times.constant());
        }
    }
}
