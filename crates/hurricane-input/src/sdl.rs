//! Host pads through SDL3's gamepad API: Xbox/XInput pads plus non-XInput
//! third-party controllers (GameSir, 8BitDo, Switch Pro, DirectInput/HIDAPI).
//!
//! `SDL3.dll` is loaded at runtime from `LARP_SDL_PATH` or beside the
//! executable (`bin\SDL3.dll`). PlayStation pads are left to `playstation.rs`
//! by default so native adaptive triggers, light bar, and PS5 haptics remain
//! active. If `SDL3.dll` is absent or fails to start, `xinput` takes over.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use crate::feedback::Motors;
use crate::pad::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PADS, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const TICK: Duration = Duration::from_millis(1);
const IDLE_TICK: Duration = Duration::from_millis(16);
const START_WAIT: Duration = Duration::from_secs(10);
const RUMBLE_HOLD_MS: u32 = 2000;
const RUMBLE_RESEND: Duration = Duration::from_secs(1);

const SDL_INIT_GAMEPAD: u32 = 0x2000;
const AXES: usize = 6;

const BUTTONS: [(c_int, u32); 15] = [
    (0, A),
    (1, B),
    (2, X),
    (3, Y),
    (4, VIEW),
    (6, MENU),
    (7, LEFT_STICK),
    (8, RIGHT_STICK),
    (9, LEFT_SHOULDER),
    (10, RIGHT_SHOULDER),
    (11, UP),
    (12, DOWN),
    (13, LEFT),
    (14, RIGHT),
    (20, VIEW), // touchpad click
];

const HINTS: [(&CStr, &CStr); 3] = [
    (c"SDL_TIMER_RESOLUTION", c"0"),
    (c"SDL_NO_SIGNAL_HANDLERS", c"1"),
    (c"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", c"1"),
];

const PS_TO_HID_HINTS: [(&CStr, &CStr); 2] = [
    (c"SDL_JOYSTICK_HIDAPI_PS4", c"0"),
    (c"SDL_JOYSTICK_HIDAPI_PS5", c"0"),
];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn prefer_hid(mode: crate::playstation::Mode, sdl_requested: bool) -> bool {
    use crate::playstation::Mode;
    match mode {
        Mode::Native => true,
        Mode::Off => false,
        Mode::Auto | Mode::Both => !sdl_requested,
    }
}

fn ps_pads_to_hid() -> bool {
    prefer_hid(
        crate::playstation::mode(),
        std::env::var("LARP_DS_SDL").is_ok_and(|v| v.trim() == "1"),
    )
}

type Gamepad = *mut c_void;
type Export = unsafe extern "system" fn() -> isize;

/// `SDL_GUID`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Guid([u8; 16]);

/// The vendor and product of the device itself, as SDL writes them in its GUID
/// (little-endian, at bytes 4 and 8).
fn device_ids(guid: Guid) -> (u16, u16) {
    let word = |at: usize| u16::from_le_bytes([guid.0[at], guid.0[at + 1]]);
    (word(4), word(8))
}

/// Steam Input's virtual pad (`28DE:11FF`). For it `SDL_GetGamepad{Vendor,Product}ForID`
/// answer with the physical pad behind it (e.g. `054C` for a DualShock 4 or DualSense),
/// which our direct HID reader cannot open: Steam hides it, or over Steam Link it is not
/// attached to this PC at all.
fn steam_virtual((vendor, product): (u16, u16)) -> bool {
    vendor == 0x28de && product == 0x11ff
}

/// Whether SDL3 should leave this pad to `playstation.rs`'s native HID reader.
fn skip_for_hid(vendor: u16, product: u16, device: (u16, u16), hid_preferred: bool) -> bool {
    hid_preferred && !steam_virtual(device) && crate::playstation::Sony::of(vendor, product).is_some()
}

macro_rules! api {
    ($($field:ident: $name:literal => $ty:ty,)*) => {
        struct Api {
            $($field: $ty,)*
        }

        impl Api {
            fn bind(find: impl Fn(&CStr) -> Result<Export, String>) -> Result<Api, String> {
                Ok(Api {
                    $($field: {
                        let f = find($name)?;
                        // SAFETY: SDL export matching the declared signature.
                        unsafe { std::mem::transmute::<Export, $ty>(f) }
                    },)*
                })
            }
        }
    };
}

