//! Which of the PC's processors the game's threads run on, and which of them go first.
//!
//! The engine lays its threads out for fourteen equal processors. A PC may have two kinds, and one of the slower ones is no place for a thread a frame
//! waits for. So where the faster kind has fourteen processors or more, all of the game's threads stay on it, and Windows spreads them there. Of an
//! AMD with two halves it is the half with the larger cache, or the first. Pipelines made ahead while one plays go to the others. Where the halves have
//! twelve processors each (7900X, 7900X3D), the renderer's own threads go to the others too, as in Hurricane. Where nothing is bound, the threads had
//! better stay off slow cores that are away from the large cache (Intel's Core Ultra).
//!
//! - `LARP_CORES`, on what Hurricane's names stand for here:
//!   - `auto` or `ccd`: the above. `fast`: the same without the second half of an AMD, which stays idle.
//!   - `split` (AMD with two halves): the engine's threads on one half, even one of twelve processors, and the renderer's own, with the work that can wait,
//!     on the other.
//!   - `no-lpe` (Intel): as `fast`, and off the slow cores that are away from the large cache.
//!   - `primary`: one processor of each core.
//!   - `title`: each of the console's fourteen processors is a core here, and threads go where the engine puts them. (Not with fewer than fourteen cores.)
//!   - `free`: nothing is bound.
//! - `LARP_AUDIO_CORES`: the threads that decode the sound are where the renderer's are (`fast`), there but on one processor of each core (`primary`), or
//!   anywhere (`all`).
//! - `LARP_BG_ECORES`: `0` leaves the work nobody waits for anywhere, `1` moves it even with `LARP_CORES=free`.
//! - `LARP_JOB_CORES=all`: the engine's workers may use the slower ones too.
//! - `LARP_DISABLE_ECOQOS=0`: the threads do not each ask for full speed (the program as a whole does, `system::threads`).
//! - `LARP_TITLE_PRIORITY_MAX`: how high a thread may stand (`off`: as high as it likes); 1 where there are twelve processors or fewer.
//!
//! The engine gives its workers more than its threads that draw, which on the console have processors of their own. Here workers push them aside in the
//! middle of a list. So those that draw stand highest, and the workers as everybody else. (`LARP_RECORD_SIDE=0`, "Render thread priority boost".)
//!
//! From Hurricane (`crates/larp-hle/src/modules/placement.rs`, after upstream and MiniXS, GPL-3.0-or-later).
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::SystemInformation::{
    GROUP_AFFINITY, GetLogicalProcessorInformationEx, LOGICAL_PROCESSOR_RELATIONSHIP, RelationCache, RelationProcessorCore,
};
use windows_sys::Win32::System::Threading::*;

/// Processors the console gives the game.
const CONSOLE_PROCESSORS: u32 = 14;

/// What `LARP_CORES` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Auto,
    Split,
    Fast,
    NoLpe,
    Primary,
    Title,
    Free,
}

/// `maker`: of the processor. (Others than AMD have no halves, others than Intel none of the slowest kind.)
fn mode(asked: Option<&str>, maker: &[u8]) -> Option<Mode> {
    let mode = match asked.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "auto" | "ccd" => Mode::Auto,
        "split" => Mode::Split,
        "fast" => Mode::Fast,
        "no-lpe" | "nolpe" | "no_lpe" => Mode::NoLpe,
        "primary" => Mode::Primary,
        "title" => Mode::Title,
        "free" => Mode::Free,
        _ => return None,
    };
    let there = match mode {
        Mode::Split => maker == b"AuthenticAMD",
        Mode::NoLpe => maker == b"GenuineIntel",
        _ => true,
    };
    Some(if there { mode } else { Mode::Fast })
}

/// Who made the processor, as it says itself.
fn maker() -> [u8; 12] {
    let said = std::arch::x86_64::__cpuid(0);
    let mut name = [0; 12];
    for (to, word) in name.as_chunks_mut::<4>().0.iter_mut().zip([said.ebx, said.edx, said.ecx]) {
        *to = word.to_le_bytes();
    }
    name
}

/// The engine's threads by where they begin: those that draw, those that record, its workers (and the sound's mixer, which asks for the highest).
const DRAWS: usize = 0x23C_EFB0;
const RECORDS: usize = 0x43C_4140;
const WORKS: usize = 0x221_C1F0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Placement {
    /// All of the game's threads.
    bound: Option<usize>,
    /// Where they are not bound: what the threads that draw had better use.
    recording: Option<usize>,
    /// For work nobody waits for.
    behind: Option<usize>,
    /// The latter are slower ones beside the same cache.
    slower: bool,
    /// The renderer's own threads, where they have others than the engine's.
    ours: Option<usize>,
    /// Where nothing is bound: what all of them had better use.
    better: Option<usize>,
    /// One logical processor per fast physical core for ideal-processor hints (0 disables hints).
    ideals: usize,
}

