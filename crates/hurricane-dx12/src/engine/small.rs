//! The small changes: one function, one jump, one number each.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use larp_game::hooks::Hooks;
use larp_game::settings::ScreenEffect;

/// The engine's function that chooses who makes the picture as large as the screen.
static UPSCALER: AtomicUsize = AtomicUsize::new(0);

/// Where the engine has what the card can do for an upscaler.
static CAPS: AtomicUsize = AtomicUsize::new(0);

/// The engine's own byte that asks it to make its picture buffers again for new sizes.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// Original `frame_reset_cb_output_render_size` callback.
static RESET_SIZES: AtomicUsize = AtomicUsize::new(0);

/// Queued live reset request from the settings/UI thread, flushed ONLY on the title's
/// render thread at frame begin (`render_frame_begins`) so the reset runs before the
/// update thread starts recording the next frame (never freeing shader instances in use).
static RESET_PENDING: AtomicBool = AtomicBool::new(false);

/// Queues a synchronized frame-size reset for the next render-thread frame boundary.
pub(super) fn request_reset() {
    if RESET_REQUEST.load(Relaxed) != 0 {
        RESET_PENDING.store(true, Release);
        tracing::info!("PC renderer: queued synchronized frame-size reset for next render frame");
    }
}

/// Called on the title's render thread at `frame_post_frame_token(0)` (frame begin):
/// raises `g_frame_reset_request = 1` here so the render thread's first frame-end test
/// catches it while the update thread is synchronized (matching Classic's `render_frame_begins`).
pub(super) fn render_frame_begins() {
    let at = RESET_REQUEST.load(Relaxed);
    if at != 0 && (RESET_PENDING.load(Acquire) || crate::dlss::scale_pending()) {
        // SAFETY: the engine's global frame-reset request byte, written on its render thread.
        unsafe { (at as *mut u8).write_volatile(1) };
    }
}

/// Detour for `frame_reset_cb_output_render_size`: latches the new upscaler scale inside
/// the synchronized frame reset so every render-target allocation sees the exact new size.
extern "system" fn reset_sizes() {
    let was_pending = RESET_PENDING.swap(false, AcqRel);
    let scale_changed = crate::dlss::scale_pending();
    crate::dlss::latch_scale();
    if was_pending || scale_changed {
        crate::streamline::on_render_reset();
        tracing::info!(
            was_pending,
            scale_changed,
            "PC renderer: synchronized frame-size reset executed on render thread"
        );
    }
    // SAFETY: original `frame_reset_cb_output_render_size`, zero arguments, returns void.
    let original: extern "system" fn() = unsafe { std::mem::transmute(RESET_SIZES.load(Acquire)) };
    original();
}

/// On the smaller console it chooses a program (7) of which there is only the console's. The engine's own (6) does it then, or DLSS ([`crate::dlss`]).
extern "system" fn upscaler() -> u32 {
    // SAFETY: the function whose place this took.
    let engine: extern "system" fn() -> u32 = unsafe { std::mem::transmute(UPSCALER.load(Acquire)) };
    let picked = engine();
    let caps = match CAPS.load(Relaxed) {
        0 => 0,
        // SAFETY: a byte of the engine's, which the call above filled in.
        at => unsafe { (at as *const u8).read_volatile() },
    };
    crate::dlss::pick(picked, caps, crate::dlss::ready())
}

static RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);

