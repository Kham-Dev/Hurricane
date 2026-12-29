//! AMD Anti-Lag 2 low-latency frame-tick hold (auto-ON on AMD GPUs when Reflex is inactive;
//! `LARP_ANTILAG2=0` disables).
//!
//! Queries `AmdExtD3DCreateInterface` from the already-loaded `amdxc64.dll` driver module (no
//! external DLL required) and calls `IAmdExtAntiLagApi::Update` before each engine tick so AMD
//! Radeon GPUs queue minimal input latency. Does not pass frame-rate cap (handled by `pace.rs`)
//! and does not tag generated frames (safe on RX 6000/7000/9000).
//!
//! Interface layout from AMD FidelityFX `ffx_antilag2_dx12.h` (MIT License, Copyright (c) 2024 AMD).

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::core::{GUID, Interface};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

const INTERFACE: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);
const DONE: i32 = 0;
const NOTHING: i32 = 1;
const ON: u32 = 1;
const OFF: u32 = 2;

#[repr(C)]
struct Mode {
    size: u32,
    version: u32,
    mode: u32,
    text: *const c_char,
    length: u32,
    most: u32,
}
const _: () = assert!(size_of::<Mode>() == 32 && std::mem::offset_of!(Mode, text) == 16 && std::mem::offset_of!(Mode, most) == 28);

type Update = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
type Release = unsafe extern "system" fn(*mut c_void) -> u32;

#[repr(C)]
struct Table {
    asks: usize,
    takes: usize,
    release: Option<Release>,
    update: Option<Update>,
}

type Create = unsafe extern "C" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;

struct Api {
    object: usize,
    update: Update,
}

impl Api {
    unsafe fn new(create: Create, device: *mut c_void) -> Result<Api, String> {
        let mut object = std::ptr::null_mut();
        // SAFETY: caller provides verified `AmdExtD3DCreateInterface` and live D3D12 device.
        let said = unsafe { create(device, &INTERFACE, &mut object) };
        if said != DONE || object.is_null() {
            return Err(format!("driver returned {:#010x}", said as u32));
        }
        // SAFETY: COM object begins with vtable pointer.
        let table = unsafe { *object.cast::<*const Table>() };
        // SAFETY: non-null vtable layout matches `IAmdExtAntiLagApi`.
        let (update, release) = if table.is_null() { (None, None) } else { unsafe { ((*table).update, (*table).release) } };
        let begun = update.ok_or("missing Update vtable entry".to_owned()).and_then(|update| {
            let api = Api { object: object as usize, update };
            match api.mode(OFF) {
                DONE => Ok(api),
                said => Err(format!("initial mode(OFF) failed ({:#010x})", said as u32)),
            }
        });
        if let (Err(_), Some(release)) = (&begun, release) {
            // SAFETY: releasing COM object on init failure.
            unsafe { release(object) };
        }
        begun
    }

    fn mode(&self, mode: u32) -> i32 {
        let mut wanted = Mode { size: size_of::<Mode>() as u32, version: 1, mode, text: std::ptr::null(), length: 0, most: 0 };
        // SAFETY: valid COM object and versioned `APIData_v1` struct.
        unsafe { (self.update)(self.object as *mut c_void, (&raw mut wanted).cast()) }
    }

    fn wait(&self) -> i32 {
        // SAFETY: null parameter triggers the Anti-Lag 2 frame-start wait.
        unsafe { (self.update)(self.object as *mut c_void, std::ptr::null_mut()) }
    }
}

#[derive(Default)]
struct Told {
    on: bool,
    refused: u32,
}

const TRIES: u32 = 3;

impl Told {
    fn tick(&mut self, api: &Api) -> Result<bool, String> {
        if !self.on {
            match api.mode(ON) {
                DONE => (self.on, self.refused) = (true, 0),
                said => {
                    self.refused += 1;
                    let why = format!("mode(ON) failed ({:#010x})", said as u32);
                    return if self.refused < TRIES { Ok(false) } else { Err(why) };
                }
            }
        }
        match api.wait() {
            DONE | NOTHING => Ok(true),
            said => Err(format!("wait failed ({:#010x})", said as u32)),
        }
    }

    fn off(&mut self, api: &Api) {
        if std::mem::take(&mut self.on) {
            let said = api.mode(OFF);
            tracing::info!("Anti-Lag 2: off{}", if said == DONE { String::new() } else { format!(" ({:#010x})", said as u32) });
        }
    }
}