api! {
    get_version: c"SDL_GetVersion" => unsafe extern "C" fn() -> c_int,
    set_main_ready: c"SDL_SetMainReady" => unsafe extern "C" fn(),
    set_hint: c"SDL_SetHint" => unsafe extern "C" fn(*const c_char, *const c_char) -> bool,
    init: c"SDL_Init" => unsafe extern "C" fn(u32) -> bool,
    quit: c"SDL_Quit" => unsafe extern "C" fn(),
    get_error: c"SDL_GetError" => unsafe extern "C" fn() -> *const c_char,
    free: c"SDL_free" => unsafe extern "C" fn(*mut c_void),
    set_joystick_events_enabled: c"SDL_SetJoystickEventsEnabled" => unsafe extern "C" fn(bool),
    set_gamepad_events_enabled: c"SDL_SetGamepadEventsEnabled" => unsafe extern "C" fn(bool),
    update_gamepads: c"SDL_UpdateGamepads" => unsafe extern "C" fn(),
    get_gamepads: c"SDL_GetGamepads" => unsafe extern "C" fn(*mut c_int) -> *mut u32,
    open_gamepad: c"SDL_OpenGamepad" => unsafe extern "C" fn(u32) -> Gamepad,
    close_gamepad: c"SDL_CloseGamepad" => unsafe extern "C" fn(Gamepad),
    gamepad_connected: c"SDL_GamepadConnected" => unsafe extern "C" fn(Gamepad) -> bool,
    get_gamepad_name: c"SDL_GetGamepadName" => unsafe extern "C" fn(Gamepad) -> *const c_char,
    get_gamepad_button: c"SDL_GetGamepadButton" => unsafe extern "C" fn(Gamepad, c_int) -> bool,
    get_gamepad_axis: c"SDL_GetGamepadAxis" => unsafe extern "C" fn(Gamepad, c_int) -> i16,
    rumble_gamepad: c"SDL_RumbleGamepad" => unsafe extern "C" fn(Gamepad, u16, u16, u32) -> bool,
    get_gamepad_vendor_for_id: c"SDL_GetGamepadVendorForID" => unsafe extern "C" fn(u32) -> u16,
    get_gamepad_product_for_id: c"SDL_GetGamepadProductForID" => unsafe extern "C" fn(u32) -> u16,
    get_gamepad_guid_for_id: c"SDL_GetGamepadGUIDForID" => unsafe extern "C" fn(u32) -> Guid,
}

