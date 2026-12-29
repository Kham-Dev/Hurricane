//! Guards a shared shader object freed while in-flight frames are still recording with it.
//!
//! When graphics settings change live, the engine rebuilds the shader object at `+0x84dca20` and
//! immediately frees the old 64-byte instance. In-flight frames capture that pointer during frame
//! assembly (`+0x7b50da`) and dereference it on worker recording threads, causing a use-after-free
//! crash at `+0x5387667`. Skipping the immediate free keeps the small object alive safely.

/// Where the engine destroys and frees the 64-byte shared shader instance.
const AT: usize = 0x0328_F9A1;
const FREES: [u8; 21] = [
    0x48, 0x89, 0xF1, // mov rcx, rsi
    0xE8, 0x87, 0x06, 0xD2, 0x01, // call +0x4fb0030
    0xBA, 0x40, 0, 0, 0, // mov edx, 40h
    0x48, 0x89, 0xF1, // mov rcx, rsi
    0xE8, 0x7A, 0xC7, 0xB0, 0x01, // call +0x4d9c130
];
/// Short jump over both calls straight to where the pointer is cleared.
const KEEPS: [u8; 21] = {
    let mut to = FREES;
    (to[0], to[1], to[2]) = (0xEB, FREES.len() as u8 - 2, 0x90);
    to
};

/// # Safety
/// The program of this build is mapped at `base` and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: by contract; original bytes are verified before patching.
    unsafe { super::mend(base, AT, &FREES, &KEEPS, "shared shader lifetime guard") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn jump_lands_directly_after_free_calls() {
        let [jump, by, ..] = super::KEEPS;
        assert_eq!((jump, 2 + usize::from(by)), (0xEB, super::FREES.len()));
        assert_eq!(super::KEEPS[3..], super::FREES[3..]);
    }
}