/// `cores`: of each its class (the higher the faster) and its processors; `caches`: of each of the third level its size and its processors.
fn select(cores: &[(u8, u64)], caches: &[(u64, u64)], allowed: u64, mode: Mode) -> Placement {
    let Some(fastest) = cores.iter().map(|c| c.0).max() else { return Placement::default() };
    let known = cores.iter().fold(0, |all, c| all | c.1);
    let fast = cores.iter().filter(|c| c.0 == fastest).fold(0, |all, c| all | c.1);
    let mut over: Vec<(u64, u64)> = caches.iter().filter(|c| c.0 != 0 && c.1 & fast != 0).copied().collect();
    let shared = over.iter().fold(0, |all, c| all | c.1 & known);
    let largest = over.iter().map(|c| c.0).max().unwrap_or(0);
    over.retain(|c| c.0 == largest);
    over.sort_unstable_by_key(|c| c.1.trailing_zeros());
    // One large enough by itself, of several alike; else all of them.
    let enough = |mask: u64| mask.count_ones() >= CONSOLE_PROCESSORS;
    let one = over.iter().map(|c| c.1 & fast).find(|&mask| enough(mask & allowed));
    let halved = mode == Mode::Split || mode == Mode::Auto && one.is_none();
    let whole = match over.first() {
        // (Two of twelve, of which the engine gets one, if the other is there and no other kind.)
        Some(first) if halved && one.is_none() && (fast & allowed & !first.1).count_ones() >= 8 && known & !fast == 0 => first.1 & fast,
        _ => one.unwrap_or_else(|| over.iter().fold(0, |all, c| all | c.1 & fast)),
    };
    let better = if whole & allowed != 0 { whole & allowed } else { fast & allowed };
    let rest = fast & allowed & !better;
    if halved && rest.count_ones() >= 8 && known & !fast == 0 && (better == whole || enough(better)) {
        return Placement { bound: Some(better as usize), ours: Some(rest as usize), behind: Some(rest as usize), ..Default::default() };
    }
    let bound = match mode {
        Mode::Title | Mode::Free => None,
        // One processor of each core.
        Mode::Primary => {
            let ones = cores.iter().map(|c| c.1 & better).fold(0, |all, c| all | c & c.wrapping_neg());
            [ones, better].into_iter().find(|&m| m != 0 && m != allowed).map(|m| m as usize)
        }
        _ => (better != allowed && enough(better)).then_some(better as usize),
    };
    // The other half of such an AMD, or the slower ones beside the same cache.
    let halves = mode == Mode::Auto && bound.is_some() && rest.count_ones() >= 8 && known & !fast == 0;
    let slow = allowed & shared & !fast;
    let slower = slow.count_ones() >= 4 && (allowed & fast).count_ones() >= 4;
    let behind = if halves { Some(rest as usize) } else { slower.then_some(slow as usize) };
    // (The desktops with twenty processors, whose faster ones are too few for all of the game's threads.)
    let whole = cores.iter().filter(|c| c.0 == fastest && c.1 & allowed != 0).count();
    let many = fast & allowed == fast && fast.count_ones() >= 8 && whole >= 6 && slow.count_ones() >= 8 && (fast | slow).count_ones() >= 20;
    let ahead = matches!(mode, Mode::Auto | Mode::Split | Mode::Fast);
    let recording = (ahead && bound.is_none() && slower && many).then_some(fast as usize);
    // Slow ones beside the large cache, and slower ones away from it.
    let near = shared & allowed;
    let away = matches!(mode, Mode::Auto | Mode::NoLpe) && bound.is_none() && slow != 0 && near != allowed && enough(near);
    Placement { bound, recording, behind, slower, ours: None, better: away.then_some(near as usize), ideals: 0 }
}

/// Draw and recording threads can share an SMT core even at highest priority. Spread their starting
/// processors across physical P-cores within the existing fast pool while keeping both siblings
/// available to Windows. `LARP_PC_PLACEMENT_OPT=0` disables these hints.
fn frame_ideals(at: Placement, cores: &[(u8, u64)], mode: Mode, maker: &[u8], opt: Option<&str>) -> usize {
    if mode != Mode::Auto || maker != b"GenuineIntel" || !at.slower || off(opt) {
        return 0;
    }
    let fast = at.bound.or(at.recording).unwrap_or(0);
    let ones = cores.iter().map(|c| c.1 as usize & fast).fold(0, |all, c| all | c & c.wrapping_neg());
    if ones != fast { ones } else { 0 }
}

/// First core for drawing, then one per recording worker; extra workers receive no individual hint.
fn ideal(mut mask: usize, index: u32) -> Option<u32> {
    if index >= mask.count_ones() {
        return None;
    }
    for _ in 0..index {
        mask &= mask - 1;
    }
    Some(mask.trailing_zeros())
}

/// For each of the console's processors a core of the PC's faster kind, in the PC's order. `None`: it has fewer.
fn cores_for_each(cores: &[(u8, u64)]) -> Option<[u64; CONSOLE_PROCESSORS as usize]> {
    let fastest = cores.iter().map(|c| c.0).max()?;
    let mut fast: Vec<u64> = cores.iter().filter(|c| c.0 == fastest && c.1 != 0).map(|c| c.1).collect();
    fast.sort_unstable_by_key(|c| c.trailing_zeros());
    fast.first_chunk().copied()
}

/// Where a thread goes that the engine puts on these of the console's processors (`LARP_CORES=title`). `None`: nowhere in particular.
pub(crate) fn of_the_console(wish: usize) -> Option<usize> {
    static CORES: OnceLock<Option<[u64; CONSOLE_PROCESSORS as usize]>> = OnceLock::new();
    let cores = CORES.get_or_init(|| {
        if asked() != Mode::Title {
            return None;
        }
        let cores = cores_for_each(&topology().0);
        match &cores {
            Some(c) => tracing::info!("threads: the console's processors are these: {}", c.iter().map(|&c| listed(Some(c as usize))).collect::<Vec<_>>().join(", ")),
            None => tracing::warn!("threads: LARP_CORES=title needs {CONSOLE_PROCESSORS} cores of the faster kind; the threads run anywhere"),
        }
        cores
    });
    translated(wish, cores.as_ref()?)
}

/// (The engine's "all of them" comes from the PC's own number, and is none of the console's.)
fn translated(wish: usize, cores: &[u64; CONSOLE_PROCESSORS as usize]) -> Option<usize> {
    let places = (wish != 0 && wish >> CONSOLE_PROCESSORS == 0).then(|| cores.iter().enumerate().filter(move |(n, _)| wish >> n & 1 != 0))?;
    Some(places.fold(0, |all, (_, c)| all | *c as usize))
}

/// What Windows says of the PC by `relation`: each entry's bytes.
fn described(relation: LOGICAL_PROCESSOR_RELATIONSHIP) -> Vec<Vec<u8>> {
    let mut len = 0u32;
    // SAFETY: with no room it says how much it wants.
    unsafe { GetLogicalProcessorInformationEx(relation, std::ptr::null_mut(), &mut len) };
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: as much room as it wanted, aligned for its masks.
    if len == 0 || unsafe { GetLogicalProcessorInformationEx(relation, words.as_mut_ptr().cast(), &mut len) } == 0 {
        return Vec::new();
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let (mut entries, mut at) = (Vec::new(), 0);
    while at + 8 <= bytes.len() {
        let size = number(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return Vec::new();
        }
        entries.push(bytes[at..at + size].to_vec());
        at += size;
    }
    entries
}

fn number(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0, |v, &b| v << 8 | u64::from(b))
}

