//! Gentle background working-set trimming when host RAM runs tight.
//!
//! Pages only leave the process working set (`VirtualUnlock` / `K32EmptyWorkingSet`);
//! file-backed shader cache pages are re-read cleanly on demand without reducing commit.
//! Trimming pauses automatically whenever pipelines are actively compiling or driver
//! background compiler threads are busy so startup and first-draw compilation never stall.
//!
//! Controlled by `LARP_RAM_TRIM=driver-cache|soft|whole|off` (default `driver-cache`,
//! which only touches idle driver shader-cache mappings when free RAM drops low).
use std::collections::HashMap;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetMappedFileNameW, K32GetProcessMemoryInfo, K32QueryWorkingSetEx,
    PROCESS_MEMORY_COUNTERS, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_GUARD, PAGE_NOCACHE,
    PAGE_READONLY, PAGE_WRITECOMBINE, VirtualQuery, VirtualUnlock,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const PAGE: usize = 4096;
/// Scan all user-mode virtual addresses (driver shader caches can be mapped below 1 TiB).
const FROM: usize = 1 << 16;

/// What idle pages may leave the process working set under RAM pressure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Mode {
    Off = 0,
    /// Only idle graphics-driver shader cache mappings when host RAM runs low.
    Driver = 1,
    /// Driver caches plus read-only mapped files when RAM is low or working set is very large.
    Files = 2,
    /// Whole working set via `K32EmptyWorkingSet` (causes brief re-fault spikes).
    Whole = 3,
}

impl Mode {
    pub(crate) fn named(name: &str) -> Option<Mode> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "driver-cache" | "driver" | "1" | "on" | "true" => Mode::Driver,
            "soft" | "files" => Mode::Files,
            "whole" => Mode::Whole,
            "off" | "0" | "false" | "no" => Mode::Off,
            _ => return None,
        })
    }
}

static MODE: AtomicU8 = AtomicU8::new(0);
/// Bytes trimmed from the working set since process start.
static WENT: AtomicU64 = AtomicU64::new(0);
/// Urgent host-RAM shortage signaled by the pipeline cache; trims mapped files after 2 s quiet.
static PRESSED: AtomicBool = AtomicBool::new(false);
const PRESSED_QUIET: Duration = Duration::from_secs(2);

/// Signals an urgent host-RAM shortage so idle mapped shader caches trim after `PRESSED_QUIET`.
pub(crate) fn pressed() {
    PRESSED.store(true, Relaxed);
}

/// Initializes background trimming from `LARP_RAM_TRIM` (defaults to `Mode::Driver`).
pub(super) fn install() {
    let chosen = std::env::var("LARP_RAM_TRIM")
        .ok()
        .and_then(|v| Mode::named(&v))
        .unwrap_or(Mode::Driver);
    set(chosen);
}

/// Updates the trim mode immediately and starts the background worker on first enable.
pub(crate) fn set(mode: Mode) {
    static THREAD: Once = Once::new();
    MODE.store(mode as u8, Relaxed);
    if mode != Mode::Off {
        THREAD.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("pc-trim".into()).spawn(work) {
                tracing::warn!("system: background working-set trim unavailable: {e}");
            }
        });
    }
}

fn mode() -> Mode {
    [Mode::Off, Mode::Driver, Mode::Files, Mode::Whole][usize::from(MODE.load(Relaxed)).min(3)]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// Host physical RAM is running low.
    Short,
    /// Process working set exceeded the soft ceiling.
    Large,
}

impl Why {
    /// Quiet period after pipeline compilation before trimming resumes.
    fn quiet(self) -> Duration {
        Duration::from_secs(if self == Why::Short { 10 } else { 60 })
    }
}

/// Driver cache files are left untouched for this long after any shader compile activity.
const FILES_QUIET: Duration = Duration::from_secs(60);

fn wanted(mode: Mode, total: u64, free: u64, has: u64, on: bool, tight_pc: bool) -> Option<Why> {
    let least = if tight_pc { 5 * GIB } else { 3 * GIB };
    let short = (total / 10).clamp(least, 8 * GIB) + if on { GIB } else { 0 };
    let large = (total / 5 * 2).clamp(6 * GIB, 20 * GIB);
    let large = if on { large - large / 8 } else { large };
    if mode == Mode::Off {
        None
    } else if free < short {
        Some(Why::Short)
    } else {
        (mode != Mode::Driver && has >= large).then_some(Why::Large)
    }
}

fn rest(why: Why, gave: u64) -> Duration {
    Duration::from_secs(if why == Why::Short && gave >= 512 * MIB { 30 } else { 120 })
}

fn of_the_driver(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.ends_with(".nvph")
        || [
            r"\nvidia\dxcache\",
            r"\nvidia\glcache\",
            r"\amd\dxcache\",
            r"\amd\dxccache\",
            r"\d3dscache\",
        ]
        .iter()
        .any(|folder| name.contains(folder))
}

