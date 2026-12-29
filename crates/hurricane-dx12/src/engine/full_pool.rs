//! Guards the world-copy pool allocation against terminating on a full pool.
//!
//! `+0xC32580` allocates a world-object copy from the pool at `[+0xA9EC960]`.
//! When no slot is free or the pool has no backing memory, it hits `int3`
//! (`+0xC32642`) and terminates with `0x80000003`. Every caller already checks
//! for a null return, and the same function has a null-return path at
//! `+0xC3263B`. Turning that breakpoint into a short jump to `+0xC3263B`
//! drops the excess copy cleanly with zero runtime overhead on normal calls.
//!
//! Enabled by default; set `LARP_FULL_POOL_GUARD=0` to keep the stock trap.

const SWITCH: &str = "LARP_FULL_POOL_GUARD";

/// `make(kind, target, name, flag, extra) -> copy_ptr_or_null`.
const MAKE: usize = 0xC3_2580;
#[rustfmt::skip]
const MAKE_HEAD: [u8; 8] = [
    0x41, 0x57, 0x41, 0x56, // push r15; push r14
    0x56, 0x57, 0x55, 0x53, // push rsi; push rdi; push rbp; push rbx
];

/// Pool load and free-slot check branching to the breakpoint at `+0xC32642`.
const TAKE: usize = 0xC3_25C2;
#[rustfmt::skip]
const TAKE_CODE: [u8; 35] = [
    0x48, 0x8B, 0x0D, 0x97, 0xA3, 0xDB, 0x09,                   // mov rcx, [pool]
    0x8B, 0xAC, 0x24, 0x80, 0x00, 0x00, 0x00,                   // mov ebp, [rsp+80h]
    0x49, 0xB8, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, // mov r8, 0xFFFFFFFF00000000
    0x48, 0x8B, 0x41, 0x20,                                     // mov rax, [rcx+20h]
    0x3D, 0xFE, 0xFF, 0x01, 0x00,                               // cmp eax, 1FFFEh
    0x74, 0x5D,                                                 // je to breakpoint
];

/// Null-return block immediately preceding the `int3` trap.
const WAY_OUT: usize = 0xC3_263B;
#[rustfmt::skip]
const WAY_OUT_CODE: [u8; 13] = [
    0x31, 0xFF,                   // xor edi, edi
    0xE9, 0xA6, 0x00, 0x00, 0x00, // jmp epilogue returning rdi
    0xCC,                         // int3
    0x31, 0xFF,                   // xor edi, edi
    0x48, 0x89, 0xF9,             // mov rcx, rdi
];
const BREAKS_AT: usize = 7;
/// Replaces `int3; xor edi, edi` (3 bytes) with `jmp -9; int3` (jump to `WAY_OUT`).
const GOES_OUT: [u8; 3] = [0xEB, 0xF7, 0xCC];

#[cfg(test)]
const POOL: usize = 0xA9E_C960;
#[cfg(test)]
const FIRST_FREE: usize = 0x20;
#[cfg(test)]
const NONE_FREE: u32 = 0x1_FFFE;

fn disabled_by_env(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn other_code(is: impl Fn(usize, &[u8]) -> bool) -> Option<usize> {
    [(MAKE, &MAKE_HEAD[..]), (TAKE, &TAKE_CODE[..]), (WAY_OUT, &WAY_OUT_CODE[..])]
        .into_iter()
        .find_map(|(rva, code)| (!is(rva, code)).then_some(rva))
}

/// Installs the zero-overhead full-pool breakpoint guard if retail bytes match.
///
/// # Safety
/// The retail image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if disabled_by_env(std::env::var(SWITCH).ok().as_deref()) {
        tracing::info!("the engine: full pool guard disabled ({SWITCH}=0)");
        return Ok(());
    }
    let matches = |rva: usize, expected: &[u8]| {
        // SAFETY: validated mapped retail code ranges.
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }
    };
    if let Some(at) = other_code(matches) {
        return Err(format!("unexpected bytes at +{at:#x}"));
    }
    let old = &WAY_OUT_CODE[BREAKS_AT..BREAKS_AT + GOES_OUT.len()];
    // SAFETY: exact 3-byte instruction replacement verified above.
    unsafe { larp_loader::patch(base + WAY_OUT + BREAKS_AT, old, &GOES_OUT) }
        .map_err(|e| format!("patch at +{:#x}: {e}", WAY_OUT + BREAKS_AT))?;
    tracing::info!("the engine: full pool guard active (zero-overhead patch, LARP_FULL_POOL_GUARD=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoint_jumps_to_null_return_path() {
        let breaks = WAY_OUT + BREAKS_AT;
        assert_eq!(WAY_OUT_CODE[BREAKS_AT], 0xCC);
        assert_eq!(GOES_OUT[0], 0xEB);
        assert_eq!((breaks + 2).wrapping_add_signed(GOES_OUT[1] as i8 as isize), WAY_OUT);
        let far = i32::from_le_bytes(WAY_OUT_CODE[3..7].try_into().unwrap());
        assert_eq!(WAY_OUT + 7 + far as usize, 0xC3_26E8);
        let after = TAKE + TAKE_CODE.len();
        assert_eq!(after + TAKE_CODE[34] as usize, breaks);
        assert_eq!(TAKE_CODE[27] as usize, FIRST_FREE);
        assert_eq!(u32::from_le_bytes(TAKE_CODE[29..33].try_into().unwrap()), NONE_FREE);
        let pool_disp = i32::from_le_bytes(TAKE_CODE[3..7].try_into().unwrap());
        assert_eq!(TAKE + 7 + pool_disp as usize, POOL);
    }

    #[test]
    fn mismatched_code_is_rejected() {
        assert_eq!(other_code(|_, _| true), None);
        for at in [MAKE, TAKE, WAY_OUT] {
            assert_eq!(other_code(|rva, _| rva != at), Some(at));
        }
    }
}
