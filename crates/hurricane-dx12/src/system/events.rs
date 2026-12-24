//! User-mode futex + micro-spin acceleration for anonymous Win32 events.
//!
//! Replaces Ring-0 `SetEvent` / `WaitForSingleObject(Ex)` transitions on hot
//! anonymous title events with a lock-free 2-tier state machine:
//! - Every `CreateEvent*` returns a real OS kernel event handle.
//! - Anonymous events with default security begin in `MODE_KERNEL` observation
//!   mode; after `PROMOTE_TRIPS` clean HLE-only trips with zero in-flight OS
//!   calls, the slot promotes atomically to `MODE_USER_FUTEX` backed by
//!   `WaitOnAddress` / `WakeByAddressSingle` / `WakeByAddressAll`.
//! - Any external signaller, alertable wait, `WaitForMultipleObjects*`,
//!   `SignalObjectAndWait`, `DuplicateHandle`, or `PulseEvent` permanently
//!   demotes the slot to `MODE_PINNED_KERNEL` via the monotonic terminal
//!   sentinel `STATE_DEMOTED` (preventing lost wakeups or stranded sleepers).
//!
//! `LARP_USER_EVENTS=0` disables user-mode promotion for clean A/B testing.
//! `LARP_USER_EVENTS_SPIN=<n>` tunes pre-sleep spin iterations (default 128).
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
};
use std::time::{Duration, Instant};

use larp_pe::{ImageInfo, ImportSymbol};
use windows_sys::Win32::Foundation::{
    CloseHandle as WinCloseHandle, DuplicateHandle as WinDuplicateHandle, ERROR_TIMEOUT,
    GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventA as WinCreateEventA, CreateEventExA as WinCreateEventExA,
    CreateEventExW as WinCreateEventExW, CreateEventW as WinCreateEventW,
    ResetEvent as WinResetEvent, SetEvent as WinSetEvent,
    WaitForMultipleObjectsEx as WinWaitForMultipleObjectsEx,
    WaitForSingleObjectEx as WinWaitForSingleObjectEx,
};

const PAGE_BITS: usize = 10;
const PAGE_LEN: usize = 1 << PAGE_BITS;
const PAGE_MASK: usize = PAGE_LEN - 1;
const PAGE_COUNT: usize = 256;
const MAX_SLOTS: usize = PAGE_COUNT * PAGE_LEN;

const INFINITE: u32 = u32::MAX;
const CREATE_EVENT_MANUAL_RESET: u32 = 0x0000_0001;
const CREATE_EVENT_INITIAL_SET: u32 = 0x0000_0002;

const PROMOTE_TRIPS: u32 = 8;

const MODE_UNUSED: u8 = 0;
const MODE_KERNEL: u8 = 1;
const MODE_TRANSITION: u8 = 2;
const MODE_USER_FUTEX: u8 = 3;
const MODE_PINNED_KERNEL: u8 = 4;

const STATE_UNSIGNALED: u32 = 0;
const STATE_SIGNALED: u32 = 1;
const STATE_DEMOTED: u32 = 2;