/// Resident, unlocked, non-large pages grouped into contiguous `(first_idx, count)` runs.
fn runs(flags: impl Iterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, _) in flags.enumerate().filter(|(_, f)| f & (1 | 1 << 22 | 1 << 23) == 1) {
        match runs.last_mut() {
            Some((first, n)) if *first + *n == i => *n += 1,
            _ => runs.push((i, 1)),
        }
    }
    runs
}

/// Evicts resident unlocked pages in `at..at + bytes` from the working set.
fn take(at: usize, bytes: usize) -> u64 {
    let mut taken = 0;
    let (mut page, end) = (at / PAGE, (at + bytes).div_ceil(PAGE));
    while page < end {
        let n = (end - page).min(1024);
        let ask = |i: usize| PSAPI_WORKING_SET_EX_INFORMATION {
            VirtualAddress: ((page + i) * PAGE) as *mut _,
            ..Default::default()
        };
        let mut said: Vec<_> = (0..n).map(ask).collect();
        // SAFETY: queries resident flags of this process without touching/faulting the pages.
        let known = unsafe {
            K32QueryWorkingSetEx(HANDLE(GetCurrentProcess()), said.as_mut_ptr().cast(), size_of_val(&said[..]) as u32)
        }
        .as_bool();
        if known {
            // SAFETY: `Flags` is a plain bitfield integer.
            for (first, count) in runs(said.iter().map(|page| unsafe { page.VirtualAttributes.Flags })) {
                // SAFETY: `VirtualUnlock` on unlocked pages trims them from the working set without discarding data.
                unsafe { VirtualUnlock(((page + first) * PAGE) as *const _, count * PAGE) };
                taken += (count * PAGE) as u64;
            }
        }
        page += n;
    }
    taken
}

#[derive(Clone, Copy)]
struct Stretch {
    at: usize,
    bytes: usize,
    driver: bool,
}

fn files(all: bool) -> Vec<Stretch> {
    const SMALLEST: usize = 1 << 20;
    let mut names: HashMap<usize, Option<bool>> = HashMap::new();
    let (mut list, mut at, mut asked) = (Vec::new(), FROM, 0u32);
    // SAFETY: zeroed `MEMORY_BASIC_INFORMATION`.
    let mut said: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: queries virtual memory regions of this process.
    while unsafe { VirtualQuery(at as *const _, &mut said, size_of::<MEMORY_BASIC_INFORMATION>()) } != 0 {
        let (base, bytes) = (said.BaseAddress as usize, said.RegionSize);
        if said.State == MEM_COMMIT && said.Type == MEM_MAPPED {
            let driver = *names.entry(said.AllocationBase as usize).or_insert_with(|| {
                let mut name = [0u16; 520];
                // SAFETY: queries mapped filename for an active region in this process.
                let n = unsafe { K32GetMappedFileNameW(HANDLE(GetCurrentProcess()), base as *const _, &mut name) } as usize;
                (n > 0).then(|| of_the_driver(&String::from_utf16_lossy(&name[..n.min(name.len())])))
            });
            let only_read = said.Protect & (PAGE_GUARD | PAGE_NOCACHE | PAGE_WRITECOMBINE) == 0
                && matches!(said.Protect & 0xff, PAGE_READONLY | PAGE_EXECUTE_READ);
            match driver {
                Some(true) => list.push(Stretch { at: base, bytes, driver: true }),
                Some(false) if all && only_read && bytes >= SMALLEST => list.push(Stretch { at: base, bytes, driver: false }),
                _ => {}
            }
        }
        let Some(next) = base.checked_add(bytes.max(PAGE)) else { break };
        at = next;
        asked += 1;
        if asked.is_multiple_of(64) {
            std::thread::yield_now();
        }
    }
    list.sort_by_key(|s| !s.driver);
    list
}

fn memory() -> Option<(u64, u64)> {
    crate::render::ram_now()
}

fn has() -> u64 {
    let mut said = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: queries this process's working-set counters.
    let known = unsafe { K32GetProcessMemoryInfo(HANDLE(GetCurrentProcess()), &mut said, said.cb) }.as_bool();
    if known { said.WorkingSetSize as u64 } else { 0 }
}

