//! User-mode futex + micro-spin HLE acceleration for anonymous title Win32 events.
//!
//! Hardware `xperf` traces of the game's simulation job scheduler show thousands
//! of `SetEvent` / `WaitForSingleObject` Ring-0 transitions per second across
//! the 14-thread simulation pool (`~450 ms/sec` of kernel CPU time, heavily
//! contending on the Windows global dispatcher lock).
//!
//! Safety architecture (zero fake handles, zero lost signals):
//! - Every `CreateEvent*` returns a real OS kernel event handle.
//! - Anonymous events with default security start in `KERNEL` observation mode
//!   and pass through to the OS while tracking whether every wakeup originates
//!   from HLE `SetEvent`.
//! - If any wakeup occurs without an HLE `SetEvent` (an external/kernel
//!   signaller), or if the handle is ever passed to `WaitForMultipleObjects*`,
//!   `MsgWaitForMultipleObjects*`, `SignalObjectAndWait`, `DuplicateHandle`,
//!   `PulseEvent`, an alertable wait, `ID3D12Fence::SetEventOnCompletion`, or
//!   overlapped `ReadFile`, the slot is permanently demoted to `PINNED_KERNEL`.
//! - After `PROMOTE_TRIPS` clean HLE-only cycles with zero in-flight kernel
//!   operations, the event promotes atomically to `USER_FUTEX`, backed by
//!   `WaitOnAddress` / `WakeByAddressSingle` / `WakeByAddressAll` with a brief
//!   user-mode micro-spin before sleeping.
//! - Demotion transitions `state` to the monotonic terminal sentinel
//!   `STATE_DEMOTED` before waking all `WaitOnAddress` sleepers, mathematically
//!   preventing lost signals or stranded waiters across concurrent demotion.
//!
//! `LARP_USER_EVENTS=0` disables user-mode promotion for clean A/B testing.
//! `LARP_USER_EVENTS_SPIN=<n>` tunes the pre-sleep spin iterations (default 128).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_TIMEOUT, GetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// Win32 handle values are multiples of 4. 256 pages * 1024 slots = 262,144
/// slots covering handle values `0x4..0x100000` with lazy page allocation.
const PAGE_BITS: usize = 10;
const PAGE_LEN: usize = 1 << PAGE_BITS;
const PAGE_MASK: usize = PAGE_LEN - 1;
const PAGE_COUNT: usize = 256;
const MAX_SLOTS: usize = PAGE_COUNT * PAGE_LEN;

const INFINITE: u32 = u32::MAX;
const CREATE_EVENT_MANUAL_RESET: u32 = 0x0000_0001;
const CREATE_EVENT_INITIAL_SET: u32 = 0x0000_0002;

/// Number of clean HLE-only kernel wait completions before promoting to `USER_FUTEX`.
const PROMOTE_TRIPS: u32 = 8;

/// Slot lifecycle modes.
const MODE_UNUSED: u8 = 0;
const MODE_KERNEL: u8 = 1;
const MODE_TRANSITION: u8 = 2;
const MODE_USER_FUTEX: u8 = 3;
const MODE_PINNED_KERNEL: u8 = 4;

/// `slot.state` values in `USER_FUTEX`. `STATE_DEMOTED` is terminal until the
/// slot is freshly promoted again; no `USER_FUTEX` op can overwrite it and
/// `WaitOnAddress(&slot.state, &0, ...)` wakes immediately upon seeing it.
const STATE_UNSIGNALED: u32 = 0;
const STATE_SIGNALED: u32 = 1;
const STATE_DEMOTED: u32 = 2;

#[repr(align(64))]
struct EventSlot {
    /// Underlying Win32 HANDLE (`0` when unused).
    handle: AtomicUsize,
    /// Current lifecycle mode (`MODE_*`).
    mode: AtomicU8,
    /// `0` = auto-reset, `1` = manual-reset.
    manual_reset: AtomicU8,
    /// Futex word: `0` = unsignaled, `1` = signaled, `2` = demoted/closed.
    state: AtomicU32,
    /// Threads currently committed to sleep in `WaitOnAddress`.
    waiters: AtomicU32,
    /// Threads currently executing an OS kernel call in `MODE_KERNEL`.
    kernel_inflight: AtomicU32,
    /// HLE-originated signals observed while in `MODE_KERNEL`.
    user_signals: AtomicU32,
    /// Clean HLE-only wait trips observed while in `MODE_KERNEL`.
    pure_trips: AtomicU32,
}

impl EventSlot {
    const fn new() -> Self {
        Self {
            handle: AtomicUsize::new(0),
            mode: AtomicU8::new(MODE_UNUSED),
            manual_reset: AtomicU8::new(0),
            state: AtomicU32::new(STATE_DEMOTED),
            waiters: AtomicU32::new(0),
            kernel_inflight: AtomicU32::new(0),
            user_signals: AtomicU32::new(0),
            pure_trips: AtomicU32::new(0),
        }
    }
}

struct SlotPage {
    slots: [EventSlot; PAGE_LEN],
}

