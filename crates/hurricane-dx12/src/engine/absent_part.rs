//! Null-pointer guards for two missing-part archetype lookups in the title binary:
//! - `+0x0069_AF10` (crashes at `+0x0069_AF23` reading `[rax + 0x20]` when `+0x0536_ABF0` returns null;
//!   all four callers skip dereferencing the part when this predicate returns `1`).
//! - `+0x044F_4190` (crashes at `+0x044F_41A4` reading `[rax + 0xE5D]` when `+0x04FA_1860` returns null;
//!   already returns `0` when its input pointer is null).
//!
//! `LARP_ABSENT_PART_GUARD=0` disables both guards.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

const SWITCH: &str = "LARP_ABSENT_PART_GUARD";

const FN_INACTIVE: usize = 0x0069_AF10;
const LOOKUP_1: usize = 0x0536_ABF0;
const FN_INACTIVE_BYTES: [u8; 31] = [
    0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0xE1, 0xF0, 0x8B, 0x89, 0x9C, 0x00, 0x00, 0x00, 0xE8, 0xCD,
    0xFC, 0xCC, 0x04, 0xF6, 0x40, 0x20, 0x01, 0x0F, 0x94, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0xC3,
];

const FN_FLAG_BIT6: usize = 0x044F_4190;
const LOOKUP_2: usize = 0x04FA_1860;
const FN_FLAG_BIT6_BYTES: [u8; 40] = [
    0x48, 0x83, 0xEC, 0x28, 0x48, 0x85, 0xC9, 0x74, 0x1B, 0x8B, 0x89, 0x9C, 0x00, 0x00, 0x00, 0xE8,
    0xBC, 0xD6, 0xAA, 0x00, 0x8A, 0x80, 0x5D, 0x0E, 0x00, 0x00, 0x24, 0x40, 0xC0, 0xE8, 0x06, 0x48,
    0x83, 0xC4, 0x28, 0xC3, 0x31, 0xC0, 0xEB, 0xF7,
];

static BASE: AtomicUsize = AtomicUsize::new(0);
static CAUGHT_1: AtomicU64 = AtomicU64::new(0);
static CAUGHT_2: AtomicU64 = AtomicU64::new(0);

extern "system" fn part_inactive_guarded(ptr: usize) -> u8 {
    let untagged = ptr & !0xF;
    if untagged == 0 {
        let n = CAUGHT_1.fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::warn!(count = n, "absent part guard: avoided null input at +{FN_INACTIVE:#x}");
        }
        return 1;
    }
    // SAFETY: verified title struct offset `+0x9C` and helper `+0x536_ABF0`.
    unsafe {
        let id = ((untagged + 0x9C) as *const u32).read();
        let lookup: extern "system" fn(u32) -> *const u8 = std::mem::transmute(BASE.load(Relaxed) + LOOKUP_1);
        let part = lookup(id);
        if part.is_null() {
            let n = CAUGHT_1.fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(count = n, id, "absent part guard: avoided null deref at +0x69af23");
            }
            return 1;
        }
        u8::from((part.add(0x20).read() & 1) == 0)
    }
}

extern "system" fn part_flag_bit6_guarded(ptr: usize) -> u8 {
    if ptr == 0 {
        return 0;
    }
    // SAFETY: verified title struct offset `+0x9C` and helper `+0x4FA_1860`.
    unsafe {
        let id = ((ptr + 0x9C) as *const u32).read();
        let lookup: extern "system" fn(u32) -> *const u8 = std::mem::transmute(BASE.load(Relaxed) + LOOKUP_2);
        let part = lookup(id);
        if part.is_null() {
            let n = CAUGHT_2.fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(count = n, id, "absent part guard: avoided null deref at +0x44f41a4");
            }
            return 0;
        }
        (part.add(0xE5D).read() & 0x40) >> 6
    }
}