/// The engine draws as large as the output for the program above, but on the smaller console. With DLSS it is what that wants.
extern "system" fn render_size(of: usize, width: *mut i32, height: *mut i32, wide: i32, high: i32) -> i32 {
    // SAFETY: the function whose place this took.
    let engine: extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32 = unsafe { std::mem::transmute(RENDER_SIZE.load(Acquire)) };
    engine(of, width, height, wide, high);
    let [w, h] = crate::dlss::render_size([wide, high]);
    // SAFETY: the two places the engine's function has just written.
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

/// So many levels coarser than the engine asks for are the textures of the files.
static COARSER: AtomicU32 = AtomicU32::new(0);

/// The finest `levels` levels of every texture stay in the files, near and far.
pub fn leave_out_levels(levels: u32) {
    COARSER.store(levels.min(3), Relaxed);
}

/// In place of the engine's choice of how fine a texture is wanted: 3 (the finest) to 0, one less with every threshold that its distance (squared)
/// reaches. Each is one level.
extern "system" fn level(distance: f32, thresholds: *const f32, count: u32, scale: f32) -> u32 {
    let distance = distance * scale;
    let thresholds = if count == 0 {
        &[]
    } else {
        // SAFETY: the engine's own `count` numbers.
        unsafe { std::slice::from_raw_parts(thresholds, count as usize) }
    };
    // (What cannot be compared counts as reached, as in the engine's.)
    let passed = thresholds.iter().position(|&t| t > distance).unwrap_or(thresholds.len());
    3u32.saturating_sub(passed as u32).saturating_sub(COARSER.load(Relaxed))
}

/// Fast-path exit for objects closer than the first mip threshold previously returned the finest
/// level directly without calling [`level`], bypassing the player's texture-detail choice.
/// Redirect it to the shared call tail (`vmovss xmm3, [rbx+0xc3c]` ... `jmp stream_band`).
mod nearest {
    pub(super) const AT: usize = 0x04F5_0211;
    // mov al, 3; add rsp, 0x1c8
    pub(super) const HAS: [u8; 9] = [0xB0, 0x03, 0x48, 0x81, 0xC4, 0xC8, 0x01, 0x00, 0x00];
    // vmovaps xmm0, xmm1 (distance); jmp ASKS
    pub(super) const GETS: [u8; 9] = [0xC5, 0xF8, 0x28, 0xC1, 0xE9, 0xD3, 0x00, 0x00, 0x00];
    #[cfg(test)]
    pub(super) const ASKS: usize = 0x04F5_02ED;
}

/// How far each of three kinds of reflected light reaches, for each quality of it: four numbers a kind, of which the engine divides by the difference
/// of the first two. For the finest quality, which neither console has, all of them are 1. It gets the middle one's.
/// (Found by aqu1nex, Nerr and sov87: larp-rt-ultra; GPL-3.0.)
mod reflections {
    pub(super) const TABLE: usize = 0x06B4_D760;
    const QUALITY: usize = 0x100;
    pub(super) const KINDS: [usize; 3] = [0x80, 0x90, 0xA0];
    pub(super) const MIDDLE: usize = TABLE + QUALITY;
    pub(super) const FINEST: usize = TABLE + 3 * QUALITY;
    pub(super) const HAS: [f32; 4] = [1.0; 4];
    pub(super) const GETS: [f32; 4] = [0.75, 1.0, 0.75, 0.75];
}

fn bytes(numbers: [f32; 4]) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes.chunks_exact_mut(4).zip(numbers).for_each(|(to, n)| to.copy_from_slice(&n.to_le_bytes()));
    bytes
}

/// # Safety
/// See [`super::install`].
unsafe fn reflections(base: usize) -> Result<(), String> {
    use reflections::*;
    for kind in KINDS {
        // SAFETY: the engine's own table, which nobody reads yet.
        let there = |at: usize| unsafe { ((base + at + kind) as *const [u8; 16]).read_unaligned() };
        // (A program made by an older version of ours has it already.)
        if there(MIDDLE) == bytes(GETS) && there(FINEST) == bytes(GETS) {
            continue;
        }
        if there(MIDDLE) != bytes(GETS) {
            return Err(format!("the engine: how far reflected light reaches at +{:#x} is another", MIDDLE + kind));
        }
        // SAFETY: by contract.
        unsafe { super::change(base, FINEST + kind, &bytes(HAS), &bytes(GETS), "how far reflected light reaches") }?;
    }
    Ok(())
}

/// The probes that light is gathered with have two grids: rays go out from one, and the filters behind them work on another that may be finer. How
/// far apart the second one's are is the quality's own number, but no more than a limit; and the engine writes the outcome over the limit (+0x6b4dc88).
/// The limit is 32, which is what every quality has but the finest, with 8. So once the finest had been chosen the second grid stayed at 8 for good,
/// sixteen times as many probes as rays go out for: shade was dark and dotted, and frames took half as long again. The limit is a number in the code now.
/// (No console lets anybody choose while the game runs.)
mod probes {
    pub(super) const LIMIT_READ: usize = 0x01EE_803F;
    // mov r15d, [rip + ..]
    pub(super) const HAS: [u8; 7] = [0x44, 0x8B, 0x3D, 0x42, 0x5C, 0xC6, 0x04];
    // mov r15d, 32; nop
    pub(super) const GETS: [u8; 7] = [0x41, 0xBF, 32, 0, 0, 0, 0x90];
}

/// Optional 4th sun shadow cascade (160 m vs 40 m) strictly behind `LARP_SUN_4_CASCADES=1`.
/// Off by default because Native DX12 requires DXR 1.1 ray tracing; enabling the 4th raster
/// cascade while RT is active adds ~2,000-3,000 CPU shadow draw calls/frame and drags base FPS
/// down into sluggish FG latency territory.
mod sun_layers {
    pub(super) const JUMP_RVA: usize = 0x0098_0666;
    // `cmp byte ptr [rcx+18Dh], 1` stands immediately before: `jne +1Eh` -> `jmp +1Eh`.
    pub(super) const OLD: [u8; 2] = [0x75, 0x1E];
    pub(super) const NEW: [u8; 2] = [0xEB, 0x1E];

    pub(super) fn wanted() -> bool {
        std::env::var("LARP_SUN_4_CASCADES")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    }

