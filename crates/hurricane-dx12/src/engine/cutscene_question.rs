//! Guards the engine's cutscene query (`+0x1d7b380`) while the world is loading.
//!
//! Before a script is active, the query reads through a null pointer and crashes
//! when plugins call it during startup. Answering `0` until a cutscene or script
//! pointer exists prevents that startup fault cleanly.
//! Disable with `LARP_CUTSCENE_GUARD=0`.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

const ASKED: usize = 0x01d7_b380;
const ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x68];
const NUMBER: usize = 0x04f6_1f00;
const NUMBER_ENTRY: [u8; 12] = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0, 0x48, 0x8B, 0x00];
const OF: usize = 0x04f6_1f30;
const OF_ENTRY: [u8; 15] = [0x56, 0x48, 0x83, 0xEC, 0x20, 0x85, 0xC9, 0x75, 0x08, 0x31, 0xC0, 0x48, 0x83, 0xC4, 0x20];
const ACTIVE_CUTSCENE: usize = 0x0a9e_cae0;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static SAFE: AtomicBool = AtomicBool::new(false);

fn can_answer(has_cutscene: bool, script_ptr: impl FnOnce() -> usize) -> bool {
    has_cutscene || script_ptr() != 0
}

extern "system" fn asked() -> u8 {
    let base = BASE.load(Relaxed);
    // SAFETY: target functions and global pointer were byte-verified before detouring.
    unsafe {
        let has_cutscene = ((base + ACTIVE_CUTSCENE) as *const usize).read_volatile() != 0;
        let script_ptr = || {
            let number: extern "system" fn(*mut u32) = std::mem::transmute(base + NUMBER);
            let of: extern "system" fn(u32) -> usize = std::mem::transmute(base + OF);
            let mut id = 0u32;
            number(&mut id);
            of(id)
        };
        if !can_answer(has_cutscene, script_ptr) {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Relaxed) {
                tracing::info!("the engine: cutscene query guarded during world load (returned false)");
            }
            return 0;
        }
        let original: extern "system" fn() -> u8 = std::mem::transmute(ORIGINAL.load(Relaxed));
        original()
    }
}

/// Installs the startup null-script guard on `+0x1d7b380`.
///
/// # Safety
/// The title image is mapped at `base` and no worker executes it yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_CUTSCENE_GUARD").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("the engine: cutscene query guard disabled (LARP_CUTSCENE_GUARD=0)");
        return Ok(());
    }
    // SAFETY: readable code pages inside the mapped title image.
    let matches = |at: usize, bytes: &[u8]| unsafe {
        std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes
    };
    if !matches(NUMBER, &NUMBER_ENTRY) || !matches(OF, &OF_ENTRY) {
        return Err("cutscene query helper bytes differ from expected".to_owned());
    }
    BASE.store(base, Relaxed);
    // SAFETY: byte-verified function prologue, installed before threads begin.
    unsafe {
        larp_loader::detour(
            base + ASKED,
            &ENTRY,
            &[],
            asked as extern "system" fn() -> u8 as usize,
            &ORIGINAL,
        )
        .map_err(|e| format!("cutscene query at +{ASKED:#x}: {e}"))?;
    }
    SAFE.store(true, Relaxed);
    tracing::info!("the engine: cutscene query guard installed (+{ASKED:#x})");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn guards_when_no_cutscene_or_script_exists() {
        assert!(!super::can_answer(false, || 0));
        assert!(super::can_answer(false, || 0x1000));
        assert!(super::can_answer(true, || unreachable!()));
    }
}
