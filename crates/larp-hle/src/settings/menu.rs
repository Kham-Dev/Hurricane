//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). The menu takes the input
//! while open and through release of the closing press. Other held inputs
//! can delay handoff only briefly. Drawn by `larp_gpu::overlay`.

mod fov;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use larp_game::settings::{Page, ScreenEffect, Setting, Target, When};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone, advisor};

use crate::modules::gameinput::{mnk, mouse};
use crate::vehicle::AutoCenterMode;

use super::{Pick, QUEUED, State, file, save_choice, save_raw, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// F7 switches the `first_person` option even when the menu is closed.
pub const FIRST_PERSON: u32 = 0x200;
/// Keep each host slot and the selected HID input distinct from Escape
/// until we compute navigation edges. Only the closing sources get a hold.
pub(crate) const PAD_BACK: u32 = 0x400;
pub(crate) const BACK_PADS: usize = 5;
pub(crate) const SCRIPT_BACK: u32 = PAD_BACK << BACK_PADS;
const BACK_SOURCES: u32 = BACK | SCRIPT_BACK | (((1 << BACK_PADS) - 1) * PAD_BACK);
/// The row picked back to its default (X on a pad, Space).
pub const RESET: u32 = 0x1_0000;
/// Every option of the tab back to its default, asked first (Y on a pad, F).
pub const RESET_ALL: u32 = 0x2_0000;

static MENU_FROM_PAD: AtomicBool = AtomicBool::new(false);
static MENU_HOVER_INTERACTIVE: AtomicBool = AtomicBool::new(false);
static PAUSE_DOCK_HOVERED: AtomicBool = AtomicBool::new(false);

pub fn is_open() -> bool {
    super::menu_open()
}

pub fn menu_from_pad() -> bool {
    MENU_FROM_PAD.load(Ordering::Relaxed)
}

pub(super) fn set_menu_from_pad(pad: bool) {
    MENU_FROM_PAD.store(pad, Ordering::Relaxed);
}

pub fn menu_hover_interactive() -> bool {
    MENU_HOVER_INTERACTIVE.load(Ordering::Relaxed)
}

pub(super) fn set_menu_hover_interactive(interactive: bool) {
    MENU_HOVER_INTERACTIVE.store(interactive, Ordering::Relaxed);
}

pub fn from_pad(pad: bool) {
    MENU_FROM_PAD.store(pad, Ordering::Relaxed);
    if let Some(s) = state().as_mut() {
        s.menu.look.pad = pad;
    }
}

pub fn sync_pause_dock(_show_dock: bool, _pad: bool) {}

const PAUSE_EXIT_SHOW_DELAY: Duration = Duration::from_millis(200);
const PAUSE_EXIT_SEL_HOLD: Duration = Duration::from_millis(400);
const PAUSE_EXIT_MISSING_LOG_DELAY: Duration = Duration::from_millis(600);
const LAST_NATIVE_ROW: usize = crate::pausemenu::NATIVE_ROWS - 1;

static PAUSE_PROMPT_STYLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[derive(Default)]
struct PauseExitState {
    opened_at: Option<Instant>,
    locale_synced: bool,
    missing_logged: bool,
    shown_logged: bool,
    last_sel: Option<(usize, Instant)>,
    /// Native row (`0` or `5`) focus was transferred from when `Exit Game` owns selection.
    focus: Option<usize>,
    /// Whether the pointer is currently hovering the `Exit Game` row.
    hovered: bool,
    /// Whether the game's currently selected native row has been dimmed via `pausemenu`.
    dimmed: bool,
    confirm_open: bool,
    confirm_hover: overlay::PauseExitHit,
    prev_dir: i8,
    prev_confirm: bool,
    prev_cancel: bool,
    prev_toggle: bool,
    swallow_up: bool,
    swallow_down: bool,
    swallow_confirm: bool,
    swallow_cancel: bool,
    /// Direction (`-1` or `1`) allowed straight through to the game to perform a wrap;
    /// suppresses re-masking until released so the game actually sees the wrap press.
    wrap_release_dir: i8,
}

static PAUSE_EXIT: std::sync::Mutex<PauseExitState> = std::sync::Mutex::new(PauseExitState {
    opened_at: None,
    locale_synced: false,
    missing_logged: false,
    shown_logged: false,
    last_sel: None,
    focus: None,
    hovered: false,
    dimmed: false,
    confirm_open: false,
    confirm_hover: overlay::PauseExitHit::None,
    prev_dir: 0,
    prev_confirm: false,
    prev_cancel: false,
    prev_toggle: false,
    swallow_up: false,
    swallow_down: false,
    swallow_confirm: false,
    swallow_cancel: false,
    wrap_release_dir: 0,
});

fn current_game_locale() -> &'static str {
    "en-US"
}

/// Returns the most recently synced prompt style for the `EXIT GAME?` confirmation banner.
pub fn pause_exit_prompt_style() -> overlay::PausePromptStyle {
    match PAUSE_PROMPT_STYLE.load(Ordering::Acquire) {
        1 => overlay::PausePromptStyle::Xbox,
        2 => overlay::PausePromptStyle::PlayStation,
        _ => overlay::PausePromptStyle::Keys,
    }
}

/// Input-filtering outcome returned by [`poll_pause_exit`] on each input poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PauseExitPoll {
    /// Hide all pad and keyboard input from the game (banner open or sitting on `Exit Game`).
    pub block_all: bool,
    /// Bottom `EXIT GAME?` confirmation banner is open right now.
    pub confirm_open: bool,
    /// Suppress `UP` / left-stick-up / `VK_UP` / `W` from reaching the game.
    pub mask_up: bool,
    /// Suppress `DOWN` / left-stick-down / `VK_DOWN` / `S` from reaching the game.
    pub mask_down: bool,
    /// Suppress `A` / `Enter` until released.
    pub swallow_confirm: bool,
    /// Suppress `B` / `Esc` / `Backspace` until released.
    pub swallow_cancel: bool,
}

enum DimOp {
    None,
    Deselect(usize),
    Restore,
    ClearSaved,
}

/// Advances the native pause-menu `Exit Game` row and confirmation banner state machine.
///
/// Mirrors `HexAbyss/vice-patch`'s navigation (`src/features/exit-game/exit_game.cpp`):
/// - Pressing Down past `Settings` (or Up past `Map`) transfers selection to `Exit Game`
///   and dims the game's highlighted row using its own style-refresh function.
/// - Continuing in the same direction wraps cleanly to the opposite end of the game's list.
/// - Going back restores the game's highlight without moving it.
/// - Confirming or clicking opens the full-width bottom `EXIT GAME?` banner.
#[allow(clippy::too_many_arguments)]
pub fn poll_pause_exit(
    pause_hud: bool,
    f10_open: bool,
    dir: i8,
    confirm_down: bool,
    cancel_down: bool,
    toggle_down: bool,
    style: overlay::PausePromptStyle,
) -> PauseExitPoll {
    PAUSE_PROMPT_STYLE.store(style as u8, Ordering::Release);
    if !crate::pausemenu::enabled() {
        return PauseExitPoll::default();
    }

    let now = Instant::now();
    let list_vis = if pause_hud && !f10_open {
        crate::pausemenu::list_visible()
    } else {
        false
    };
    let mem_sel = if list_vis {
        crate::pausemenu::selected_row()
    } else {
        None
    };

    let mut sync_locale = false;
    let mut note_missing = false;
    let mut dim_op = DimOp::None;
    let mut show_row: Option<bool> = None;
    let mut show_banner: Option<overlay::PauseExitHit> = None;
    let mut trigger_exit = false;
    let mut log_shown_ms: Option<u64> = None;
    let mut log_opened_pad = false;

    let out = {
        let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
        if dir != -1 {
            st.swallow_up = false;
        }
        if dir != 1 {
            st.swallow_down = false;
        }
        if !confirm_down {
            st.swallow_confirm = false;
        }
        if !cancel_down {
            st.swallow_cancel = false;
        }
        if st.wrap_release_dir != 0 && dir != st.wrap_release_dir {
            st.wrap_release_dir = 0;
        }

        let dir_edge = if dir != 0 && dir != st.prev_dir { dir } else { 0 };
        let confirm_edge = confirm_down && !st.prev_confirm;
        let cancel_edge = cancel_down && !st.prev_cancel;
        let toggle_edge = toggle_down && !st.prev_toggle;
        st.prev_dir = dir;
        st.prev_confirm = confirm_down;
        st.prev_cancel = cancel_down;
        st.prev_toggle = toggle_down;

        if !pause_hud || f10_open {
            if st.dimmed {
                dim_op = if f10_open { DimOp::Restore } else { DimOp::ClearSaved };
                st.dimmed = false;
            }
            st.opened_at = None;
            st.locale_synced = false;
            st.missing_logged = false;
            st.shown_logged = false;
            st.last_sel = None;
            st.focus = None;
            st.hovered = false;
            st.confirm_open = false;
            st.confirm_hover = overlay::PauseExitHit::None;
            st.wrap_release_dir = 0;
            PauseExitPoll {
                block_all: false,
                confirm_open: false,
                mask_up: st.swallow_up,
                mask_down: st.swallow_down,
                swallow_confirm: st.swallow_confirm,
                swallow_cancel: st.swallow_cancel,
            }
        } else {
            let opened = *st.opened_at.get_or_insert(now);
            let elapsed = now.saturating_duration_since(opened);
            if !st.locale_synced {
                st.locale_synced = true;
                sync_locale = true;
            }

            if !list_vis && !st.confirm_open {
                if st.dimmed {
                    dim_op = DimOp::Restore;
                    st.dimmed = false;
                }
                st.focus = None;
                st.hovered = false;
                st.last_sel = None;
                if !st.missing_logged && elapsed >= PAUSE_EXIT_MISSING_LOG_DELAY && crate::pausemenu::list_addr() == 0 {
                    st.missing_logged = true;
                    note_missing = true;
                }
                PauseExitPoll {
                    block_all: false,
                    confirm_open: false,
                    mask_up: st.swallow_up,
                    mask_down: st.swallow_down,
                    swallow_confirm: st.swallow_confirm,
                    swallow_cancel: st.swallow_cancel,
                }
            } else if elapsed < PAUSE_EXIT_SHOW_DELAY && !st.confirm_open {
                if let Some(r) = mem_sel {
                    st.last_sel = Some((r, now));
                }
                PauseExitPoll {
                    block_all: false,
                    confirm_open: false,
                    mask_up: st.swallow_up,
                    mask_down: st.swallow_down,
                    swallow_confirm: st.swallow_confirm,
                    swallow_cancel: st.swallow_cancel,
                }
            } else if st.confirm_open {
                if style != overlay::PausePromptStyle::Keys && st.confirm_hover != overlay::PauseExitHit::None {
                    st.confirm_hover = overlay::PauseExitHit::None;
                }
                if confirm_edge {
                    st.confirm_open = false;
                    st.confirm_hover = overlay::PauseExitHit::None;
                    st.swallow_confirm = true;
                    trigger_exit = true;
                    PauseExitPoll {
                        block_all: true,
                        confirm_open: true,
                        mask_up: true,
                        mask_down: true,
                        swallow_confirm: true,
                        swallow_cancel: true,
                    }
                } else if cancel_edge || toggle_edge {
                    st.confirm_open = false;
                    st.confirm_hover = overlay::PauseExitHit::None;
                    st.swallow_cancel = cancel_edge;
                    if toggle_edge {
                        st.focus = None;
                        st.hovered = false;
                        if st.dimmed {
                            dim_op = DimOp::Restore;
                            st.dimmed = false;
                        }
                    } else {
                        show_row = Some(st.focus.is_some() || st.hovered);
                    }
                    PauseExitPoll {
                        block_all: st.focus.is_some() && !toggle_edge,
                        confirm_open: false,
                        mask_up: st.swallow_up,
                        mask_down: st.swallow_down,
                        swallow_confirm: st.swallow_confirm,
                        swallow_cancel: st.swallow_cancel,
                    }
                } else {
                    show_row = Some(true);
                    show_banner = Some(st.confirm_hover);
                    PauseExitPoll {
                        block_all: true,
                        confirm_open: true,
                        mask_up: true,
                        mask_down: true,
                        swallow_confirm: true,
                        swallow_cancel: true,
                    }
                }
            } else {
                // If the game itself lit a native row (e.g. mouse hover moved back
                // onto Map..Settings while we had dimmed a row), yield focus cleanly.
                if st.dimmed && mem_sel.is_some() {
                    st.focus = None;
                    st.hovered = false;
                    st.dimmed = false;
                    dim_op = DimOp::ClearSaved;
                }
                if let Some(r) = mem_sel {
                    st.last_sel = Some((r, now));
                }
                let sel = st
                    .last_sel
                    .filter(|(_, t)| st.dimmed || now.saturating_duration_since(*t) < PAUSE_EXIT_SEL_HOLD)
                    .map(|(r, _)| r);

                if !st.shown_logged {
                    st.shown_logged = true;
                    log_shown_ms = Some(elapsed.as_millis() as u64);
                }

                let mut block_all = false;
                let mut mask_up = st.swallow_up;
                let mut mask_down = st.swallow_down;

                if let Some(from_row) = st.focus {
                    let from_top = from_row == 0;
                    if toggle_edge {
                        st.focus = None;
                        st.hovered = false;
                        if st.dimmed {
                            dim_op = DimOp::Restore;
                            st.dimmed = false;
                        }
                    } else if cancel_edge {
                        // Let Back/Esc close the game's pause menu as usual.
                        st.focus = None;
                        st.hovered = false;
                        if st.dimmed {
                            dim_op = DimOp::Restore;
                            st.dimmed = false;
                        }
                    } else if confirm_edge {
                        st.confirm_open = true;
                        st.confirm_hover = overlay::PauseExitHit::None;
                        st.swallow_confirm = true;
                        block_all = true;
                        log_opened_pad = true;
                        show_banner = Some(overlay::PauseExitHit::None);
                    } else if dir_edge == -1 {
                        st.focus = None;
                        if from_top {
                            // Came from Map via Up: Up again wraps in-game to Settings.
                            st.dimmed = false;
                            dim_op = DimOp::ClearSaved;
                            st.wrap_release_dir = -1;
                        } else {
                            // Came from Settings via Down: Up returns to Settings (already parked).
                            if st.dimmed {
                                dim_op = DimOp::Restore;
                                st.dimmed = false;
                            }
                            st.swallow_up = true;
                            mask_up = true;
                        }
                    } else if dir_edge == 1 {
                        st.focus = None;
                        if !from_top {
                            // Came from Settings via Down: Down again wraps in-game to Map.
                            st.dimmed = false;
                            dim_op = DimOp::ClearSaved;
                            st.wrap_release_dir = 1;
                        } else {
                            // Came from Map via Up: Down returns to Map (already parked).
                            if st.dimmed {
                                dim_op = DimOp::Restore;
                                st.dimmed = false;
                            }
                            st.swallow_down = true;
                            mask_down = true;
                        }
                    } else {
                        block_all = true;
                    }
                } else {
                    if sel == Some(0) && st.wrap_release_dir != -1 {
                        mask_up = true;
                    }
                    if sel == Some(LAST_NATIVE_ROW) && st.wrap_release_dir != 1 {
                        mask_down = true;
                    }
                    if sel == Some(LAST_NATIVE_ROW) && dir_edge == 1 && st.wrap_release_dir != 1 {
                        st.focus = Some(LAST_NATIVE_ROW);
                        st.swallow_down = true;
                        block_all = true;
                    } else if sel == Some(0) && dir_edge == -1 && st.wrap_release_dir != -1 {
                        st.focus = Some(0);
                        st.swallow_up = true;
                        block_all = true;
                    }
                }

                let lit = st.confirm_open || st.focus.is_some() || st.hovered;
                if matches!(dim_op, DimOp::None) {
                    if lit && !st.dimmed {
                        if let Some(row) = st.focus.or(sel) {
                            dim_op = DimOp::Deselect(row);
                            st.dimmed = true;
                        }
                    } else if !lit && st.dimmed {
                        dim_op = DimOp::Restore;
                        st.dimmed = false;
                    }
                }

                if !trigger_exit {
                    show_row = Some(lit);
                }

                PauseExitPoll {
                    block_all,
                    confirm_open: st.confirm_open,
                    mask_up,
                    mask_down,
                    swallow_confirm: st.swallow_confirm,
                    swallow_cancel: st.swallow_cancel,
                }
            }
        }
    };

    if sync_locale {
        overlay::set_pause_exit_locale(current_game_locale());
    }
    if note_missing {
        crate::pausemenu::note_missing_list();
    }
    if let Some(ms) = log_shown_ms {
        tracing::info!(ms, "pausemenu: Exit Game row shown");
    }
    if log_opened_pad {
        tracing::info!("pausemenu: Exit Game confirmation opened from pause row");
    }
    match dim_op {
        DimOp::None => {}
        DimOp::Deselect(row) => {
            if !crate::pausemenu::queue_deselect(row) {
                let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
                st.dimmed = false;
            }
        }
        DimOp::Restore => crate::pausemenu::queue_restore(),
        DimOp::ClearSaved => crate::pausemenu::clear_saved(),
    }
    match show_row {
        Some(lit) => overlay::show_pause_dock(lit),
        None => {
            PAUSE_DOCK_HOVERED.store(false, Ordering::Relaxed);
            overlay::hide_pause_dock();
        }
    }
    match show_banner {
        Some(hover) => overlay::show_pause_exit_confirm(style, hover),
        None => overlay::hide_pause_exit_confirm(),
    }
    if trigger_exit {
        crate::modules::lifecycle::end_title("exit from pause menu", Box::new(|| {}));
    }
    out
}