pub(crate) fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| {
        !std::env::var("LARP_ANTILAG2")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static API: OnceLock<Option<Api>> = OnceLock::new();
static TOLD: Mutex<Option<Told>> = Mutex::new(None);

#[allow(dead_code)]
pub(crate) fn is_active() -> bool {
    ACTIVE.load(Relaxed)
}

fn open() -> Result<Api, String> {
    let device = &super::card::get().ok_or("no active D3D12 device")?.device;
    if !super::card::is_amd() {
        return Err("non-AMD GPU".into());
    }
    // SAFETY: queries already-loaded `amdxc64.dll` without loading new modules.
    let create = unsafe {
        let library = GetModuleHandleA(c"amdxc64.dll".as_ptr().cast());
        if library.is_null() {
            return Err("amdxc64.dll not loaded".into());
        }
        GetProcAddress(library, c"AmdExtD3DCreateInterface".as_ptr().cast()).ok_or("AmdExtD3DCreateInterface missing")?
    };
    // SAFETY: AMD extension factory function signature.
    let create = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create) };
    // SAFETY: live device owned by `card`.
    unsafe { Api::new(create, device.as_raw()) }
}

/// Called right before each engine simulation tick on the main thread.
pub(crate) fn tick() {
    if !wanted() {
        return;
    }
    let api = API.get_or_init(|| {
        let api = open().inspect_err(|why| tracing::info!("Anti-Lag 2: unavailable ({why})")).ok()?;
        tracing::info!("Anti-Lag 2: active (LARP_ANTILAG2=1)");
        *TOLD.lock().unwrap_or_else(PoisonError::into_inner) = Some(Told::default());
        Some(api)
    });
    let mut told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
    let (Some(api), Some(state)) = (api, told.as_mut()) else { return };
    ACTIVE.store(true, Relaxed);
    if let Err(why) = state.tick(api) {
        tracing::warn!("Anti-Lag 2: disabling for rest of session ({why})");
        state.off(api);
        ACTIVE.store(false, Relaxed);
        *told = None;
    }
}

#[allow(dead_code)]
pub(crate) fn rests() {
    if !ACTIVE.swap(false, Relaxed) {
        return;
    }
    let mut told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
    if let (Some(Some(api)), Some(state)) = (API.get(), told.as_mut()) {
        state.off(api);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static LET_GO: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static CALLS: RefCell<(Vec<Option<(u32, u32)>>, Vec<i32>)> = const { RefCell::new((Vec::new(), Vec::new())) };
    }

    unsafe extern "system" fn update(_: *mut c_void, data: *mut c_void) -> i32 {
        // SAFETY: `Api` passes `Mode` or null.
        let mode = unsafe { data.cast::<Mode>().as_ref() };
        CALLS.with_borrow_mut(|(calls, says)| {
            calls.push(mode.map(|m| (m.mode, m.most)));
            if says.is_empty() { DONE } else { says.remove(0) }
        })
    }

    unsafe extern "system" fn release(_: *mut c_void) -> u32 {
        LET_GO.set(LET_GO.get() + 1);
        0
    }

    static TABLE: Table = Table { asks: 0, takes: 0, release: Some(release), update: Some(update) };
    struct Object(*const Table);
    unsafe impl Sync for Object {}
    static OBJECT: Object = Object(&TABLE);

    unsafe extern "C" fn create(device: *mut c_void, id: *const GUID, out: *mut *mut c_void) -> i32 {
        // SAFETY: test factory matching `Create`.
        unsafe {
            assert_eq!(*id, INTERFACE);
            if device.is_null() {
                return -1;
            }
            *out = (&raw const OBJECT).cast_mut().cast();
        }
        DONE
    }

    fn calls(says: &[i32], f: impl FnOnce()) -> Vec<Option<(u32, u32)>> {
        LET_GO.set(0);
        CALLS.with_borrow_mut(|c| *c = (Vec::new(), says.to_vec()));
        f();
        CALLS.with_borrow(|c| c.0.clone())
    }

    #[test]
    fn mode_and_wait_sequence_behaves_cleanly() {
        let said = calls(&[], || {
            let api = unsafe { Api::new(create, 8 as *mut c_void) }.unwrap();
            let mut told = Told::default();
            assert_eq!(told.tick(&api), Ok(true));
            assert_eq!(told.tick(&api), Ok(true));
            told.off(&api);
            assert_eq!(told.tick(&api), Ok(true));
        });
        assert_eq!(said, [Some((OFF, 0)), Some((ON, 0)), None, None, Some((OFF, 0)), Some((ON, 0)), None]);
        assert_eq!(LET_GO.get(), 0);
    }
}
