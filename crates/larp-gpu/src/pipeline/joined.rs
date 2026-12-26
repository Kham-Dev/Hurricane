//! Four of the title's thread groups in one host group (`LARP_PAIR_GROUPS`, on by default
//! on NVIDIA Wave32 cards; set `LARP_PAIR_GROUPS=0` to disable).
//!
//! An RTX 3060 runs at most 16 thread groups a shader core at a time, whatever their size
//! (measured with a count of the threads in flight: 16 waves in groups of 32 threads, 32 in
//! groups of 64, 48, all there are places for, from 96 on). A program of 32-thread groups so
//! leaves two thirds of the places empty while its waves wait for memory, unless its registers
//! fill the core first.
//!
//! A listed program gets a second host pipeline beside its own, with the same root signature:
//! its replacement compiled once more with larger groups (`apps/larp/build.rs`). A direct
//! dispatch whose rows the factor divides runs that one; every other (indirect ones, another
//! count, a custom replacement, a refused pipeline) runs as without the switch.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12PipelineState};
use windows::core::Interface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Direct dispatch joined along Y (e.g. 4x `34fb51b8a0312e82`).
    DirectY,
    /// Indirect 1D tile-list dispatch packed 2x along Z (`2dc364df5d3278b8`, `940c2635dc1312f4`).
    IndirectX2,
}

const JOINED: &[(&str, u32, Mode)] = &[
    ("34fb51b8a0312e82", 4, Mode::DirectY),    // temporal GI reprojection
    ("2dc364df5d3278b8", 2, Mode::IndirectX2), // GI FinalGather primary (indirect tile list)
    ("940c2635dc1312f4", 2, Mode::IndirectX2), // GI FinalGather SSS/translucent (indirect tile list)
];

fn setting(value: Option<&str>) -> bool {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        Some(_) => true,
    }
}

/// Enabled by default on NVIDIA Wave32 cards (`LARP_PAIR_GROUPS=0` to opt out).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_PAIR_GROUPS").ok();
        let asked = setting(raw.as_deref());
        let on = asked && crate::vendor::joins_thread_groups();
        if on || raw.is_some() {
            tracing::info!(on, programs = JOINED.len(), "thread groups joined four to a host group (LARP_PAIR_GROUPS)");
        }
        on
    })
}

/// How many groups of program `hash` are joined and by which dispatch mode.
pub(super) fn listed(hash: &str) -> Option<(u32, Mode)> {
    JOINED.iter().find(|(h, _, _)| *h == hash).map(|(_, n, mode)| (*n, *mode))
}

/// The joined form of a compute pipeline.
pub(crate) struct Joined {
    pso: ID3D12PipelineState,
    /// Its own: the program's pipeline is bound before it.
    first_bind: super::host::FirstBind,
    groups: u32,
    mode: Mode,
    used: AtomicBool,
}

impl Joined {
    pub(super) fn new(pso: ID3D12PipelineState, groups: u32, mode: Mode) -> Self {
        Self { pso, first_bind: super::host::FirstBind::default(), groups, mode, used: AtomicBool::new(false) }
    }

    pub(crate) fn is_indirect_x2(&self) -> bool {
        self.mode == Mode::IndirectX2
    }

    /// The host groups of a direct dispatch of `count` of the title's groups by `program`, or
    /// `None` to run it as made. The first one of a program is logged.
    pub(crate) fn groups(&self, program: &str, count: [u32; 3]) -> Option<[u32; 3]> {
        if self.mode != Mode::DirectY {
            return None;
        }
        let joined = join(self.groups, count)?;
        if !self.used.load(Relaxed) && !self.used.swap(true, Relaxed) {
            tracing::info!(program, ?count, groups = self.groups, "joined thread groups: in use (LARP_PAIR_GROUPS)");
        }
        Some(joined)
    }

    /// Logs first use for an indirect 2x packed dispatch and binds its PSO.
    ///
    /// # Safety
    /// `list` is an open list whose compute root signature is the pipeline's.
    pub(crate) unsafe fn bind_indirect(&self, list: &ID3D12GraphicsCommandList, program: &str) {
        if !self.used.load(Relaxed) && !self.used.swap(true, Relaxed) {
            tracing::info!(program, groups = self.groups, "joined indirect GI thread groups: in use (LARP_PAIR_GROUPS)");
        }
        // SAFETY: caller guarantees open list & matching root signature.
        unsafe { self.bind(list) };
    }

    /// Sets the joined form, its first time not on two threads at once ([`super::host::FirstBind`]).
    ///
    /// # Safety
    /// `list` is an open list whose compute root signature is the pipeline's.
    pub(crate) unsafe fn bind(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: the caller's; a live pipeline.
        self.first_bind.run(self.pso.as_raw() as usize, "", || unsafe { list.SetPipelineState(&self.pso) });
    }
}

/// `[x, y, z]` of the title's groups with `groups` of them in one along y, if that covers each
/// exactly once. A count in x beyond one host dispatch already runs in parts.
fn join(groups: u32, [x, y, z]: [u32; 3]) -> Option<[u32; 3]> {
    (x != 0 && x <= crate::indirect::PART && y != 0 && z != 0 && y.is_multiple_of(groups)).then_some([x, y / groups, z])
}

/// The joined form's code for `shader`, whose own form is `own`. `None`, said once a program,
/// if it cannot be had.
pub(super) fn code(shader: &super::Shader, own: &super::Translated, groups: u32) -> Option<Vec<u8>> {
    let made = if own.replaced {
        crate::shader_replace::joined(&shader.hash, shader.stage, groups)
    } else {
        Err("its replacement is not in use".to_owned())
    };
    made.map_err(|why| tracing::warn!(hash = %shader.hash, groups, "joined thread groups: {why}; run as made")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dispatch_is_joined_only_if_every_group_runs_once() {
        for y in 1..400u32 {
            let joined = join(4, [214, y, 1]);
            assert_eq!(joined, (y % 4 == 0).then_some([214, y / 4, 1]), "{y}");
        }
        for empty in [[0, 4, 1], [214, 0, 1], [214, 4, 0], [crate::indirect::PART + 1, 4, 1]] {
            assert_eq!(join(4, empty), None);
        }
    }

    #[test]
    fn only_the_listed_programs_and_default_on_with_opt_out() {
        assert_eq!(listed("34fb51b8a0312e82"), Some((4, Mode::DirectY)));
        assert_eq!(listed("2dc364df5d3278b8"), Some((2, Mode::IndirectX2)));
        assert_eq!(listed("940c2635dc1312f4"), Some((2, Mode::IndirectX2)));
        assert_eq!(listed("deadbeef00000000"), None);
        for (value, on) in [
            (None, true),
            (Some(""), true),
            (Some("1"), true),
            (Some(" 1 "), true),
            (Some("true"), true),
            (Some("on"), true),
            (Some("0"), false),
            (Some("off"), false),
            (Some("false"), false),
            (Some("no"), false),
        ] {
            assert_eq!(setting(value), on, "{value:?}");
        }
    }
}
