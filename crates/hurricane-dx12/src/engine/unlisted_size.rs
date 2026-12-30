//! Null-pointer guard for unlisted resource size lookup (`+0x028C_DE50`).
//!
//! The function checks three tables (`+0x4E3_FA90`, `+0x556_8AE0`, `+0x28C_D220`), checking
//! `rax != null` on the first two but dereferencing `[rax + 0x0F]` unchecked on the third
//! (`+0x028C_DEBD`), crashing with `0xC0000005` reading `0x0F` when an entry is absent from all three.
//!
//! `LARP_UNLISTED_SIZE_GUARD=0` disables this guard.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

const SWITCH: &str = "LARP_UNLISTED_SIZE_GUARD";

const FN_SIZE: usize = 0x028C_DE50;
const FN_KEY: usize = 0x0530_5880;
const FN_TABLE1: usize = 0x04E3_FA90;
const FN_TABLE2: usize = 0x0556_8AE0;
const FN_TABLE3: usize = 0x028C_D220;

const FN_SIZE_BYTES: [u8; 129] = [
    0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0xE8, 0x22, 0x7A, 0xA3, 0x02, 0x0F, 0xB7,
    0xF8, 0x48, 0x83, 0xC6, 0x28, 0x48, 0x89, 0xF1, 0x89, 0xFA, 0xE8, 0x21, 0x1C, 0x57, 0x02, 0x48,
    0x85, 0xC0, 0x74, 0x0F, 0x80, 0x78, 0x11, 0x00, 0x74, 0x49, 0x8B, 0x40, 0x0C, 0x48, 0xC1, 0xE0,
    0x04, 0xEB, 0x42, 0x48, 0x89, 0xF1, 0x89, 0xFA, 0xE8, 0x53, 0xAC, 0xC9, 0x02, 0x48, 0x85, 0xC0,
    0x74, 0x21, 0x48, 0x8B, 0x08, 0x48, 0x89, 0xC8, 0x48, 0xC1, 0xE8, 0x30, 0x84, 0xC0, 0x74, 0x23,
    0x48, 0xC1, 0xE1, 0x04, 0x48, 0xB8, 0xF0, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x00, 0x00, 0x48, 0x21,
    0xC8, 0xEB, 0x12, 0x48, 0x89, 0xF1, 0x89, 0xFA, 0xE8, 0x63, 0xF3, 0xFF, 0xFF, 0x80, 0x78, 0x0F,
    0x00, 0x75, 0x09, 0x31, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3, 0x8B, 0x40, 0x04, 0xEB,
    0xAC,
];

static BASE: AtomicUsize = AtomicUsize::new(0);
static CAUGHT: AtomicU64 = AtomicU64::new(0);

extern "system" fn size_of_guarded(obj: usize) -> u64 {
    let base = BASE.load(Relaxed);
    // SAFETY: verified helper RVAs and field offsets matching `FN_SIZE_BYTES`.
    unsafe {
        let get_key: extern "system" fn(usize) -> u16 = std::mem::transmute(base + FN_KEY);
        let find1: extern "system" fn(usize, u32) -> *const u8 = std::mem::transmute(base + FN_TABLE1);
        let find2: extern "system" fn(usize, u32) -> *const u64 = std::mem::transmute(base + FN_TABLE2);
        let find3: extern "system" fn(usize, u32) -> *const u8 = std::mem::transmute(base + FN_TABLE3);

        let key = u32::from(get_key(obj));
        let table = obj.wrapping_add(0x28);

        let e1 = find1(table, key);
        if !e1.is_null() {
            if e1.add(0x11).read() == 0 {
                return 0;
            }
            return u64::from(e1.add(0x0C).cast::<u32>().read_unaligned()) << 4;
        }

        let e2 = find2(table, key);
        if !e2.is_null() {
            let q = e2.read_unaligned();
            if ((q >> 48) as u8) == 0 {
                return 0;
            }
            return (q << 4) & 0x0FFF_FFFF_FFF0;
        }

        let e3 = find3(table, key);
        if e3.is_null() {
            let n = CAUGHT.fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(count = n, key, "unlisted size guard: avoided null deref at +0x28cdebd");
            }
            return 0;
        }
        if e3.add(0x0F).read() == 0 {
            return 0;
        }
        u64::from(e3.add(0x04).cast::<u32>().read_unaligned()) << 4
    }
}