impl SlotPage {
    fn new_boxed() -> Box<Self> {
        let mut slots = Vec::with_capacity(PAGE_LEN);
        for _ in 0..PAGE_LEN {
            slots.push(EventSlot::new());
        }
        let arr: Box<[EventSlot; PAGE_LEN]> = slots
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!());
        // SAFETY: `SlotPage` is a transparent wrapper around `[EventSlot; PAGE_LEN]`.
        let raw = Box::into_raw(arr).cast::<SlotPage>();
        unsafe { Box::from_raw(raw) }
    }
}

static PAGES: [OnceLock<Box<SlotPage>>; PAGE_COUNT] = [const { OnceLock::new() }; PAGE_COUNT];

static PROMOTED_COUNT: AtomicU64 = AtomicU64::new(0);
static DEMOTED_COUNT: AtomicU64 = AtomicU64::new(0);
static FAST_SETS: AtomicU64 = AtomicU64::new(0);
static FAST_WAITS: AtomicU64 = AtomicU64::new(0);
static FAST_WAKE_SYSCALLS: AtomicU64 = AtomicU64::new(0);

type WaitOnAddressFn = unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;
type WakeByAddressFn = unsafe extern "system" fn(*const c_void);

struct SynchApi {
    wait: WaitOnAddressFn,
    wake_single: WakeByAddressFn,
    wake_all: WakeByAddressFn,
}

fn synch_api() -> Option<&'static SynchApi> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    static API: OnceLock<Option<SynchApi>> = OnceLock::new();
    API.get_or_init(|| {
        let name = windows::core::w!("api-ms-win-core-synch-l1-2-0.dll");
        // SAFETY: NUL-terminated system API-set library and export names.
        unsafe {
            let mut module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                module = LoadLibraryW(name.as_ptr());
            }
            if module.is_null() {
                return None;
            }
            type Proc = unsafe extern "system" fn() -> isize;
            let wait = GetProcAddress(module, c"WaitOnAddress".as_ptr().cast())?;
            let wake_single = GetProcAddress(module, c"WakeByAddressSingle".as_ptr().cast())?;
            let wake_all = GetProcAddress(module, c"WakeByAddressAll".as_ptr().cast())?;
            Some(SynchApi {
                wait: std::mem::transmute::<Proc, WaitOnAddressFn>(wait),
                wake_single: std::mem::transmute::<Proc, WakeByAddressFn>(wake_single),
                wake_all: std::mem::transmute::<Proc, WakeByAddressFn>(wake_all),
            })
        }
    })
    .as_ref()
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env_on = !std::env::var("LARP_USER_EVENTS").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
        });
        let api_ok = synch_api().is_some();
        let on = env_on && api_ok;
        tracing::info!(
            enabled = on,
            env_on,
            api_ok,
            spin = spin_iters(),
            "hle events: user-mode futex acceleration initialized (LARP_USER_EVENTS=0 disables)"
        );
        on
    })
}

#[inline]
fn spin_iters() -> u32 {
    static SPIN: OnceLock<u32> = OnceLock::new();
    *SPIN.get_or_init(|| {
        std::env::var("LARP_USER_EVENTS_SPIN")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map(|v| v.min(4096))
            .unwrap_or(128)
    })
}

#[inline]
fn slot_index(handle: usize) -> Option<usize> {
    if handle == 0 || (handle & 3) != 0 {
        return None;
    }
    let idx = handle >> 2;
    (idx < MAX_SLOTS).then_some(idx)
}

#[inline]
fn get_slot(handle: usize) -> Option<&'static EventSlot> {
    let idx = slot_index(handle)?;
    let page = PAGES[idx >> PAGE_BITS].get()?;
    Some(&page.slots[idx & PAGE_MASK])
}

#[inline]
fn get_or_alloc_slot(handle: usize) -> Option<&'static EventSlot> {
    let idx = slot_index(handle)?;
    let page = PAGES[idx >> PAGE_BITS].get_or_init(SlotPage::new_boxed);
    Some(&page.slots[idx & PAGE_MASK])
}

#[inline]
fn os_set_event(h: *mut c_void) -> i32 {
    host!("kernel32.dll", "SetEvent": extern "system" fn(*mut c_void) -> i32)(h)
}

#[inline]
fn os_reset_event(h: *mut c_void) -> i32 {
    host!("kernel32.dll", "ResetEvent": extern "system" fn(*mut c_void) -> i32)(h)
}

#[inline]
fn os_pulse_event(h: *mut c_void) -> i32 {
    host!("kernel32.dll", "PulseEvent": extern "system" fn(*mut c_void) -> i32)(h)
}

#[inline]
fn os_wait_single_ex(h: *mut c_void, ms: u32, alertable: i32) -> u32 {
    host!("kernel32.dll", "WaitForSingleObjectEx": extern "system" fn(*mut c_void, u32, i32) -> u32)(
        h, ms, alertable,
    )
}

#[inline]
fn os_wait_multiple_ex(count: u32, handles: *const *mut c_void, wait_all: i32, ms: u32, alertable: i32) -> u32 {
    host!(
        "kernel32.dll",
        "WaitForMultipleObjectsEx": extern "system" fn(u32, *const *mut c_void, i32, u32, i32) -> u32
    )(count, handles, wait_all, ms, alertable)
}

#[inline]
fn os_signal_and_wait(to_signal: *mut c_void, to_wait: *mut c_void, ms: u32, alertable: i32) -> u32 {
    host!(
        "kernel32.dll",
        "SignalObjectAndWait": extern "system" fn(*mut c_void, *mut c_void, u32, i32) -> u32
    )(to_signal, to_wait, ms, alertable)
}

