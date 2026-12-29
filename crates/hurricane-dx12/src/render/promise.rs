//! Windows commit-limit awareness and `E_OUTOFMEMORY` retry backoff.
//!
//! When Windows or the driver transiently refuses a D3D12 allocation (`0x8007000E`), signals
//! texture caches to shed spare memory and retries over ~525 ms instead of letting a draw proceed
//! with missing allocations or crashing the GPU.
//!
//! `LARP_MEMORY_AGAIN=0` disables allocation retries.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const FLOOR: u64 = 4 * GIB;
const DOUBT: u64 = 60_000;

fn now() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u64
}

static DOUBTED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicBool = AtomicBool::new(false);
static VAIN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn refused() {
    DOUBTED.store(now() + DOUBT, Relaxed);
    REFUSED.store(true, Relaxed);
}

pub(super) fn is_in_doubt() -> bool {
    now() < DOUBTED.load(Relaxed)
}

fn asks_again() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_MEMORY_AGAIN")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Retries a D3D12 call on `E_OUTOFMEMORY` after signaling caches to release spare memory.
pub(super) fn again<T>(make: impl Fn() -> windows::core::Result<T>) -> windows::core::Result<T> {
    asked_again(make, |e| e.code() == windows::Win32::Foundation::E_OUTOFMEMORY, || (), &VAIN, refused)
}

/// Retries a string-error allocation closure when the error carries `0x8007000E`.
#[allow(dead_code)]
pub(super) fn again_in_words<T>(make: impl Fn() -> Result<T, String>, gives: impl Fn()) -> Result<T, String> {
    asked_again(make, |why| why.contains("0x8007000E"), gives, &VAIN, refused)
}

fn asked_again<T, E>(make: impl Fn() -> Result<T, E>, none: impl Fn(&E) -> bool, gives: impl Fn(), vain: &AtomicU64, refused: fn()) -> Result<T, E> {
    const WAITS: [u64; 4] = [15, 60, 150, 300];
    let is_none = |made: &Result<T, E>| made.as_ref().is_err_and(&none);
    let mut made = make();
    if !is_none(&made) || !asks_again() {
        return made;
    }
    refused();
    if now() < vain.load(Relaxed) {
        return made;
    }
    let began = Instant::now();
    for wait in WAITS {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        gives();
        made = make();
        if !is_none(&made) {
            tracing::warn!("PC renderer: recovered from transient E_OUTOFMEMORY after {} ms", began.elapsed().as_millis());
            return made;
        }
    }
    vain.store(now() + 20_000, Relaxed);
    made
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RamStatus {
    pub(super) free_phys: u64,
    pub(super) total_phys: u64,
    pub(super) avail_commit: u64,
    pub(super) total_commit: u64,
}

pub(super) fn ram_now() -> Option<RamStatus> {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: valid sized `MEMORYSTATUSEX` passed to `GlobalMemoryStatusEx`.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(RamStatus {
        free_phys: status.ullAvailPhys,
        total_phys: status.ullTotalPhys,
        avail_commit: status.ullAvailPageFile,
        total_commit: status.ullTotalPageFile,
    })
}

pub(super) fn is_low() -> bool {
    ram_now().is_some_and(|r| r.avail_commit < FLOOR)
}

pub(crate) fn line() -> Option<String> {
    let r = ram_now()?;
    // SAFETY: valid sized `PROCESS_MEMORY_COUNTERS`.
    let ours = unsafe {
        let mut game: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        game.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        (K32GetProcessMemoryInfo(GetCurrentProcess(), &mut game, game.cb) != 0).then_some(game.PagefileUsage as u64)
    }?;
    Some(format!(
        "commit: {} MiB free of {} MiB (process {} MiB, phys {} / {} MiB{})",
        r.avail_commit / MIB,
        r.total_commit / MIB,
        ours / MIB,
        r.free_phys / MIB,
        r.total_phys / MIB,
        if is_in_doubt() { ", low-commit guard active" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_only_out_of_memory_and_backs_off_after_exhaustion() {
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
        let (asked, vain) = (std::cell::Cell::new(0), AtomicU64::new(0));
        let after = |many: u32, why: windows::core::HRESULT| {
            asked.set(0);
            let make = || {
                asked.set(asked.get() + 1);
                if asked.get() > many { Ok(asked.get()) } else { Err(windows::core::Error::from(why)) }
            };
            asked_again(make, |e| e.code() == E_OUTOFMEMORY, || (), &vain, || ())
        };
        assert_eq!((after(0, E_OUTOFMEMORY).unwrap(), after(2, E_OUTOFMEMORY).unwrap()), (1, 3));
        assert!(after(2, E_INVALIDARG).is_err() && asked.get() == 1);
        assert!(after(u32::MAX, E_OUTOFMEMORY).is_err() && asked.get() == 5);
        assert!(after(2, E_OUTOFMEMORY).is_err() && asked.get() == 1);
    }

    #[test]
    fn ram_status_reports_sane_values() {
        let r = ram_now().expect("GlobalMemoryStatusEx");
        assert!(r.total_phys > 0 && r.avail_commit <= r.total_commit);
        assert!(line().is_some());
    }
}
