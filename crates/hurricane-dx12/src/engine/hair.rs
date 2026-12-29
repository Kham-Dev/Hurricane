//! Keeps dedicated sun-shadow hair tile boxes active even when `rt_local_shadows` is at Low.
//!
//! The engine dispatches dedicated hair shadow shaders (`CS_ShadowRenderTiledMiscHair*`) only on
//! tiles intersecting a hair bounding box, and emits those boxes (`+0x3b14b9`) only when bit 28
//! of the hair flags is set. Stock code gates bit 28 on three startup bytes that are only enabled
//! above Low `rt_local_shadows`, causing sunlit backlit hair to glow brightly through foliage
//! shaders at Low. Setting bit 28 unconditionally restores proper hair shading at all local shadow
//! levels (`LARP_HAIR_TILE_SHADOWS=0` opts out).

const PLACE: usize = 0x3b_10a5;
/// Stock instruction sequence computing bit 28 from the three startup RT local-shadow bytes.
const CODE: [u8; 35] = [
    0x80, 0x3d, 0x34, 0x9a, 0x9c, 0x08, 0x00, 0x74, 0x1a, 0x8a, 0x0d, 0x75, 0x8b, 0x9a, 0x08, 0x0a,
    0x0d, 0x6e, 0x8b, 0x9a, 0x08, 0x8b, 0x45, 0xf0, 0x0f, 0xb6, 0xc9, 0x83, 0xe1, 0x01, 0xc1, 0xe1,
    0x1c, 0xeb, 0x05,
];
/// `mov eax, [rbp-10h]; mov ecx, 1 << 28; jmp +0x1e; nop5` replacing the first 15 bytes.
const SET: [u8; 15] = [
    0x8b, 0x45, 0xf0, 0xb9, 0, 0, 0, 0x10, 0xeb, 0x1e, 0x0f, 0x1f, 0x44, 0, 0,
];

/// # Safety
/// The retail image is mapped at `base` and none of its threads run yet.
pub(super) unsafe fn install(base: usize) {
    if std::env::var("LARP_HAIR_TILE_SHADOWS")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
    {
        tracing::info!("the engine: hair sun-shadow boxes left at stock gating (LARP_HAIR_TILE_SHADOWS=0)");
        return;
    }
    // SAFETY: mapped `.text` of the retail image before any thread runs.
    if unsafe { std::slice::from_raw_parts((base + PLACE) as *const u8, CODE.len()) } != CODE {
        tracing::warn!("the engine: hair sun-shadow boxes skipped (unexpected code at +{PLACE:#x})");
        return;
    }
    // SAFETY: verified exact single-entry block; replaces 15 bytes with whole instructions jumping to block end.
    match unsafe { larp_loader::patch(base + PLACE, &CODE[..SET.len()], &SET) } {
        Ok(()) => tracing::info!("the engine: dedicated hair sun-shadow boxes enabled for all rt_local_shadows levels"),
        Err(e) => tracing::warn!("the engine: hair sun-shadow boxes skipped at +{PLACE:#x}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_goes_on_where_the_block_ends() {
        const END: usize = 0x3b_10cd;
        assert_eq!((SET[8], PLACE + 10 + SET[9] as usize), (0xeb, END));
        assert_eq!((CODE[33], PLACE + CODE.len() + CODE[34] as usize), (0xeb, END));
        assert_eq!(u32::from_le_bytes(SET[4..8].try_into().unwrap()), 1 << 28);
    }
}