#[inline]
fn os_close_handle(h: *mut c_void) -> i32 {
    host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32)(h)
}

#[inline]
fn wake_single(addr: &AtomicU32) {
    if let Some(api) = synch_api() {
        FAST_WAKE_SYSCALLS.fetch_add(1, Relaxed);
        // SAFETY: `addr` lives in a static `SlotPage` for the process lifetime.
        unsafe { (api.wake_single)((&raw const *addr).cast()) };
    }
}

#[inline]
fn wake_all(addr: &AtomicU32) {
    if let Some(api) = synch_api() {
        FAST_WAKE_SYSCALLS.fetch_add(1, Relaxed);
        // SAFETY: `addr` lives in a static `SlotPage` for the process lifetime.
        unsafe { (api.wake_all)((&raw const *addr).cast()) };
    }
}

#[inline]
fn wait_address(addr: &AtomicU32, expected: u32, timeout_ms: u32) -> bool {
    let Some(api) = synch_api() else {
        return false;
    };
    // SAFETY: `addr` and `&expected` are valid 4-byte aligned pointers.
    unsafe { (api.wait)((&raw const *addr).cast(), (&raw const expected).cast(), 4, timeout_ms) != 0 }
}

/// Registers a freshly created anonymous OS event handle in `MODE_KERNEL`.
fn register_anonymous_event(handle: *mut c_void, manual_reset: bool, initial_state: bool) {
    if handle.is_null() || !enabled() {
        return;
    }
    let h = handle as usize;
    let Some(slot) = get_or_alloc_slot(h) else {
        return;
    };
    // If a handle was closed outside our HLE CloseHandle hook and recycled by
    // the OS, cleanly clear any stale slot metadata first.
    loop {
        let mode = slot.mode.load(Acquire);
        if mode == MODE_TRANSITION {
            std::hint::spin_loop();
            continue;
        }
        if slot
            .mode
            .compare_exchange(mode, MODE_TRANSITION, SeqCst, Acquire)
            .is_ok()
        {
            if mode == MODE_USER_FUTEX {
                slot.state.store(STATE_DEMOTED, SeqCst);
                wake_all(&slot.state);
            }
            slot.manual_reset.store(u8::from(manual_reset), Relaxed);
            slot.state.store(STATE_DEMOTED, Relaxed);
            slot.waiters.store(0, Relaxed);
            slot.user_signals.store(u32::from(initial_state), Relaxed);
            slot.pure_trips.store(0, Relaxed);
            slot.handle.store(h, Release);
            slot.mode.store(MODE_KERNEL, SeqCst);
            return;
        }
    }
}

/// Permanently demotes `handle` (if tracked) to `MODE_PINNED_KERNEL`, moving
/// any pending user-mode signal into the real OS event and waking all
/// `WaitOnAddress` sleepers so they resume on OS `WaitForSingleObjectEx`.
pub fn pin_kernel(handle: usize) {
    let Some(slot) = get_slot(handle) else {
        return;
    };
    loop {
        if slot.handle.load(Acquire) != handle {
            return;
        }
        match slot.mode.load(Acquire) {
            MODE_UNUSED | MODE_PINNED_KERNEL => return,
            MODE_TRANSITION => {
                std::hint::spin_loop();
            }
            MODE_KERNEL => {
                if slot
                    .mode
                    .compare_exchange(MODE_KERNEL, MODE_PINNED_KERNEL, SeqCst, Acquire)
                    .is_ok()
                {
                    DEMOTED_COUNT.fetch_add(1, Relaxed);
                    return;
                }
            }
            MODE_USER_FUTEX => {
                if slot
                    .mode
                    .compare_exchange(MODE_USER_FUTEX, MODE_TRANSITION, SeqCst, Acquire)
                    .is_ok()
                {
                    // Re-verify handle identity now that we own the transition.
                    if slot.handle.load(Acquire) == handle {
                        // Move state atomically to monotonic terminal STATE_DEMOTED:
                        // no USER_FUTEX op can overwrite STATE_DEMOTED, and any
                        // waiter calling WaitOnAddress(&state, &0) wakes at once.
                        let was_sig = slot.state.swap(STATE_DEMOTED, SeqCst) == STATE_SIGNALED;
                        if was_sig {
                            let _ = os_set_event(handle as *mut c_void);
                        }
                        slot.mode.store(MODE_PINNED_KERNEL, SeqCst);
                        wake_all(&slot.state);
                        DEMOTED_COUNT.fetch_add(1, Relaxed);
                    } else {
                        slot.mode.store(MODE_UNUSED, SeqCst);
                        wake_all(&slot.state);
                    }
                    return;
                }
            }
            _ => return,
        }
    }
}

