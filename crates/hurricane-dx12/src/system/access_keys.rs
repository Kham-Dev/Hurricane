//! Suppresses Windows Sticky Keys, Filter Keys, and Toggle Keys hotkey prompts while the game
//! window is focused (e.g. tapping Shift five times while sprinting), restoring them cleanly on
//! focus loss, window destruction, or exit/crash. Features already enabled by the user are never
//! altered, and registry settings are never modified.
//!
//! `LARP_ACCESS_KEYS_GUARD=0` disables suppression.

use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Mutex, Once, OnceLock, TryLockError};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;
use windows_sys::core::w;

use super::tasks::lock;

type Settings = [u32; 6];

const IN_USE: u32 = 0x1;
const SHORTCUT: u32 = 0x4;
const SHORTCUT_ASKS: u32 = 0x8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feature {
    Sticky,
    Toggle,
    Filter,
}

const FEATURES: [Feature; 3] = [Feature::Sticky, Feature::Toggle, Feature::Filter];

impl Feature {
    fn bytes(self) -> u32 {
        match self {
            Feature::Sticky | Feature::Toggle => 8,
            Feature::Filter => 24,
        }
    }
}

trait Keyboard {
    fn read(&self, feature: Feature) -> Option<Settings>;
    fn write(&self, feature: Feature, settings: Settings) -> bool;
    fn saved_flags(&self, feature: Feature) -> Option<u32>;
}

fn without_shortcut(mut settings: Settings) -> Settings {
    settings[1] &= !(SHORTCUT | SHORTCUT_ASKS);
    settings
}

fn to_put_back(now: Settings, saved: Option<u32>) -> Option<Settings> {
    if now[1] & IN_USE != 0 {
        return None;
    }
    if now[1] & SHORTCUT != 0 {
        return Some(now);
    }
    let saved = saved.filter(|&flags| flags & SHORTCUT != 0 && flags & !(SHORTCUT | SHORTCUT_ASKS) == now[1])?;
    let mut before = now;
    before[1] = saved;
    Some(before)
}

struct Front {
    held: [Option<Settings>; 3],
}

impl Front {
    fn came(&mut self, keyboard: &impl Keyboard) -> bool {
        let mut any = false;
        for (feature, held) in FEATURES.into_iter().zip(&mut self.held) {
            if held.is_some() {
                continue;
            }
            let Some(now) = keyboard.read(feature) else { continue };
            let Some(before) = to_put_back(now, keyboard.saved_flags(feature)) else { continue };
            let quiet = without_shortcut(now);
            if quiet == now || keyboard.write(feature, quiet) {
                *held = Some(before);
                any = true;
            }
        }
        any
    }

    fn left(&mut self, keyboard: &impl Keyboard) {
        for (feature, held) in FEATURES.into_iter().zip(&mut self.held) {
            let Some(before) = held.take() else { continue };
            if keyboard.read(feature) == Some(without_shortcut(before)) {
                keyboard.write(feature, before);
            }
        }
    }
}

static FRONT: Mutex<Front> = Mutex::new(Front { held: [None; 3] });
static OVER: AtomicBool = AtomicBool::new(false);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    !cfg!(test)
        && *ON.get_or_init(|| {
            let asked = std::env::var("LARP_ACCESS_KEYS_GUARD").unwrap_or_default();
            !matches!(asked.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        })
}

struct Windows;

impl Keyboard for Windows {
    fn read(&self, feature: Feature) -> Option<Settings> {
        let ask = match feature {
            Feature::Sticky => wm::SPI_GETSTICKYKEYS,
            Feature::Toggle => wm::SPI_GETTOGGLEKEYS,
            Feature::Filter => wm::SPI_GETFILTERKEYS,
        };
        let mut settings: Settings = [0; 6];
        settings[0] = feature.bytes();
        // SAFETY: `cbSize` set in `settings[0]`; buffer covers largest accessibility struct (`FILTERKEYS`).
        let done = unsafe { wm::SystemParametersInfoW(ask, feature.bytes(), settings.as_mut_ptr().cast(), 0) };
        (done != 0).then_some(settings)
    }