pub fn set_pause_dock_hover(hovered: bool) {
    PAUSE_DOCK_HOVERED.store(hovered, Ordering::Relaxed);
    let mut dim_op = DimOp::None;
    let lit = {
        let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
        if st.confirm_open || !overlay::pause_dock_visible() || super::menu_open() {
            return;
        }
        if st.hovered == hovered && (hovered || st.focus.is_none()) {
            return;
        }
        st.hovered = hovered;
        if hovered {
            if !st.dimmed
                && let Some(row) = st.focus.or_else(|| st.last_sel.map(|(r, _)| r))
            {
                dim_op = DimOp::Deselect(row);
                st.dimmed = true;
            }
        } else {
            st.focus = None;
            if st.dimmed {
                dim_op = DimOp::Restore;
                st.dimmed = false;
            }
        }
        st.hovered || st.focus.is_some()
    };
    if hovered {
        MENU_FROM_PAD.store(false, Ordering::Relaxed);
        PAUSE_PROMPT_STYLE.store(overlay::PausePromptStyle::Keys as u8, Ordering::Release);
    }
    match dim_op {
        DimOp::Deselect(row) => {
            if !crate::pausemenu::queue_deselect(row) {
                let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
                st.dimmed = false;
            }
        }
        DimOp::Restore => crate::pausemenu::queue_restore(),
        _ => {}
    }
    overlay::show_pause_dock(lit);
}

/// Opens the bottom `EXIT GAME?` confirmation banner from a mouse click on the `Exit Game` row.
pub fn open_from_pause_dock() -> bool {
    if super::menu_open() {
        return false;
    }
    let mut dim_row = None;
    {
        let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
        if st.confirm_open {
            return false;
        }
        st.confirm_open = true;
        st.hovered = true;
        st.confirm_hover = overlay::PauseExitHit::None;
        st.prev_confirm = true;
        st.prev_cancel = true;
        st.prev_toggle = true;
        if !st.dimmed {
            dim_row = st.focus.or_else(|| st.last_sel.map(|(r, _)| r));
            if dim_row.is_some() {
                st.dimmed = true;
            }
        }
    }
    if let Some(row) = dim_row
        && !crate::pausemenu::queue_deselect(row)
    {
        let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
        st.dimmed = false;
    }
    MENU_FROM_PAD.store(false, Ordering::Relaxed);
    PAUSE_PROMPT_STYLE.store(overlay::PausePromptStyle::Keys as u8, Ordering::Release);
    mnk::MENU_OPEN.store(true, Ordering::Relaxed);
    overlay::show_pause_dock(true);
    overlay::show_pause_exit_confirm(overlay::PausePromptStyle::Keys, overlay::PauseExitHit::None);
    tracing::info!("pausemenu: Exit Game confirmation opened from row click");
    true
}

pub fn set_pause_exit_confirm_hover(hit: overlay::PauseExitHit) {
    let repaint = {
        let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
        if !st.confirm_open || st.confirm_hover == hit {
            false
        } else {
            st.confirm_hover = hit;
            true
        }
    };
    if repaint {
        MENU_FROM_PAD.store(false, Ordering::Relaxed);
        PAUSE_PROMPT_STYLE.store(overlay::PausePromptStyle::Keys as u8, Ordering::Release);
        overlay::show_pause_exit_confirm(overlay::PausePromptStyle::Keys, hit);
    }
}

pub fn click_pause_exit_confirm(hit: overlay::PauseExitHit) {
    match hit {
        overlay::PauseExitHit::Exit => {
            {
                let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
                if !st.confirm_open {
                    return;
                }
                st.confirm_open = false;
                st.confirm_hover = overlay::PauseExitHit::None;
            }
            overlay::hide_pause_exit_confirm();
            crate::modules::lifecycle::end_title("exit from pause menu", Box::new(|| {}));
        }
        overlay::PauseExitHit::Cancel => {
            let lit = {
                let mut st = PAUSE_EXIT.lock().unwrap_or_else(|e| e.into_inner());
                if !st.confirm_open {
                    return;
                }
                st.confirm_open = false;
                st.confirm_hover = overlay::PauseExitHit::None;
                st.swallow_cancel = true;
                st.focus.is_some() || st.hovered
            };
            overlay::hide_pause_exit_confirm();
            overlay::show_pause_dock(lit);
        }
        overlay::PauseExitHit::None => {}
    }
}

