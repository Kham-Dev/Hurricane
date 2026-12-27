//! Native replacements for the engine's script modifier set/clear functions so
//! opening and closing the in-game phone preserves ongoing exposure adaptation.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_game::phone_exposure as site;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static FIRST_PHONE_LOGGED: AtomicBool = AtomicBool::new(false);

type Resolve = unsafe extern "system" fn(*const u8, u32) -> i32;
type Request = unsafe extern "system" fn(u32);

// The engine clears the index and strength with a single unaligned 64-bit store.
#[repr(C, packed)]
struct Modifier {
    index: i32,
    strength: f32,
}

unsafe fn resolve(base: usize, hash: u32) -> i32 {
    // SAFETY: the installer verified the resolver and its table reference.
    let lookup: Resolve = unsafe { std::mem::transmute(base + site::LOOKUP) };
    unsafe { lookup((base + site::MODIFIER_TABLE) as *const u8, hash) }
}

unsafe fn request(base: usize, frames: Option<u32>) {
    if let Some(frames) = frames {
        // SAFETY: the installer verified the exposure request function.
        let setter: Request = unsafe { std::mem::transmute(base + site::EXPOSURE_REQUEST) };
        unsafe { setter(frames) };
    } else if !FIRST_PHONE_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!("the engine: phone exposure active (preserved exposure adaptation across phone modifier)");
    }
}

unsafe extern "system" fn set(hash: u32) {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    // SAFETY: verified image and script-thread ownership match the original entry.
    unsafe {
        let index = resolve(base, hash);
        ((base + site::MODIFIER_INDEX) as *mut i32).write_volatile(index);
        ((base + site::MODIFIER_SECONDARY) as *mut i32).write_volatile(site::UNSET);
        request(base, site::request_on_set(hash, index));
    }
}

unsafe extern "system" fn clear() {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    // SAFETY: verified image and script-thread ownership match the original entry.
    unsafe {
        let index = ((base + site::MODIFIER_INDEX) as *const i32).read_volatile();
        let frames = site::request_on_clear(index, || resolve(base, site::PHONE));
        ((base + site::MODIFIER_INDEX) as *mut Modifier).write_volatile(Modifier {
            index: site::UNSET,
            strength: 1.0,
        });
        ((base + site::MODIFIER_SECONDARY) as *mut i32).write_volatile(site::UNSET);
        ((base + site::MODIFIER_TRANSITION) as *mut u8).write_volatile(0);
        request(base, frames);
    }
}

/// # Safety
/// The program of this build is mapped at `base` and none of its threads run yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_PHONE_EXPOSURE").is_ok_and(|value| value.trim() == "0") {
        tracing::info!("the engine: phone exposure fix opted out via LARP_PHONE_EXPOSURE=0");
        return Ok(());
    }
    // SAFETY: these addresses come from the known mapped image, before title threads start.
    if let Some(rva) = site::signature_mismatch(|rva, expected| unsafe {
        std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected
    }) {
        return Err(format!("unexpected code at +{rva:#x}"));
    }
    IMAGE_BASE.store(base, Ordering::Relaxed);
    let set_at = base + site::SET;
    let clear_at = base + site::CLEAR;
    // SAFETY: both entries were verified above, and the replacement ABIs match.
    unsafe {
        larp_loader::replace(set_at, &site::SET_HEAD, set as *const () as usize)
            .map_err(|e| format!("set entry could not be replaced: {e}"))?;
        if let Err(error) = larp_loader::replace(clear_at, &site::CLEAR_HEAD, clear as *const () as usize) {
            let patched = (set_at as *const [u8; site::SET_HEAD.len()]).read();
            let rollback = larp_loader::patch(set_at, &patched, &site::SET_HEAD);
            return Err(format!("clear entry could not be replaced: {error} (rollback: {rollback:?})"));
        }
    }
    tracing::info!("the engine: phone exposure fix installed");
    Ok(())
}
