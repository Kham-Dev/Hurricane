//! The in-game overlays, drawn on the processor: the F9 performance panel
//! ([`perf`]), the F10 settings ([`settings`]) and the notices at the top of
//! the picture ([`notice`]).
//!
//! Each panel is a plain value (a *view*) that its owner fills in. A view
//! says how large it is, draws itself into a [`Picture`] at any scale, and
//! the settings also say what lies under the pointer. Nothing here knows
//! about D3D12, windows, files or the game: `larp-gpu` blends the pictures
//! into the frame and `larp-hle` fills the settings.
//!
//! Lengths are in design units: pixels of a 1280 x 720 picture.

pub mod canvas;
pub mod geometry;
pub mod notice;
pub mod perf;
pub mod settings;
pub mod text;
pub mod theme;
pub mod widgets;

pub use canvas::{Canvas, Picture};
pub use geometry::{Point, Rect, Size};
pub use notice::Notice;
pub use perf::PerfView;
pub use settings::SettingsView;
pub use theme::{Rgb, Theme};

/// Cached CPU brand string from x86_64 CPUID leaves `0x8000_0002..=0x8000_0004`
/// with collapsed whitespace and trailing `" Processor"` trimmed for crisp HUD display.
pub fn cpu_name() -> &'static str {
    static CPU: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CPU.get_or_init(|| {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            #[cfg(target_arch = "x86_64")]
            use core::arch::x86_64::__cpuid;
            #[cfg(target_arch = "x86")]
            use core::arch::x86::__cpuid;
            let max_ext = __cpuid(0x8000_0000).eax;
            if max_ext >= 0x8000_0004 {
                let mut bytes = [0u8; 48];
                for (i, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].into_iter().enumerate() {
                    let res = __cpuid(leaf);
                    let off = i * 16;
                    bytes[off..off + 4].copy_from_slice(&res.eax.to_le_bytes());
                    bytes[off + 4..off + 8].copy_from_slice(&res.ebx.to_le_bytes());
                    bytes[off + 8..off + 12].copy_from_slice(&res.ecx.to_le_bytes());
                    bytes[off + 12..off + 16].copy_from_slice(&res.edx.to_le_bytes());
                }
                let raw = String::from_utf8_lossy(&bytes);
                let raw = raw.trim_end_matches('\0');
                let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                let cleaned = compact
                    .strip_suffix(" Processor")
                    .unwrap_or(&compact)
                    .replace("(R)", "")
                    .replace("(TM)", "")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                return cleaned;
            }
        }
        String::new()
    })
}

/// A number with its thousands separated: "3,798".
pub fn count(value: u64) -> String {
    let mut digits = value.to_string();
    let mut end = digits.len();
    while end > 3 {
        end -= 3;
        digits.insert(end, ',');
    }
    digits
}

/// What holds the frame rate back, in words, and what helps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limiter {
    /// "GPU is the limit".
    pub headline: String,
    /// The figure behind it: "97% busy".
    pub figure: Option<String>,
    /// What to do: "Turn on frame generation or lower the upscaling mode".
    pub tip: Option<String>,
    /// A problem (memory), not only the current limit.
    pub urgent: bool,
}

/// A key and what it does: "F11", "Dismiss".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyHint {
    pub keys: Vec<String>,
    pub action: String,
}

/// The card's memory in use, against the target the layer aims to stay
/// under (or the budget where there is none).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Vram {
    pub used: u64,
    pub target: Option<u64>,
    pub budget: u64,
    /// What holds it, largest first. Drawn as segments of the bar.
    pub pools: Vec<Pool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    pub name: String,
    pub bytes: u64,
}