/// The PC's cores and caches of the third level as [`select`] wants them. No cores: it does not say, or its processors are in more than one group.
fn topology() -> (Vec<(u8, u64)>, Vec<(u64, u64)>) {
    let mut cores = Vec::new();
    for e in described(RelationProcessorCore) {
        if e.len() < 48 || number(&e, 30, 2) != 1 || number(&e, 40, 2) != 0 {
            return Default::default();
        }
        cores.push((e[9], number(&e, 32, 8)));
    }
    let caches = described(RelationCache).iter().filter(|e| e.len() >= 56 && e[8] == 3 && number(e, 48, 2) == 0).map(|e| (number(e, 12, 4), number(e, 40, 8))).collect();
    (cores, caches)
}

fn off(asked: Option<&str>) -> bool {
    asked.is_some_and(|v| ["0", "off", "false", "no"].iter().any(|o| v.trim().eq_ignore_ascii_case(o)))
}

/// What `LARP_BG_ECORES` leaves of it.
fn wanted(mut found: Placement, mode: Mode, behind: Option<&str>) -> Placement {
    if off(behind) || mode == Mode::Free && behind.map(str::trim) != Some("1") {
        found.behind = None;
    }
    found
}

fn asked() -> Mode {
    static ASKED: OnceLock<Mode> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = std::env::var("LARP_CORES").ok();
        mode(asked.as_deref(), &maker()).unwrap_or_else(|| {
            tracing::warn!("threads: LARP_CORES={} is none of auto, ccd, split, fast, no-lpe, primary, title and free; fast it is", asked.unwrap_or_default());
            Mode::Fast
        })
    })
}

fn listed(mask: Option<usize>) -> String {
    let Some(mask) = mask else { return "-".into() };
    (0..usize::BITS).filter(|n| mask >> n & 1 != 0).map(|n| n.to_string()).collect::<Vec<_>>().join(" ")
}

fn placement() -> Placement {
    static CHOSEN: OnceLock<Placement> = OnceLock::new();
    *CHOSEN.get_or_init(|| {
        let mode = asked();
        let (mut allowed, mut system) = (0usize, 0usize);
        // SAFETY: this process, and room for both answers.
        if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system) } == 0 {
            return Placement::default();
        }
        let (cores, caches) = topology();
        let mut chosen = wanted(select(&cores, &caches, allowed as u64, mode), mode, std::env::var("LARP_BG_ECORES").ok().as_deref());
        chosen.ideals = frame_ideals(chosen, &cores, mode, &maker(), std::env::var("LARP_PC_PLACEMENT_OPT").ok().as_deref());
        tracing::info!(
            ?mode,
            game = listed(chosen.bound.or(chosen.better)),
            renderer = listed(chosen.ours.or(chosen.bound).or(chosen.better)),
            "threads that draw" = listed(chosen.recording),
            "work ahead" = listed(chosen.behind),
            "draw and record ideals" = listed((chosen.ideals != 0).then_some(chosen.ideals)),
            "main and queue preference" = listed(chosen.frame_preference()),
            of = allowed.count_ones(),
            "threads: the processors each kind is held on (-: any); ideals and preferences are hints"
        );
        chosen
    })
}

/// The thread stays on these processors.
fn hold(thread: HANDLE, mask: usize) -> usize {
    // SAFETY: a thread of this process, and processors of its own.
    let before = unsafe { SetThreadAffinityMask(thread, mask) };
    if before == 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("threads: Windows does not hold a thread where it should run: {}", std::io::Error::last_os_error()));
    }
    before
}

/// The thread had better run on these, says Windows 11 (older ones do not have the call).
fn prefer(thread: HANDLE, mask: usize) {
    type Set = unsafe extern "system" fn(HANDLE, *const GROUP_AFFINITY, u16) -> i32;
    static SET: OnceLock<Option<Set>> = OnceLock::new();
    let set = SET.get_or_init(|| {
        // SAFETY: a library that is always there, a name with its end, and the function's documented shape.
        unsafe {
            let there = GetProcAddress(GetModuleHandleW(windows_sys::w!("kernel32.dll")), windows_sys::s!("SetThreadSelectedCpuSetMasks"))?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Set>(there))
        }
    });
    if let Some(set) = set {
        let masks = GROUP_AFFINITY { Mask: mask, Group: 0, Reserved: [0; 3] };
        // SAFETY: a thread of this process, and one mask.
        unsafe { set(thread, &masks, 1) };
    }
}

/// The thread is never slowed down to save power, whatever Windows takes its window for.
fn full_speed(thread: HANDLE) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| !std::env::var("LARP_DISABLE_ECOQOS").is_ok_and(|v| off(Some(&v)) || v.trim().eq_ignore_ascii_case("allow"))) {
        return;
    }
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: a thread of this process; the state outlives the call. (Older versions of Windows refuse it, and nothing changes.)
    unsafe { SetThreadInformation(thread, ThreadPowerThrottling, (&raw const state).cast(), size_of_val(&state) as u32) };
}

impl Placement {
    /// On 6-P-core hybrids where the full game pool cannot fit, prefer the recording pool for the
    /// main and queue threads while general workers stay free to spill onto E-cores.
    fn frame_preference(self) -> Option<usize> {
        self.recording.filter(|_| self.ideals != 0)
    }
}

fn start(thread: HANDLE, bound: Option<usize>, preferred: Option<usize>) {
    if let Some(mask) = bound {
        hold(thread, mask);
    } else if let Some(mask) = preferred {
        prefer(thread, mask);
    }
    full_speed(thread);
}