#[repr(align(64))]
struct EventSlot {
    handle: AtomicUsize,
    mode: AtomicU8,
    manual_reset: AtomicU8,
    state: AtomicU32,
    waiters: AtomicU32,
    kernel_inflight: AtomicU32,
    user_signals: AtomicU32,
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
        let raw = Box::into_raw(arr).cast::<SlotPage>();
        // SAFETY: `SlotPage` is a single-field wrapper around `[EventSlot; PAGE_LEN]`.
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
        let name: Vec<u16> = "api-ms-win-core-synch-l1-2-0.dll"
            .encode_utf16()
            .chain([0])
            .collect();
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

pub(crate) fn enabled() -> bool {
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
            "events: user-mode futex acceleration initialized (LARP_USER_EVENTS=0 disables)"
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

fn register_anonymous_event(handle: HANDLE, manual_reset: bool, initial_state: bool) {
    if handle.is_null() || !enabled() {
        return;
    }
    let h = handle as usize;
    let Some(slot) = get_or_alloc_slot(h) else {
        return;
    };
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

/// Permanently demotes `handle` (if tracked) to `MODE_PINNED_KERNEL`, moving any
/// pending user-mode signal into the real OS event and waking sleepers.
pub(crate) fn pin_kernel(handle: usize) {
    let Some(slot) = get_slot(handle) else {
        return;
    };
    loop {
        if slot.handle.load(Acquire) != handle {
            return;
        }
        match slot.mode.load(Acquire) {
            MODE_UNUSED | MODE_PINNED_KERNEL => return,
            MODE_TRANSITION => std::hint::spin_loop(),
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
                    if slot.handle.load(Acquire) == handle {
                        let was_sig = slot.state.swap(STATE_DEMOTED, SeqCst) == STATE_SIGNALED;
                        if was_sig {
                            // SAFETY: live OS event handle owned by this slot.
                            let _ = unsafe { WinSetEvent(handle as HANDLE) };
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

/// Signals a title-created event handle from Hurricane's own Rust subsystems
/// (GPU fence completion in `render::submit` and multi-part async file reads
/// in `system::files`), routing cleanly through the futex fast path if promoted.
pub(crate) fn signal_event(handle: usize) {
    if handle != 0 {
        let _ = set_event(handle as HANDLE);
    }
}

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
    if slot.kernel_inflight.load(SeqCst) != 0 {
        slot.mode.store(MODE_KERNEL, Release);
        return;
    }
    // SAFETY: non-blocking poll of the OS event handle owned by this slot.
    let was_sig = unsafe { WinWaitForSingleObjectEx(handle as HANDLE, 0, 0) } == WAIT_OBJECT_0;
    if was_sig && slot.manual_reset.load(Relaxed) != 0 {
        // SAFETY: manual-reset OS event owned by this slot.
        let _ = unsafe { WinResetEvent(handle as HANDLE) };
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
            "events: promoted anonymous event(s) to user-mode futex"
        );
    }
}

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
            "events: user-mode futex heartbeat"
        );
    }
}

#[inline]
fn user_set_event(slot: &'static EventSlot) -> Option<i32> {
    match slot
        .state
        .compare_exchange(STATE_UNSIGNALED, STATE_SIGNALED, SeqCst, Acquire)
    {
        Ok(_) => {
            FAST_SETS.fetch_add(1, Relaxed);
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
            if slot.waiters.load(SeqCst) > 0 {
                if slot.manual_reset.load(Relaxed) != 0 {
                    wake_all(&slot.state);
                } else {
                    wake_single(&slot.state);
                }
            }
            Some(1)
        }
        Err(_) => None,
    }
}

#[inline]
fn user_reset_event(slot: &'static EventSlot) -> Option<i32> {
    match slot
        .state
        .compare_exchange(STATE_SIGNALED, STATE_UNSIGNALED, SeqCst, Acquire)
    {
        Ok(_) | Err(STATE_UNSIGNALED) => Some(1),
        Err(_) => None,
    }
}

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

fn user_wait_single(slot: &'static EventSlot, remaining_ms: &mut u32) -> Option<u32> {
    let manual = slot.manual_reset.load(Relaxed) != 0;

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

    let spins = spin_iters();
    for _ in 0..spins {
        std::hint::spin_loop();
        if slot.state.load(Relaxed) == STATE_UNSIGNALED {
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

        slot.waiters.fetch_add(1, SeqCst);
        match try_acquire_user(slot, manual) {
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
// Title Import Hooks
// ---------------------------------------------------------------------------

unsafe extern "system" fn create_event_w(
    attrs: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
    manual_reset: i32,
    initial_state: i32,
    name: *const u16,
) -> HANDLE {
    // SAFETY: forwarded directly from the title's IAT call.
    let h = unsafe { WinCreateEventW(attrs, manual_reset, initial_state, name) };
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(h, manual_reset != 0, initial_state != 0);
    }
    h
}

unsafe extern "system" fn create_event_a(
    attrs: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
    manual_reset: i32,
    initial_state: i32,
    name: *const u8,
) -> HANDLE {
    // SAFETY: forwarded directly from the title's IAT call.
    let h = unsafe { WinCreateEventA(attrs, manual_reset, initial_state, name) };
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(h, manual_reset != 0, initial_state != 0);
    }
    h
}

unsafe extern "system" fn create_event_ex_w(
    attrs: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
    name: *const u16,
    flags: u32,
    access: u32,
) -> HANDLE {
    // SAFETY: forwarded directly from the title's IAT call.
    let h = unsafe { WinCreateEventExW(attrs, name, flags, access) };
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(
            h,
            flags & CREATE_EVENT_MANUAL_RESET != 0,
            flags & CREATE_EVENT_INITIAL_SET != 0,
        );
    }
    h
}

unsafe extern "system" fn create_event_ex_a(
    attrs: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
    name: *const u8,
    flags: u32,
    access: u32,
) -> HANDLE {
    // SAFETY: forwarded directly from the title's IAT call.
    let h = unsafe { WinCreateEventExA(attrs, name, flags, access) };
    if !h.is_null() && attrs.is_null() && name.is_null() {
        register_anonymous_event(
            h,
            flags & CREATE_EVENT_MANUAL_RESET != 0,
            flags & CREATE_EVENT_INITIAL_SET != 0,
        );
    }
    h
}

extern "system" fn set_event(event: HANDLE) -> i32 {
    let h = event as usize;
    let Some(slot) = get_slot(h) else {
        // SAFETY: forwarded OS event call.
        return unsafe { WinSetEvent(event) };
    };
    loop {
        if slot.handle.load(Acquire) != h {
            return unsafe { WinSetEvent(event) };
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
                slot.user_signals.fetch_add(1, Release);
                // SAFETY: forwarded OS event call.
                let res = unsafe { WinSetEvent(event) };
                slot.kernel_inflight.fetch_sub(1, Release);
                return res;
            }
            MODE_TRANSITION => std::hint::spin_loop(),
            _ => return unsafe { WinSetEvent(event) },
        }
    }
}

extern "system" fn reset_event(event: HANDLE) -> i32 {
    let h = event as usize;
    let Some(slot) = get_slot(h) else {
        return unsafe { WinResetEvent(event) };
    };
    loop {
        if slot.handle.load(Acquire) != h {
            return unsafe { WinResetEvent(event) };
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
                let res = unsafe { WinResetEvent(event) };
                slot.user_signals.store(0, Release);
                slot.kernel_inflight.fetch_sub(1, Release);
                return res;
            }
            MODE_TRANSITION => std::hint::spin_loop(),
            _ => return unsafe { WinResetEvent(event) },
        }
    }
}

extern "system" fn wait_single(handle: HANDLE, ms: u32) -> u32 {
    wait_single_ex(handle, ms, 0)
}

extern "system" fn wait_single_ex(handle: HANDLE, mut ms: u32, alertable: i32) -> u32 {
    let h = handle as usize;
    let Some(slot) = get_slot(h) else {
        return unsafe { WinWaitForSingleObjectEx(handle, ms, alertable) };
    };
    if alertable != 0 {
        pin_kernel(h);
        return unsafe { WinWaitForSingleObjectEx(handle, ms, alertable) };
    }
    loop {
        if slot.handle.load(Acquire) != h {
            return unsafe { WinWaitForSingleObjectEx(handle, ms, 0) };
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
                let res = unsafe { WinWaitForSingleObjectEx(handle, ms, 0) };
                let mut should_promote = false;
                if res == WAIT_OBJECT_0 {
                    let manual = slot.manual_reset.load(Relaxed) != 0;
                    let saw_user = if manual {
                        slot.user_signals.load(Acquire) > 0
                    } else {
                        slot.user_signals
                            .fetch_update(AcqRel, Acquire, |v| v.checked_sub(1))
                            .is_ok()
                    };
                    if !saw_user {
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
            _ => return unsafe { WinWaitForSingleObjectEx(handle, ms, 0) },
        }
    }
}

unsafe extern "system" fn wait_multiple(
    count: u32,
    handles: *const HANDLE,
    wait_all: i32,
    ms: u32,
) -> u32 {
    unsafe { wait_multiple_ex(count, handles, wait_all, ms, 0) }
}

unsafe extern "system" fn wait_multiple_ex(
    count: u32,
    handles: *const HANDLE,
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
    unsafe { WinWaitForMultipleObjectsEx(count, handles, wait_all, ms, alertable) }
}

unsafe extern "system" fn duplicate_handle(
    src_proc: HANDLE,
    src_handle: HANDLE,
    dst_proc: HANDLE,
    dst_handle: *mut HANDLE,
    access: u32,
    inherit: i32,
    options: u32,
) -> i32 {
    pin_kernel(src_handle as usize);
    unsafe {
        WinDuplicateHandle(
            src_proc, src_handle, dst_proc, dst_handle, access, inherit, options,
        )
    }
}

extern "system" fn close_handle(handle: HANDLE) -> i32 {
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
    // SAFETY: forwarded OS close.
    unsafe { WinCloseHandle(handle) }
}

/// Scans `info.imports` dynamically for all Windows synchronization/handle event
/// imports and returns `(iat_slot_rva, hook_fn)` pairs to install via `imports::fill`.
pub(super) fn places(info: &ImageInfo) -> Vec<(u32, usize)> {
    if !enabled() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for module in &info.imports {
        let dll = module.dll.to_ascii_lowercase();
        let relevant = dll.starts_with("api-ms-win-core-synch-")
            || dll.starts_with("api-ms-win-core-handle-")
            || dll == "kernel32.dll"
            || dll == "kernelbase.dll";
        if !relevant {
            continue;
        }
        for entry in &module.entries {
            let ImportSymbol::Name { name, .. } = &entry.symbol else {
                continue;
            };
            let target = match name.as_str() {
                "CreateEventW" => create_event_w as *const () as usize,
                "CreateEventA" => create_event_a as *const () as usize,
                "CreateEventExW" => create_event_ex_w as *const () as usize,
                "CreateEventExA" => create_event_ex_a as *const () as usize,
                "SetEvent" => set_event as *const () as usize,
                "ResetEvent" => reset_event as *const () as usize,
                "WaitForSingleObject" => wait_single as *const () as usize,
                "WaitForSingleObjectEx" => wait_single_ex as *const () as usize,
                "WaitForMultipleObjects" => wait_multiple as *const () as usize,
                "WaitForMultipleObjectsEx" => wait_multiple_ex as *const () as usize,
                "DuplicateHandle" => duplicate_handle as *const () as usize,
                "CloseHandle" => close_handle as *const () as usize,
                _ => continue,
            };
            out.push((entry.iat_slot_rva, target));
        }
    }
    tracing::info!(hooked_slots = out.len(), "events: bound title event IAT slots to futex path");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_reset_event_promotes_and_demotes_safely() {
        if !enabled() {
            return;
        }
        // SAFETY: anonymous auto-reset event created and closed cleanly in this test.
        let h = unsafe { create_event_w(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!h.is_null());
        for _ in 0..(PROMOTE_TRIPS + 4) {
            assert_eq!(set_event(h), 1);
            assert_eq!(wait_single(h, 500), WAIT_OBJECT_0);
        }
        assert_eq!(get_slot(h as usize).unwrap().mode.load(Acquire), MODE_USER_FUTEX);
        // Signal before demotion -> OS event must preserve the pending signal!
        assert_eq!(set_event(h), 1);
        pin_kernel(h as usize);
        assert_eq!(get_slot(h as usize).unwrap().mode.load(Acquire), MODE_PINNED_KERNEL);
        assert_eq!(wait_single(h, 500), WAIT_OBJECT_0);
        assert_eq!(close_handle(h), 1);
    }
}
