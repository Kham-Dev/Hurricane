//! Zeros bogus first-frame drawable motion (`+0x8fbd8`) to preserve RT sun-shadow smoothing.
//!
//! When a drawable is newly created (such as during LOD transitions), its previous
//! matrix position is `(0, 0, 0)`, so the engine stores its entire map position as
//! a single-frame move at `[rdi+0xF4]`. Static props keep that stale value and lose
//! temporal smoothing in ray-traced sun shadows. Writing `0` when the previous position
//! is zero or the packed motion is `>= 64 m/frame` preserves clean shadow smoothing
//! without altering registers, flags, or real moving objects.
//! Disable with `LARP_FIRST_MOVE=0`.

const CHECK_LEA: usize = 0x8_FAB3;
const CHECK_LEA_CODE: [u8; 5] = [0x48, 0x8D, 0x74, 0x24, 0x50];
const CHECK_POS: usize = 0x8_FADB;
const CHECK_POS_CODE: [u8; 5] = [0xC5, 0xF9, 0x6F, 0x46, 0x30];
const STORE: usize = 0x8_FBD8;
const STORE_CODE: [u8; 6] = [0x89, 0x87, 0xF4, 0x00, 0x00, 0x00];

/// Packed exponent `>= 22` corresponds to `>= 64 m` in a single frame.
#[cfg(test)]
const TOO_FAR: u32 = 22 << 27;

#[rustfmt::skip]
const STORE_STUB: [u8; 46] = [
    0x9C,                                                       // pushfq
    0x3D, 0x00, 0x00, 0x00, 0xB0,                               // cmp eax, 22<<27 (64 m/frame)
    0x73, 0x12,                                                 // jae zero
    0x83, 0x7E, 0x30, 0x00,                                     // cmp dword [rsi+0x30], 0
    0x75, 0x18,                                                 // jne store
    0x83, 0x7E, 0x34, 0x00,                                     // cmp dword [rsi+0x34], 0
    0x75, 0x12,                                                 // jne store
    0x83, 0x7E, 0x38, 0x00,                                     // cmp dword [rsi+0x38], 0
    0x75, 0x0C,                                                 // jne store
    // zero:
    0xC7, 0x87, 0xF4, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // mov dword [rdi+0xF4], 0
    0x9D,                                                       // popfq
    0xC3,                                                       // ret
    // store:
    0x89, 0x87, 0xF4, 0x00, 0x00, 0x00,                         // mov [rdi+0xF4], eax
    0x9D,                                                       // popfq
    0xC3,                                                       // ret
];

/// Installs the first-frame motion clamp at `+0x8fbd8`.
///
/// # Safety
/// The title image is mapped at `base` and no worker executes it yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_FIRST_MOVE").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("the engine: first-frame motion clamp disabled (LARP_FIRST_MOVE=0)");
        return Ok(());
    }
    // SAFETY: readable code pages inside the mapped title image.
    let matches = |at: usize, bytes: &[u8]| unsafe {
        std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes
    };
    if !matches(CHECK_LEA, &CHECK_LEA_CODE) || !matches(CHECK_POS, &CHECK_POS_CODE) {
        return Err("first-frame motion context bytes differ from expected".to_owned());
    }
    // SAFETY: byte-verified store instruction, stub preserves all registers and flags.
    unsafe {
        larp_loader::call_stub(base + STORE, &STORE_CODE, &STORE_STUB)
            .map_err(|e| format!("first-frame motion store at +{STORE:#x}: {e}"))?;
    }
    tracing::info!("the engine: first-frame motion clamp installed (+{STORE:#x})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(way: [f32; 3]) -> u32 {
        let most = way.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let exponent = if most == 0.0 { 0 } else { (most.log2().floor() as i32 + 16).clamp(0, 31) };
        way.iter().enumerate().fold((exponent as u32) << 27, |word, (i, v)| {
            let part = (v.abs() / 2f32.powi(exponent - 24)) as u32 & 0x1FE;
            word | (part | u32::from(*v < 0.0)) << (9 * i)
        })
    }

    #[test]
    fn threshold_is_64_metres() {
        assert!(pack([0.0, -63.9, 1.0]) < TOO_FAR);
        assert!(pack([0.0, -64.0, 1.0]) >= TOO_FAR);
        assert_eq!(STORE_STUB[2..6], TOO_FAR.to_le_bytes());
    }
}