/// # Safety
/// The program of this build is mapped at `base` and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off(SWITCH) {
        tracing::info!("absent part guard: disabled ({SWITCH}=0)");
        return Ok(());
    }
    let matches = |rva: usize, expected: &[u8]| {
        // SAFETY: mapped image code.
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }
    };
    if !matches(FN_INACTIVE, &FN_INACTIVE_BYTES) {
        return Err(format!("absent part code mismatch at +{FN_INACTIVE:#x}"));
    }
    if !matches(FN_FLAG_BIT6, &FN_FLAG_BIT6_BYTES) {
        return Err(format!("absent part code mismatch at +{FN_FLAG_BIT6:#x}"));
    }
    BASE.store(base, Relaxed);
    // SAFETY: full function bodies verified above (31 and 39 bytes >= 14-byte jump).
    unsafe {
        larp_loader::replace(base + FN_INACTIVE, &FN_INACTIVE_BYTES[..14], part_inactive_guarded as *const () as usize)
            .map_err(|e| format!("absent part at +{FN_INACTIVE:#x}: {e}"))?;
        larp_loader::replace(base + FN_FLAG_BIT6, &FN_FLAG_BIT6_BYTES[..14], part_flag_bit6_guarded as *const () as usize)
            .map_err(|e| format!("absent part at +{FN_FLAG_BIT6:#x}: {e}"))?;
    }
    tracing::info!("the engine: absent-part null deref guards installed ({SWITCH}=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    static NEXT_PART: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn stub_lookup(id: u32) -> *const u8 {
        if id == 77 { NEXT_PART.load(Relaxed) as *const u8 } else { std::ptr::null() }
    }

    #[test]
    fn call_targets_match_verified_rvas() {
        let rel1 = i32::from_le_bytes(FN_INACTIVE_BYTES[15..19].try_into().unwrap());
        assert_eq!((FN_INACTIVE + 19).wrapping_add_signed(rel1 as isize), LOOKUP_1);
        let rel2 = i32::from_le_bytes(FN_FLAG_BIT6_BYTES[16..20].try_into().unwrap());
        assert_eq!((FN_FLAG_BIT6 + 20).wrapping_add_signed(rel2 as isize), LOOKUP_2);
    }

    #[test]
    fn null_and_valid_lookups_behave_safely() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        const BYTES: usize = 0x540_0000;
        let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(base, 0);
        let put = |rva: usize, code: &[u8]| unsafe {
            assert!(!VirtualAlloc((base + rva) as *const _, code.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), (base + rva) as *mut u8, code.len());
        };
        let mut jmp = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        jmp[6..].copy_from_slice(&(stub_lookup as *const () as usize as u64).to_le_bytes());
        put(LOOKUP_1, &jmp);
        put(LOOKUP_2, &jmp);
        put(FN_INACTIVE, &FN_INACTIVE_BYTES);
        put(FN_FLAG_BIT6, &FN_FLAG_BIT6_BYTES);
        unsafe { install(base) }.unwrap();

        let f1: extern "system" fn(usize) -> u8 = unsafe { std::mem::transmute(base + FN_INACTIVE) };
        let f2: extern "system" fn(usize) -> u8 = unsafe { std::mem::transmute(base + FN_FLAG_BIT6) };

        let mut obj = [0u8; 0x100];
        let obj_ptr = obj.as_mut_ptr() as usize;
        let mut part = [0u8; 0xF00];
        NEXT_PART.store(part.as_mut_ptr() as usize, Relaxed);

        // Missing lookup (id = 99 -> null) returns safe defaults without crashing.
        obj[0x9C..0xA0].copy_from_slice(&99u32.to_le_bytes());
        assert_eq!(f1(obj_ptr | 0x3), 1);
        assert_eq!(f1(0x5), 1);
        assert_eq!(f2(obj_ptr), 0);
        assert_eq!(f2(0), 0);

        // Present lookup (id = 77) preserves exact bit logic.
        obj[0x9C..0xA0].copy_from_slice(&77u32.to_le_bytes());
        let p_ptr = part.as_mut_ptr();
        unsafe { p_ptr.add(0x20).write(0) };
        assert_eq!(f1(obj_ptr | 0x3), 1);
        unsafe { p_ptr.add(0x20).write(1) };
        assert_eq!(f1(obj_ptr | 0x3), 0);
        unsafe { p_ptr.add(0xE5D).write(0) };
        assert_eq!(f2(obj_ptr), 0);
        unsafe { p_ptr.add(0xE5D).write(0x40) };
        assert_eq!(f2(obj_ptr), 1);
        std::hint::black_box(&part);

        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }
}