/// Attempts to promote a hot HLE-only `MODE_KERNEL` slot to `MODE_USER_FUTEX`.
#[cold]
fn try_promote(slot: &'static EventSlot, handle: usize) {
    if slot
        .mode
        .compare_exchange(MODE_KERNEL, MODE_TRANSITION, SeqCst, Acquire)
        .is_err()
    {
        return;
    }
    if slot.handle.load(Acquire) != handle {
        slot.mode.store(MODE_UNUSED, SeqCst);
        return;
    }
    // Dekker check: every MODE_KERNEL caller increments `kernel_inflight`
    // (SeqCst) BEFORE checking `mode == MODE_KERNEL`. Seeing 0 here proves
    // zero threads are inside OS SetEvent / ResetEvent / WaitForSingleObjectEx.
    if slot.kernel_inflight.load(SeqCst) != 0 {
        slot.mode.store(MODE_KERNEL, Release);
        return;
    }
    // Drain the OS event's current signaled state into `slot.state`.
    let was_sig = os_wait_single_ex(handle as *mut c_void, 0, 0) == WAIT_OBJECT_0;
    if was_sig && slot.manual_reset.load(Relaxed) != 0 {
        let _ = os_reset_event(handle as *mut c_void);
    }
    slot.waiters.store(0, Relaxed);
    slot.state
        .store(if was_sig { STATE_SIGNALED } else { STATE_UNSIGNALED }, Release);
    slot.mode.store(MODE_USER_FUTEX, SeqCst);

    let n = PROMOTED_COUNT.fetch_add(1, Relaxed) + 1;
    if n == 1 || (n >= 16 && n.is_power_of_two()) {
        tracing::info!(
            promoted = n,
            demoted = DEMOTED_COUNT.load(Relaxed),
            fast_sets = FAST_SETS.load(Relaxed),
            fast_waits = FAST_WAITS.load(Relaxed),
            wake_syscalls = FAST_WAKE_SYSCALLS.load(Relaxed),
            "hle events: promoted anonymous event(s) to user-mode futex"
        );
    }
}

/// Logs periodic runtime proof of fast-path execution without log spam.
#[inline]
fn note_fast_wait() {
    let n = FAST_WAITS.fetch_add(1, Relaxed) + 1;
    if n == 100_000 || (n >= 1_000_000 && n % 1_000_000 == 0) {
        tracing::info!(
            promoted = PROMOTED_COUNT.load(Relaxed),
            demoted = DEMOTED_COUNT.load(Relaxed),
            fast_sets = FAST_SETS.load(Relaxed),
            fast_waits = n,
            wake_syscalls = FAST_WAKE_SYSCALLS.load(Relaxed),
            "hle events: user-mode futex heartbeat"
        );
    }
}

/// `USER_FUTEX` fast path for `SetEvent`. Returns `Some(1)` if handled in user
/// mode, or `None` if the slot was concurrently demoted/closed and must re-dispatch.
#[inline]
fn user_set_event(slot: &'static EventSlot) -> Option<i32> {
    match slot
        .state
        .compare_exchange(STATE_UNSIGNALED, STATE_SIGNALED, SeqCst, Acquire)
    {
        Ok(_) => {
            FAST_SETS.fetch_add(1, Relaxed);
            // Dekker pair with waiter's `waiters.fetch_add(1, SeqCst)` + `state.load(SeqCst)`.
            if slot.waiters.load(SeqCst) > 0 {
                if slot.manual_reset.load(Relaxed) != 0 {
                    wake_all(&slot.state);
                } else {
                    wake_single(&slot.state);
                }
            }
            Some(1)
        }
        Err(STATE_SIGNALED) => {
            FAST_SETS.fetch_add(1, Relaxed);
            // Already signaled; wake if a waiter is somehow still registered.
            if slot.waiters.load(SeqCst) > 0 {
                if slot.manual_reset.load(Relaxed) != 0 {
                    wake_all(&slot.state);
                } else {
                    wake_single(&slot.state);
                }
            }
            Some(1)
        }
        Err(_) => None, // STATE_DEMOTED: slot left USER_FUTEX
    }
}

/// `USER_FUTEX` fast path for `ResetEvent`.
#[inline]
fn user_reset_event(slot: &'static EventSlot) -> Option<i32> {
    match slot
        .state
        .compare_exchange(STATE_SIGNALED, STATE_UNSIGNALED, SeqCst, Acquire)
    {
        Ok(_) | Err(STATE_UNSIGNALED) => Some(1),
        Err(_) => None, // STATE_DEMOTED
    }
}

/// Attempts one non-blocking acquire of `slot` in `USER_FUTEX`.
/// Returns `Ok(true)` if signaled, `Ok(false)` if unsignaled, `Err(())` if demoted.
#[inline]
fn try_acquire_user(slot: &'static EventSlot, manual: bool) -> Result<bool, ()> {
    if manual {
        match slot.state.load(Acquire) {
            STATE_SIGNALED => Ok(true),
            STATE_UNSIGNALED => Ok(false),
            _ => Err(()),
        }
    } else {
        match slot
            .state
            .compare_exchange(STATE_SIGNALED, STATE_UNSIGNALED, SeqCst, Acquire)
        {
            Ok(_) => Ok(true),
            Err(STATE_UNSIGNALED) => Ok(false),
            Err(_) => Err(()),
        }
    }
}

