//! The game on a PC.
//!
//! The game's program was built for a console: its engine speaks to that one's graphics chip, memory, files, sound and system. Here is what stands in
//! the place of all these parts, inside the program: PC code that does what the engine asks for with Windows, Direct3D 12 and nothing else. Nothing is
//! translated on the way, and nothing here knows what the console would have done with an answer.
//!
//! * [`start`]: from Windows' first call into our library to the engine's own entry point.
//! * [`render`]: everything that is drawn (`docs/PC_RENDER.md`).
//! * [`system`]: memory, files, saves, the user, the window, threads, the network (`docs/PC_SYSTEM.md`). Input and sound are crates of their own
//!   (`hurricane-input`, `hurricane-sound`).
//! * [`engine`]: what is changed in the engine itself: mistakes of its own, sizes, and what the settings ask of it. [`settings`]: the player's file.
//!   [`scale`]: the size it draws in.
//! * `dlss`: NVIDIA's upscaler in the place of the engine's.
//! * `streamline`: NVIDIA's Reflex and frame generation.
//! * [`panels`]: figures and the settings' menu over the picture.
//! * [`scene`]: scripted scenes for tests. [`mods`]: libraries of others beside the program.
//!
//! [`title`] names the build all addresses are of; [`d3d`] is what every caller of Direct3D shares.
pub mod d3d;
mod dlss;
pub mod engine;
pub(crate) mod fsrfg;
pub mod mods;
pub mod panels;
pub mod render;
pub mod scale;
pub mod scene;
mod session;
mod streamline;
pub mod settings;
pub mod start;
pub mod system;
pub mod title;

/// Umbrella performance X-Ray diagnostic switch (`HURRICANE_PERF_XRAY=1`).
///
/// Zero-cost (`OnceLock<bool>`) when unset. Enables outer frame timers, DX12/subrender/job
/// profilers, GPU pass timestamps, submit diagnostics, unfit buffer histograms, and contended
/// lock caller RVA sampling in one pass. Because the prefix is `HURRICANE_`, launchers pass it
/// through without needing allowlist changes.
#[inline]
pub(crate) fn perf_xray_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("HURRICANE_PERF_XRAY")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"));
        if on {
            tracing::info!(
                "Hurricane perf X-Ray active (HURRICANE_PERF_XRAY=1): frame_diag, job_profile, subrender_prof, render_prof, submit_diag, gpu_times, lock_callers"
            );
        }
        on
    })
}

/// Evaluates an opt-in diagnostic environment variable with fallback to `HURRICANE_PERF_XRAY=1`.
/// An explicit `0`/`off`/`false`/`no` on `name` still disables that individual probe.
#[inline]
pub(crate) fn env_flag_with_xray(name: &str) -> bool {
    match std::env::var(name).ok().as_deref().map(str::trim) {
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") => false,
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes") => true,
        _ => perf_xray_enabled(),
    }
}