/// A thread of the game's, before it runs. `what`: where the engine's own threads begin, as an offset in the program.
pub(crate) fn begins(thread: HANDLE, what: Option<usize>) {
    let at = placement();
    start(thread, at.bound, at.recording.filter(|_| draws(what)).or(at.better));
    if at.ideals != 0 && draws(what) {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        static NEXT_RECORDING: AtomicU32 = AtomicU32::new(1);
        let index = if what == Some(DRAWS) { 0 } else { NEXT_RECORDING.fetch_add(1, Relaxed) };
        if let Some(cpu) = ideal(at.ideals, index) {
            // SAFETY: valid thread handle of this process and allowed group-zero processor; failure leaves affinity unchanged.
            if unsafe { SetThreadIdealProcessor(thread, cpu) } == u32::MAX {
                static SAID: std::sync::Once = std::sync::Once::new();
                let why = std::io::Error::last_os_error();
                SAID.call_once(|| tracing::warn!(cpu, %why, "threads: Windows refused the ideal processor hint"));
            }
        }
    }
}

/// The calling thread is one of the renderer's that a frame waits for.
pub(crate) fn in_front() {
    let at = placement();
    // SAFETY: the calling thread.
    start(unsafe { GetCurrentThread() }, at.ours.or(at.bound), at.frame_preference().or(at.better));
}

/// The processors for the threads that decode the sound, of those the renderer's have; `None`: any. (Every one of them where the renderer's are not bound,
/// as they do less than a tenth of one.)
fn for_sound(asked: Option<&str>, held: Option<usize>, cores: &[(u8, u64)]) -> Option<usize> {
    match asked.map(str::trim) {
        Some("all") => None,
        Some("primary") => {
            let all = held.map_or(u64::MAX, |mask| mask as u64);
            let ones = cores.iter().map(|c| c.1 & all).fold(0, |ones, c| ones | c & c.wrapping_neg());
            (ones != 0).then_some(ones as usize).or(held)
        }
        _ => held,
    }
}

/// The calling thread is one of those that decode the sound.
pub(crate) fn sounds() {
    let at = placement();
    let mask = for_sound(std::env::var("LARP_AUDIO_CORES").ok().as_deref(), at.ours.or(at.bound), &topology().0);
    // SAFETY: the calling thread.
    let me = unsafe { GetCurrentThread() };
    if let Some(mask) = mask {
        hold(me, mask);
    }
    full_speed(me);
}

/// The calling thread is the program's first one.
pub(crate) fn first() {
    let at = placement();
    // SAFETY: the calling thread.
    start(unsafe { GetCurrentThread() }, at.bound, at.frame_preference().or(at.better));
}

// What a thread had before it went [`behind`]: `(affinity_mask, thread_priority)`.
thread_local! { static BEFORE: Cell<(usize, i32)> = const { Cell::new((0, THREAD_PRIORITY_NORMAL)) } }

/// Whether the calling thread's work can wait. While one plays it goes to the processors the game's
/// threads leave free at `THREAD_PRIORITY_BELOW_NORMAL` — keeping `dwm.exe`, Windows Graphics Capture,
/// and streaming/voice capture responsive — and returns to its prior mask and priority when waited on.
pub(crate) fn behind(can_wait: bool) {
    let Some(mask) = placement().behind else { return };
    let (before_mask, before_prio) = BEFORE.get();
    let there = can_wait && super::jobs::plays();
    if there == (before_mask != 0) {
        return;
    }
    // SAFETY: the calling thread.
    let me = unsafe { GetCurrentThread() };
    let old_prio = if there { unsafe { GetThreadPriority(me) } } else { before_prio };
    let was = hold(me, if there { mask } else { before_mask });
    if was != 0 {
        if there {
            // SAFETY: lower only background threads (`can_wait = true`) so DWM/capture never starve.
            unsafe { SetThreadPriority(me, THREAD_PRIORITY_BELOW_NORMAL) };
            BEFORE.set((was, if old_prio == i32::MAX { THREAD_PRIORITY_NORMAL } else { old_prio }));
        } else {
            // SAFETY: restore original thread priority when leaving background E-cores.
            unsafe { SetThreadPriority(me, before_prio) };
            BEFORE.set((0, THREAD_PRIORITY_NORMAL));
        }
    }
}

/// The processors the calling thread had before it went [`behind`]; 0: it is not there.
pub(crate) fn before() -> usize {
    BEFORE.get().0
}

/// Another thread of ours is waited for now: back it goes to these ([`before`]). (It has to say itself that it is no longer [`behind`].)
pub(crate) fn back(thread: HANDLE, before: usize) {
    if before != 0 {
        hold(thread, before);
    }
}

fn draws(what: Option<usize>) -> bool {
    matches!(what, Some(DRAWS | RECORDS))
}

/// Whether it matters to [`rank`] what this thread is.
pub(crate) fn has_a_rank(what: usize) -> bool {
    matches!(what, DRAWS | RECORDS | WORKS)
}

/// Priority targets `(DRAWS, RECORDS)` for the render and recording threads.
///
/// When `split::active()` is enabled (default), `RECORDS` runs at `NORMAL (0)` on equal footing
/// with `WORKS (0)` so `split.rs`'s `BoostScope::Producers` dynamically boosts only the 2 critical-
/// path producers (`LightA2` + `p78_rt`) to `ABOVE_NORMAL (+1)` instead of letting all 8 recording
/// threads preempt the 13 simulation workers during `TaskGraph` joins. `DRAWS` (1 thread) stays at
/// `ABOVE_NORMAL (+1)`. Set `LARP_RECORD_SIDE=above` or `highest` to override.
fn priority_policy(asked: Option<&str>, split_active: bool) -> (i32, i32) {
    match asked.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("highest") => (THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_HIGHEST),
        Some(v) if v.eq_ignore_ascii_case("above") => (THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL),
        _ => (
            THREAD_PRIORITY_ABOVE_NORMAL,
            if split_active { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_ABOVE_NORMAL },
        ),
    }
}