/// `USER_FUTEX` fast path for `WaitForSingleObject(Ex)` (non-alertable).
/// Returns `Some(wait_result)` if completed in user mode, or `None` if demoted
/// (with `remaining_ms` updated for the OS fallback).
fn user_wait_single(slot: &'static EventSlot, remaining_ms: &mut u32) -> Option<u32> {
    let manual = slot.manual_reset.load(Relaxed) != 0;

    // 1. Immediate lock-free try.
    match try_acquire_user(slot, manual) {
        Ok(true) => {
            note_fast_wait();
            return Some(WAIT_OBJECT_0);
        }
        Err(()) => return None,
        Ok(false) => {}
    }

    if *remaining_ms == 0 {
        note_fast_wait();
        return Some(WAIT_TIMEOUT);
    }

    // 2. Short user-mode micro-spin to catch back-to-back micro-jobs without
    //    touching the kernel on either waiter or signaller.
    let spins = spin_iters();
    for _ in 0..spins {
        std::hint::spin_loop();
        let s = slot.state.load(Relaxed);
        if s == STATE_UNSIGNALED {
            continue;
        }
        match try_acquire_user(slot, manual) {
            Ok(true) => {
                note_fast_wait();
                return Some(WAIT_OBJECT_0);
            }
            Err(()) => return None,
            Ok(false) => {}
        }
    }

    // 3. Sleep on `slot.state` via `WaitOnAddress`.
    let deadline = (*remaining_ms != INFINITE)
        .then(|| Instant::now() + Duration::from_millis(u64::from(*remaining_ms)));

    loop {
        let wait_ms = match deadline {
            None => INFINITE,
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    *remaining_ms = 0;
                    note_fast_wait();
                    return Some(WAIT_TIMEOUT);
                }
                let rem = (dl - now).as_millis().min(u128::from(INFINITE - 1)) as u32;
                rem.max(1)
            }
        };

        // Dekker publish: increment `waiters` (SeqCst) BEFORE rechecking `state`.
        slot.waiters.fetch_add(1, SeqCst);
        let acquired = try_acquire_user(slot, manual);
        match acquired {
            Ok(true) => {
                slot.waiters.fetch_sub(1, Release);
                note_fast_wait();
                return Some(WAIT_OBJECT_0);
            }
            Err(()) => {
                slot.waiters.fetch_sub(1, Release);
                if let Some(dl) = deadline {
                    *remaining_ms = dl
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(u128::from(INFINITE - 1)) as u32;
                }
                return None;
            }
            Ok(false) => {}
        }

        let woke = wait_address(&slot.state, STATE_UNSIGNALED, wait_ms);
        slot.waiters.fetch_sub(1, Release);

        match try_acquire_user(slot, manual) {
            Ok(true) => {
                note_fast_wait();
                return Some(WAIT_OBJECT_0);
            }
            Err(()) => {
                if let Some(dl) = deadline {
                    *remaining_ms = dl
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(u128::from(INFINITE - 1)) as u32;
                }
                return None;
            }
            Ok(false) => {
                // SAFETY: plain query of thread's last error.
                if !woke && unsafe { GetLastError() } == ERROR_TIMEOUT {
                    if let Some(dl) = deadline
                        && Instant::now() >= dl
                    {
                        *remaining_ms = 0;
                        note_fast_wait();
                        return Some(WAIT_TIMEOUT);
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Exported Win32 Synchronization & Handle APIs
// ---------------------------------------------------------------------------

pub extern "system" fn CreateEventW(
    attrs: *const c_void,
    manual_reset: i32,
    initial_state: i32,
    name: *const u16,
) -> *mut c_void {
    let h = host!(
        "kernel32.dll",
        "CreateEventW": extern "system" fn(*const c_void, i32, i32, *const u16) -> *mut c_void
    )(attrs, manual_reset, initial_state, name);
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(h, manual_reset != 0, initial_state != 0);
    }
    h
}

pub extern "system" fn CreateEventA(
    attrs: *const c_void,
    manual_reset: i32,
    initial_state: i32,
    name: *const u8,
) -> *mut c_void {
    let h = host!(
        "kernel32.dll",
        "CreateEventA": extern "system" fn(*const c_void, i32, i32, *const u8) -> *mut c_void
    )(attrs, manual_reset, initial_state, name);
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(h, manual_reset != 0, initial_state != 0);
    }
    h
}

pub extern "system" fn CreateEventExW(
    attrs: *const c_void,
    name: *const u16,
    flags: u32,
    access: u32,
) -> *mut c_void {
    let h = host!(
        "kernel32.dll",
        "CreateEventExW": extern "system" fn(*const c_void, *const u16, u32, u32) -> *mut c_void
    )(attrs, name, flags, access);
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(
            h,
            flags & CREATE_EVENT_MANUAL_RESET != 0,
            flags & CREATE_EVENT_INITIAL_SET != 0,
        );
    }
    h
}

pub extern "system" fn CreateEventExA(
    attrs: *const c_void,
    name: *const u8,
    flags: u32,
    access: u32,
) -> *mut c_void {
    let h = host!(
        "kernel32.dll",
        "CreateEventExA": extern "system" fn(*const c_void, *const u8, u32, u32) -> *mut c_void
    )(attrs, name, flags, access);
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(
            h,
            flags & CREATE_EVENT_MANUAL_RESET != 0,
            flags & CREATE_EVENT_INITIAL_SET != 0,
        );
    }
    h
}

