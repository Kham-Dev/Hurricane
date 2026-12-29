//! Guards the engine's job worker against executing a job whose target object was destroyed.
//!
//! Before acquiring the object's lock (`object + 0x10`) and invoking its virtual method (`+0x27EFBE`),
//! verifies that the object's vtable pointer still lies inside the title's `.rdata` section.
//! If the object has already been freed/reused, skips the lock, virtual call, and unlock cleanly.
//!
//! `LARP_STALE_JOB_GUARD=0` disables the guard.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "LARP_STALE_JOB_GUARD";

#[derive(Debug, Clone, Copy)]
struct JobLock {
    rva: usize,
    code: [u8; 32],
    call_at: usize,
    lock: usize,
    lock_entry: [u8; 8],
}

impl JobLock {
    fn call(&self) -> &[u8] {
        &self.code[self.call_at..self.call_at + 5]
    }
}

#[rustfmt::skip]
const SITE: JobLock = JobLock {
    rva: 0x27_EFA9,
    code: [
        0x4C, 0x89, 0xE9, 0xE8, 0x8F, 0x5B, 0xD8, 0xFF, 0x41, 0x83, 0x7F, 0x0C, 0x03, 0x74, 0x09, 0x49, 0x8B, 0x07, 0x4C,
        0x89, 0xF9, 0xFF, 0x50, 0x08, 0x4C, 0x89, 0xE9, 0xE8, 0xE7, 0xEA, 0xB1, 0x04,
    ],
    call_at: 3,
    lock: 0x4B40,
    lock_entry: [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
};

/// Title `.rdata` section range `(rva, size)` where all valid class vtables live.
const CONSTANTS: (usize, usize) = (0x5F4_1000, 0x8A_0C0C);

static TABLES: AtomicUsize = AtomicUsize::new(0);
static TABLES_LEN: AtomicUsize = AtomicUsize::new(0);
static LOCK: AtomicUsize = AtomicUsize::new(0);
static BEHIND: AtomicUsize = AtomicUsize::new(0);

#[unsafe(naked)]
extern "system" fn take_lock(_lock: usize) {
    core::arch::naked_asm!(
        "mov rax, [rcx - 0x10]",
        "sub rax, [rip + {tables}]",
        "cmp rax, [rip + {len}]",
        "jae 2f",
        "jmp [rip + {lock}]",
        "2:",
        "mov rdx, [rcx - 0x10]",
        "sub rsp, 0x28",
        "call {said}",
        "add rsp, 0x30",
        "jmp [rip + {behind}]",
        tables = sym TABLES,
        len = sym TABLES_LEN,
        lock = sym LOCK,
        said = sym left_out,
        behind = sym BEHIND,
    )
}

extern "system" fn left_out(lock: usize, table: u64) {
    static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
    let n = LEFT_OUT.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(
            "stale jobs: skipped {n} stale job(s); last object at {:#x} had invalid vtable {table:#x}",
            lock.wrapping_sub(0x10)
        );
    }
}

/// # Safety
/// The program of this build is mapped at `base`, stays mapped, and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off(SWITCH) {
        tracing::info!("stale jobs: disabled ({SWITCH}=0)");
        return Ok(());
    }
    let (site, (start, len)) = (SITE, CONSTANTS);
    for (rva, code) in [(site.rva, &site.code[..]), (site.lock, &site.lock_entry)] {
        // SAFETY: by contract, mapped code of the image.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            return Err(format!("code at +{rva:#x} does not match expected bytes"));
        }
    }
    TABLES.store(base + start, Ordering::Relaxed);
    TABLES_LEN.store(len, Ordering::Relaxed);
    LOCK.store(base + site.lock, Ordering::Relaxed);
    BEHIND.store(base + site.rva + site.code.len(), Ordering::Relaxed);
    let call = site.call().try_into().expect("five bytes");
    // SAFETY: direct call site verified above; `take_lock` preserves stack and registers on both paths.
    unsafe { larp_loader::call_site(base + site.rva + site.call_at, call, take_lock as *const () as usize) }
        .map_err(|e| format!("title+{:#x}: {e}", site.rva))?;
    tracing::info!("stale jobs: vtable guard installed ({SWITCH}=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_call_and_skip_offsets() {
        let s = SITE;
        let call = s.call();
        assert_eq!(call[0], 0xE8);
        let to = i32::from_le_bytes(call[1..].try_into().unwrap());
        assert_eq!((s.rva + s.call_at + 5).wrapping_add_signed(to as isize), s.lock);
        let skip = s.code.windows(2).position(|w| w == [0x74, 0x09]).unwrap();
        assert_eq!(s.code[skip + 2 + 9..][..3], s.code[..3]);
        assert_eq!(s.code[skip + 2 + 9 + 3], 0xE8);
        assert_eq!(skip + 2 + 9 + 3 + 5, s.code.len());
    }

    type Object = [u64; 3];
    static TABLE: [u64; 4] = [0; 4];

    extern "system" fn lock(lock: *mut u64) {
        // SAFETY: test-owned object.
        unsafe { *lock += 1 };
    }

    #[unsafe(naked)]
    extern "system" fn worker(_lock: *mut u64) -> u64 {
        core::arch::naked_asm!(
            "push rbx",
            "sub rsp, 0x20",
            "mov ebx, 7",
            "call {take}",
            "lea rax, [rbx - 6]",
            "add rsp, 0x20",
            "pop rbx",
            "ret",
            take = sym take_lock,
        )
    }

    #[unsafe(naked)]
    extern "system" fn behind() {
        core::arch::naked_asm!("lea rax, [rbx - 5]", "add rsp, 0x20", "pop rbx", "ret")
    }

    #[test]
    fn only_valid_vtable_acquires_lock() {
        let start = TABLE.as_ptr() as usize;
        TABLES.store(start, Ordering::Relaxed);
        TABLES_LEN.store(size_of_val(&TABLE), Ordering::Relaxed);
        LOCK.store(lock as *const () as usize, Ordering::Relaxed);
        BEHIND.store(behind as *const () as usize, Ordering::Relaxed);
        let end = start + size_of_val(&TABLE);
        let run = |table: u64| {
            let mut object: Object = [table, 0, 40];
            let result = worker(&mut object[2]);
            (result, object[2])
        };
        for live in [start, start + 8, end - 8] {
            assert_eq!(run(live as u64), (1, 41), "{live:#x}");
        }
        for gone in [0, 0xFFFF_FFFF_0000_0000, start as u64 - 8, end as u64] {
            assert_eq!(run(gone), (2, 40), "{gone:#x}");
        }
    }
}