fn draw_rank_targets() -> (i32, i32) {
    static TARGETS: OnceLock<(i32, i32)> = OnceLock::new();
    *TARGETS.get_or_init(|| {
        let split_on = super::split::active();
        let (draw_prio, rec_prio) = priority_policy(std::env::var("LARP_RECORD_SIDE").ok().as_deref(), split_on);
        tracing::info!(
            draw_priority = draw_prio,
            record_priority = rec_prio,
            split_active = split_on,
            "threads: priority policy active (split critical-path boost owns RECORDS; prevents simulation worker preemption)"
        );
        (draw_prio, rec_prio)
    })
}

fn rank_with(what: Option<usize>, wish: i32, draw_target: i32, record_target: i32) -> i32 {
    match what {
        Some(DRAWS) if wish < THREAD_PRIORITY_TIME_CRITICAL => draw_target,
        Some(RECORDS) if wish < THREAD_PRIORITY_TIME_CRITICAL => record_target,
        Some(WORKS) if wish == THREAD_PRIORITY_HIGHEST => THREAD_PRIORITY_NORMAL,
        _ => wish,
    }
}

/// The priority such a thread gets when the engine wishes for this one. (The highest of all is the sound's, and stays.)
pub(crate) fn rank(what: Option<usize>, wish: i32) -> i32 {
    let (draw_target, record_target) = draw_rank_targets();
    rank_with(what, wish, draw_target, record_target)
}

/// Widens engine simulation workers (`WORKS`) onto shared-L3 E-cores on hybrid Intel CPUs
/// only when explicitly requested (`LARP_JOB_CORES=all`). By default on `>= 8P` shared-L3 hybrid
/// CPUs (`LARP_JOB_CORES=tiered`), Pool 0 (`8` primary workers) stays pinned to fast P-cores while
/// Pool 1 (`5` workers, which receive direct frame-blocking visibility/culling jobs such as
/// `+0x23e00f0` as well as linked Pool 0 overflow) is widened across all shared-L3 P+E cores via
/// [`pin_overflow_pool`] so Windows spills them to E-cores while P-cores are saturated by `RECORDS`
/// and immediately boosts them onto free P-cores during `wait_flip` / partial-wave gaps.
/// `LARP_JOB_CORES=ecore` restores the strict E-core-only cage; dual-CCD AMD X3D (`slower == false`)
/// is never widened across CCDs.
pub(crate) fn widen(thread: HANDLE, what: Option<usize>, wish: i32) {
    static MASK: OnceLock<Option<usize>> = OnceLock::new();
    if what == Some(WORKS)
        && wish == THREAD_PRIORITY_HIGHEST
        && let Some(mask) = *MASK.get_or_init(|| {
            let at = placement();
            let chosen = wider(at, std::env::var("LARP_JOB_CORES").ok().as_deref());
            if let Some(m) = chosen {
                tracing::info!(
                    workers = listed(Some(m)),
                    "threads: engine job workers widened across shared-L3 P+E cores (LARP_JOB_CORES=all)"
                );
            } else if at.slower && at.bound.is_some() {
                let overflow = overflow_pool_placement(at, std::env::var("LARP_JOB_CORES").ok().as_deref()).map(|(m, _)| m);
                tracing::info!(
                    workers = listed(at.bound),
                    overflow = listed(overflow),
                    "threads: Pool 0 simulation workers pinned to fast P-cores (LARP_JOB_CORES=tiered|ecore|fast|all)"
                );
            }
            chosen
        })
    {
        hold(thread, mask);
    }
}

/// Returns `Some((affinity_mask, ecore_caged))` for `SysDependency` Pool 1 workers on shared-L3
/// hybrid Intel CPUs (`>= 8P`). Returns `None` on uniform CPUs, dual-CCD AMD X3D, `fast`, or `all`.
fn overflow_pool_placement(at: Placement, asked: Option<&str>) -> Option<(usize, bool)> {
    if !at.slower {
        return None;
    }
    let bound = at.bound?;
    let behind = at.behind?;
    if behind.count_ones() < 2 {
        return None;
    }
    let trimmed = asked.map(str::trim);
    match trimmed {
        None | Some("") => Some((bound | behind, false)),
        Some(v) if v.eq_ignore_ascii_case("tiered") || v.eq_ignore_ascii_case("auto") => Some((bound | behind, false)),
        Some(v) if v.eq_ignore_ascii_case("ecore") || v.eq_ignore_ascii_case("ecores") => Some((behind, true)),
        Some(v) if v.eq_ignore_ascii_case("all") || v == "1" => None,
        Some(v) if v.eq_ignore_ascii_case("fast") || v.eq_ignore_ascii_case("pcore") || off(Some(v)) => None,
        _ => Some((bound | behind, false)),
    }
}

/// Applies the Pool 1 affinity policy on hybrid Intel CPUs (`LARP_JOB_CORES=tiered` default widens
/// Pool 1 across shared-L3 P+E cores; `LARP_JOB_CORES=ecore` hard-pins Pool 1 to E-cores only).
/// Returns `true` ONLY when Pool 1 is strictly caged to E-cores (so `jobs.rs` caps its spin).
/// No-op (`false`) on uniform AMD/Intel CPUs and dual-CCD AMD X3D (`slower == false`).
pub(crate) fn pin_overflow_pool() -> bool {
    static CHOICE: OnceLock<Option<(usize, bool)>> = OnceLock::new();
    let Some((mask, ecore_caged)) = *CHOICE.get_or_init(|| {
        let at = placement();
        let chosen = overflow_pool_placement(at, std::env::var("LARP_JOB_CORES").ok().as_deref());
        if let Some((m, caged)) = chosen {
            if caged {
                tracing::info!(
                    overflow_ecores = listed(Some(m)),
                    pcores = listed(at.bound),
                    "threads: Pool 1 workers caged to shared-L3 E-cores (LARP_JOB_CORES=ecore); Pool 0 stays on fast P-cores"
                );
            } else {
                tracing::info!(
                    pool1_cores = listed(Some(m)),
                    pool0_pcores = listed(at.bound),
                    "threads: Pool 1 workers widened across shared-L3 P+E cores; Pool 0 stays on fast P-cores (LARP_JOB_CORES=tiered|ecore|fast|all)"
                );
            }
        }
        chosen
    }) else {
        return false;
    };
    // SAFETY: the calling worker thread.
    let me = unsafe { GetCurrentThread() };
    hold(me, mask);
    full_speed(me);
    ecore_caged
}