pub extern "system" fn SetEvent(event: *mut c_void) -> i32 {
    let h = event as usize;
    let Some(slot) = get_slot(h) else {
        return os_set_event(event);
    };
    loop {
        if slot.handle.load(Acquire) != h {
            return os_set_event(event);
        }
        match slot.mode.load(Acquire) {
            MODE_USER_FUTEX => {
                if let Some(res) = user_set_event(slot) {
                    return res;
                }
            }
            MODE_KERNEL => {
                slot.kernel_inflight.fetch_add(1, SeqCst);
                if slot.mode.load(SeqCst) != MODE_KERNEL || slot.handle.load(Acquire) != h {
                    slot.kernel_inflight.fetch_sub(1, Release);
                    continue;
                }
                // Publish user signal BEFORE OS SetEvent so a waking waiter always observes it.
                slot.user_signals.fetch_add(1, Release);
                let res = os_set_event(event);
                slot.kernel_inflight.fetch_sub(1, Release);
                return res;
            }
            MODE_TRANSITION => std::hint::spin_loop(),
            _ => return os_set_event(event),
        }
    }
}

pub extern "system" fn ResetEvent(event: *mut c_void) -> i32 {
    let h = event as usize;
    let Some(slot) = get_slot(h) else {
        return os_reset_event(event);
    };
    loop {
        if slot.handle.load(Acquire) != h {
            return os_reset_event(event);
        }
        match slot.mode.load(Acquire) {
            MODE_USER_FUTEX => {
                if let Some(res) = user_reset_event(slot) {
                    return res;
                }
            }
            MODE_KERNEL => {
                slot.kernel_inflight.fetch_add(1, SeqCst);
                if slot.mode.load(SeqCst) != MODE_KERNEL || slot.handle.load(Acquire) != h {
                    slot.kernel_inflight.fetch_sub(1, Release);
                    continue;
                }
                let res = os_reset_event(event);
                slot.user_signals.store(0, Release);
                slot.kernel_inflight.fetch_sub(1, Release);
                return res;
            }
            MODE_TRANSITION => std::hint::spin_loop(),
            _ => return os_reset_event(event),
        }
    }
}

pub extern "system" fn PulseEvent(event: *mut c_void) -> i32 {
    pin_kernel(event as usize);
    os_pulse_event(event)
}

pub extern "system" fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32 {
    WaitForSingleObjectEx(handle, ms, 0)
}

pub extern "system" fn WaitForSingleObjectEx(handle: *mut c_void, mut ms: u32, alertable: i32) -> u32 {
    let h = handle as usize;
    let Some(slot) = get_slot(h) else {
        return os_wait_single_ex(handle, ms, alertable);
    };
    if alertable != 0 {
        pin_kernel(h);
        return os_wait_single_ex(handle, ms, alertable);
    }
    loop {
        if slot.handle.load(Acquire) != h {
            return os_wait_single_ex(handle, ms, 0);
        }
        match slot.mode.load(Acquire) {
            MODE_USER_FUTEX => {
                if let Some(res) = user_wait_single(slot, &mut ms) {
                    return res;
                }
            }
            MODE_KERNEL => {
                slot.kernel_inflight.fetch_add(1, SeqCst);
                if slot.mode.load(SeqCst) != MODE_KERNEL || slot.handle.load(Acquire) != h {
                    slot.kernel_inflight.fetch_sub(1, Release);
                    continue;
                }
                let res = os_wait_single_ex(handle, ms, 0);
                let mut should_promote = false;
                if res == WAIT_OBJECT_0 {
                    let manual = slot.manual_reset.load(Relaxed) != 0;
                    let saw_user = if manual {
                        slot.user_signals.load(Acquire) > 0
                    } else {
                        // Consume one HLE-recorded signal token if present.
                        slot.user_signals
                            .fetch_update(AcqRel, Acquire, |v| v.checked_sub(1))
                            .is_ok()
                    };
                    if !saw_user {
                        // Signaled externally without passing through HLE SetEvent!
                        // Permanently pin this event to the OS kernel.
                        let _ = slot.mode.compare_exchange(
                            MODE_KERNEL,
                            MODE_PINNED_KERNEL,
                            SeqCst,
                            Relaxed,
                        );
                        DEMOTED_COUNT.fetch_add(1, Relaxed);
                    } else {
                        let trips = slot.pure_trips.fetch_add(1, Relaxed) + 1;
                        if trips >= PROMOTE_TRIPS {
                            should_promote = true;
                        }
                    }
                }
                slot.kernel_inflight.fetch_sub(1, Release);
                if should_promote {
                    try_promote(slot, h);
                }
                return res;
            }
            MODE_TRANSITION => std::hint::spin_loop(),
            _ => return os_wait_single_ex(handle, ms, 0),
        }
    }
}

pub extern "system" fn WaitForMultipleObjects(
    count: u32,
    handles: *const *mut c_void,
    wait_all: i32,
    ms: u32,
) -> u32 {
    WaitForMultipleObjectsEx(count, handles, wait_all, ms, 0)
}

pub extern "system" fn WaitForMultipleObjectsEx(
    count: u32,
    handles: *const *mut c_void,
    wait_all: i32,
    ms: u32,
    alertable: i32,
) -> u32 {
    if !handles.is_null() && count > 0 && count <= 64 {
        // SAFETY: title passed an array of `count` handles (MAXIMUM_WAIT_OBJECTS = 64).
        let slice = unsafe { std::slice::from_raw_parts(handles, count as usize) };
        for &h in slice {
            pin_kernel(h as usize);
        }
    }
    os_wait_multiple_ex(count, handles, wait_all, ms, alertable)
}