/// # Safety
/// The program of this build is mapped at `base` and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off(SWITCH) {
        tracing::info!("unlisted size guard: disabled ({SWITCH}=0)");
        return Ok(());
    }
    // SAFETY: mapped image code.
    let matches = unsafe { std::slice::from_raw_parts((base + FN_SIZE) as *const u8, FN_SIZE_BYTES.len()) == FN_SIZE_BYTES };
    if !matches {
        return Err(format!("unlisted size code mismatch at +{FN_SIZE:#x}"));
    }
    BASE.store(base, Relaxed);
    // SAFETY: full 129-byte function body verified above (>= 14-byte jump).
    unsafe {
        larp_loader::replace(base + FN_SIZE, &FN_SIZE_BYTES[..14], size_of_guarded as *const () as usize)
            .map_err(|e| format!("unlisted size at +{FN_SIZE:#x}: {e}"))?;
    }
    tracing::info!("the engine: unlisted-size null deref guard installed ({SWITCH}=0 disables)");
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
    static E1: AtomicUsize = AtomicUsize::new(0);
    static E2: AtomicUsize = AtomicUsize::new(0);
    static E3: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn stub_key(obj: usize) -> u16 {
        (obj & 0xFFFF) as u16
    }
    extern "system" fn stub_find1(_: usize, _: u32) -> *const u8 {
        E1.load(Relaxed) as *const u8
    }
    extern "system" fn stub_find2(_: usize, _: u32) -> *const u64 {
        E2.load(Relaxed) as *const u64
    }
    extern "system" fn stub_find3(_: usize, _: u32) -> *const u8 {
        E3.load(Relaxed) as *const u8
    }

    #[test]
    fn call_targets_match_verified_rvas() {
        for (disp_off, want) in [(10usize, FN_KEY), (27, FN_TABLE1), (57, FN_TABLE2), (105, FN_TABLE3)] {
            let rel = i32::from_le_bytes(FN_SIZE_BYTES[disp_off..disp_off + 4].try_into().unwrap());
            assert_eq!((FN_SIZE + disp_off + 4).wrapping_add_signed(rel as isize), want);
        }
    }

    #[test]
    fn handles_all_three_tables_and_unlisted_null_safely() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        const BYTES: usize = 0x560_0000;
        let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(base, 0);
        let put = |rva: usize, code: &[u8]| unsafe {
            assert!(!VirtualAlloc((base + rva) as *const _, code.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
            std::ptr::copy_nonoverlapping(code.as_ptr(), (base + rva) as *mut u8, code.len());
        };
        let put_jmp = |rva: usize, target: usize| {
            let mut jmp = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            jmp[6..].copy_from_slice(&(target as u64).to_le_bytes());
            put(rva, &jmp);
        };
        put_jmp(FN_KEY, stub_key as *const () as usize);
        put_jmp(FN_TABLE1, stub_find1 as *const () as usize);
        put_jmp(FN_TABLE2, stub_find2 as *const () as usize);
        put_jmp(FN_TABLE3, stub_find3 as *const () as usize);
        put(FN_SIZE, &FN_SIZE_BYTES);
        unsafe { install(base) }.unwrap();

        let f: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(base + FN_SIZE) };

        // Unlisted in all 3 tables -> returns 0 cleanly without null deref.
        E1.store(0, Relaxed);
        E2.store(0, Relaxed);
        E3.store(0, Relaxed);
        assert_eq!(f(0x1000), 0);

        // Table 3 present (flag=0 -> 0, flag=1 -> dword@+4 << 4).
        let mut t3 = [0u8; 32];
        t3[4..8].copy_from_slice(&0x123u32.to_le_bytes());
        let p3 = t3.as_mut_ptr();
        E3.store(p3 as usize, Relaxed);
        assert_eq!(f(0x1000), 0);
        unsafe { p3.add(0x0F).write(1) };
        assert_eq!(f(0x1000), 0x1230);

        // Table 2 present (byte6=0 -> 0, byte6!=0 -> (q << 4) & 0x0FFF_FFFF_FFF0).
        let mut t2 = 0x0000_1234_5678_9ABCu64;
        let p2: *mut u64 = &mut t2;
        E2.store(p2 as usize, Relaxed);
        assert_eq!(f(0x1000), 0);
        unsafe { p2.write(0xFF01_0000_0000_00ABu64) };
        assert_eq!(f(0x1000), 0xAB0);

        // Table 1 present (byte@+17=0 -> 0, byte@+17!=0 -> dword@+12 << 4).
        let mut t1 = [0u8; 32];
        t1[0x0C..0x10].copy_from_slice(&0x55u32.to_le_bytes());
        let p1 = t1.as_mut_ptr();
        E1.store(p1 as usize, Relaxed);
        assert_eq!(f(0x1000), 0);
        unsafe { p1.add(0x11).write(1) };
        assert_eq!(f(0x1000), 0x550);
        std::hint::black_box((&t1, &t2, &t3));

        E1.store(0, Relaxed);
        E2.store(0, Relaxed);
        E3.store(0, Relaxed);
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }
}