impl Api {
    fn load() -> Result<(Api, PathBuf), String> {
        let folder = match std::env::var_os("LARP_SDL_PATH").filter(|p| !p.is_empty()) {
            Some(folder) => PathBuf::from(folder),
            None => std::env::current_exe()
                .map_err(|e| format!("no SDL3.dll: executable folder unknown ({e})"))?
                .parent()
                .map(PathBuf::from)
                .unwrap_or_default(),
        };
        let path = folder.join("SDL3.dll");
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated UTF-16 DLL path.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(format!(
                "SDL3.dll not loaded from {} ({})",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let api = Api::bind(|name| {
            // SAFETY: live module handle and NUL-terminated ASCII export name.
            unsafe { GetProcAddress(module, name.as_ptr().cast()) }
                .ok_or_else(|| format!("{} has no {}", path.display(), name.to_string_lossy()))
        })?;
        Ok((api, path))
    }

    fn error(&self) -> String {
        // SAFETY: SDL thread-local error string.
        unsafe { text((self.get_error)()) }
    }

    fn gamepads(&self) -> Option<Vec<u32>> {
        let mut count = 0;
        // SAFETY: out pointer for pad count.
        let list = unsafe { (self.get_gamepads)(&mut count) };
        if list.is_null() {
            return None;
        }
        // SAFETY: `count` u32 instance IDs allocated by SDL and released with `SDL_free`.
        let ids = unsafe { std::slice::from_raw_parts(list, count.max(0) as usize) }.to_vec();
        // SAFETY: pointer returned by `SDL_GetGamepads`.
        unsafe { (self.free)(list.cast()) };
        Some(ids)
    }
}

unsafe fn text(s: *const c_char) -> String {
    if s.is_null() {
        String::new()
    } else {
        // SAFETY: caller passes a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

#[derive(Clone, Copy)]
struct Snapshot {
    id: u32,
    state: PadState,
}

struct Shared {
    pads: Mutex<[Option<Snapshot>; PADS]>,
    rumble: Mutex<[Option<(u32, Motors)>; PADS]>,
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

fn request_for(id: u32, pending: Option<(u32, Motors)>) -> Option<Motors> {
    pending.and_then(|(target, request)| (target == id).then_some(request))
}

fn buttons_from(mut pressed: impl FnMut(c_int) -> bool) -> u32 {
    BUTTONS
        .iter()
        .filter(|&&(button, _)| pressed(button))
        .fold(0, |all, (_, bit)| all | bit)
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Raw {
    buttons: u32,
    axes: [i16; AXES],
}

impl Raw {
    fn read(api: &Api, gamepad: Gamepad) -> Raw {
        // SAFETY: open gamepad handle and SDL3 button/axis indices.
        unsafe {
            Raw {
                buttons: buttons_from(|button| (api.get_gamepad_button)(gamepad, button)),
                axes: std::array::from_fn(|axis| (api.get_gamepad_axis)(gamepad, axis as c_int)),
            }
        }
    }

    fn state(&self) -> PadState {
        let [left_x, left_y, right_x, right_y, left_trigger, right_trigger] = self.axes.map(f32::from);
        let stick = |v: f32| (v / 32767.0).clamp(-1.0, 1.0);
        let trigger = |v: f32| (v / 32767.0).clamp(0.0, 1.0);
        PadState {
            buttons: self.buttons,
            left_trigger: trigger(left_trigger),
            right_trigger: trigger(right_trigger),
            left_x: stick(left_x),
            left_y: stick(-left_y),
            right_x: stick(right_x),
            right_y: stick(-right_y),
        }
    }
}

fn send_rumble((left, right): (u16, u16), mut send: impl FnMut(u16, u16, u32) -> bool) -> bool {
    if (left, right) == (0, 0) {
        send(0, 0, 0) || send(0, 0, 0)
    } else {
        send(left, right, RUMBLE_HOLD_MS)
    }
}

struct Pad {
    id: u32,
    gamepad: Gamepad,
    name: String,
    raw: Raw,
    rumble: Option<(Motors, Instant)>,
}

struct Thread<'a> {
    api: Api,
    shared: &'a Shared,
    pads: [Option<Pad>; PADS],
    refused: Vec<u32>,
    rumble_refused: bool,
}

fn period<T>(pads: &[Option<T>]) -> Duration {
    if pads.iter().any(Option::is_some) { TICK } else { IDLE_TICK }
}

fn pump() {
    let mut msg = MSG::default();
    // SAFETY: thread message queue drain for SDL's hidden joystick window.
    unsafe {
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn init_sdl() -> Result<(Api, String), String> {
    let (api, path) = Api::load()?;
    // SAFETY: called exclusively on the SDL owner thread with static NUL-terminated hints.
    unsafe {
        (api.set_main_ready)();
        for (name, value) in HINTS {
            (api.set_hint)(name.as_ptr(), value.as_ptr());
        }
        if ps_pads_to_hid() {
            for (name, value) in PS_TO_HID_HINTS {
                (api.set_hint)(name.as_ptr(), value.as_ptr());
            }
            tracing::info!(
                "input: SDL3 leaving PlayStation pads to native HID reader (adaptive triggers, light bar, rumble)"
            );
        }
        if !(api.init)(SDL_INIT_GAMEPAD) {
            let why = api.error();
            (api.quit)();
            return Err(format!("SDL_Init(GAMEPAD) failed: {why}"));
        }
        (api.set_joystick_events_enabled)(false);
        (api.set_gamepad_events_enabled)(false);
    }
    // SAFETY: live SDL runtime on owner thread.
    let version = unsafe { (api.get_version)() };
    let what = format!(
        "SDL {}.{}.{} ({})",
        version / 1_000_000,
        version / 1000 % 1000,
        version % 1000,
        path.display()
    );
    Ok((api, what))
}

fn run(ready: SyncSender<Result<String, String>>, shared: &Shared) {
    let (api, what) = match init_sdl() {
        Ok(started) => started,
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    let mut thread = Thread {
        api,
        shared,
        pads: [const { None }; PADS],
        refused: Vec::new(),
        rumble_refused: false,
    };
    thread.tick();
    if ready.send(Ok(what)).is_err() {
        thread.stop();
        return;
    }
    loop {
        std::thread::sleep(period(&thread.pads));
        thread.tick();
    }
}

impl Thread<'_> {
    fn tick(&mut self) {
        pump();
        // SAFETY: SDL owner thread.
        unsafe { (self.api.update_gamepads)() };
        self.plug();
        self.read();
        self.rumble();
    }

    fn plug(&mut self) {
        let Some(listed) = self.api.gamepads() else {
            return;
        };
        for slot in 0..PADS {
            let Some(pad) = &self.pads[slot] else {
                continue;
            };
            // SAFETY: open gamepad handle.
            if listed.contains(&pad.id) && unsafe { (self.api.gamepad_connected)(pad.gamepad) } {
                continue;
            }
            tracing::info!(slot, "input: SDL3 pad disconnected: {}", pad.name);
            // SAFETY: closed once.
            unsafe { (self.api.close_gamepad)(pad.gamepad) };
            self.pads[slot] = None;
            lock(&self.shared.pads)[slot] = None;
        }
        self.refused.retain(|id| listed.contains(id));
        for id in listed {
            if self.refused.contains(&id) || self.pads.iter().flatten().any(|p| p.id == id) {
                continue;
            }
            // SAFETY: instance id returned by `SDL_GetGamepads`.
            let (vendor, product, device) = unsafe {
                (
                    (self.api.get_gamepad_vendor_for_id)(id),
                    (self.api.get_gamepad_product_for_id)(id),
                    device_ids((self.api.get_gamepad_guid_for_id)(id)),
                )
            };
            if skip_for_hid(vendor, product, device, ps_pads_to_hid()) {
                tracing::info!(
                    id,
                    "input: SDL3 leaving native PlayStation pad {vendor:04X}:{product:04X} to HID reader"
                );
                self.refused.push(id);
                continue;
            }
            let Some(slot) = self.pads.iter().position(Option::is_none) else {
                return;
            };
            // SAFETY: instance id returned by `SDL_GetGamepads`.
            let gamepad = unsafe { (self.api.open_gamepad)(id) };
            if gamepad.is_null() {
                tracing::warn!(id, "input: SDL3 could not open pad: {}", self.api.error());
                self.refused.push(id);
                continue;
            }
            // SAFETY: open gamepad handle.
            let name = unsafe { text((self.api.get_gamepad_name)(gamepad)) };
            tracing::info!(slot, "input: SDL3 pad connected: {name}");
            let raw = Raw::read(&self.api, gamepad);
            self.pads[slot] = Some(Pad { id, gamepad, name, raw, rumble: None });
            lock(&self.shared.pads)[slot] = Some(Snapshot { id, state: raw.state() });
        }
    }

    fn read(&mut self) {
        let mut changed = [None; PADS];
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            let raw = Raw::read(&self.api, pad.gamepad);
            if raw != pad.raw {
                pad.raw = raw;
                changed[slot] = Some(Snapshot { id: pad.id, state: raw.state() });
            }
        }
        if changed.iter().any(Option::is_some) {
            let mut snapshot = lock(&self.shared.pads);
            for (slot, pad) in changed.into_iter().enumerate() {
                if pad.is_some() {
                    snapshot[slot] = pad;
                }
            }
        }
    }

    fn rumble(&mut self) {
        let asked = std::mem::take(&mut *lock(&self.shared.rumble));
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            let held = pad
                .rumble
                .filter(|(req, sent)| sent.elapsed() >= RUMBLE_RESEND || req.speeds() == (0, 0))
                .map(|(req, _)| req);
            let Some(request) = request_for(pad.id, asked[slot]).or(held) else {
                continue;
            };
            let speeds = request.speeds();
            let stop = speeds == (0, 0);
            let sent = send_rumble(speeds, |low, high, duration| {
                // SAFETY: open gamepad on SDL owner thread.
                unsafe { (self.api.rumble_gamepad)(pad.gamepad, low, high, duration) }
            });
            if !sent && !self.rumble_refused {
                self.rumble_refused = true;
                tracing::warn!(slot, "input: SDL3 refused rumble: {}", self.api.error());
            }
            pad.rumble = (!stop).then(|| (request, Instant::now()));
        }
    }

    fn stop(&mut self) {
        for pad in self.pads.iter_mut().filter_map(Option::take) {
            // SAFETY: open gamepad handle closed once.
            unsafe { (self.api.close_gamepad)(pad.gamepad) };
        }
        // SAFETY: matches `SDL_Init` on owner thread.
        unsafe { (self.api.quit)() };
    }
}

/// Attempts to start SDL3 gamepad support. Returns `true` when SDL3 is active
/// and owns host pad polling (so `xinput` does not need to run alongside it).
pub(crate) fn start() -> bool {
    if std::env::var("LARP_SDL").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")) {
        tracing::info!("input: SDL3 disabled by LARP_SDL=0; using XInput");
        return false;
    }
    if SHARED.get().is_some() {
        return true;
    }
    let shared = Arc::new(Shared {
        pads: Mutex::new([None; PADS]),
        rumble: Mutex::new([None; PADS]),
    });
    let (ready, started) = std::sync::mpsc::sync_channel(0);
    let theirs = shared.clone();
    let spawned = std::thread::Builder::new()
        .name("input: sdl3".into())
        .spawn(move || run(ready, &theirs));
    if let Err(why) = spawned {
        tracing::warn!(%why, "input: could not spawn SDL3 thread; falling back to XInput");
        return false;
    }
    match started.recv_timeout(START_WAIT) {
        Ok(Ok(what)) => {
            let _ = SHARED.set(shared);
            tracing::info!("input: host pads active via {what} (Xbox + GameSir/generic controllers)");
            true
        }
        Ok(Err(why)) => {
            tracing::info!("input: SDL3 unavailable ({why}); using XInput");
            false
        }
        Err(RecvTimeoutError::Timeout) => {
            tracing::warn!("input: SDL3 did not start within {} s; falling back to XInput", START_WAIT.as_secs());
            false
        }
        Err(RecvTimeoutError::Disconnected) => {
            tracing::warn!("input: SDL3 thread exited before ready; falling back to XInput");
            false
        }
    }
}

/// Copies SDL3 pad snapshots into `out`. Returns `true` when SDL3 is active.
pub(crate) fn read(out: &mut [Option<PadState>; PADS]) -> bool {
    let Some(shared) = SHARED.get() else {
        return false;
    };
    let snap = *lock(&shared.pads);
    for (dst, src) in out.iter_mut().zip(snap) {
        *dst = src.map(|s| s.state);
    }
    true
}

/// Sends rumble to an SDL3 pad slot. Returns `true` when SDL3 is active.
pub(crate) fn rumble(place: usize, motors: Motors) -> bool {
    let Some(shared) = SHARED.get() else {
        return false;
    };
    if place < PADS {
        let target = lock(&shared.pads)[place].map(|p| p.id);
        lock(&shared.rumble)[place] = target.map(|id| (id, motors));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feedback::Feedback;
    use crate::playstation::Mode;

    #[test]
    fn raw_scales_sticks_and_triggers_and_inverts_y() {
        let raw = Raw {
            buttons: A | MENU,
            axes: [32767, -32767, -32768, 32767, 16384, 32767],
        };
        let state = raw.state();
        assert_eq!(state.buttons, A | MENU);
        assert!((state.left_x - 1.0).abs() < 1e-4);
        assert!((state.left_y - 1.0).abs() < 1e-4);
        assert!((state.right_x + 1.0).abs() < 1e-4);
        assert!((state.right_y + 1.0).abs() < 1e-4);
        assert!((state.left_trigger - 0.5).abs() < 1e-3);
        assert!((state.right_trigger - 1.0).abs() < 1e-4);
    }

    #[test]
    fn prefer_hid_respects_native_and_override() {
        assert!(prefer_hid(Mode::Native, true));
        assert!(prefer_hid(Mode::Auto, false));
        assert!(!prefer_hid(Mode::Auto, true));
        assert!(!prefer_hid(Mode::Off, false));
    }

    #[test]
    fn send_rumble_retries_stop_once() {
        let mut calls = 0;
        assert!(send_rumble((0, 0), |l, h, d| {
            calls += 1;
            assert_eq!((l, h, d), (0, 0, 0));
            calls == 2
        }));
        assert_eq!(calls, 2);
        let req = Feedback::FIRST.motors(1000, 2000);
        assert_eq!(request_for(7, Some((7, req))), Some(req));
        assert_eq!(request_for(8, Some((7, req))), None);
    }

    #[test]
    fn steam_inputs_virtual_pad_is_known_by_its_own_ids() {
        let guid = |vendor: u16, product: u16| {
            let mut bytes = [0; 16];
            bytes[4..6].copy_from_slice(&vendor.to_le_bytes());
            bytes[8..10].copy_from_slice(&product.to_le_bytes());
            Guid(bytes)
        };
        let steam = device_ids(guid(0x28de, 0x11ff));
        let ds4 = device_ids(guid(0x054c, 0x09cc));
        let deck = device_ids(guid(0x28de, 0x1205));
        assert!(steam_virtual(steam));
        assert!(!steam_virtual(ds4));
        assert!(!steam_virtual(deck), "the Steam Deck's own pad");
        // SDL reports the DualShock 4 behind Steam Input, and it stays with SDL all the same.
        assert!(!skip_for_hid(0x054C, 0x09CC, steam, true));
        // Native Sony pads are left to `playstation.rs` when HID is preferred.
        assert!(skip_for_hid(0x054C, 0x09CC, ds4, true));
        assert!(!skip_for_hid(0x054C, 0x09CC, ds4, false));
    }
}