pub extern "system" fn SignalObjectAndWait(
    to_signal: *mut c_void,
    to_wait: *mut c_void,
    ms: u32,
    alertable: i32,
) -> u32 {
    pin_kernel(to_signal as usize);
    pin_kernel(to_wait as usize);
    os_signal_and_wait(to_signal, to_wait, ms, alertable)
}

pub extern "system" fn DuplicateHandle(
    src_proc: *mut c_void,
    src_handle: *mut c_void,
    dst_proc: *mut c_void,
    dst_handle: *mut *mut c_void,
    access: u32,
    inherit: i32,
    options: u32,
) -> i32 {
    pin_kernel(src_handle as usize);
    host!(
        "kernel32.dll",
        "DuplicateHandle": extern "system" fn(
            *mut c_void, *mut c_void, *mut c_void, *mut *mut c_void, u32, i32, u32
        ) -> i32
    )(src_proc, src_handle, dst_proc, dst_handle, access, inherit, options)
}

pub extern "system" fn CloseHandle(handle: *mut c_void) -> i32 {
    let h = handle as usize;
    if let Some(slot) = get_slot(h)
        && slot.handle.load(Acquire) == h
    {
        loop {
            if slot.handle.load(Acquire) != h {
                break;
            }
            let mode = slot.mode.load(Acquire);
            if mode == MODE_UNUSED {
                break;
            }
            if mode == MODE_TRANSITION {
                std::hint::spin_loop();
                continue;
            }
            if slot
                .mode
                .compare_exchange(mode, MODE_TRANSITION, SeqCst, Acquire)
                .is_ok()
            {
                if slot.handle.load(Acquire) == h {
                    slot.state.store(STATE_DEMOTED, SeqCst);
                    slot.handle.store(0, SeqCst);
                    slot.mode.store(MODE_UNUSED, SeqCst);
                    if mode == MODE_USER_FUTEX {
                        wake_all(&slot.state);
                    }
                } else {
                    slot.mode.store(MODE_UNUSED, SeqCst);
                }
                break;
            }
        }
    }
    os_close_handle(handle)
}

pub extern "system" fn MsgWaitForMultipleObjects(
    count: u32,
    handles: *const *mut c_void,
    wait_all: i32,
    ms: u32,
    wake_mask: u32,
) -> u32 {
    if !handles.is_null() && count > 0 && count <= 64 {
        // SAFETY: caller passed `count` handles.
        let slice = unsafe { std::slice::from_raw_parts(handles, count as usize) };
        for &h in slice {
            pin_kernel(h as usize);
        }
    }
    host!(
        "user32.dll",
        "MsgWaitForMultipleObjects": extern "system" fn(u32, *const *mut c_void, i32, u32, u32) -> u32
    )(count, handles, wait_all, ms, wake_mask)
}

pub extern "system" fn MsgWaitForMultipleObjectsEx(
    count: u32,
    handles: *const *mut c_void,
    ms: u32,
    wake_mask: u32,
    flags: u32,
) -> u32 {
    if !handles.is_null() && count > 0 && count <= 64 {
        // SAFETY: caller passed `count` handles.
        let slice = unsafe { std::slice::from_raw_parts(handles, count as usize) };
        for &h in slice {
            pin_kernel(h as usize);
        }
    }
    host!(
        "user32.dll",
        "MsgWaitForMultipleObjectsEx": extern "system" fn(u32, *const *mut c_void, u32, u32, u32) -> u32
    )(count, handles, ms, wake_mask, flags)
}

pub(crate) fn module() -> HleModule {
    // Register kernel-pin callback with D3D12 fences before title code starts.
    larp_gpu::fence::on_event_handle(pin_kernel);
    HleModule {
        name: "events",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-synch-*",
            "api-ms-win-core-handle-*",
        ],
        exports: vec![
            hle_export!(CreateEventW),
            hle_export!(CreateEventA),
            hle_export!(CreateEventExW),
            hle_export!(CreateEventExA),
            hle_export!(SetEvent),
            hle_export!(ResetEvent),
            hle_export!(PulseEvent),
            hle_export!(WaitForSingleObject),
            hle_export!(WaitForSingleObjectEx),
            hle_export!(WaitForMultipleObjects),
            hle_export!(WaitForMultipleObjectsEx),
            hle_export!(SignalObjectAndWait),
            hle_export!(DuplicateHandle),
            hle_export!(CloseHandle),
        ],
    }
}

