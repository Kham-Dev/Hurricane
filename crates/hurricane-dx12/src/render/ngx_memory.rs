//! Marks NVIDIA NGX (DLSS / Ray Reconstruction) internal VRAM allocations (300-700 MiB) with
//! picture-tier D3D12 residency priority (`D3D12_RESIDENCY_PRIORITY_HIGH`) so Windows does not
//! evict DLSS buffers to system RAM under 8-12 GB VRAM pressure, and retries transient
//! `E_OUTOFMEMORY` failures via [`super::promise::again`].
//!
//! Enabled automatically on GPUs with `< 12 GiB` dedicated VRAM, or whenever
//! `LARP_NGX_PRIORITY=1` is set (`LARP_NGX_PRIORITY=0` disables).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{IUnknown, Interface};

use super::card;

type Allocate = unsafe extern "C" fn(*mut D3D12_RESOURCE_DESC, i32, *mut D3D12_HEAP_PROPERTIES, *mut *mut c_void);
type Release = unsafe extern "C" fn(*mut c_void);

static MADE: AtomicU64 = AtomicU64::new(0);
static GONE: AtomicU64 = AtomicU64::new(0);

const AUTO_VRAM_CEILING: u64 = 12 << 30;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = match std::env::var("LARP_NGX_PRIORITY").ok().as_deref().map(str::trim) {
            Some(v) if matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes") => true,
            Some(v) if matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") => false,
            _ => card::get().is_some_and(|c| c.memory > 0 && c.memory < AUTO_VRAM_CEILING),
        };
        if on {
            tracing::info!("DLSS: protecting NGX internal VRAM allocations at picture residency priority (LARP_NGX_PRIORITY=0 disables)");
        }
        on
    })
}

/// Registers NGX custom allocation/release callbacks if residency protection is active.
pub(crate) fn callbacks() -> Option<(*const c_void, *const c_void)> {
    enabled().then(|| {
        let (make, free): (Allocate, Release) = (allocate, release);
        (make as *const c_void, free as *const c_void)
    })
}

unsafe extern "C" fn allocate(desc: *mut D3D12_RESOURCE_DESC, state: i32, heap: *mut D3D12_HEAP_PROPERTIES, out: *mut *mut c_void) {
    if out.is_null() {
        return;
    }
    // SAFETY: NGX output slot and input descriptors are valid for the duration of the callback.
    let (desc, heap) = unsafe {
        out.write(std::ptr::null_mut());
        (desc.as_ref(), heap.as_ref())
    };
    let (Some(desc), Some(heap), Some(card)) = (desc, heap, card::get()) else { return };
    let make = || {
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: standard committed resource creation matching NGX's exact requested descriptors.
        unsafe { card.device.CreateCommittedResource(heap, D3D12_HEAP_FLAG_NONE, desc, D3D12_RESOURCE_STATES(state), None, &mut made) }.map(|()| made)
    };
    let made = match super::promise::again(make) {
        Ok(Some(made)) => made,
        refused => {
            tracing::warn!("DLSS: {}x{} NGX allocation refused: {:?}", desc.Width, desc.Height, refused.err());
            return;
        }
    };
    if heap.Type == D3D12_HEAP_TYPE_DEFAULT {
        card::stays_as_pictures(&card.device, &[&made]);
    }
    MADE.fetch_add(1, Relaxed);
    // SAFETY: transfers ownership of the COM pointer to NGX (released via `release`).
    unsafe { out.write(made.into_raw()) };
}

static LEFT: Mutex<VecDeque<(u64, Left)>> = Mutex::new(VecDeque::new());
static FRAME: AtomicU64 = AtomicU64::new(0);
const FRAMES: u64 = 6;

struct Left(#[allow(dead_code, reason = "dropped once GPU passes FRAMES")] IUnknown);
// SAFETY: COM D3D12 resource pointer safe to drop from any thread once GPU has retired it.
unsafe impl Send for Left {}

/// Advances deferred release queue by one rendered frame.
pub(super) fn frame() {
    let now = FRAME.fetch_add(1, Relaxed) + 1;
    let gone: Vec<_> = {
        let mut left = LEFT.lock().unwrap_or_else(PoisonError::into_inner);
        let count = left.iter().take_while(|(since, _)| since + FRAMES <= now).count();
        left.drain(..count).collect()
    };
    GONE.fetch_add(gone.len() as u64, Relaxed);
}

unsafe extern "C" fn release(object: *mut c_void) {
    if !object.is_null() {
        // SAFETY: matches `into_raw()` handed to NGX in `allocate`.
        let left = Left(unsafe { IUnknown::from_raw(object) });
        LEFT.lock().unwrap_or_else(PoisonError::into_inner).push_back((FRAME.load(Relaxed), left));
    }
}

#[allow(dead_code)]
pub(super) fn line() -> Option<String> {
    let [made, gone] = [&MADE, &GONE].map(|n| n.load(Relaxed));
    (made > 0).then(|| format!("DLSS NGX protected objects: {} live ({made} total)", made.saturating_sub(gone)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_descriptors_allocate_nothing_safely() {
        let mut out = std::ptr::without_provenance_mut::<c_void>(8);
        // SAFETY: null pointers handled safely before dereference.
        unsafe {
            allocate(std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut out);
            allocate(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut());
            release(std::ptr::null_mut());
        }
        assert!(out.is_null());
    }
}
