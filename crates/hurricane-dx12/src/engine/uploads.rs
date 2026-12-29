//! Prevents the upload queue-drain worker from underflowing an empty list.
//!
//! One engine job collects queues that still hold GPU work (up to 64) and
//! loops until each completes. After removing a finished queue, it checks a
//! shared counter across threads rather than its own list count. If another
//! thread enqueues work just as the final queue is popped, the worker loops
//! again on an empty list, decrements past zero, and walks off the end of
//! the thread stack during heavy streaming or teleports.
//!
//! This patch makes the worker exit as soon as its own list count hits zero;
//! any work enqueued concurrently is picked up on the next pass.

/// Where a finished queue is removed and the list length is decremented.
const AT: usize = 0x053F_EB7B;
const HAS: [u8; 10] = [
    0x8B, 0x46, 0x04, // mov eax, [rsi+4]
    0xFF, 0xC8, // dec eax
    0x89, 0x46, 0x04, // mov [rsi+4], eax
    0xEB, 0xAF, // jmp continue_loop
];
/// Stop immediately when the list length reaches zero.
const GETS: [u8; 10] = [
    0xFF, 0x4E, 0x04, // dec dword ptr [rsi+4]
    0x8B, 0x46, 0x04, // mov eax, [rsi+4]
    0x75, 0xB1, // jnz continue_loop
    0x66, 0x90, // nop
];

/// Patches the queue-drain exit condition if the retail bytes match.
///
/// # Safety
/// The retail image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: by contract; `change` verifies the exact 10-byte sequence before patching.
    unsafe { super::change(base, AT, &HAS, &GETS, "upload queue list end") }?;
    tracing::info!("the engine: upload queue list-end guard active");
    Ok(())
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    /// Executes `bytes` against a list of `count`, returning `(looped, eax, remaining)`.
    fn run(bytes: &[u8; 10], count: u32) -> (bool, u32, u32) {
        const FROM: usize = 0x60;
        let mut code = vec![0x56, 0x48, 0x89, 0xCE, 0xEB, (FROM - 6) as u8];
        code.resize(FROM - 0x47, 0xCC);
        code.extend([0x48, 0x0F, 0xBA, 0xE8, 0x20, 0x5E, 0xC3]);
        code.resize(FROM, 0xCC);
        code.extend(bytes);
        code.extend([0x5E, 0xC3]);
        let mut list = [64, count];
        // SAFETY: allocates a private executable page running self-contained test stubs.
        let said = unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                code.len(),
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            );
            assert!(!page.is_null());
            page.cast::<u8>().copy_from_nonoverlapping(code.as_ptr(), code.len());
            let f: extern "system" fn(*mut [u32; 2]) -> u64 = std::mem::transmute(page);
            let said = f(&mut list);
            VirtualFree(page, 0, MEM_RELEASE);
            said
        };
        assert_eq!(list[0], 64);
        (said >> 32 == 1, said as u32, list[1])
    }

    #[test]
    fn list_ends_when_last_queue_is_removed() {
        for count in [64, 3, 2] {
            assert_eq!(run(&super::HAS, count), (true, count - 1, count - 1));
            assert_eq!(run(&super::GETS, count), (true, count - 1, count - 1));
        }
        assert_eq!(run(&super::HAS, 1), (true, 0, 0));
        assert_eq!(run(&super::GETS, 1), (false, 0, 0));
    }
}
