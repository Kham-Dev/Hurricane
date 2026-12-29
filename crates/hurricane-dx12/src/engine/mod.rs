//! What is changed in the engine itself, apart from the functions that reached for the console (those are [`crate::render`]'s, [`crate::system`]'s
//! and the sound's): mistakes of its own that a PC brings out, sizes it has for one screen only, and what the player's settings ask of it.
//!
//! All of it is of one build of the game. Every change compares the bytes it replaces first; one that does not fit stops the start, for then the
//! program is not the one these tables are of.
use std::sync::atomic::AtomicUsize;

use larp_game::hooks::{Function, Hooks};

mod aim;
mod bare_vehicle;
mod batch_draw;
mod batches;
mod beside;
pub(crate) mod bones;
pub mod budget;
mod buffer_deadline;
mod console_only;
pub mod crowds;
mod csm_tuning;
mod cutscene_question;
mod driver_threads;
pub mod effects;
mod far_objects;
pub(crate) mod fast_simulation;
pub(crate) mod finer;
mod first_move;
pub mod first_person;
pub(crate) mod frame_diag;
mod full_pool;
mod futex;
mod glass;
mod hair;
mod hotspots;
pub(crate) mod jobs;
mod jobpool;
mod joinwake;
mod loading_frame;
mod low_latency;
#[cfg(test)]
mod mapped;
mod near_far;
pub(crate) mod object_room;
mod occlusion;
pub(crate) mod order;
mod phase_room;
mod phone_exposure;
pub(crate) mod placement;
mod queue_put;
pub mod rain;
mod rain_range;
mod ranges;
mod ray_ahead;
mod record32;
mod record_guard;
mod records;
pub(crate) mod reflections;
mod reflection_tiles;
mod requests;
mod rt_room;
pub(crate) mod rtultra;
mod save_wait;
pub mod scene_queue;
mod script_rate;
mod shared_shader;
mod small;
mod spins;
mod split;
mod stale_job;
pub(crate) mod sun_reach;
mod sun_shaders;
mod tables;
mod textures;
pub mod threads;
mod tree_fade;
mod trees;
mod unheld;
mod uploads;
pub mod view_angle;
mod wait_events;
mod watchdog;
mod water_order;
mod weather;

pub use small::leave_out_levels;

/// Asks the engine to rebuild its picture buffers after a live size change.
pub(crate) fn request_reset() {
    small::request_reset();
}

/// Where the engine has its functions and data.
pub fn places() -> Result<&'static Hooks, String> {
    larp_game::hooks::hooks(crate::title::BUILD).ok_or_else(|| "the engine: no table for this build of the game".into())
}

/// What a table must have for this build.
fn known<T>(entry: Option<T>, what: &str) -> Result<T, String> {
    entry.ok_or_else(|| format!("the engine: {what} is not in the table for this build"))
}

/// Puts `ours` before a function of the engine's, which can be called through `original` from then on.
///
/// # Safety
/// `f` is of the program mapped at `base`, of which nothing runs yet, and `ours` has the function's signature.
unsafe fn before(base: usize, f: &Function, ours: usize, original: &AtomicUsize, what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original) }.map_err(|e| format!("the engine: {what} at +{:#x}: {e}", f.rva))
}

/// Changes some bytes of the engine's code.
///
/// # Safety
/// `rva` is in the program mapped at `base`, and nobody runs that code now.
unsafe fn change(base: usize, rva: usize, old: &[u8], new: &[u8], what: &str) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { larp_loader::patch(base + rva, old, new) }.map_err(|e| format!("the engine: {what} at +{rva:#x}: {e}"))
}

/// Patches `old` to `new` unless a mod already placed a `0xE9` jump at `rva` (which is left untouched).
///
/// # Safety
/// `rva` is in the program mapped at `base`, and nobody runs that code now.
unsafe fn mend(base: usize, rva: usize, old: &[u8], new: &[u8], what: &str) -> Result<(), String> {
    // SAFETY: mapped code byte check.
    if unsafe { *((base + rva) as *const u8) } == 0xE9 && old.first() != Some(&0xE9) {
        tracing::info!("the engine: {what} at +{rva:#x} left to an existing mod hook");
        return Ok(());
    }
    // SAFETY: by contract.
    unsafe { change(base, rva, old, new, what) }
}

fn switch_off(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// The calling thread's block of the program's thread-local data (nought: it has none).
pub(crate) fn thread_block() -> usize {
    let array: usize;
    // SAFETY: the thread's own pointer to its array of blocks.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    match larp_loader::title_tls_index() {
        // SAFETY: the array has a place for every module with such data.
        Some(slot) if array != 0 => unsafe { ((array + slot as usize * 8) as *const usize).read() },
        _ => 0,
    }
}