    pub(super) unsafe fn install(base: usize) -> Result<(), String> {
        if !wanted() {
            return Ok(());
        }
        // SAFETY: verified 2-byte conditional jump; `mend` preserves any mod hook.
        unsafe { super::super::mend(base, JUMP_RVA, &OLD, &NEW, "all four sun shadow cascades") }
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    let mode = super::known(hooks.upscaler_mode, "the choice of the upscaler")?;
    let band = super::known(hooks.stream_band, "the textures' levels")?;
    let turn = super::known(hooks.turn_limit, "the camera's turn")?;
    CAPS.store(base + mode.caps, Relaxed);
    RESET_REQUEST.store(base + mode.reset_request, Relaxed);
    if crate::dlss::ready() {
        // SAFETY: by contract.
        unsafe {
            super::before(base, &mode.render_size, render_size as *const () as usize, &RENDER_SIZE, "the size DLSS is drawn for")?;
        }
    }
    // SAFETY: by contract.
    unsafe {
        super::before(base, &mode.reset_sizes, reset_sizes as *const () as usize, &RESET_SIZES, "the synchronized render-size reset")?;
        super::before(base, &mode.pick, upscaler as *const () as usize, &UPSCALER, "the choice of the upscaler")?;
        larp_loader::replace(base + band.rva, band.entry, level as *const () as usize)
            .map_err(|e| format!("the engine: the textures' levels at +{:#x}: {e}", band.rva))?;
        super::change(base, nearest::AT, &nearest::HAS, &nearest::GETS, "the nearest textures' levels")?;
        // It holds the camera's turn between two frames down to a few degrees, so what it says of where things moved is far too little in a fast
        // turn. (Found by SASKOMANDO: SAS CNF LARP LAUNCHER 1.4.2, GPL-3.0.)
        super::change(base, turn.rva, turn.old, turn.new, "the camera's turn")?;
        reflections(base)?;
        super::change(base, probes::LIMIT_READ, &probes::HAS, &probes::GETS, "how far apart the light's probes are")?;
        sun_layers::install(base)?;
    }
    if !crate::settings::screen_effect_kept(ScreenEffect::AimVignette) {
        // The dark edges when the player aims or moves fast: both jumps around them are always taken.
        let edges = super::known(hooks.aim_vignette.as_ref(), "the dark edges")?;
        for (jump, (rva, code)) in edges.jumps().into_iter().zip(edges.guards) {
            // SAFETY: the engine's code, which nobody runs yet.
            if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
                return Err(format!("the engine: the dark edges at +{rva:#x} are others"));
            }
            let old = &code[code.len() - 2..];
            // SAFETY: by contract: `jne` becomes `jmp` to the same place.
            unsafe { super::change(base, jump, old, &[0xEB, old[1]], "the dark edges") }?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn textures_are_as_fine_as_the_engine_asks_less_what_the_player_leaves_out() {
        let t = [100.0, 400.0, 1600.0];
        let levels = |scale| [0.0, 99.0, 100.0, 400.0, 1e9, f32::NAN].map(|d| level(d, t.as_ptr(), 3, scale));
        assert_eq!(levels(1.0), [3, 3, 2, 1, 0, 0]);
        assert_eq!(levels(4.0), [3, 2, 1, 0, 0, 0]);
        assert_eq!(level(5.0, std::ptr::null(), 0, 1.0), 3);
        leave_out_levels(1);
        assert_eq!(levels(1.0), [2, 2, 1, 0, 0, 0]);
        leave_out_levels(0);
    }

    #[test]
    fn the_finest_reflections_reach_as_far_as_the_middle_ones() {
        // (A stand-in for the program, whose table lies far in.)
        let mut image = vec![0u8; reflections::TABLE + 0x400];
        let base = image.as_mut_ptr() as usize;
        let row = |quality: usize, kind: usize| reflections::TABLE + quality * 0x100 + kind;
        for kind in reflections::KINDS {
            image[row(1, kind)..][..16].copy_from_slice(&bytes(reflections::GETS));
            image[row(3, kind)..][..16].copy_from_slice(&bytes(reflections::HAS));
        }
        let before = image.clone();
        // SAFETY: this test's own memory. (Twice: the second time there is nothing left to do.)
        unsafe { reflections(base).and_then(|()| reflections(base)) }.unwrap();
        for kind in reflections::KINDS {
            assert_eq!(image[row(3, kind)..][..16], bytes(reflections::GETS));
            image[row(3, kind)..][..16].copy_from_slice(&bytes(reflections::HAS));
        }
        assert!(image == before, "nothing else changes");
        // Another table is not touched.
        image[row(3, 0x90)] ^= 1;
        // SAFETY: as above.
        assert!(unsafe { reflections(base) }.is_err());
    }

    #[test]
    fn a_program_of_the_consoles_is_never_chosen() {
        extern "system" fn chosen<const N: u32>() -> u32 {
            N
        }
        let ours = |engine: extern "system" fn() -> u32| {
            UPSCALER.store(engine as *const () as usize, Release);
            upscaler()
        };
        assert_eq!([ours(chosen::<7>), ours(chosen::<6>), ours(chosen::<2>)], [6, 6, 2]);
    }
}
