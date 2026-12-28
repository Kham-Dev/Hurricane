//! Memory watchdog for the out-of-process pipeline compiler (`compile_everything`).
//!
//! If a GPU driver shader compiler enters runaway memory growth on a single pipeline, terminating the
//! helper process with `STATUS_NO_MEMORY` (`0xc0000017`) prevents system-wide paging hangs and lets
//! the parent recover and isolate the offending pipeline cleanly.

use std::time::Duration;

use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST, TerminateProcess};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// `STATUS_NO_MEMORY`: recognized by the parent process as a recoverable compiler crash.
const NO_MEMORY: u32 = 0xc000_0017;
const LOOK: Duration = Duration::from_millis(100);
const PROMISE: u64 = 2 << 30;
const ENDLESS: u64 = 16 << 30;

#[derive(Clone, Copy, Debug)]
pub(super) struct Memory {
    pub(super) own: u64,
    all: u64,
    free: u64,
    promise: u64,
}

impl Memory {
    pub(super) fn now() -> Option<Memory> {
        let mut own = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        // SAFETY: queries current process and system memory with properly initialized `cb` / `dwLength`.
        unsafe {
            if !K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut own).cast::<PROCESS_MEMORY_COUNTERS>(), own.cb).as_bool() {
                return None;
            }
            let mut all: MEMORYSTATUSEX = std::mem::zeroed();
            all.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            let known = GlobalMemoryStatusEx(&mut all) != 0;
            known.then_some(Memory { own: own.PrivateUsage as u64, all: all.ullTotalPhys, free: all.ullAvailPhys, promise: all.ullAvailPageFile })
        }
    }

    pub(super) fn is_too_much(&self) -> bool {
        self.own >= ENDLESS || self.own >= self.all / 2 && (self.free < self.all / 8 || self.promise < PROMISE)
    }
}

/// Spawns a high-priority watchdog thread that terminates this compiler process when `too_much` holds.
pub(super) fn watch(too_much: impl Fn(&Memory) -> bool + Send + 'static) {
    let look = move || {
        // SAFETY: elevates only this lightweight watchdog thread so it runs ahead of busy compiler workers.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        loop {
            std::thread::sleep(LOOK);
            let Some(now) = Memory::now().filter(|now| too_much(now)) else { continue };
            let [own, all, free, promise] = [now.own, now.all, now.free, now.promise].map(|bytes| bytes >> 20);
            tracing::warn!(
                "PC renderer: shader compiler helper reached {own} MiB of {all} MiB RAM ({free} MiB free, {promise} MiB commit left): ending helper to protect system responsiveness"
            );
            // SAFETY: intentional immediate termination of the helper process with `STATUS_NO_MEMORY`.
            unsafe {
                let _ = TerminateProcess(GetCurrentProcess(), NO_MEMORY);
            }
        }
    };
    if let Err(why) = std::thread::Builder::new().name("pc-memory".into()).spawn(look) {
        tracing::warn!("PC renderer: shader compiler memory watchdog failed to start: {why}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_limit_triggers_only_when_helper_itself_exhausts_ram() {
        const GB: u64 = 1 << 30;
        let too_much = |own, free, promise| Memory { own: own * GB, all: 16 * GB, free: free * GB, promise: promise * GB }.is_too_much();
        assert!(too_much(12, 1, 8) && too_much(8, 1, 8));
        assert!(!too_much(12, 3, 8) && !too_much(9, 2, 2));
        assert!(too_much(9, 4, 1));
        assert!(!too_much(3, 1, 1) && !too_much(7, 0, 0));
        let large = |own| Memory { own: own * GB, all: 128 * GB, free: 90 * GB, promise: 100 * GB }.is_too_much();
        assert!(large(16) && !large(15));
    }
}