fn wider(at: Placement, asked: Option<&str>) -> Option<usize> {
    if !at.slower {
        return None;
    }
    let trimmed = asked.map(str::trim);
    let enabled = match trimmed {
        None | Some("") => false,
        Some(v) if v.eq_ignore_ascii_case("all") || v == "1" => true,
        Some(v) if v.eq_ignore_ascii_case("fast") || v.eq_ignore_ascii_case("pcore") || v.eq_ignore_ascii_case("auto") || off(Some(v)) => false,
        _ => false,
    };
    if enabled { Some(at.bound? | at.behind?) } else { None }
}

/// How many processors the engine's threads have.
pub(crate) fn frame_threads() -> usize {
    placement().bound.map_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()), |mask| mask.count_ones() as usize)
}

/// True on hybrid CPUs whose faster cores cannot hold all game threads alone, so background readers
/// share E-cores with engine workers (e.g. 6P+4E / 6P+8E).
pub(crate) fn shared_behind() -> bool {
    let at = placement();
    at.bound.is_none() && at.slower
}

/// Logical-processor affinity mask for overflow/background cores on hybrid CPUs (e.g. Intel E-cores).
pub(crate) fn overflow_affinity_mask() -> Option<usize> {
    let at = placement();
    at.behind.filter(|&m| m != 0 && at.slower)
}

/// How high a thread may stand. Where there are few processors, the engine's many far above the rest would leave the driver's none.
pub(crate) fn at_most(wish: i32) -> i32 {
    static MOST: OnceLock<Option<i32>> = OnceLock::new();
    let most = *MOST.get_or_init(|| {
        most(std::env::var("LARP_TITLE_PRIORITY_MAX").ok().as_deref(), frame_threads())
    });
    if wish >= THREAD_PRIORITY_TIME_CRITICAL { wish } else { most.map_or(wish, |most| wish.min(most)) }
}

fn most(asked: Option<&str>, processors: usize) -> Option<i32> {
    let asked = asked.map(str::trim);
    if asked.is_some_and(|v| ["off", "none"].iter().any(|o| v.eq_ignore_ascii_case(o))) {
        return None;
    }
    asked.and_then(|v| v.parse::<i32>().ok()).map(|v| v.clamp(-2, 15)).or((processors <= 12).then_some(THREAD_PRIORITY_ABOVE_NORMAL))
}

