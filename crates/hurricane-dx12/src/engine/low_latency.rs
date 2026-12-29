//! Where the engine's update and its drawing begin, for Reflex ([`crate::streamline`]). Only where that is there.
use std::sync::atomic::{AtomicUsize, Ordering::Acquire};

use larp_game::hooks::Hooks;

use crate::streamline;

static TICK: AtomicUsize = AtomicUsize::new(0);
static POST: AtomicUsize = AtomicUsize::new(0);

/// One update of the game: the pads are read in it, and at its end the frame's draws are made.
extern "system" fn tick(state: usize) -> usize {
    // SAFETY: the function whose place this took.
    let engine: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(TICK.load(Acquire)) };
    if streamline::there() {
        streamline::ticks();
    } else {
        crate::render::antilag::tick();
    }
    let t0 = super::frame_diag::main_tick_begin();
    let done = engine(state);
    super::frame_diag::main_tick_end(t0);
    if streamline::there() {
        streamline::ticked();
    }
    done
}

/// The thread that draws begins a frame (0: a usual one).
extern "system" fn post(kind: u64) -> u64 {
    // SAFETY: as above.
    let engine: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POST.load(Acquire)) };
    if kind == 0 {
        if streamline::there() {
            streamline::posted();
        }
        super::small::render_frame_begins();
    }
    engine(kind)
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    let posts = super::known(hooks.post_frame_token, "the beginning of a frame")?;
    // SAFETY: by contract; `post_frame_token` is always hooked so render-thread-synchronized
    // live resolution resets work even when Streamline is inactive (AMD/Intel/TAA).
    unsafe {
        super::before(base, &posts, post as *const () as usize, &POST, "the beginning of a frame")?;
        if streamline::there() || crate::render::antilag::wanted() {
            let ticks = super::known(hooks.ingame_tick, "the game's update")?;
            super::before(base, &ticks, tick as *const () as usize, &TICK, "the game's update")?;
        }
    }
    Ok(())
}
