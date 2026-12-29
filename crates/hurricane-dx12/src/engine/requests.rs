//! Guards against a null-pointer dereference (`+0x28`) when an object request is emptied
//! concurrently between listener notification and acquiring the target object's lock.

/// Where the engine reads `[rdi+0x10]` and tests byte `[rax+0x28]`.
const AT: usize = 0x01EC_8C2F;
const HAS: [u8; 24] = [
    0x48, 0x8B, 0x47, 0x10, // mov rax, [rdi+10h]
    0x49, 0xBC, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, // mov r12, 0FFFFFFFF00000000h
    0x80, 0x78, 0x28, 0, // cmp byte ptr [rax+28h], 0
    0x0F, 0x88, 0x0C, 0x01, 0, 0, // js next
];
/// Same behavior plus skipping null (`dec rax; js next` uses `rbp = 1<<32` to build `r12` compactly).
const GETS: [u8; 24] = [
    0x48, 0x8B, 0x47, 0x10, // mov rax, [rdi+10h]
    0x4C, 0x6B, 0xE5, 0xFF, // imul r12, rbp, -1
    0x48, 0xFF, 0xC8, // dec rax
    0x78, 0x04, // js the jump
    0x80, 0x78, 0x29, 0, // cmp byte ptr [rax+29h], 0
    0x0F, 0x88, 0x0D, 0x01, 0, 0, // js next
    0x90,
];

/// # Safety
/// The program of this build is mapped at `base` and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: by contract; original bytes are verified before patching.
    unsafe { super::mend(base, AT, &HAS, &GETS, "emptied request null guard") }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};

    fn run(bytes: &[u8; 24], request: &[usize; 3]) -> (bool, u64) {
        let mut code = vec![0x57, 0x55, 0x41, 0x54, 0x48, 0x89, 0xCF, 0x48, 0xBD, 0, 0, 0, 0, 1, 0, 0, 0];
        code.extend(bytes);
        let end = [0x4C, 0x89, 0x22, 0x89, 0xC8, 0x41, 0x5C, 0x5D, 0x5F, 0xC3];
        let next = code.len() + 0x10C;
        code.extend([0x31, 0xC9]);
        code.extend(end);
        code.resize(next, 0xCC);
        code.extend([0xB9, 1, 0, 0, 0]);
        code.extend(end);
        let mut mask = 0;
        // SAFETY: temporary executable page holding self-contained test shellcode.
        let passed = unsafe {
            let page = VirtualAlloc(std::ptr::null(), code.len(), MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!page.is_null());
            page.cast::<u8>().copy_from_nonoverlapping(code.as_ptr(), code.len());
            let f: extern "system" fn(*const [usize; 3], *mut u64) -> u32 = std::mem::transmute(page);
            let passed = f(request, &mut mask);
            VirtualFree(page, 0, MEM_RELEASE);
            passed
        };
        (passed == 1, mask)
    }

    #[test]
    fn skips_null_request_and_preserves_non_null_behavior() {
        const MASK: u64 = 0xFFFF_FFFF_0000_0000;
        let mut held = [0u8; 64];
        for (state, passes) in [(0u8, false), (1, false), (0x7F, false), (0x80, true), (0xFF, true)] {
            held[0x28] = state;
            (held[0x27], held[0x29]) = (!state, !state);
            let request = [0, 0, held.as_ptr() as usize];
            assert_eq!(run(&super::HAS, &request), (passes, MASK));
            assert_eq!(run(&super::GETS, &request), (passes, MASK));
        }
        assert_eq!(run(&super::GETS, &[0, 0, 0]), (true, MASK));
    }
}