pub(crate) fn user32_module() -> HleModule {
    HleModule {
        name: "events-user32",
        dlls: &["user32.dll", "ext-ms-win-ntuser-synch-*"],
        exports: vec![
            hle_export!(MsgWaitForMultipleObjects),
            hle_export!(MsgWaitForMultipleObjectsEx),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn auto_reset_promotes_and_handles_ping_pong_and_timeout() {
        let ev = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        assert!(!ev.is_null());

        // Timeout on unsignaled kernel event.
        assert_eq!(WaitForSingleObject(ev, 0), WAIT_TIMEOUT);

        // Drive past PROMOTE_TRIPS to enter USER_FUTEX.
        for _ in 0..(PROMOTE_TRIPS + 4) {
            assert_eq!(SetEvent(ev), 1);
            assert_eq!(WaitForSingleObject(ev, 1000), WAIT_OBJECT_0);
        }
        let slot = get_slot(ev as usize).expect("tracked slot");
        assert_eq!(slot.mode.load(Acquire), MODE_USER_FUTEX);

        // Unsignaled timeout in USER_FUTEX.
        assert_eq!(WaitForSingleObject(ev, 0), WAIT_TIMEOUT);
        assert_eq!(WaitForSingleObject(ev, 5), WAIT_TIMEOUT);

        // Cross-thread ping-pong in USER_FUTEX.
        let ev_raw = ev as usize;
        let t = std::thread::spawn(move || {
            for _ in 0..200 {
                assert_eq!(WaitForSingleObject(ev_raw as *mut c_void, 5000), WAIT_OBJECT_0);
            }
        });
        for _ in 0..200 {
            while slot.state.load(Acquire) != STATE_UNSIGNALED {
                std::thread::yield_now();
            }
            assert_eq!(SetEvent(ev), 1);
        }
        t.join().unwrap();

        assert_eq!(CloseHandle(ev), 1);
        assert_eq!(slot.mode.load(Acquire), MODE_UNUSED);
        assert_eq!(slot.handle.load(Acquire), 0);
    }

    #[test]
    fn manual_reset_promotes_wakes_all_and_resets() {
        let ev = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        assert!(!ev.is_null());

        for _ in 0..(PROMOTE_TRIPS + 2) {
            assert_eq!(SetEvent(ev), 1);
            assert_eq!(WaitForSingleObject(ev, 1000), WAIT_OBJECT_0);
            assert_eq!(ResetEvent(ev), 1);
        }
        let slot = get_slot(ev as usize).expect("tracked slot");
        assert_eq!(slot.mode.load(Acquire), MODE_USER_FUTEX);

        let barrier = Arc::new(Barrier::new(5));
        let ev_raw = ev as usize;
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let b = barrier.clone();
                std::thread::spawn(move || {
                    b.wait();
                    assert_eq!(WaitForSingleObject(ev_raw as *mut c_void, 5000), WAIT_OBJECT_0);
                })
            })
            .collect();
        barrier.wait();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(SetEvent(ev), 1);
        for t in threads {
            t.join().unwrap();
        }
        // Still signaled until ResetEvent.
        assert_eq!(WaitForSingleObject(ev, 0), WAIT_OBJECT_0);
        assert_eq!(ResetEvent(ev), 1);
        assert_eq!(WaitForSingleObject(ev, 0), WAIT_TIMEOUT);
        assert_eq!(CloseHandle(ev), 1);
    }

    #[test]
    fn external_os_signal_pins_event_to_kernel_forever() {
        let ev = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        assert!(!ev.is_null());
        let slot = get_slot(ev as usize).expect("tracked slot");

        // Signal directly via OS, bypassing HLE SetEvent.
        assert_eq!(os_set_event(ev), 1);
        assert_eq!(WaitForSingleObject(ev, 1000), WAIT_OBJECT_0);
        assert_eq!(slot.mode.load(Acquire), MODE_PINNED_KERNEL);

        // Subsequent HLE trips must never promote it.
        for _ in 0..(PROMOTE_TRIPS + 4) {
            assert_eq!(SetEvent(ev), 1);
            assert_eq!(WaitForSingleObject(ev, 1000), WAIT_OBJECT_0);
        }
        assert_eq!(slot.mode.load(Acquire), MODE_PINNED_KERNEL);
        assert_eq!(CloseHandle(ev), 1);
    }

    #[test]
    fn demotion_wakes_sleeping_futex_waiter_and_preserves_signal() {
        let ev = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        assert!(!ev.is_null());
        for _ in 0..(PROMOTE_TRIPS + 2) {
            assert_eq!(SetEvent(ev), 1);
            assert_eq!(WaitForSingleObject(ev, 1000), WAIT_OBJECT_0);
        }
        let slot = get_slot(ev as usize).expect("tracked slot");
        assert_eq!(slot.mode.load(Acquire), MODE_USER_FUTEX);

        // Park a thread sleeping inside WaitOnAddress.
        let ev_raw = ev as usize;
        let waiter = std::thread::spawn(move || WaitForSingleObject(ev_raw as *mut c_void, 5000));
        while slot.waiters.load(Acquire) == 0 {
            std::thread::yield_now();
        }

        // Demote via WaitForMultipleObjects / pin_kernel, then signal via raw OS SetEvent.
        pin_kernel(ev_raw);
        assert_eq!(slot.mode.load(Acquire), MODE_PINNED_KERNEL);
        assert_eq!(os_set_event(ev), 1);
        assert_eq!(waiter.join().unwrap(), WAIT_OBJECT_0);

        // Also test demotion while signaled transfers state into the OS event.
        let ev2 = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        for _ in 0..(PROMOTE_TRIPS + 2) {
            assert_eq!(SetEvent(ev2), 1);
            assert_eq!(WaitForSingleObject(ev2, 1000), WAIT_OBJECT_0);
        }
        assert_eq!(SetEvent(ev2), 1);
        pin_kernel(ev2 as usize);
        assert_eq!(os_wait_single_ex(ev2, 0, 0), WAIT_OBJECT_0);

        assert_eq!(CloseHandle(ev), 1);
        assert_eq!(CloseHandle(ev2), 1);
    }
}
