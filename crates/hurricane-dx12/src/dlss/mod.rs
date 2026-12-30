//! PC upscalers (NVIDIA DLSS, AMD FSR 3.1/4, Intel XeSS) in place of the game's upscaler.
//!
//! * [`ffx`]: what the game says through its FidelityFX calls.
//! * [`ffx_runtime`]: AMD FidelityFX DX12 SDK loader (shared by FSR SR and FSR FG).
//! * [`ngx`]: NVIDIA NGX / DLSS Super Resolution.
//! * [`fsr`]: AMD FSR 3.1 / FSR 4 Super Resolution.
//! * [`xess`]: Intel XeSS Super Resolution.
//! * [`game`]: unified selection, lifecycle, and frame-generation input feed.
mod ffx;
pub(crate) mod ffx_runtime;
mod fsr;
mod game;
mod ngx;
mod xess;

pub(crate) use game::{
    active_label, active_scale, function, last_sizes, latch_scale, pick, ready, render_size, scale_pending, set_preset, set_scale, set_sharpening, start,
};