/// The calling thread's second context, for lists that run beside the drawing (nought: it has none, or none now; [`beside`]).
pub(crate) fn second_context() -> usize {
    match (places().ok().and_then(|p| p.subrender), thread_block()) {
        (None, _) | (_, 0) => 0,
        // SAFETY: the engine's word in the thread's own block.
        (Some(s), block) => unsafe { ((block + s.beside.second) as *const usize).read() },
    }
}

/// What has to come last of all, because others compare the places it changes: right before the program runs.
///
/// # Safety
/// As [`install`], and nothing else is put in after it.
pub unsafe fn finish(base: usize, info: &larp_pe::ImageInfo) {
    // Must run before `spins::install(base)` which replaces `0x4D9DA60`.
    hotspots::install_priority_scan(base, info);
    spins::install(base);
    hotspots::install(base, info);
    // (The thread this runs on is the one the program begins on.)
    placement::first();
    driver_threads::install();
}

/// Puts all of them in place.
///
/// # Safety
/// The program of this build ([`crate::title::BUILD`]) is mapped at `base` and nothing of it runs yet; the settings are loaded.
pub unsafe fn install(base: usize) -> Result<(), String> {
    let hooks = places()?;
    // SAFETY: by contract.
    unsafe {
        ranges::install(base, hooks)?;
        tables::install(base, hooks)?;
        textures::install(base)?;
        small::install(base, hooks)?;
        low_latency::install(base, hooks)?;
        // (It compares the places `jobs` / `futex` change.)
        joinwake::install(crate::title::BUILD, base);
        jobs::install(base)?;
        if let Err(why) = object_room::install(base) {
            tracing::warn!(why, "the engine: object pools left as is");
        }
        jobpool::install(base);
        bones::install(base)?;
        if let Err(why) = record32::install(base) {
            tracing::warn!(why, "the engine: 32-byte record pool left as is");
        }
        if let Err(why) = records::install(base) {
            tracing::warn!(why, "the engine: its records of draws are left as they are");
        }
        loading_frame::install(base, hooks)?;
        batches::install(base)?;
        // (The lighting split comes with an order of its own.)
        if !split::active() {
            order::install(base, hooks)?;
        }
        effects::install(base)?;
        first_person::install(base, hooks)?;
        view_angle::install(base)?;
        crowds::install(base, hooks)?;
        rain_range::install(base, hooks)?;
        reflection_tiles::install(base, hooks)?;
        reflections::install(base)?;
        rtultra::install(base);
        finer::install(base);
        hair::install(base);
        trees::install(base);
        csm_tuning::install(crate::title::BUILD, base);
        for (what, done) in [
            ("batch_4eea9a0", batch_draw::install(base)),
            ("sun shadow reach", sun_reach::install(base)),
            ("sun shadow shaders", sun_shaders::install(base)),
            ("ripples", water_order::install(base)),
            ("the area of full detail", near_far::install(base)),
            ("glass", glass::install(base)),
            ("a view's list", unheld::install(base, hooks)),
            ("its watchdog", watchdog::install(base)),
            ("aiming", aim::install(base)),
            ("a queue's put", queue_put::install(base)),
            ("the room for recording jobs", phase_room::install(base)),
            ("its list of what to draw", scene_queue::install(base)),
            ("buffer deadlines", buffer_deadline::install(base, hooks)),
            ("phone exposure", phone_exposure::install(base)),
            ("RT reflection distance", far_objects::install(base)),
            ("RT corner room", rt_room::install(base)),
            ("tree imposter fade", tree_fade::install(crate::title::BUILD, base)),
            ("upload queue list end", uploads::install(base)),
            ("full pool guard", full_pool::install(base)),
            ("cutscene query guard", cutscene_question::install(base)),
            ("script frame-rate clamp", script_rate::install(base)),
            ("first-frame motion clamp", first_move::install(base)),
            ("shared shader lifetime guard", shared_shader::install(base)),
            ("stale job worker guard", stale_job::install(base)),
            ("wait events and table lock pools", wait_events::install(base)),
            ("emptied request null guard", requests::install(base)),
            ("console-only CPU instructions", console_only::install(base)),
            ("16-bit record-set overflow guard", record_guard::install(base)),
            ("unfinished vehicle script guard", bare_vehicle::install(base)),
            ("real-time save wait timeout", save_wait::install(base)),
            ("ray_ahead", ray_ahead::install(base)),
            ("frame diagnostics", frame_diag::install(base)),
        ] {
            if let Err(why) = done {
                tracing::warn!(why, "the engine: {what} is left as it is");
            }
        }
        occlusion::install(base);
    }
    // (These two only if they are asked for: `LARP_WEATHER_FIX=1`, `LARP_RAIN_FIX=1` or the setting.)
    weather::install(base);
    rain::install(base, weather::installed());
    tracing::info!("the engine: every change is in place");
    Ok(())
}