    fn write(&self, feature: Feature, mut settings: Settings) -> bool {
        let set = match feature {
            Feature::Sticky => wm::SPI_SETSTICKYKEYS,
            Feature::Toggle => wm::SPI_SETTOGGLEKEYS,
            Feature::Filter => wm::SPI_SETFILTERKEYS,
        };
        // SAFETY: session-only (`fWinIni = 0`), never writes user profile.
        unsafe { wm::SystemParametersInfoW(set, feature.bytes(), settings.as_mut_ptr().cast(), 0) != 0 }
    }

    fn saved_flags(&self, feature: Feature) -> Option<u32> {
        let key = match feature {
            Feature::Sticky => w!("Control Panel\\Accessibility\\StickyKeys"),
            Feature::Toggle => w!("Control Panel\\Accessibility\\ToggleKeys"),
            Feature::Filter => w!("Control Panel\\Accessibility\\Keyboard Response"),
        };
        let mut text = [0u16; 16];
        let mut bytes = size_of_val(&text) as u32;
        // SAFETY: read-only registry query bounded by `bytes`.
        let failed = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, key, w!("Flags"), RRF_RT_REG_SZ, std::ptr::null_mut(), text.as_mut_ptr().cast(), &mut bytes)
        };
        if failed != 0 {
            return None;
        }
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        String::from_utf16_lossy(&text[..end]).trim().parse().ok()
    }
}

pub(super) fn says(message: u32, wparam: usize) -> Option<bool> {
    match message {
        wm::WM_ACTIVATE => Some(wparam & 0xFFFF != 0 && (wparam >> 16) & 0xFFFF == 0),
        wm::WM_SETFOCUS => Some(true),
        wm::WM_NCDESTROY => Some(false),
        _ => None,
    }
}

pub(super) fn message(window: HWND, message: u32, wparam: usize) {
    match says(message, wparam) {
        Some(true) if on() => came(window),
        Some(false) if on() => lock(&FRONT).left(&Windows),
        _ => {}
    }
}

pub(super) fn came(window: HWND) {
    // SAFETY: plain foreground window query.
    if !on() || OVER.load(Acquire) || window != unsafe { wm::GetForegroundWindow() } {
        return;
    }
    if lock(&FRONT).came(&Windows) {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::info!("window: suppressed Sticky/Filter/Toggle Keys hotkeys while focused (LARP_ACCESS_KEYS_GUARD=0 disables)");
        });
    }
}

pub(super) fn ends() {
    OVER.store(true, Release);
    let mut front = match FRONT.try_lock() {
        Ok(front) => front,
        Err(TryLockError::Poisoned(front)) => front.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    front.left(&Windows);
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    const NEW: [u32; 3] = [510, 62, 126];
    const QUIET: [u32; 3] = [498, 50, 114];

    struct Pc {
        now: RefCell<[Settings; 3]>,
        saved: [u32; 3],
        writes: Cell<u32>,
    }

    fn a_pc(flags: [u32; 3], saved: [u32; 3]) -> (Pc, Front) {
        let now = [[8, flags[0], 0, 0, 0, 0], [8, flags[1], 0, 0, 0, 0], [24, flags[2], 1000, 1000, 500, 0]];
        (Pc { now: RefCell::new(now), saved, writes: Cell::new(0) }, Front { held: [None; 3] })
    }

    impl Pc {
        fn flags(&self) -> [u32; 3] {
            self.now.borrow().map(|settings| settings[1])
        }
    }

    impl Keyboard for Pc {
        fn read(&self, feature: Feature) -> Option<Settings> {
            Some(self.now.borrow()[feature as usize])
        }
        fn write(&self, feature: Feature, settings: Settings) -> bool {
            self.writes.set(self.writes.get() + 1);
            self.now.borrow_mut()[feature as usize] = settings;
            true
        }
        fn saved_flags(&self, feature: Feature) -> Option<u32> {
            Some(self.saved[feature as usize])
        }
    }

    #[test]
    fn suppresses_and_restores_shortcuts_cleanly() {
        let (pc, mut front) = a_pc(NEW, NEW);
        assert!(front.came(&pc));
        assert_eq!(pc.flags(), QUIET);
        front.left(&pc);
        assert_eq!(pc.flags(), NEW);

        let flags = [510 | IN_USE, 50, 126 | IN_USE];
        let (pc2, mut front2) = a_pc(flags, flags);
        assert!(!front2.came(&pc2));
        assert_eq!(pc2.writes.get(), 0);
    }
}