pub fn handle_pointer_move(x: i32, y: i32, cw: u32, ch: u32, left_down: bool) {
    if !super::menu_open() {
        return;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    if !s.menu.open || classic(s) {
        return;
    }
    if super::look::handle_pointer_move(s, x, y, cw, ch, left_down) {
        show(s);
    }
}

pub fn handle_pointer_release() {
    if !super::menu_open() {
        return;
    }
    let mut guard = state();
    if let Some(s) = guard.as_mut() {
        super::look::handle_pointer_release(s);
    }
}

pub fn handle_pointer_button(right: bool, x: i32, y: i32, cw: u32, ch: u32) -> bool {
    if !super::menu_open() {
        return false;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    if !s.menu.open || classic(s) {
        return false;
    }
    let (handled, redraw) = super::look::handle_pointer_button(s, right, x, y, cw, ch);
    if redraw && s.menu.open {
        show(s);
    }
    handled
}

pub fn handle_pointer_wheel(delta: i16, x: i32, y: i32, cw: u32, ch: u32) -> bool {
    if !super::menu_open() {
        return false;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    if !s.menu.open || classic(s) {
        return false;
    }
    let (handled, redraw) = super::look::handle_pointer_wheel(s, delta, x, y, cw, ch);
    if redraw && s.menu.open {
        show(s);
    }
    handled
}

pub fn is_rebind_cancel_hit(x: i32, y: i32, cw: u32, ch: u32) -> bool {
    super::menu_open() && super::keybinds::is_rebind_cancel_hit(x, y, cw, ch)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BackPads {
    pub held: u32,
    pub ids: [u64; BACK_PADS],
}

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);
/// Bound the wait for neutral input after closing (#1078, @oVolkra's #1118).
const SWALLOW_MAX: Duration = Duration::from_secs(2);

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

const PICTURE_PAGE: usize = 0;
const HDR_FX_PAGE: usize = 1;
const UNTESTED_PAGE: usize = 2;
const CONTROLS_PAGE: usize = 3;
const PAGE_COUNT: usize = 4;
const PAGE_NAMES: [&str; PAGE_COUNT] = ["Picture", "HDR & FX", "Untested", "Controls"];

const AIM_SENS_STEPS: &[f32] = &[
    0.0004, 0.0006, 0.0008, 0.0010, 0.0012, 0.0015, 0.0018, 0.0022, 0.0026, 0.0030, 0.0040, 0.0050,
    0.0060,
];

const STICK_SENS_STEPS: &[f32] = &[0.045, 0.075, 0.100, 0.135, 0.175, 0.220, 0.280, 0.350];

#[derive(Clone, Copy, Debug)]
enum ControlRow {
    PadSetting(usize),
    AimSensitivity,
    StickSensitivity,
    InvertY,
    SprintMode,
    KeyboardDriving,
    VehicleAutoCenter,
    NativeActions,
    WheelWeaponSwitch,
    AutoPadLayout,
    PromptStyle,
    Bind(usize),
    ResetDefaults,
}

fn control_rows(s: &State) -> Vec<ControlRow> {
    let mut rows: Vec<_> = on_page(s, CONTROLS_PAGE).into_iter().map(ControlRow::PadSetting).collect();
    rows.extend([
        ControlRow::AimSensitivity,
        ControlRow::StickSensitivity,
        ControlRow::InvertY,
        ControlRow::SprintMode,
        ControlRow::KeyboardDriving,
        ControlRow::VehicleAutoCenter,
        ControlRow::NativeActions,
        ControlRow::WheelWeaponSwitch,
        ControlRow::AutoPadLayout,
        ControlRow::PromptStyle,
    ]);
    for i in 0..mnk::CONTROLS.len() {
        rows.push(ControlRow::Bind(i));
    }
    rows.push(ControlRow::ResetDefaults);
    rows
}

#[cfg(test)]
pub(crate) fn first_binding_row() -> usize {
    let s = state();
    control_rows(s.as_ref().unwrap()).iter().position(|r| matches!(r, ControlRow::Bind(0))).unwrap()
}

fn nearest_idx(steps: &[f32], cur: f32) -> usize {
    steps
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - cur).abs().total_cmp(&(*b - cur).abs()))
        .map_or(0, |(i, _)| i)
}

#[derive(Debug)]
struct Rebind {
    control_idx: usize,
    /// Wait for the Enter/A press that started rebinding to be released first.
    wait_release: bool,
    /// A key already down when capture starts is not the player's next press.
    ignored: Vec<u8>,
    /// Slot & scope when triggered from Hurricane's painted Key Bindings tab.
    slot: Option<mouse::BindSlot>,
    scope: mouse::BindScope,
    label: String,
    /// Uses `mouse::CONTROLS` index instead of `mnk::CONTROLS` when started from painted F10.
    painted: bool,
}

impl Rebind {
    fn next_key(&mut self, raw_vks: &[u8]) -> Option<u8> {
        self.ignored.retain(|key| raw_vks.contains(key));
        let mut fresh = raw_vks.iter().copied().filter(|vk| *vk != 0 && !self.ignored.contains(vk));
        fresh.clone().find(|&vk| !matches!(vk, 0x10..=0x12 | 0xA0..=0xA5)).or_else(|| fresh.next())
    }
}

struct CloseHold {
    /// Only closing buttons held continuously since close can outlast the deadline.
    sources: u32,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct Menu {
    pub(super) open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default on settings pages).
    edit: Option<usize>,
    /// Present only while the FOV row is visible on HDR & FX.
    slider: Option<fov::Slider>,
    /// While listening for a key or Mouse1..Mouse5 click to rebind.
    rebind: Option<Rebind>,
    pub(super) rebind_next: Vec<usize>,
    pub(super) rebind_got: Vec<(usize, u8)>,
    /// What was held at the last poll.
    held: u32,
    back_ids: [u64; BACK_PADS],
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    swallow: Option<CloseHold>,
    /// A line for the next panel (status / feedback note).
    pub(super) note: Option<String>,
    /// Key armed for two-step confirmation before saving a shader-rebuilding change.
    pub(super) shader_confirm: Option<String>,
    /// The advisor's generation the `Limiter:` row was drawn at
    /// (`larp_gpu::overlay::advisor::generation`).
    limiter_seen: u64,
    values: Option<BTreeMap<String, String>>,
    /// State of Hurricane's painted Obsidian-Plum F10 menu.
    pub(super) look: super::look::Place,
}

fn values(s: &mut State) -> BTreeMap<String, String> {
    match &s.menu.values {
        Some(v) => v.clone(),
        None => super::menu_values(&s.path),
    }
}

pub(super) fn value(s: &State, key: &str) -> Option<String> {
    match &s.menu.values {
        Some(v) => v.get(key).cloned(),
        None => super::menu_values(&s.path).remove(key),
    }
}

pub(super) fn set_value(s: &mut State, key: &str, to: Option<&str>) {
    let mut v = values(s);
    match to {
        Some(to) => {
            v.insert(key.to_owned(), to.to_owned());
        }
        None => {
            v.remove(key);
        }
    }
    let text: String = v.iter().map(|(k, x)| format!("{k} = {x}\n")).collect();
    s.menu.values = Some(v);
    if let Err(e) = save_raw(&super::menu_path(&s.path), &text) {
        println!("settings       menu: menu file not written ({e})");
    }
}

pub(super) fn classic(s: &State) -> bool {
    value(s, "style").as_deref() == Some("classic")
}

#[cfg(test)]
pub(super) fn set_classic_in_memory(s: &mut State) {
    let mut v = values(s);
    v.insert("style".to_owned(), "classic".to_owned());
    s.menu.values = Some(v);
}

#[cfg(test)]
impl Menu {
    pub(super) fn classic_for_test() -> Self {
        let mut m = Self::default();
        m.values = Some(BTreeMap::from([("style".to_owned(), "classic".to_owned())]));
        m
    }
}

pub(super) fn series_s(s: &State) -> bool {
    match value(s, "console").as_deref() {
        Some("series-s") => true,
        Some("series-x") => false,
        _ => crate::console::current() == crate::console::Console::SeriesS,
    }
}

pub(super) fn console_fixed() -> bool {
    super::CONSOLE_FROM_COMMAND_LINE.load(Ordering::Relaxed)
}

pub(super) const SEES: [u8; 9] = [0, 10, 20, 30, 40, 50, 60, 70, 80];
pub(super) const SEE_DEFAULT: u8 = 20;

pub(super) fn see(s: &State) -> u8 {
    value(s, "see")
        .and_then(|v| v.parse().ok())
        .filter(|v| SEES.contains(v))
        .unwrap_or(SEE_DEFAULT)
}

pub(super) fn set_see(s: &mut State, to: u8) {
    set_value(s, "see", Some(&to.to_string()));
}

pub(super) fn switch_console(s: &mut State) {
    let to = !series_s(s);
    set_value(s, "console", Some(if to { "series-s" } else { "series-x" }));
    println!(
        "settings       menu: console at the next start -> {}",
        if to { "Series S" } else { "Series X" }
    );
}

pub(super) fn switch_style(s: &mut State) {
    let to = !classic(s);
    set_value(s, "style", Some(if to { "classic" } else { "new" }));
}

pub(super) fn current_vendor() -> larp_gpu::HostVendor {
    larp_gpu::host_vendor()
}

pub(super) fn key_visible_for_vendor(vendor: larp_gpu::HostVendor, key: &str) -> bool {
    let non_nvidia = matches!(
        vendor,
        larp_gpu::HostVendor::Amd | larp_gpu::HostVendor::Intel | larp_gpu::HostVendor::Other
    );
    match key {
        "*heap"
        | "nvapi_cvv"
        | "+fg_backend"
        | "+mfg_unlocker"
        | "ray_reconstruction"
        | "neural_rendering"
        | "neural_rendering_scale"
        | "frame_warp"
        | "frame_warp_reach"
        | "upscaler_sharpener" => !non_nvidia,
        "reflex" => !matches!(vendor, larp_gpu::HostVendor::Intel | larp_gpu::HostVendor::Other),
        _ => true,
    }
}

pub(super) fn visible_picks_for_vendor(
    vendor: larp_gpu::HostVendor,
    def: &larp_game::settings::Setting,
) -> Vec<Pick> {
    visible_picks_for_host(vendor, super::display_native_size(), def)
}

pub(super) fn visible_picks_for_host(
    vendor: larp_gpu::HostVendor,
    display: Option<(u32, u32)>,
    def: &larp_game::settings::Setting,
) -> Vec<Pick> {
    let non_nvidia = matches!(
        vendor,
        larp_gpu::HostVendor::Amd | larp_gpu::HostVendor::Intel | larp_gpu::HostVendor::Other
    );
    let mut picks = Vec::with_capacity(def.choices.len() + 1);
    picks.push(None);
    for (i, choice) in def.choices.iter().enumerate() {
        if non_nvidia && matches!(def.target, Target::Upscaler | Target::FrameGenerator) && choice.text == "dlss" {
            continue;
        }
        if vendor == larp_gpu::HostVendor::Amd && def.target == Target::Reflex && choice.text == "boost" {
            continue;
        }
        if matches!(def.target, Target::Upscaler | Target::FrameGenerator)
            && matches!(choice.text, "dittosr" | "ditto")
        {
            continue;
        }
        if matches!(def.target, Target::OutputSize { .. })
            && let Some((dw, dh)) = display
        {
            let (w, h) = larp_game::settings::size_of(choice.value);
            if w > dw || h > dh {
                continue;
            }
        }
        if hidden(def, i + 1) {
            continue;
        }
        picks.push(Some(i));
    }
    picks
}

pub(super) fn setting_label_for_vendor(
    vendor: larp_gpu::HostVendor,
    def: &larp_game::settings::Setting,
) -> &str {
    if vendor == larp_gpu::HostVendor::Amd && def.key == "reflex" {
        return larp_core::i18n::lookup("setting.antilag2.label").unwrap_or("AMD Anti-Lag 2");
    }
    let key = format!("setting.{}.label", def.key);
    larp_core::i18n::lookup(&key).unwrap_or(def.label)
}

pub(super) fn setting_about_for_vendor(
    vendor: larp_gpu::HostVendor,
    def: &larp_game::settings::Setting,
) -> &str {
    if vendor == larp_gpu::HostVendor::Amd && def.key == "reflex" {
        return larp_core::i18n::lookup("setting.antilag2.about")
            .unwrap_or("AMD Radeon Anti-Lag 2 low-latency pacing (automatically paused while Frame Generation runs).");
    }
    let key = format!("setting.{}.about", def.key);
    larp_core::i18n::lookup(&key).unwrap_or(def.about)
}

pub(super) fn setting_label(def: &larp_game::settings::Setting) -> &str {
    setting_label_for_vendor(current_vendor(), def)
}

pub(super) fn setting_about(def: &larp_game::settings::Setting) -> &str {
    setting_about_for_vendor(current_vendor(), def)
}

pub(super) fn asking(s: &State) -> Option<(usize, usize, usize)> {
    let at = s.menu.rebind_got.len() + 1;
    s.menu
        .rebind
        .as_ref()
        .map(|r| (r.control_idx, at, at + s.menu.rebind_next.len()))
}

pub(super) fn asking_label(s: &State) -> Option<String> {
    s.menu
        .rebind
        .as_ref()
        .filter(|r| !r.label.is_empty())
        .map(|r| r.label.clone())
}

pub(super) fn start_rebind(s: &mut State, control_idx: usize) {
    mnk::set_capturing_rebind(true);
    s.menu.rebind = Some(Rebind {
        control_idx,
        wait_release: true,
        ignored: Vec::new(),
        slot: None,
        scope: mouse::BindScope::Global,
        label: String::new(),
        painted: true,
    });
    s.menu.note = Some("Press any keyboard key or Mouse1-5 (Esc cancels, Del clears).".to_owned());
}

pub(super) fn start_rebind_slot(
    s: &mut State,
    control_idx: usize,
    slot: mouse::BindSlot,
    scope: mouse::BindScope,
    label: String,
) {
    mnk::set_capturing_rebind(true);
    s.menu.rebind = Some(Rebind {
        control_idx,
        wait_release: true,
        ignored: Vec::new(),
        slot: Some(slot),
        scope,
        label,
        painted: true,
    });
    s.menu.note = Some("Press any keyboard key or Mouse1-5 (Esc cancels, Del clears).".to_owned());
}

pub(super) fn cancel_rebind(s: &mut State) {
    if s.menu.rebind.take().is_some() {
        mnk::set_capturing_rebind(false);
        s.menu.rebind_got.clear();
        s.menu.rebind_next.clear();
        s.menu.note = Some("Rebind cancelled.".to_owned());
    }
}

pub(super) fn set_keyboard_driving(s: &mut State, on: bool) {
    s.menu.note = mouse::set_keyboard_driving(on).err();
}

pub(super) fn set_smooth_steering(s: &mut State, on: bool) {
    s.menu.note = mouse::set_smooth_steering(on).err();
}

pub(super) fn set_flight_mouse(s: &mut State, on: bool) {
    s.menu.note = mouse::set_flight_mouse(on).err();
}

/// Split `[picture]` only in F10. New settings stay on Picture unless routed here.
fn picture_page(key: &str) -> usize {
    match key {
        "hdr" | "hdr_peak_brightness" | "hdr_black_level" | "hdr_brightness" | "hdr_paper_white"
        | "gamma" | "first_person" | "first_person_fov" | "depth_of_field" | "vignette"
        | "aim_vignette" | "dark_edges" | "heat_haze" | "motion_blur" | "motion_blur_limit"
        | "motion_blur_scale" | "scaling_mode" | "taa" | "sync_interval" | "rain_fix"
        | "panel_scale" | "perf_alerts" => HDR_FX_PAGE,
        "left_stick_sensitivity" | "left_stick_curve" | "right_stick_sensitivity" | "right_stick_curve" => CONTROLS_PAGE,
        _ => PICTURE_PAGE,
    }
}

/// Visible option indices in the settings table's order.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    (0..s.opts.len())
        .filter(|&i| {
            let def = s.opts[i].def;
            if def.at_launch() || def.ini_only() {
                return false;
            }
            match def.page {
                Page::Picture => picture_page(def.key) == page,
                Page::Untested => page == UNTESTED_PAGE,
            }
        })
        .collect()
}

fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Hide Native when the active profile, output or backend cannot use it.
/// Recheck on confirmation too, in case the backend changed while editing.
fn hidden(def: &larp_game::settings::Setting, index: usize) -> bool {
    matches!(def.target, Target::UpscalerScale)
        && pick(index).is_some_and(|i| def.choices[i].value == 1.0)
        && !larp_gpu::dlss::native_available()
}

/// The next choice from `from` by `step` (1 or `n - 1`) of `n`, past those
/// the menu leaves out.
fn step_choice(def: &larp_game::settings::Setting, from: usize, step: usize, n: usize) -> usize {
    let mut at = from;
    for _ in 0..n {
        at = (at + step) % n;
        if !hidden(def, at) {
            break;
        }
    }
    at
}

/// The menu's share of a poll of the input (without raw keyboard keys).
pub fn input(held: u32, anything: bool) -> bool {
    input_with_keys(held, anything, &[])
}

/// The menu's share of a poll of the input: `held` actions, `anything` pressed,
/// and `raw_vks` (currently held keyboard virtual keys for live key rebinding).
/// Returns true if the title is to get no input from this poll.
pub fn input_with_keys(held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    input_with_pad_ids(held, anything, raw_vks, [0; BACK_PADS]).0
}

/// Return full capture and the individual closing presses still hidden
/// from gameplay together, using the same poll and connection identities.
pub(crate) fn input_with_pad_ids(held: u32, anything: bool, raw_vks: &[u8], ids: [u64; BACK_PADS]) -> (bool, u32) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return (false, 0);
    };
    let taken = poll_with_pad_ids(s, held, anything, raw_vks, ids);
    (taken, s.menu.swallow.as_ref().map_or(0, |hold| hold.sources))
}

fn poll_with_pad_ids(s: &mut State, held: u32, anything: bool, raw_vks: &[u8], ids: [u64; BACK_PADS]) -> bool {
    // Retire a replaced connection permanently, even if it returns during grace.
    // Leave the navigation mask alone so uninterrupted B is still one Back edge.
    if let Some(hold) = &mut s.menu.swallow {
        for (slot, (&old, &new)) in s.menu.back_ids.iter().zip(&ids).enumerate() {
            if old != new {
                hold.sources &= !(PAD_BACK << slot);
            }
        }
    }
    s.menu.back_ids = ids;
    poll(s, held, anything, raw_vks)
}

