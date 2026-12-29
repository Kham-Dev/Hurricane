//! Tracks which GPU-written row-major textures the title's processor can actually read,
//! skipping ~6 MiB/frame of unread water-simulation GPU->CPU readbacks.
//!
//! `LARP_PC_RENDER_ROWS_ALL=1` disables skipping and copies all row-major textures.
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Relaxed;

use super::resources;
use crate::title::get;

const CREATE: usize = 0x193_DE10;
const CREATE_CODE: [u8; 60] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xE0, 0x00, 0x00, 0x00, 0x0F, 0xB7, 0x69, 0x0E, 0x48, 0x89, 0xD7, 0x48, 0x89, 0xCE, 0x48, 0x85, 0xD2,
    0x74, 0x3B, 0x48, 0x8B, 0x47, 0x10, 0x48, 0x85, 0xC0, 0x74, 0x0D, 0x48, 0x83, 0x7F, 0x18, 0x00, 0x74, 0x06, 0xF6, 0x46, 0x10, 0x10, 0x75, 0x02, 0x31, 0xC0, 0x48, 0x89, 0x46, 0x18,
];
const CALLS: [(usize, [u8; 5]); 2] = [(0x34_BFFC, [0xE8, 0x0F, 0x1E, 0x5F, 0x01]), (0x131_A288, [0xE8, 0x83, 0x3B, 0x62, 0x00])];

mod at {
    pub const MEMORY: usize = 0x18;
    pub const OBJECT: usize = 0x20;
    pub const GIVEN: usize = 0x10;
}

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// True when `LARP_PC_RENDER_ROWS_ALL=1` forces copying every row-major texture.
#[inline]
pub(super) fn rows_all() -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    *ALL.get_or_init(|| std::env::var("LARP_PC_RENDER_ROWS_ALL").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")))
}

/// Returns CPU backing memory for textures created without a GPU object (e.g. dynamic phone-app
/// mod textures) so reused allocations trigger fresh uploads instead of stale cached pixels.
fn without_object(made: bool, memory: u64, object: u64) -> Option<u64> {
    (made && memory != 0 && object == 0).then_some(memory)
}

extern "system" fn made(texture: usize, from: usize) -> u64 {
    // SAFETY: original title texture resource creation function and live texture struct.
    unsafe {
        let given = from != 0 && get::<u64>(from + at::GIVEN) != 0;
        let create = std::mem::transmute::<usize, extern "system" fn(usize, usize) -> u64>(ORIGINAL.load(Relaxed));
        let done = create(texture, from);
        if done as u8 != 0 && !given && get::<u64>(texture + at::MEMORY) == 0 {
            resources::nobody_has(get(texture + at::OBJECT));
        }
        if let Some(address) = without_object(done as u8 != 0, get(texture + at::MEMORY), get(texture + at::OBJECT))
            && let Some(files) = super::handles::files()
        {
            files.memory_written(address);
        }
        done
    }
}

/// # Safety
/// The retail image is mapped at `base` and none of its threads run yet.
pub(super) unsafe fn install(base: usize) {
    if rows_all() {
        tracing::info!("PC renderer: rows for the title's processor: all are copied (LARP_PC_RENDER_ROWS_ALL=1)");
        return;
    }
    // SAFETY: by contract.
    match unsafe { place(base) } {
        Ok(()) => tracing::info!("PC renderer: skipping unread GPU->CPU row-major texture readbacks"),
        Err(why) => tracing::warn!("PC renderer: copying all row-major textures (hook skipped: {why})"),
    }
}

unsafe fn place(base: usize) -> Result<(), String> {
    let there = |at: usize, code: &[u8]| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) == code };
    if !there(CREATE, &CREATE_CODE) {
        return Err(format!("unexpected bytes at +{CREATE:#x}"));
    }
    if let Some((at, _)) = CALLS.iter().find(|(at, code)| !there(*at, code)) {
        return Err(format!("missing call at +{at:#x}"));
    }
    ORIGINAL.store(base + CREATE, Relaxed);
    for (at, code) in CALLS {
        unsafe { larp_loader::call_site(base + at, &code, made as *const () as usize) }
            .map_err(|e| format!("call at +{at:#x}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_without_an_object_is_told() {
        assert_eq!(without_object(true, 0x8000, 0), Some(0x8000));
        assert_eq!(
            [(false, 0x8000, 0), (true, 0, 0), (true, 0x8000, 0x5000)]
                .map(|(done, memory, object)| without_object(done, memory, object)),
            [None; 3]
        );
    }
}
