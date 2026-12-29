//! Confines graphics driver background shader-recompilation threads off the hot game cores.
//!
//! At high CPU utilization the driver's `"D3D Background Thread"` pool can steal P-core slots
//! while optimizing shaders in the background. On hybrid CPUs (e.g. P-cores + E-cores) this
//! watcher pins those threads to the slower/overflow logical processors via
//! `SetThreadSelectedCpuSets` (or the last 2 cores on homogeneous >= 12-LP CPUs).
//!
//! `LARP_PC_DRIVER_THREADS=any`: leave driver threads unpinned.
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{OpenThread, SetThreadAffinityMask, THREAD_SET_LIMITED_INFORMATION};

const POLL_INTERVAL: Duration = Duration::from_secs(3);

fn wanted() -> bool {
    !std::env::var("LARP_PC_DRIVER_THREADS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "any" | "0" | "off" | "false" | "no"))
}

/// Computes an affinity mask selecting the overflow/background cores (E-cores on Intel hybrid,
/// or the last 2 logical processors on homogeneous systems with >= 12 logical processors).
fn target_mask() -> Option<usize> {
    if let Some(mask) = super::placement::overflow_affinity_mask() {
        return Some(mask);
    }
    let lps = std::thread::available_parallelism().map_or(0, usize::from);
    if lps >= 12 && lps <= usize::BITS as usize {
        // Reserve the last 2 logical processors for background driver recompiles.
        Some(0b11usize << (lps - 2))
    } else {
        None
    }
}

fn pin_thread(tid: u32, mask: usize) -> bool {
    // SAFETY: opens thread handle for affinity adjustment and closes it immediately.
    unsafe {
        let h = OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, tid);
        if h.is_null() {
            return false;
        }
        let ok = SetThreadAffinityMask(h, mask) != 0;
        CloseHandle(h);
        ok
    }
}

/// Spawns the lightweight background watcher if driver-thread confinement is enabled.
pub(super) fn install() {
    if !wanted() {
        tracing::info!("the engine: D3D background threads left unpinned (LARP_PC_DRIVER_THREADS=any)");
        return;
    }
    let Some(mask) = target_mask() else {
        return;
    };
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Relaxed) {
        return;
    }
    let spawn = std::thread::Builder::new().name("driver-threads".into()).spawn(move || {
        let mut pinned = HashSet::<u32>::new();
        let mut logged = false;
        loop {
            std::thread::sleep(POLL_INTERVAL);
            let ids = crate::render::driver_background_thread_ids();
            pinned.retain(|id| ids.contains(id));
            let mut newly = 0usize;
            for id in ids {
                if pinned.insert(id) && pin_thread(id, mask) {
                    newly += 1;
                }
            }
            if newly > 0 && !logged {
                logged = true;
                tracing::info!(
                    count = newly,
                    mask = format_args!("{mask:#x}"),
                    "the engine: confined D3D Background Thread(s) off hot game cores (LARP_PC_DRIVER_THREADS=any disables)"
                );
            }
        }
    });
    if let Err(why) = spawn {
        tracing::warn!(%why, "the engine: failed to spawn driver-threads watcher");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_mask_is_nonzero_on_wide_cpus() {
        if let Some(m) = target_mask() {
            assert_ne!(m, 0);
        }
    }
}