fn poll(s: &mut State, held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    // The settings import's file dialog runs on a thread of its own: take its
    // result, and give the title and the menu nothing while it is open.
    if let Some(result) = super::share::take_picked() {
        let note = super::share::finish_pick(s, result);
        s.menu.note = Some(note);
        s.menu.held = held;
        if s.menu.open {
            show(s);
        }
        return true;
    }
    if super::share::picking() {
        s.menu.held = held;
        return true;
    }
    // Switching between Escape and B without releasing both is still one
    // Back action, but a different button must not prolong the closing press.
    let escape_pressed = held & BACK != 0 && s.menu.held & BACK == 0;
    let mut pressed = held & !s.menu.held & !BACK_SOURCES;
    if held & BACK_SOURCES != 0 && s.menu.held & BACK_SOURCES == 0 {
        pressed |= BACK;
    }
    s.menu.held = held;

    // F10 is reserved even while waiting for Enter/A to go up or capturing
    // a new binding. Neither a stuck key nor a simultaneous click can trap it.
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close_with(s, TOGGLE);
        } else {
            s.menu.open = true;
            super::set_menu_open(true);
            mnk::MENU_OPEN.store(true, Ordering::Relaxed);
            overlay::hide_pause_dock();
            s.menu.swallow = None;
            show(s);
        }
        return true;
    }

    // While listening for a rebind, capture the next keyboard key or Mouse1..Mouse5 click.
    if s.menu.open
        && let Some(rb) = &mut s.menu.rebind
    {
        if rb.wait_release && !escape_pressed {
            mnk::set_capturing_rebind(false);
            let _ = mnk::take_rebind_mouse_vk();
            if held & CONFIRM == 0 {
                rb.wait_release = false;
                rb.ignored.extend_from_slice(raw_vks);
                mnk::set_capturing_rebind(true);
            }
            return true;
        }
        let mouse_vk = mnk::take_rebind_mouse_vk();
        let key_vk = if escape_pressed { Some(0x1b) } else { mouse_vk.or_else(|| rb.next_key(raw_vks)) };
        if let Some(vk) = key_vk {
            mnk::set_capturing_rebind(false);
            let rb = s.menu.rebind.take().unwrap();
            s.menu.repeat = None;
            if vk == 0x1B /* Esc */ {
                s.menu.rebind_next.clear();
                s.menu.rebind_got.clear();
                s.menu.note = Some("Rebind cancelled.".to_owned());
            } else if rb.painted {
                if let Some(slot) = rb.slot {
                    super::look::finish_slot_rebind(s, rb.control_idx, slot, rb.scope, rb.label, vk);
                } else {
                    s.menu.rebind_got.push((rb.control_idx, vk));
                    if let Some(next_idx) = (!s.menu.rebind_next.is_empty()).then(|| s.menu.rebind_next.remove(0)) {
                        start_rebind(s, next_idx);
                    } else {
                        let got = std::mem::take(&mut s.menu.rebind_got);
                        for (cidx, gvk) in got {
                            if let Some(meta) = mouse::CONTROLS.get(cidx) {
                                let target_vk = (gvk != 0x2E).then_some(gvk);
                                if let Err(e) = mouse::set_control_slot(meta.key, mouse::BindSlot::Primary, target_vk) {
                                    s.menu.note = Some(e);
                                }
                            }
                        }
                    }
                }
            } else {
                let meta = mnk::CONTROLS[rb.control_idx];
                if vk == 0x2E /* Delete */ {
                    s.menu.note = Some(match mnk::set_binding(meta.key, None) {
                        Ok(path) => format!(
                            "Cleared {} (saved {}).",
                            meta.label,
                            path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                        ),
                        Err(e) => format!("Cleared {}, could not save ({e}).", meta.label),
                    });
                } else {
                    let name = mnk::vk_name(vk);
                    s.menu.note = Some(match mnk::set_binding(meta.key, Some(vk)) {
                        Ok(path) => format!(
                            "Bound {} -> {name} ({}).",
                            meta.label,
                            path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                        ),
                        Err(e) => format!("Could not bind {} -> {name} ({e}).", meta.label),
                    });
                }
            }
            show(s);
        }
        return true;
    }

    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        change(s, o, Some(usize::from(!crate::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    if !s.menu.open {
        if let Some(hold) = &mut s.menu.swallow {
            hold.sources &= held;
            if anything && Instant::now() < hold.deadline {
                return true;
            }
            if hold.sources == 0 {
                s.menu.swallow = None;
            }
        }
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    let mut need_show = false;
    if act != 0 {
        act_on(s, act);
        need_show = s.menu.open;
    }
    if s.menu.open
        && !classic(s)
        && super::look::handle_extra_keys(s, raw_vks, held, pressed)
    {
        need_show = true;
    }
    if need_show {
        show(s);
    } else if s.menu.open && classic(s) && (fov::mouse(s) || s.menu.limiter_seen != advisor::generation()) {
        show(s);
    }
    true
}

pub(super) fn close(s: &mut State) {
    close_with(s, BACK_SOURCES);
}

fn close_with(s: &mut State, sources: u32) {
    fov::cancel(s);
    s.menu.slider = None;
    mnk::set_capturing_rebind(false);
    MENU_HOVER_INTERACTIVE.store(false, Ordering::Relaxed);
    super::look::on_close(s);
    s.menu.open = false;
    super::set_menu_open(false);
    mnk::MENU_OPEN.store(false, Ordering::Relaxed);
    s.menu.edit = None;
    s.menu.rebind = None;
    s.menu.rebind_next.clear();
    s.menu.rebind_got.clear();
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.shader_confirm = None;
    s.menu.swallow = Some(CloseHold {
        sources: s.menu.held & sources,
        deadline: Instant::now() + SWALLOW_MAX,
    });
    overlay::hide();
}

fn control_choice_count(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => AIM_SENS_STEPS.len(),
        ControlRow::StickSensitivity => STICK_SENS_STEPS.len(),
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::AutoPadLayout
        | ControlRow::WheelWeaponSwitch => 2,
        ControlRow::SprintMode => mnk::SprintMode::ALL.len(),
        ControlRow::VehicleAutoCenter => 3,
        ControlRow::PromptStyle => mnk::PromptMode::ALL.len(),
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_current_idx(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => nearest_idx(AIM_SENS_STEPS, mnk::aim_sensitivity()),
        ControlRow::StickSensitivity => nearest_idx(STICK_SENS_STEPS, mnk::stick_sensitivity()),
        ControlRow::InvertY => usize::from(mnk::invert_y()),
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .iter()
            .position(|&m| m == mnk::sprint_mode())
            .unwrap_or(0),
        ControlRow::KeyboardDriving => usize::from(mnk::keyboard_driving_setting()),
        ControlRow::VehicleAutoCenter => match mnk::vehicle_auto_center_mode() {
            AutoCenterMode::Off => 0,
            AutoCenterMode::Auto => 1,
            AutoCenterMode::On => 2,
        },
        ControlRow::NativeActions => usize::from(mnk::native_actions_enabled()),
        ControlRow::WheelWeaponSwitch => usize::from(mnk::wheel_weapon_switch_enabled()),
        ControlRow::AutoPadLayout => usize::from(mnk::auto_pad_layout_enabled()),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .iter()
            .position(|&m| m == mnk::prompt_mode())
            .unwrap_or(0),
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_choice_text(row: ControlRow, idx: usize) -> String {
    match row {
        ControlRow::AimSensitivity => {
            format!("{:.4}", AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)])
        }
        ControlRow::StickSensitivity => {
            format!("{:.3}", STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)])
        }
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::AutoPadLayout
        | ControlRow::WheelWeaponSwitch => {
            if idx != 0 { "on" } else { "off" }.to_owned()
        }
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::VehicleAutoCenter => match idx {
            0 => "off",
            1 => "auto (1.5s)",
            _ => "on",
        }
        .to_owned(),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => String::new(),
    }
}

fn apply_control_choice(s: &mut State, row: ControlRow, idx: usize) {
    let file_label = |p: &std::path::Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("bindings.ini")
            .to_owned()
    };
    let res = match row {
        ControlRow::AimSensitivity => {
            let v = AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)];
            mnk::set_aim_sensitivity(v).map(|p| format!("AimSensitivity -> {v:.4} ({})", file_label(&p)))
        }
        ControlRow::StickSensitivity => {
            let v = STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)];
            mnk::set_stick_sensitivity(v).map(|p| format!("Sensitivity -> {v:.3} ({})", file_label(&p)))
        }
        ControlRow::InvertY => {
            let on = idx != 0;
            mnk::set_invert_y(on).map(|p| {
                format!("InvertY -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::SprintMode => {
            let mode = mnk::SprintMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_sprint_mode(mode)
                .map(|p| format!("SprintMode -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::KeyboardDriving => {
            let on = idx != 0;
            mnk::set_keyboard_driving(on).map(|p| {
                format!("KeyboardDriving -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::VehicleAutoCenter => {
            let mode = match idx {
                0 => AutoCenterMode::Off,
                1 => AutoCenterMode::Auto,
                _ => AutoCenterMode::On,
            };
            mnk::set_vehicle_auto_center_mode(mode)
                .map(|p| format!("VehicleAutoCenter -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::NativeActions => {
            let on = idx != 0;
            mnk::set_native_actions_enabled(on).map(|p| {
                format!("NativeActions -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::WheelWeaponSwitch => {
            let on = idx != 0;
            mnk::set_wheel_weapon_switch_enabled(on).map(|p| {
                format!(
                    "WheelWeaponSwitch -> {} ({})",
                    if on { "on" } else { "off" },
                    file_label(&p)
                )
            })
        }
        ControlRow::AutoPadLayout => {
            let on = idx != 0;
            mnk::set_auto_pad_layout(on).map(|p| {
                format!("AutoPadLayout -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::PromptStyle => {
            let mode = mnk::PromptMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_prompt_mode(mode).map(|p| {
                format!("Prompts -> {} (next start, {})", mode.as_str(), file_label(&p))
            })
        }
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => return,
    };
    s.menu.note = Some(match res {
        Ok(msg) => msg,
        Err(e) => format!("Could not save bindings.ini ({e})."),
    });
}

pub(super) const SHADER_CONFIRM_NOTE: &str =
    "Changing this rebuilds shaders on next launch. Press again to apply.";

/// Settings whose change alters the compiled shader cache key or console preset on next launch.
pub(super) fn needs_shader_confirm(def: &Setting) -> bool {
    matches!(
        def.target,
        Target::ScreenEffect(
            ScreenEffect::DepthOfField
                | ScreenEffect::Vignette
                | ScreenEffect::DarkEdges
                | ScreenEffect::HeatHaze
        )
    ) || def.key == "graphics_quality_preset"
}

/// Two-step gate before saving a shader-rebuilding setting. Returns `true` on the
/// second consecutive attempt for `key`; otherwise arms `key`, shows a warning note,
/// and returns `false`.
pub(super) fn confirm_shader_change(s: &mut State, armed_key: Option<&str>, key: &str) -> bool {
    if armed_key == Some(key) {
        s.menu.shader_confirm = None;
        if s.menu.note.as_deref() == Some(SHADER_CONFIRM_NOTE) {
            s.menu.note = None;
        }
        true
    } else {
        s.menu.shader_confirm = Some(key.to_owned());
        s.menu.note = Some(SHADER_CONFIRM_NOTE.to_owned());
        false
    }
}

fn edit_setting(s: &mut State, o: usize, e: usize, act: u32, shader_armed: Option<&str>) {
    let def = s.opts[o].def;
    if def.target == Target::FirstPersonFov {
        fov::adjust(s, o, e, act);
        return;
    }
    let n = def.choices.len() + 1;
    if act & (UP | LEFT) != 0 {
        s.menu.edit = Some(step_choice(def, e, n - 1, n));
    } else if act & (DOWN | RIGHT) != 0 {
        s.menu.edit = Some(step_choice(def, e, 1, n));
    } else if act & CONFIRM != 0 {
        let chosen = pick(e);
        if !hidden(def, e)
            && s.opts[o].wanted != chosen
            && needs_shader_confirm(def)
            && !confirm_shader_change(s, shader_armed, def.key)
        {
            s.menu.edit = Some(e);
            return;
        }
        s.menu.edit = None;
        if !hidden(def, e) {
            change(s, o, chosen);
        }
    } else if act & BACK != 0 {
        s.menu.edit = None;
    }
}

fn act_on_controls(s: &mut State, act: u32) {
    let list = control_rows(s);
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let Some(&row) = list.get(at) else { return };
    s.menu.note = None;
    s.menu.shader_confirm = None;

    if let Some(e) = s.menu.edit {
        if let ControlRow::PadSetting(o) = row {
            edit_setting(s, o, e, act, None);
            return;
        }
        let n = control_choice_count(row).max(1);
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            apply_control_choice(s, row, e);
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & UP != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        if let ControlRow::PadSetting(o) = row {
            s.menu.edit = Some(index(s.opts[o].wanted));
            return;
        }
        if !mnk::enabled() {
            s.menu.note = Some("Mouse & Keyboard inactive (check Enabled=1 or bindings.ini syntax).".to_owned());
            return;
        }
        match row {
            ControlRow::Bind(i) => {
                s.menu.rebind = Some(Rebind {
                    control_idx: i,
                    wait_release: true,
                    ignored: Vec::new(),
                    slot: None,
                    scope: mouse::BindScope::Global,
                    label: String::new(),
                    painted: false,
                });
                return;
            }
            ControlRow::ResetDefaults => {
                s.menu.note = Some(match mnk::reset_defaults() {
                    Ok(p) => format!(
                        "Reset controls to defaults ({}).",
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Could not reset bindings.ini ({e})."),
                });
            }
            _ => s.menu.edit = Some(control_current_idx(row)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }

    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

fn act_on(s: &mut State, act: u32) {
    if !classic(s) {
        super::look::act_on(s, act);
        return;
    }
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        act_on_controls(s, act);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    let shader_armed = s.menu.shader_confirm.take();
    s.menu.note = None;
    if let Some(e) = s.menu.edit {
        edit_setting(s, o, e, act, shader_armed.as_deref());
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                s.menu.note = Some(format!(
                    "Fixed by {var} in the environment: not changed here."
                ))
            }
            None => {
                let opt = &s.opts[o];
                let current = index(opt.wanted);
                // A saved Native may have come from a different profile.
                // Open on the effective choice without overwriting the file.
                s.menu.edit = Some(if hidden(opt.def, current) {
                    index(opt.def.choices.iter().position(|c| c.text == "quality"))
                } else {
                    current
                });
            }
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
pub(super) fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    let text = to.map_or("default", |i| def.choices[i].text);
    if let Err(e) = save_choice(&s.path, &mut s.file, def, text) {
        // The FOV slider previews before confirmation. All other choices
        // remain unapplied until the save succeeds, so retry stays possible.
        if def.target == Target::FirstPersonFov {
            super::ours(def.target, opt.written());
        }
        s.menu.note = Some("Could not save settings.ini. Check file access and try again.".into());
        tracing::warn!(path = %s.path.display(), %e, "settings: menu choice not saved");
        return;
    }
    opt.wanted = to;
    let saved = format!("written to {}", s.path.display());
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span { column, text: text.into(), tone }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => ("now", Tone::Now),
        When::Reset => ("now, resets", Tone::Now),
        When::Start(_) => ("next start", Tone::Later),
    }
}

fn title_bar(page: usize) -> Row {
    let mut title = vec![span(1, "Hurricane Settings", Tone::Heading)];
    // Reserve two bracket columns per tab and one space after each.
    let mut column = COLUMNS - PAGE_NAMES.iter().map(|name| name.len() as u16 + 3).sum::<u16>();
    for (i, name) in PAGE_NAMES.iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = text.len() as u16 + 1;
        title.push(span(column, text, tone));
        column += width;
    }
    row(Band::Title, title)
}

/// Where the `Limiter:` row's text starts: after its label, the text has
/// [`advisor::SUMMARY_MOST`] columns.
const LIMITER_AT: u16 = 10;

/// What limits the frame rate now (`larp_gpu::overlay::advisor`), under
/// the title on every page, so opening F10 says what to change.
fn limiter_row() -> Row {
    let (text, tone) = advisor::limiter();
    row(Band::Plain, vec![span(1, "Limiter:", Tone::Dim), span(LIMITER_AT, text, tone)])
}

fn control_row_view(s: &State, r: ControlRow) -> (&'static str, String, &'static str, &'static str) {
    match r {
        ControlRow::PadSetting(o) => {
            let opt = &s.opts[o];
            (opt.def.label, opt.text(opt.wanted), when_text(opt.when(s.live)).0, opt.def.about)
        }
        ControlRow::AimSensitivity => (
            "Aim sensitivity",
            format!("{:.4}", mnk::aim_sensitivity()),
            "now",
            "1:1 native mouse sensitivity (rad/count). Hotkeys: [ / ] adjust live.",
        ),
        ControlRow::StickSensitivity => (
            "Mouse stick sensitivity",
            format!("{:.3}", mnk::stick_sensitivity()),
            "now",
            "Mouse-to-right-stick speed (used on weapon wheel and Alt RightStickMouse).",
        ),
        ControlRow::InvertY => (
            "Invert Y",
            if mnk::invert_y() { "on" } else { "off" }.to_owned(),
            "now",
            "Invert vertical 1:1 mouse aiming.",
        ),
        ControlRow::SprintMode => (
            "Sprint mode",
            mnk::sprint_mode().as_str().to_owned(),
            "now",
            "Optional Auto-Sprint mode: tap (auto-tap A), holda (hold A), click/hold (LS for Standard FPS).",
        ),
        ControlRow::KeyboardDriving => (
            "Keyboard driving",
            if mnk::keyboard_driving_setting() { "on" } else { "off" }.to_owned(),
            "now",
            "W/S gas/brake or throttle, Shift/Ctrl lean or pitch, Space handbrake/boat jump, Q/E yaw, G gear. F5 toggles.",
        ),
        ControlRow::VehicleAutoCenter => (
            "Vehicle auto-center",
            match mnk::vehicle_auto_center_mode() {
                AutoCenterMode::Off => "off",
                AutoCenterMode::Auto => "auto (1.5s)",
                AutoCenterMode::On => "on",
            }
            .to_owned(),
            if crate::vehicle::auto_center_hook_active() { "now" } else { "next start" },
            "Vehicle follow camera: auto (1.5s mouse hold), off (never), or on (stock). F8 cycles live.",
        ),
        ControlRow::NativeActions => (
            "Native PC actions",
            if mnk::native_actions_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Direct PC native controls: wheel weapon switch, H headlights, G quick-throw, X shoulder, Ctrl dive, RMB car aim.",
        ),
        ControlRow::WheelWeaponSwitch => (
            "Wheel weapon switch",
            if mnk::wheel_weapon_switch_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Scroll wheel cycles weapons on foot and items inside Weapon Wheel (Map zoom and Menus unaffected).",
        ),
        ControlRow::AutoPadLayout => (
            "Automatic controller layout",
            if mnk::auto_pad_layout_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Adapt on-foot keys to the controller layout. Turn off to send the buttons you mapped.",
        ),
        ControlRow::PromptStyle => (
            "Button prompts",
            mnk::prompt_mode().as_str().to_owned(),
            "next start",
            "On-screen icon style: auto (PC key caps with bindings.ini), keys, xbox, or playstation.",
        ),
        ControlRow::Bind(i) => {
            let m = mnk::CONTROLS[i];
            (m.label, mnk::format_binding(m.key), "rebind", m.about)
        }
        ControlRow::ResetDefaults => (
            "Reset Mouse & Keyboard",
            "press Enter".to_owned(),
            "now",
            "Restore all default Mouse & Keyboard settings and bindings in bindings.ini.",
        ),
    }
}

fn show_controls(s: &State) {
    let list = control_rows(s);
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let top = s.menu.top[CONTROLS_PAGE];
    let mut rows = Vec::new();
    rows.push(title_bar(CONTROLS_PAGE));
    rows.push(limiter_row());
    rows.push(row(
        Band::Plain,
        vec![
            span(1, "Controller and Mouse & Keyboard (use Classic for mouse input).", Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());

    for slot in 0..VISIBLE {
        let Some(&item) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let (label, value, when, _) = control_row_view(s, item);
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let when_tone = match when {
            "next start" => Tone::Later,
            "rebind" => Tone::Dim,
            _ => Tone::Now,
        };
        let mut spans = vec![span(LABEL_AT, label, label_tone)];
        if selected && s.menu.rebind.is_some() {
            spans.push(span(VALUE_AT, "[ Press key... ]", Tone::Later));
            spans.push(span(WHEN_AT, "listening", Tone::Later));
        } else if let Some(e) = s.menu.edit.filter(|_| selected) {
            let value = match item {
                ControlRow::PadSetting(o) => s.opts[o].text(pick(e)),
                _ => control_choice_text(item, e),
            };
            spans.push(span(VALUE_AT, format!("< {value} >"), Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        } else {
            spans.push(span(VALUE_AT, value, Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        }
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
    }

    rows.push(rule());
    let about_text = list.get(at).map_or("", |&item| control_row_view(s, item).3);
    let mut about = wrap(about_text, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }

    let pad = match list.get(at) {
        Some(&ControlRow::PadSetting(o)) => Some(&s.opts[o]),
        _ => None,
    };
    let effect_text = if pad.is_some() {
        "Saved to settings.ini. Applies during gameplay. Menus always use the original stick response.".to_owned()
    } else if s.menu.rebind.is_some() {
        "Press any keyboard key or Mouse1..Mouse5 to bind. Esc cancels; Delete clears.".to_owned()
    } else if let Some(ControlRow::Bind(i)) = list.get(at).copied() {
        format!("Default: {}. Applies immediately and saves to bindings.ini.", mnk::CONTROLS[i].default_text)
    } else {
        "Applies immediately and saves to bindings.ini. Hotkeys: F5 on-foot, F6 cursor, F8 auto-center, [/] sens.".to_owned()
    };
    let mut effect = wrap(&effect_text, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(
            Band::Plain,
            vec![span(1, line, if s.menu.rebind.is_some() { Tone::Later } else { Tone::Now })],
        ));
    }

    let status = s.menu.note.clone().unwrap_or_else(|| {
        if let Some(o) = pad {
            return super::ours_status(o.def);
        }
        match mnk::bindings_path() {
            Some(p) => format!("File: {}", p.display()),
            None => "Inactive: Mouse & Keyboard disabled (LARP_MNK=0, Enabled=0, or invalid bindings.ini).".to_owned(),
        }
    });
    let max_status = (COLUMNS - 2) as usize;
    let status = if status.chars().count() > max_status {
        let tail: String = status
            .chars()
            .rev()
            .take(max_status - 3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("...{tail}")
    } else {
        status
    };
    rows.push(row(Band::Plain, vec![span(1, status, Tone::Later)]));
    rows.push(rule());
    let hints = if s.menu.rebind.is_some() {
        "Press key or Mouse1-5   Esc cancel   Delete clear"
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move  Left/Right tab  Enter edit/rebind  Esc close  F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel { columns: COLUMNS, rows });
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &mut State) {
    if !classic(s) && super::look::show(s) {
        return;
    }
    let page = s.menu.page;
    s.menu.limiter_seen = advisor::generation();
    let mut previous = s.menu.slider.take();
    if page == CONTROLS_PAGE {
        show_controls(s);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = Vec::new();
    rows.push(title_bar(page));
    rows.push(limiter_row());
    let about_page = match page {
        PICTURE_PAGE => "Display, performance, upscaling, and world density.",
        HDR_FX_PAGE => "HDR, camera, screen effects, and overlay options.",
        UNTESTED_PAGE => "Read by the title; their effect on this host is not known.",
        _ => unreachable!("Controls has its own panel"),
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let opt = &s.opts[o];
        let selected = top + slot == at;
        if opt.def.target == Target::FirstPersonFov {
            let edit = s.menu.edit.filter(|_| selected);
            rows.push(fov::row(opt, selected, edit));
            if selected || s.menu.edit.is_none() {
                s.menu.slider = Some(previous.take().unwrap_or_else(|| fov::Slider::new(top + slot, o)));
            }
            continue;
        }
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, opt.def.label, label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, "environment", Tone::Fixed));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let selected = list.get(at).map(|&o| &s.opts[o]);
    let mut about = selected.map_or_else(Vec::new, |o| wrap(o.def.about, (COLUMNS - 2) as usize));
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                format!("Fixed by {var}={text} in the environment; the file's value is not used."),
                Tone::Fixed,
                if o.def.target == Target::UpscalerScale {
                    super::ours_status(o.def)
                } else {
                    String::new()
                },
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    format!("This run: {}.", o.text(o.running))
                } else {
                    super::ours_status(o.def)
                };
                (file::when(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.menu.note.is_none() && s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                "No hooks for this build: the title's settings are not changed.",
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.edit.is_some() && selected.is_some_and(|o| o.def.target == Target::FirstPersonFov) {
        "Left/Right adjust   Down reset   A/Enter save   B/Esc cancel"
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move   Left/Right page   A/Enter change   B/Esc close   F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_menu() -> State {
        State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: Vec::new(),
            menu: Menu { open: true, ..Menu::classic_for_test() },
            manager: None,
            live: false,
            applied: false,
        }
    }

    fn menu_with_options() -> State {
        let mut s = open_menu();
        s.opts = crate::settings::options(&s.path, &s.file);
        s
    }

    #[test]
    fn picture_hdr_fx_and_controls_partition_the_visible_picture_settings() {
        let s = menu_with_options();
        let keys = |page| {
            on_page(&s, page).into_iter().map(|i| s.opts[i].def.key).collect::<Vec<_>>()
        };
        let visible = |page| {
            larp_game::settings::SETTINGS.iter()
                .filter(|def| def.page == page && !def.at_launch() && !def.ini_only())
                .map(|def| def.key)
                .collect::<Vec<_>>()
        };
        let picture = keys(PICTURE_PAGE);
        let fx = keys(HDR_FX_PAGE);
        let controls = keys(CONTROLS_PAGE);
        let mut actual = [picture.as_slice(), fx.as_slice(), controls.as_slice()].concat();
        let mut expected = visible(Page::Picture);
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected);
        assert!(actual.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(keys(UNTESTED_PAGE), visible(Page::Untested));
        assert_eq!(controls, [
            "left_stick_sensitivity", "left_stick_curve", "right_stick_sensitivity", "right_stick_curve",
        ]);

        assert!(picture.starts_with(&["display_mode", "frame_rate", "upscaler", "upscaler_mode"]));
        assert!(!picture.iter().any(|key| key.starts_with("hdr")));
        for key in ["ray_reconstruction", "frame_generation", "reflex"] {
            assert!(picture[..VISIBLE].contains(&key), "{key}");
        }
        assert!(fx.starts_with(&[
            "hdr", "hdr_peak_brightness", "hdr_black_level", "hdr_brightness", "hdr_paper_white",
        ]));
        for key in [
            "gamma", "first_person", "first_person_fov", "depth_of_field", "vignette",
            "aim_vignette", "dark_edges", "heat_haze", "motion_blur", "motion_blur_limit",
            "motion_blur_scale", "scaling_mode", "taa", "sync_interval", "rain_fix",
            "panel_scale", "perf_alerts",
        ] {
            assert!(fx.contains(&key), "{key}");
        }
        assert_eq!(picture_page("future_picture_option"), PICTURE_PAGE);
    }

    #[test]
    fn title_tabs_fit_with_room_between_spans_on_every_page() {
        let names = ["Picture", "HDR & FX", "Untested", "Controls"];
        for page in 0..names.len() {
            let title = title_bar(page);
            assert_eq!(title.spans.len(), names.len() + 1);
            assert_eq!(title.spans[0].text, "Hurricane Settings");
            let mut end = 0;
            for span in &title.spans {
                assert!(span.column > end, "{span:?}");
                end = span.column + span.text.chars().count() as u16;
                assert!(end < COLUMNS, "{span:?}");
            }
            for (i, name) in names.iter().enumerate() {
                let tab = &title.spans[i + 1];
                if i == page {
                    assert_eq!(tab.text, format!("[{name}]"));
                    assert_eq!(tab.tone, Tone::Value);
                } else {
                    assert_eq!(tab.text.trim(), *name);
                    assert_eq!(tab.tone, Tone::Dim);
                }
            }
        }
    }

    #[test]
    fn page_keys_and_arrows_wrap_and_preserve_scroll_positions() {
        let mut s = menu_with_options();
        assert_eq!(s.menu.page, 0);
        for page in 0..4 {
            assert_eq!(s.menu.page, page);
            assert_eq!((s.menu.cursor[page], s.menu.top[page]), (0, 0));
            act_on(&mut s, UP);
            assert!(s.menu.top[page] > 0);
            act_on(&mut s, NEXT_PAGE);
        }
        assert_eq!(s.menu.page, 0);
        let positions = (s.menu.cursor, s.menu.top);
        for (action, order) in [
            (PREV_PAGE, [3, 2, 1, 0]),
            (RIGHT, [1, 2, 3, 0]),
            (LEFT, [3, 2, 1, 0]),
        ] {
            for page in order {
                act_on(&mut s, action);
                assert_eq!(s.menu.page, page);
                assert_eq!((s.menu.cursor, s.menu.top), positions);
            }
        }
    }

    #[test]
    fn fov_slider_activates_only_on_hdr_fx_while_its_row_is_visible() {
        let mut s = menu_with_options();
        show(&mut s);
        assert!(s.menu.slider.is_none());
        act_on(&mut s, NEXT_PAGE);
        show(&mut s);
        assert_eq!(s.menu.page, HDR_FX_PAGE);
        assert!(s.menu.slider.is_some());
        let row = on_page(&s, HDR_FX_PAGE)
            .iter()
            .position(|&i| s.opts[i].def.target == Target::FirstPersonFov)
            .unwrap();
        // Wrapping to the last row scrolls the slider out of mouse reach.
        act_on(&mut s, UP);
        show(&mut s);
        assert!(s.menu.top[HDR_FX_PAGE] > row);
        assert!(s.menu.slider.is_none());
        act_on(&mut s, DOWN);
        for _ in 0..row {
            act_on(&mut s, DOWN);
        }
        act_on(&mut s, CONFIRM);
        show(&mut s);
        assert!(s.menu.slider.is_some() && s.menu.edit.is_some());
        act_on(&mut s, CONFIRM);
        act_on(&mut s, NEXT_PAGE);
        show(&mut s);
        assert!(s.menu.slider.is_none());
        act_on(&mut s, PREV_PAGE);
        show(&mut s);
        assert_eq!(s.menu.cursor[HDR_FX_PAGE], row);
        assert!(s.menu.slider.is_some());
        overlay::hide();
    }

    #[test]
    fn controller_rows_save_cancel_and_reset_without_mouse_or_keyboard() {
        // Keep live stick settings, bindings and the overlay private to this test.
        const CHILD: &str = "LARP_TEST_PAD_MENU";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .env("LARP_MNK", "0")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        assert!(!mnk::enabled());
        let mut s = menu_with_options();
        s.menu.page = CONTROLS_PAGE;
        let path = std::env::temp_dir().join(format!("larp-pad-menu-{}.ini", std::process::id()));
        let text = "[picture]\n; keep\nperf_alerts = auto\n";
        std::fs::write(&path, text).unwrap();
        s.file = file::File::parse(text);
        let rows = control_rows(&s);
        let options = on_page(&s, CONTROLS_PAGE);
        assert_eq!(options.len(), 4);
        for (at, o) in options.into_iter().enumerate() {
            assert!(matches!(rows[at], ControlRow::PadSetting(i) if i == o));
            assert_eq!(s.menu.cursor[CONTROLS_PAGE], at);
            assert!(super::super::ours_status(s.opts[o].def).contains("inactive"));
            let (_, value, when, _) = control_row_view(&s, rows[at]);
            assert_eq!(value, s.opts[o].text(None));
            assert_eq!(when, "now");
            act_on(&mut s, CONFIRM);
            assert_eq!(s.menu.edit, Some(0));
            act_on(&mut s, LEFT);
            let last = s.opts[o].def.choices.len();
            assert_eq!(s.menu.edit, Some(last));
            show(&mut s);
            act_on(&mut s, BACK);
            assert!(s.menu.open && s.menu.edit.is_none());
            let before = s.file.text();
            // A file cannot be its own parent directory. Saving must fail.
            s.path = path.join("settings.ini");
            for action in [CONFIRM, LEFT, CONFIRM] {
                act_on(&mut s, action);
            }
            assert!(s.menu.note.as_deref().unwrap().contains("Could not save"));
            assert_eq!((s.opts[o].wanted, s.opts[o].running), (None, None));
            assert_eq!(s.file.text(), before);
            s.path = path.clone();
            for (direction, expected) in [(LEFT, Some(last - 1)), (RIGHT, None)] {
                for action in [CONFIRM, direction, CONFIRM] {
                    act_on(&mut s, action);
                }
                assert_eq!((s.opts[o].wanted, s.opts[o].running), (expected, expected));
                assert!(s.opts[o].queued.is_none());
                let saved = std::fs::read_to_string(&path).unwrap();
                assert!(saved.contains("; keep") && saved.contains("perf_alerts = auto"));
                assert_eq!(crate::settings::options(&path, &file::File::parse(&saved))[o].wanted, expected);
            }
            act_on(&mut s, DOWN);
        }
        act_on(&mut s, CONFIRM);
        assert!(s.menu.note.as_deref().unwrap().contains("Mouse & Keyboard inactive"));
        let first = rows.iter().position(|row| matches!(row, ControlRow::Bind(0))).unwrap();
        while s.menu.cursor[CONTROLS_PAGE] < first {
            act_on(&mut s, DOWN);
        }
        assert_eq!(s.menu.top[CONTROLS_PAGE] + VISIBLE, first + 1);
        show(&mut s);
        assert!(matches!(rows.last(), Some(ControlRow::ResetDefaults)));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn automatic_pad_layout_is_one_switch_outside_the_action_list() {
        let rows = control_rows(&menu_with_options());
        assert_eq!(rows.iter().filter(|r| matches!(r, ControlRow::AutoPadLayout)).count(), 1);
        assert_eq!(control_choice_count(ControlRow::AutoPadLayout), 2);
        assert_eq!(control_choice_text(ControlRow::AutoPadLayout, 0), "off");
        assert_eq!(control_choice_text(ControlRow::AutoPadLayout, 1), "on");
        assert!(!mnk::CONTROLS.iter().any(|m| m.key == "AutoPadLayout"));
    }

    #[test]
    fn close_returns_gameplay_at_the_deadline_and_tracks_only_the_original_press() {
        for (action, keys) in [(TOGGLE, &[0x79][..]), (BACK, &[0x1b][..]), (PAD_BACK, &[][..])] {
            let mut s = open_menu();
            // Controls accepts Back without a settings file or picture rows.
            s.menu.page = CONTROLS_PAGE;
            assert!(poll(&mut s, action, true, keys));
            assert!(!s.menu.open);
            assert!(poll(&mut s, action, true, keys));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            let mut moving = keys.to_vec();
            moving.push(b'W');
            assert!(!poll(&mut s, action | UP, true, &moving));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, action);
            assert!(!poll(&mut s, UP, true, b"W"));
            assert!(s.menu.swallow.is_none());
            assert!(!poll(&mut s, 0, false, &[]));
            assert!(!poll(&mut s, BACK, true, &[0x1b]));
        }
    }

    #[test]
    fn closing_back_follows_only_continuous_visible_connections() {
        use crate::modules::gameinput::back_sample;
        let sample = |reports: &[(u64, bool)]| back_sample(true, Some((1, true)), true, reports);
        let hid = sample(&[(8, true)]);
        let replaced = sample(&[(7, true), (8, false)]);
        let disconnected = sample(&[(7, true)]);
        let overlap = back_sample(false, Some((1, true)), false, &[(8, true)]);
        let host = back_sample(false, Some((1, true)), false, &[]);
        let script = back_sample(false, None, true, &[]);
        let script_on_idle_pad = back_sample(false, Some((1, false)), true, &[]);
        assert_eq!(script_on_idle_pad.held, SCRIPT_BACK);
        let both = back_sample(false, Some((1, true)), true, &[]);
        assert_eq!(hid.held, PAD_BACK << 4);
        assert_eq!(sample(&[(7, false), (8, true)]).held, 0);
        assert_eq!(both.held, PAD_BACK | SCRIPT_BACK);
        assert_eq!(overlap.held, PAD_BACK | (PAD_BACK << 4));
        let read = |s: &mut State, b: BackPads| poll_with_pad_ids(s, b.held, b.held != 0, &[], b.ids);
        for (first, next, last, taken) in [
            (hid, hid, hid, true),
            (hid, replaced, replaced, false),
            (hid, replaced, hid, false),
            (hid, disconnected, disconnected, false),
            (overlap, host, host, true),
            (overlap, hid, hid, true),
            (host, both, script, false),
            (script, both, host, false),
            (script_on_idle_pad, both, host, false),
            (both, script, script, true),
            (host, host, back_sample(false, Some((2, true)), false, &[]), false),
            (both, hid, hid, false),
        ] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(read(&mut s, first));
            assert!(!s.menu.open);
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now() + Duration::from_secs(3600);
            assert!(read(&mut s, next));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!read(&mut s, last));
            assert_eq!(s.menu.swallow.is_some(), taken, "{first:?} -> {next:?} -> {last:?}");
        }
    }

    fn poll_back(s: &mut State, sources: u32) -> bool {
        let keys: &[u8] = if sources & BACK != 0 { &[0x1b] } else { &[] };
        poll(s, sources, sources != 0, keys)
    }

    #[test]
    fn back_handoff_without_a_neutral_poll_keeps_only_the_grace_period() {
        for (first, second) in [(BACK, PAD_BACK), (PAD_BACK, BACK), (PAD_BACK, PAD_BACK << 1)] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(poll_back(&mut s, first));
            assert!(!s.menu.open);
            assert!(poll_back(&mut s, second));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll_back(&mut s, second));
            assert!(s.menu.swallow.is_none());
        }
    }

    #[test]
    fn back_handoff_during_overlap_waits_only_for_continuous_closing_presses() {
        for (first, second) in [(BACK, PAD_BACK), (PAD_BACK, BACK), (PAD_BACK << 4, PAD_BACK << 1)] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(poll_back(&mut s, first));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll_back(&mut s, first | second));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, first);
            assert!(!poll_back(&mut s, second));
            assert!(s.menu.swallow.is_none());

            // Both closed together. Once released, the first button cannot
            // take over again when the second is finally released.
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(poll_back(&mut s, first | second));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll_back(&mut s, second));
            assert!(!poll_back(&mut s, first | second));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, second);
            assert!(!poll_back(&mut s, first));
            assert!(s.menu.swallow.is_none());
        }
    }

    #[test]
    fn back_handoff_does_not_turn_edit_cancel_into_a_second_navigation_press() {
        let mut s = open_menu();
        // Redraw an in-memory settings row without loading live bindings.
        s.opts = crate::settings::options(&s.path, &s.file);
        s.opts.retain(|o| o.def.key == "reflection_quality");
        s.menu.page = UNTESTED_PAGE;
        s.menu.edit = Some(0);
        assert!(poll_back(&mut s, PAD_BACK));
        assert!(s.menu.open && s.menu.edit.is_none());
        let mut ids = [0; BACK_PADS];
        ids[0] = 7;
        assert!(poll_with_pad_ids(&mut s, PAD_BACK, true, &[], ids));
        assert!(s.menu.open);
        assert!(poll_back(&mut s, PAD_BACK | BACK));
        assert!(poll_back(&mut s, BACK));
        assert!(s.menu.open);
        assert!(poll_back(&mut s, 0));
        assert!(poll_back(&mut s, BACK));
        assert!(!s.menu.open);
    }

    #[test]
    fn a_neutral_poll_releases_immediately_but_drift_and_unrelated_holds_are_bounded() {
        let mut s = open_menu();
        assert!(poll(&mut s, TOGGLE, true, &[0x79]));
        assert!(!poll(&mut s, 0, false, &[]));
        assert!(!poll(&mut s, 0, true, b"W"));

        // A trigger or mild drift contributes only to "anything". Larger
        // left-stick drift also contributes a menu direction.
        for (held, keys) in [(0, &[][..]), (UP, &[][..]), (0, &b"W"[..]), (BACK, &[0x1b][..])] {
            let mut s = open_menu();
            assert!(poll(&mut s, TOGGLE | held, true, &[0x79]));
            assert!(poll(&mut s, held, true, keys));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll(&mut s, held, true, keys));
            assert!(s.menu.swallow.is_none());
            assert!(!poll(&mut s, held, true, keys));
        }
    }

    #[test]
    fn reopening_cancels_the_previous_hold_and_a_new_back_press_is_not_the_old_one() {
        let mut s = open_menu();
        assert!(poll(&mut s, TOGGLE, true, &[0x79]));
        assert!(poll(&mut s, 0, true, &[]));
        assert!(poll(&mut s, TOGGLE, true, &[0x79]));
        assert!(s.menu.open && s.menu.swallow.is_none());
        assert!(poll(&mut s, 0, false, &[]));
        s.menu.page = CONTROLS_PAGE;
        assert!(poll(&mut s, PAD_BACK, true, &[]));
        assert!(poll(&mut s, 0, true, &[]));
        s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
        assert!(!poll(&mut s, PAD_BACK, true, &[]));
    }

    #[test]
    fn escape_cancels_even_when_confirm_releases_in_the_same_poll() {
        for confirm in [0, CONFIRM] {
            let mut s = open_menu();
            s.menu.rebind = Some(Rebind {
                control_idx: 0,
                wait_release: true,
                ignored: Vec::new(),
                slot: None,
                scope: mouse::BindScope::Global,
                label: String::new(),
                painted: false,
            });
            assert!(poll(&mut s, CONFIRM, true, &[0x0d]));
            assert!(poll(&mut s, confirm | BACK, true, &[0x1b]));
            assert!(s.menu.open && s.menu.rebind.is_none());
            assert_eq!(s.menu.note.as_deref(), Some("Rebind cancelled."));
            assert!(poll(&mut s, BACK, true, &[0x1b, b'K']));
            assert!(s.menu.open && s.menu.rebind.is_none());
        }
    }

    #[test]
    fn escape_beats_a_fresh_key_and_click_on_release_or_during_rebind() {
        use windows_sys::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;

        // The bindings store and mouse queue are process-wide. An empty file
        // loads built-in defaults. Block the atomic writer even on regression.
        const CHILD: &str = "LARP_TEST_REBIND_ESCAPE";
        let Some(root) = std::env::var_os(CHILD) else {
            let root = std::env::temp_dir().join(format!("larp-rebind-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            let path = root.join("bindings.ini");
            std::fs::File::create_new(&path).unwrap();
            let blocker = path.with_extension("ini.new");
            std::fs::create_dir(&blocker).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, &root)
                .env("LARP_MNK", "1")
                .env("LARP_MNK_BINDINGS", &path)
                .env("LARP_DATA_DIR", &path)
                .output();
            std::fs::remove_dir(blocker).unwrap();
            std::fs::remove_file(path).unwrap();
            std::fs::remove_dir(root).unwrap();
            let output = output.unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let root = std::path::PathBuf::from(root);
        let path = root.join("bindings.ini");
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert_eq!(std::env::var_os("LARP_MNK_BINDINGS").as_deref(), Some(path.as_os_str()));
        assert!(path.is_file() && path.with_extension("ini.new").is_dir());
        assert_eq!(mnk::bindings_path(), Some(path));

        for (capturing, click) in [(false, false), (true, false), (true, true)] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            s.menu.cursor[CONTROLS_PAGE] = control_rows(&s)
                .iter()
                .position(|r| matches!(r, ControlRow::Bind(0)))
                .unwrap();
            assert!(poll(&mut s, CONFIRM, true, &[0x0d, b'W']));
            assert!(s.menu.rebind.as_ref().unwrap().wait_release);
            if capturing {
                assert!(poll(&mut s, 0, true, b"W"));
                assert!(!s.menu.rebind.as_ref().unwrap().wait_release);
            }
            if click {
                assert_eq!(mnk::window_message(std::ptr::null_mut(), WM_LBUTTONDOWN, 0, 0), Some(0));
            }
            // K precedes Escape so ordinary first-key selection would try to save.
            assert!(poll(&mut s, BACK, true, &[b'W', b'K', 0x1b]));
            assert!(s.menu.open && s.menu.rebind.is_none());
            // A save attempt, including a failed one, reports a different note.
            assert_eq!(s.menu.note.as_deref(), Some("Rebind cancelled."));
            assert_eq!(mnk::take_rebind_mouse_vk(), None);
            assert!(poll(&mut s, BACK, true, &[b'W', b'K', 0x1b]));
            assert!(s.menu.open);

            // Start another edit without releasing W or K. Neither key nor
            // the cancelled click may complete it, even after both keys lift.
            assert!(poll(&mut s, CONFIRM, true, &[0x0d, b'W', b'K']));
            assert!(poll(&mut s, 0, true, b"WK"));
            assert!(poll(&mut s, 0, true, b"WK"));
            assert!(poll(&mut s, 0, false, &[]));
            let rb = s.menu.rebind.as_mut().unwrap();
            assert!(!rb.wait_release);
            assert_eq!(rb.next_key(b"K"), Some(b'K'));
            assert!(poll(&mut s, BACK, true, &[0x1b]));
            assert_eq!(s.menu.note.as_deref(), Some("Rebind cancelled."));
        }
    }

    #[test]
    fn rebind_ignores_preexisting_keys_and_f10_can_always_close() {
        let mut s = open_menu();
        s.menu.rebind = Some(Rebind {
            control_idx: 0,
            wait_release: true,
            ignored: Vec::new(),
            slot: None,
            scope: mouse::BindScope::Global,
            label: String::new(),
            painted: false,
        });
        assert!(poll(&mut s, CONFIRM, true, &[0x0d, b'W']));
        assert!(poll(&mut s, 0, true, b"W"));
        let rb = s.menu.rebind.as_mut().unwrap();
        assert!(!rb.wait_release);
        assert_eq!(rb.next_key(b"W"), None);
        assert_eq!(rb.next_key(&[b'W', 0x10, b'K']), Some(b'K'));
        assert_eq!(rb.next_key(&[]), None);
        assert_eq!(rb.next_key(b"W"), Some(b'W'));
        // Escape cancels the rebind. A held Escape must not close the menu too.
        assert!(poll(&mut s, BACK, true, &[0x1b]));
        assert!(s.menu.open && s.menu.rebind.is_none());
        assert!(poll(&mut s, BACK, true, &[0x1b]));
        assert!(s.menu.open);
        assert!(poll(&mut s, BACK | TOGGLE, true, &[0x1b, 0x79]));
        assert!(!s.menu.open);
        for wait_release in [false, true] {
            let mut s = open_menu();
            s.menu.rebind = Some(Rebind {
                control_idx: 0,
                wait_release,
                ignored: Vec::new(),
                slot: None,
                scope: mouse::BindScope::Global,
                label: String::new(),
                painted: false,
            });
            assert!(poll(&mut s, CONFIRM | TOGGLE, true, &[0x0d, 0x79]));
            assert!(!s.menu.open && s.menu.rebind.is_none());
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll(&mut s, TOGGLE, true, &[0x79]));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, TOGGLE);
            assert!(!poll(&mut s, CONFIRM, true, &[0x0d]));
        }
    }

    #[test]
    fn reflection_quality_waits_for_restart_in_both_directions() {
        use crate::settings::{BLOCK_SIZE, applying, load};
        use std::sync::atomic::Ordering;

        // load and applying touch process-wide settings shared with other tests.
        const CHILD: &str = "LARP_TEST_REFLECTION_RESTART";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let root = std::env::temp_dir().join(format!("larp-reflections-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("settings.ini");
        std::fs::write(&path, "[untested]\nreflection_quality = default\n").unwrap();
        let apply = |title: i32| {
            let mut block = [0u8; BLOCK_SIZE];
            block[0x4c4..0x4c8].copy_from_slice(&title.to_le_bytes());
            // SAFETY: this test owns a complete, writable settings block.
            unsafe { applying(block.as_mut_ptr()) };
            i32::from_le_bytes(block[0x4c4..0x4c8].try_into().unwrap())
        };
        load(path.clone());
        assert_eq!(apply(0), 0);
        for (actions, saved, title, current, next) in [
            (&[LEFT][..], "ultra", 0, 0, 3),
            (&[RIGHT, RIGHT][..], "low", 1, 3, 0),
            (&[LEFT][..], "default", 1, 0, 1),
        ] {
            {
                let mut guard = state();
                let s = guard.as_mut().unwrap();
                s.live = true;
                s.menu = Menu::classic_for_test();
                s.menu.page = UNTESTED_PAGE;
                let rows = on_page(s, UNTESTED_PAGE);
                let row = rows.iter()
                    .position(|&i| s.opts[i].def.key == "reflection_quality")
                    .unwrap();
                s.menu.cursor[UNTESTED_PAGE] = row;
                act_on(s, CONFIRM);
                for &action in actions {
                    act_on(s, action);
                }
                act_on(s, CONFIRM);
                let opt = &s.opts[rows[row]];
                assert_eq!(when_text(opt.when(s.live)).0, "next start");
                assert_ne!(opt.wanted, opt.running);
                assert_eq!(opt.queued, None);
                assert!(!QUEUED.load(Ordering::Acquire));
            }
            assert_eq!(apply(title), current);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                format!("[untested]\nreflection_quality = {saved}\n")
            );
            load(path.clone());
            assert_eq!(apply(1), next);
        }

        let mut guard = state();
        let s = guard.as_mut().unwrap();
        s.live = true;
        for (key, when) in [("mirror_quality", When::Reset), ("particle_quality", When::Now)] {
            let i = s.opts.iter().position(|o| o.def.key == key).unwrap();
            assert_eq!(s.opts[i].when(s.live), when);
            change(s, i, Some(1));
            assert_eq!(s.opts[i].queued, Some(Some(1)));
            assert!(QUEUED.swap(false, Ordering::AcqRel));
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn the_limiter_row_fits_and_follows_the_advisor() {
        let r = limiter_row();
        assert_eq!(r.band, Band::Plain);
        assert_eq!(r.spans[0].text, "Limiter:");
        assert!(1 + r.spans[0].text.len() < usize::from(LIMITER_AT));
        assert_eq!(r.spans[1].column, LIMITER_AT);
        // Every summary the advisor makes fits the menu's width.
        assert!(usize::from(LIMITER_AT) + advisor::SUMMARY_MOST <= usize::from(COLUMNS));
        assert!(r.spans[1].text.chars().count() <= advisor::SUMMARY_MOST);
        // Drawing records the advisor's generation, so the menu redraws
        // only when the summary moves.
        let mut s = open_menu();
        s.menu.limiter_seen = u64::MAX;
        show(&mut s);
        assert_ne!(s.menu.limiter_seen, u64::MAX);
        s.menu.page = CONTROLS_PAGE;
        s.menu.limiter_seen = u64::MAX;
        show(&mut s);
        assert_ne!(s.menu.limiter_seen, u64::MAX);
        overlay::hide();
    }

    #[test]
    fn upscaler_mode_default_fits_and_resets_without_baking_in_the_profile() {
        use crate::console::{self, Console};
        // The profile and frame-reset hooks are process-wide.
        const CHILD: &str = "LARP_TEST_F10_UPSCALER";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-upscaler-menu-{}.ini", std::process::id()));
        let contents = "[picture]\nupscaler = off\nupscaler_mode = performance\n";
        std::fs::write(&s.path, contents).unwrap();
        s.file = file::File::parse(contents);
        s.opts = crate::settings::options(&s.path, &s.file);
        let i = s.opts.iter().position(|o| o.def.target == Target::UpscalerScale).unwrap();
        s.opts[i].env = None;
        let def = s.opts[i].def;
        assert!(on_page(&s, PICTURE_PAGE).contains(&i));
        assert!(wrap(def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
        assert!(def.label.len() < usize::from(VALUE_AT - LABEL_AT));
        for (profile, label) in [
            (Console::SeriesX, "default (performance)"),
            (Console::SeriesS, "default (quality)"),
            (Console::SeriesX, "default (performance)"),
        ] {
            console::set(profile);
            assert_eq!(s.opts[i].text(None), label);
            assert!(format!("< {label} >").len() < usize::from(WHEN_AT - VALUE_AT));
            assert_eq!(s.opts[i].text(s.opts[i].wanted), "performance");
        }
        console::set(Console::SeriesS);
        let mut request = 0_u8;
        larp_gpu::dlss::reset_hooked(&raw mut request as usize);
        larp_gpu::dlss::render_thread_hooked();
        assert_eq!(s.opts[i].when(s.live), When::Reset);
        let performance = s.opts[i].wanted;
        for choice in [None, performance, None] {
            change(&mut s, i, choice);
            assert_eq!(s.opts[i].running, choice);
            assert_eq!(s.opts[i].text(choice), if choice.is_some() { "performance" } else { "default (quality)" });
            let saved = std::fs::read_to_string(&s.path).unwrap();
            assert!(saved.contains("upscaler = off"));
            assert_eq!(crate::settings::options(&s.path, &file::File::parse(&saved))[i].running, choice);
        }
        std::fs::remove_file(s.path).unwrap();
    }

    #[test]
    fn rain_fix_changes_live_and_reset_restores_the_launcher_default() {
        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-rain-menu-{}.ini", std::process::id()));
        let contents = "[picture]\nrain_fix = default\n; keep\n";
        std::fs::write(&s.path, contents).unwrap();
        s.file = file::File::parse(contents);
        s.opts = crate::settings::options(&s.path, &s.file);
        let i = s.opts.iter().position(|o| o.def.target == Target::RainFix).unwrap();
        assert!(on_page(&s, HDR_FX_PAGE).contains(&i));
        assert_eq!(s.opts[i].when(false), When::Now);
        assert_eq!(s.opts[i].written(), None);
        for (pick, expected) in [(Some(1), Some(true)), (Some(0), Some(false)), (None, None)] {
            change(&mut s, i, pick);
            assert_eq!(crate::settings::rain_fix(), expected);
            let saved = std::fs::read_to_string(&s.path).unwrap();
            assert!(saved.contains("; keep"));
            let reread = crate::settings::options(&s.path, &file::File::parse(&saved));
            assert_eq!(reread[i].running, pick);
        }
        std::fs::remove_file(s.path).unwrap();
    }

    #[test]
    fn neural_rendering_round_trips_launcher_and_f10_choices() {
        use crate::settings::options;
        use larp_gpu::dlss::nr;

        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-nr-menu-{}.ini", std::process::id()));
        let launcher = "[picture]\nneural_rendering = off\nneural_rendering_scale = 75%\n; keep\n";
        std::fs::write(&s.path, launcher).unwrap();
        s.file = file::File::parse(launcher);
        s.opts = options(&s.path, &s.file);
        let find = |target| s.opts.iter().position(|o| o.def.target == target).unwrap();
        let on = find(Target::NeuralRendering);
        let scale = find(Target::NeuralRenderingScale);
        for index in [on, scale] {
            let opt = &s.opts[index];
            assert!(on_page(&s, PICTURE_PAGE).contains(&index));
            assert!(wrap(opt.def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
            assert!(opt.def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT));
            assert_eq!(opt.when(false), When::Now);
            crate::settings::ours(opt.def.target, opt.written());
        }
        assert!(!nr::asked());
        assert_eq!(nr::scale(), 0.75);
        change(&mut s, on, Some(1));
        change(&mut s, scale, Some(2));
        assert!(nr::asked());
        assert_eq!(nr::scale(), 0.5);
        assert!(nr::status().chars().count() <= usize::from(COLUMNS - 2));
        let saved = std::fs::read_to_string(&s.path).unwrap();
        assert!(saved.contains("; keep"));
        let reread = options(&s.path, &file::File::parse(&saved));
        assert_eq!(reread[on].written(), Some(1.0));
        assert_eq!(reread[scale].written(), Some(0.5));
        change(&mut s, on, None);
        change(&mut s, scale, None);
        assert!(!nr::asked());
        assert_eq!(nr::scale(), 1.0);
        std::fs::remove_file(s.path).unwrap();
    }

    /// The screen effects' help texts carry their warnings: each is shown whole in the
    /// panel's rows for it, and each label fits before the value's column.
    #[test]
    fn the_screen_effects_help_fits_the_panel() {
        for key in ["depth_of_field", "vignette", "aim_vignette", "dark_edges", "heat_haze"] {
            let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == key).expect(key);
            let about = wrap(def.about, (COLUMNS - 2) as usize);
            assert!(about.len() <= ABOUT_ROWS, "{key}: {about:?}");
            assert!(def.about.starts_with("Experimental"), "{key}");
            assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT), "{key}");
        }
    }

    #[test]
    fn shader_rebuilding_settings_require_two_step_confirm() {
        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-shader-confirm-v97-{}.ini", std::process::id()));
        let _ = std::fs::write(&s.path, "[picture]\n");
        s.file = file::File::parse("[picture]\n");
        s.opts = crate::settings::options(&s.path, &s.file);
        let dark = s.opts.iter().position(|o| o.def.key == "dark_edges").unwrap();
        let dof = s.opts.iter().position(|o| o.def.key == "depth_of_field").unwrap();
        let aim = s.opts.iter().position(|o| o.def.key == "aim_vignette").unwrap();
        assert!(needs_shader_confirm(s.opts[dark].def));
        assert!(needs_shader_confirm(s.opts[dof].def));
        assert!(!needs_shader_confirm(s.opts[aim].def));

        let armed = s.menu.shader_confirm.take();
        assert!(!confirm_shader_change(&mut s, armed.as_deref(), "dark_edges"));
        assert_eq!(s.menu.shader_confirm.as_deref(), Some("dark_edges"));
        assert_eq!(s.menu.note.as_deref(), Some(SHADER_CONFIRM_NOTE));

        // Different key re-arms instead of confirming.
        let armed = s.menu.shader_confirm.take();
        assert!(!confirm_shader_change(&mut s, armed.as_deref(), "depth_of_field"));
        assert_eq!(s.menu.shader_confirm.as_deref(), Some("depth_of_field"));

        // Second consecutive attempt on the same key confirms and clears state.
        let armed = s.menu.shader_confirm.take();
        assert!(confirm_shader_change(&mut s, armed.as_deref(), "depth_of_field"));
        assert_eq!(s.menu.shader_confirm, None);

        let _ = std::fs::remove_file(s.path);
    }
}