fn work() {
    const LOOKS: Duration = Duration::from_secs(1);
    const AT_A_TIME: usize = 4 << 20;
    const BETWEEN: Duration = Duration::from_millis(16);
    const LISTED: Duration = Duration::from_secs(60);
    let (mut busy, mut on) = (Instant::now(), false);
    let mut listed: Option<Instant> = None;
    let mut list = Vec::new();
    let mut whole: Option<(Instant, Duration)> = None;
    let mut told = (Instant::now(), 0u64);
    let mut pressed = false;
    loop {
        std::thread::sleep(LOOKS);
        let mode = mode();
        let Some((total, free)) = memory() else { continue };
        let tight_pc = total <= 18 * GIB;
        let why = wanted(mode, total, free, has(), on, tight_pc);
        on = why.is_some();
        if PRESSED.swap(false, Relaxed) && on && !pressed {
            pressed = true;
            listed = None;
        }
        pressed &= on;
        let Some(why) = why else { continue };
        if crate::render::compiles() {
            busy = Instant::now();
            continue;
        }
        if busy.elapsed() < if pressed { PRESSED_QUIET } else { why.quiet() } {
            continue;
        }
        if mode == Mode::Whole {
            if whole.is_none_or(|(since, rest)| since.elapsed() >= rest) {
                let (before, began) = (has(), Instant::now());
                // SAFETY: trims this process's working set without discarding contents.
                let done = unsafe { K32EmptyWorkingSet(HANDLE(GetCurrentProcess())) }.as_bool();
                let gave = before.saturating_sub(has());
                WENT.fetch_add(gave, Relaxed);
                whole = Some((Instant::now(), rest(why, gave)));
                tracing::info!(
                    "system: trimmed working set ({why:?}, {} MiB free): {} of {} MiB in {:?}{}",
                    free / MIB,
                    gave / MIB,
                    before / MIB,
                    began.elapsed(),
                    if done { "" } else { "; Windows declined" }
                );
            }
            continue;
        }
        if listed.is_none_or(|since| since.elapsed() >= LISTED) {
            (listed, list) = (Some(Instant::now()), files(mode == Mode::Files || pressed));
            list.reverse();
        }
        let began = Instant::now();
        while began.elapsed() < LOOKS && !crate::render::compiles() {
            let Some(next) = list.last_mut() else { break };
            if next.driver && busy.elapsed() < if pressed { PRESSED_QUIET } else { FILES_QUIET } {
                break;
            }
            let bytes = next.bytes.min(AT_A_TIME);
            let taken = take(next.at, bytes);
            (next.at, next.bytes) = (next.at + bytes, next.bytes - bytes);
            if next.bytes == 0 {
                list.pop();
                pressed &= !list.is_empty();
            }
            WENT.fetch_add(taken, Relaxed);
            if taken > 0 {
                std::thread::sleep(BETWEEN);
            }
        }
        let went = WENT.load(Relaxed);
        if went > told.1 && (told.0.elapsed() >= Duration::from_secs(30) || (list.is_empty() && went - told.1 >= 256 * MIB)) {
            tracing::info!(
                "system: trimmed idle file cache ({why:?}, {} MiB free): {} MiB, {} MiB total",
                free / MIB,
                (went - told.1) / MIB,
                went / MIB
            );
            told = (Instant::now(), went);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_and_hysteresis_behave_cleanly() {
        let total = 32 * GIB;
        let check = |mode, total, free, has, on| wanted(mode, total, free, has, on, false);
        assert_eq!(wanted(Mode::Driver, 16 * GIB, 4 * GIB, GIB, false, true), Some(Why::Short));
        assert_eq!(check(Mode::Driver, 16 * GIB, 4 * GIB, GIB, false), None);
        assert_eq!(check(Mode::Files, total, 3 * GIB, GIB, false), Some(Why::Short));
        assert_eq!(check(Mode::Files, total, 4 * GIB, GIB, false), None);
        assert_eq!(check(Mode::Files, total, 4 * GIB, GIB, true), Some(Why::Short));
        assert_eq!(check(Mode::Files, total, 9 * GIB, 13 * GIB, false), Some(Why::Large));
        assert_eq!((check(Mode::Driver, total, 9 * GIB, 13 * GIB, false), check(Mode::Off, total, 0, 30 * GIB, true)), (None, None));
    }

    #[test]
    fn groups_only_resident_unlocked_pages_and_recognizes_driver_caches() {
        assert_eq!(runs([1, 1, 0, 1 | 1 << 22, 1, 1 | 1 << 23, 1, 1].into_iter()), [(0, 2), (4, 1), (6, 2)]);
        assert!(of_the_driver(r"\Device\HarddiskVolume3\Users\a\AppData\Local\NVIDIA\DXCache\12ab.nvph"));
        assert!(!of_the_driver(r"\Device\HarddiskVolume3\game\render.pack"));
        assert_eq!(
            ["driver-cache", "soft", "whole", "off", "what"].map(Mode::named),
            [Some(Mode::Driver), Some(Mode::Files), Some(Mode::Whole), Some(Mode::Off), None]
        );
    }

    #[test]
    fn trimmed_pages_preserve_contents_when_read_again() {
        let bytes: Vec<u8> = (0..1usize << 20).map(|i| (i * 7 + i / 4096) as u8).collect();
        let copy = bytes.clone();
        assert!(take(bytes.as_ptr() as usize, bytes.len()) >= bytes.len() as u64 / 2);
        assert_eq!(bytes, copy);
    }
}