/// The offset in the program where a thread really begins, if the engine begins it: it does so at one place, with a block whose first word says it.
///
/// # Safety
/// `base`: the program of the build this is for; `own`: what it gives the thread, which has not run yet.
pub(crate) unsafe fn what(base: usize, routine: usize, own: *const c_void) -> Option<usize> {
    const BEGINS: usize = 0x221_5EA0;
    // SAFETY: by contract; what begins there reads the same word.
    (base != 0 && routine == base + BEGINS && !own.is_null()).then(|| unsafe { own.cast::<usize>().read_unaligned() }.wrapping_sub(base))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` cores of a class, with `threads` processors each, from processor `first` on.
    fn cores(class: u8, first: u32, n: u32, threads: u32) -> Vec<(u8, u64)> {
        (0..n).map(|i| (class, ((1u64 << threads) - 1) << (first + i * threads))).collect()
    }

    fn placed(parts: &[Vec<(u8, u64)>], caches: &[(u64, u64)]) -> Placement {
        let cores = parts.concat();
        let all = cores.iter().fold(0, |all, c| all | c.1);
        select(&cores, caches, all, Mode::Auto)
    }

    #[test]
    fn a_12900k_keeps_the_game_on_its_fast_cores() {
        let at = placed(&[cores(1, 0, 8, 2), cores(0, 16, 8, 1)], &[(30, 0xFF_FFFF)]);
        assert_eq!(at, Placement { bound: Some(0xFFFF), recording: None, behind: Some(0xFF_0000), slower: true, ..Default::default() });
        assert_eq!((wider(at, None), wider(at, Some(" ALL ")), wider(at, Some("fast"))), (None, Some(0xFF_FFFF), None));
        // (With its slower ones turned off there is nothing to choose.)
        assert_eq!(placed(&[cores(0, 0, 8, 2)], &[(30, 0xFFFF)]), Placement::default());
        // Restricted from outside to four slow ones and all fast ones.
        assert_eq!(select(&[cores(1, 0, 8, 2), cores(0, 16, 8, 1)].concat(), &[(30, 0xFF_FFFF)], 0xF_FFFF, Mode::Auto).behind, Some(0xF_0000));
    }

    #[test]
    fn too_few_fast_ones_hold_nothing_but_draw_better() {
        // 13600K: six with two each, eight slower.
        let at = placed(&[cores(1, 0, 6, 2), cores(0, 12, 8, 1)], &[(24, 0xF_FFFF)]);
        assert_eq!(at, Placement { bound: None, recording: Some(0xFFF), behind: Some(0xF_F000), slower: true, ..Default::default() });
        assert_eq!(wider(at, Some("all")), None);
        // Four slower ones only.
        assert_eq!(placed(&[cores(1, 0, 6, 2), cores(0, 12, 4, 1)], &[(20, 0xFFFF)]).recording, None);
    }

    #[test]
    fn slow_ones_away_from_the_cache_take_nothing() {
        // Six fast, eight slower beside them, two far off.
        let at = placed(&[cores(2, 0, 6, 2), cores(1, 12, 8, 1), cores(0, 20, 2, 1)], &[(24, 0xF_FFFF)]);
        assert_eq!(at.behind, Some(0xF_F000));
    }

    #[test]
    fn an_amd_of_two_halves_keeps_the_game_on_one() {
        let (low, high) = (0xFFFF_u64, 0xFFFF_0000_u64);
        let both = [cores(0, 0, 16, 2)];
        let of = |a, b| placed(&both, &[(a, low), (b, high)]);
        assert_eq!(of(96, 32), Placement { bound: Some(low as usize), recording: None, behind: Some(high as usize), ..Default::default() });
        assert_eq!(of(32, 96).bound, Some(high as usize));
        assert_eq!(of(32, 32).bound, Some(low as usize));
        assert_eq!(wider(of(96, 32), Some("all")), None, "the other half has a cache of its own");
        // Halves of six: the engine on one, the renderer on the other. One half has nothing to choose.
        for (a, b, first) in [(32, 32, 0xFFF), (96, 32, 0xFFF), (32, 96, 0xFF_F000)] {
            let at = placed(&[cores(0, 0, 12, 2)], &[(a, 0xFFF), (b, 0xFF_F000)]);
            let rest = Some(0xFF_FFFF & !first);
            assert_eq!(at, Placement { bound: Some(first), ours: rest, behind: rest, ..Default::default() });
        }
        assert_eq!(select(&cores(0, 0, 12, 2), &[(32, 0xFFF), (32, 0xFF_F000)], 0xFF_FFFF, Mode::Fast), Placement::default());
        // (Only a part of the first half is the process's.)
        assert_eq!(select(&cores(0, 0, 12, 2), &[(32, 0xFFF), (32, 0xFF_F000)], 0xFF_F003, Mode::Auto).bound, None);
        assert_eq!(placed(&[cores(0, 0, 8, 2)], &[(96, low)]), Placement::default());
    }

    #[test]
    fn nothing_known_binds_nothing() {
        assert_eq!(select(&[], &[], 0xFF, Mode::Auto), Placement::default());
        assert_eq!(placed(&[cores(1, 0, 8, 2), cores(0, 16, 8, 1)], &[]), Placement { bound: Some(0xFFFF), ..Default::default() });
    }

    #[test]
    fn it_can_be_left_out() {
        let (cores, caches) = ([cores(1, 0, 8, 2), cores(0, 16, 8, 1)].concat(), [(30, 0xFF_FFFF)]);
        let of = |mode, behind| wanted(select(&cores, &caches, 0xFF_FFFF, mode), mode, behind);
        let found = of(Mode::Auto, None);
        assert_eq!(of(Mode::Fast, Some("0")), Placement { behind: None, ..found });
        assert_eq!(of(Mode::Free, None), Placement { slower: true, ..Default::default() });
        assert_eq!(of(Mode::Free, Some("1")), Placement { bound: None, ..found });
        assert_eq!(of(Mode::Primary, None), Placement { bound: Some(0x5555), ..found });
        assert_eq!(of(Mode::Title, None), Placement { bound: None, ..found });
    }

    #[test]
    fn it_can_be_said_otherwise() {
        let (amd, intel) = (b"AuthenticAMD", b"GenuineIntel");
        assert_eq!([None, Some(" CCD "), Some("split"), Some("no_lpe"), Some("x")].map(|a| mode(a, amd)), [
            Some(Mode::Auto),
            Some(Mode::Auto),
            Some(Mode::Split),
            Some(Mode::Fast),
            None
        ]);
        assert_eq!([Some("split"), Some("no-lpe"), Some("Free")].map(|a| mode(a, intel)), [Some(Mode::Fast), Some(Mode::NoLpe), Some(Mode::Free)]);
        assert!([amd, intel].contains(&&maker()) || cfg!(not(windows)), "{:?}", maker());
    }

    #[test]
    fn an_amd_of_two_halves_can_be_split() {
        let both = [cores(0, 0, 16, 2)].concat();
        let caches = [(32, 0xFFFF), (32, 0xFFFF_0000)];
        let split = select(&both, &caches, 0xFFFF_FFFF, Mode::Split);
        assert_eq!(split, Placement { bound: Some(0xFFFF), ours: Some(0xFFFF_0000), behind: Some(0xFFFF_0000), ..Default::default() });
        assert_eq!(select(&both, &caches, 0xFFFF_FFFF, Mode::Fast), Placement { bound: Some(0xFFFF), ..Default::default() });
        // Halves of six, of which one may have the larger cache.
        let both = [cores(0, 0, 12, 2)].concat();
        for (caches, first) in [([(32, 0xFFF), (32, 0xFF_F000)], 0xFFF), ([(32, 0xFFF), (96, 0xFF_F000)], 0xFF_F000)] {
            let split = select(&both, &caches, 0xFF_FFFF, Mode::Split);
            assert_eq!((split.bound, split.ours), (Some(first), Some(0xFF_FFFF & !first)));
        }
        // One half has nothing to split.
        assert_eq!(select(&cores(0, 0, 8, 2), &[(96, 0xFFFF)], 0xFFFF, Mode::Split), Placement::default());
    }

    #[test]
    fn the_slowest_can_be_left_out() {
        // Six fast, eight slower beside them, two far off.
        let all = [cores(2, 0, 6, 2), cores(1, 12, 8, 1), cores(0, 20, 2, 1)].concat();
        let of = |mode| select(&all, &[(24, 0xF_FFFF)], 0x3F_FFFF, mode);
        assert_eq!((of(Mode::NoLpe).bound, of(Mode::NoLpe).better, of(Mode::Fast).better), (None, Some(0xF_FFFF), None));
        assert_eq!((of(Mode::Auto).bound, of(Mode::Auto).better), (None, Some(0xF_FFFF)));
    }

    #[test]
    fn a_processor_of_the_consoles_is_a_core_here() {
        assert_eq!(cores_for_each(&cores(0, 0, 12, 2)), None);
        let each = cores_for_each(&cores(0, 0, 16, 2)).unwrap();
        assert_eq!([0, 0b1, 0b1_0010_0000_0000, 1 << 14, 0xFFFF_FFFF].map(|wish| translated(wish, &each)), [None, Some(3), Some(3 << 18 | 3 << 24), None, None]);
    }

    #[test]
    fn the_sound_goes_where_the_renderer_does_unless_it_is_said_otherwise() {
        // Eight cores of two processors each, of which the renderer has the first four.
        let all = cores(0, 0, 8, 2);
        assert_eq!(for_sound(None, None, &all), None);
        assert_eq!(for_sound(None, Some(0xFF), &all), Some(0xFF));
        assert_eq!(for_sound(Some("fast"), Some(0xFF), &all), Some(0xFF));
        assert_eq!(for_sound(Some("primary"), Some(0xFF), &all), Some(0x55));
        assert_eq!(for_sound(Some(" primary "), None, &all), Some(0x5555));
        assert_eq!(for_sound(Some("primary"), None, &[]), None);
        assert_eq!(for_sound(Some("all"), Some(0xFF), &all), None);
    }

    #[test]
    fn those_that_draw_go_before_the_workers() {
        let (normal, above, high, critical) = (THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL);
        assert_eq!(priority_policy(None, true), (above, normal));
        assert_eq!(priority_policy(None, false), (above, above));
        assert_eq!(priority_policy(Some("above"), true), (above, above));
        assert_eq!(priority_policy(Some("highest"), true), (high, high));
        assert_eq!([0, 1, high, critical].map(|wish| rank_with(Some(DRAWS), wish, above, normal)), [above, above, above, critical]);
        assert_eq!([0, 1, high, critical].map(|wish| rank_with(Some(RECORDS), wish, above, normal)), [normal, normal, normal, critical]);
        assert_eq!([0, 1, high, critical].map(|wish| rank_with(Some(RECORDS), wish, high, high)), [high, high, high, critical]);
        assert_eq!([-1, 1, high, critical].map(|wish| rank_with(Some(WORKS), wish, above, normal)), [-1, 1, 0, critical]);
        assert_eq!([-1, 0, high].map(|wish| rank_with(None, wish, above, normal)), [-1, 0, high]);
    }

    #[test]
    fn intel_auto_spreads_recorders_without_narrowing_affinity() {
        for (p, e) in [(8, 8), (8, 16), (6, 8)] {
            let list = [cores(1, 0, p, 2), cores(0, 2 * p, e, 1)].concat();
            let all = (1u64 << (2 * p + e)) - 1;
            let at = select(&list, &[(24, all)], all, Mode::Auto);
            let ideals = frame_ideals(at, &list, Mode::Auto, b"GenuineIntel", None);
            let with = Placement { ideals, ..at };
            assert_eq!(with.frame_preference(), (p == 6).then_some(0xFFF));
            assert_eq!(with.bound, (p == 8).then_some(0xFFFF));
            assert_eq!(ideals & at.behind.unwrap(), 0);
            for i in 0..p {
                assert_eq!(ideal(ideals, i), Some(i * 2));
            }
            assert_eq!(ideal(ideals, p), None);
            assert_eq!(ideal(ideals, u32::MAX), None);
        }
        let parts = [cores(1, 0, 6, 2), cores(0, 12, 8, 1)].concat();
        let at = select(&parts, &[(24, 0xF_FFFF)], 0xF_FFFF, Mode::Auto);
        assert_eq!(frame_ideals(at, &parts, Mode::Auto, b"GenuineIntel", Some("0")), 0);
        assert_eq!(frame_ideals(at, &parts, Mode::Auto, b"AuthenticAMD", None), 0);
        assert_eq!(frame_ideals(at, &parts, Mode::Fast, b"GenuineIntel", None), 0);
    }

    #[test]
    fn job_workers_stay_on_fast_cores_by_default_and_widen_only_when_asked() {
        let hybrid = Placement { bound: Some(0xFFFF), behind: Some(0xF_0000), slower: true, ..Placement::default() };
        assert_eq!(wider(hybrid, None), None);
        assert_eq!(wider(hybrid, Some("")), None);
        assert_eq!(wider(hybrid, Some("auto")), None);
        assert_eq!(wider(hybrid, Some("fast")), None);
        assert_eq!(wider(hybrid, Some("all")), Some(0xF_FFFF));
        assert_eq!(wider(hybrid, Some("1")), Some(0xF_FFFF));
        let dual_ccd = Placement { bound: Some(0xFFFF), behind: Some(0xFFFF_0000), slower: false, ..Placement::default() };
        assert_eq!(wider(dual_ccd, Some("all")), None);
        assert_eq!(overflow_pool_placement(hybrid, None), Some((0xF_FFFF, false)));
        assert_eq!(overflow_pool_placement(hybrid, Some("tiered")), Some((0xF_FFFF, false)));
        assert_eq!(overflow_pool_placement(hybrid, Some("ecore")), Some((0xF_0000, true)));
        assert_eq!(overflow_pool_placement(hybrid, Some("fast")), None);
        assert_eq!(overflow_pool_placement(hybrid, Some("all")), None);
        assert_eq!(overflow_pool_placement(dual_ccd, None), None);
    }

    #[test]
    fn few_processors_hold_priorities_down() {
        assert_eq!([(None, 12), (None, 16), (Some("off"), 8), (Some("0"), 24), (Some("99"), 8), (Some("x"), 8)].map(|(a, n)| most(a, n)), [
            Some(1),
            None,
            None,
            Some(0),
            Some(15),
            Some(1)
        ]);
        assert_eq!(at_most(THREAD_PRIORITY_TIME_CRITICAL), THREAD_PRIORITY_TIME_CRITICAL);
    }

    #[test]
    fn this_pc_takes_it() {
        std::thread::spawn(|| {
            in_front();
            let (cores, _) = topology();
            let mut now = GROUP_AFFINITY::default();
            // SAFETY: the calling thread, and room for the answer.
            assert_ne!(unsafe { GetThreadGroupAffinity(GetCurrentThread(), &mut now) }, 0);
            if !cores.is_empty() && let Some(mask) = placement().bound {
                assert_eq!(now.Mask, mask);
            }
        })
        .join()
        .unwrap();
    }
}
