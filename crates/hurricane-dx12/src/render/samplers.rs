//! The engine's samplers (`docs/PC_RENDER.md`, "The device").
//!
//! It describes one in the console's words, which name the fields of the card there, and has 16 bytes for it, into which a description of the PC's
//! does not fit. So what is written there is a number: which one of those made so far it is.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::records::Numbers;

const TAG: u32 = u32::from_le_bytes(*b"smPC");
/// Room for as many as differ. (The engine has 128 at a time.)
const ROOM: usize = 4096;

/// A sampler's record.
pub(super) type Record = [u32; 4];
/// `D3D12_SAMPLER_DESC` as words.
pub(super) type Desc = [u32; 13];
/// `D3D12_SAMPLER_DESC` words plus the engine's secondary upscaler bias word (`described[12]`).
type Said = [u32; 14];

#[derive(Clone, Copy, Debug, PartialEq)]
enum MipBiasMode {
    Off,
    Auto,
    AutoSoft,
    Offset(f32),
}

fn parse_mip_bias(raw: &str) -> MipBiasMode {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("auto") {
        return MipBiasMode::Auto;
    }
    if t.eq_ignore_ascii_case("auto-soft") {
        return MipBiasMode::AutoSoft;
    }
    if matches!(t.to_ascii_lowercase().as_str(), "off" | "none" | "false") {
        return MipBiasMode::Off;
    }
    match t.parse::<f32>() {
        Ok(v) if v.is_finite() => {
            if v == 0.0 { MipBiasMode::Off } else { MipBiasMode::Offset(v.clamp(-16.0, 16.0)) }
        }
        _ => MipBiasMode::Auto,
    }
}

fn mip_bias_mode() -> MipBiasMode {
    static MODE: OnceLock<MipBiasMode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("LARP_MIP_BIAS") {
        Ok(v) => parse_mip_bias(&v),
        Err(_) => MipBiasMode::Auto,
    })
}

/// Computes the effective MipLODBias offset for a sampler given `mode`, upscaler `scale`, and the
/// engine's secondary upscaler-bias word (`second`, `described[12]`).
///
/// The engine sets `described[12]` to `log2(drawn / output) - 1` (clamped to `[-2.0, 31/16]`)
/// ONLY on material samplers that need upscaler sharpening/ray-hit alpha accuracy, and `0.0` on
/// non-material, decal, effect, and lookup samplers.
///
/// - `MipBiasMode::Auto` (default): honours the engine's `described[12]` flag—tracks live upscaler
///   scale changes on engine-flagged material samplers (`second < 0.0`), preserves any positive
///   engine bias, and leaves `second == 0.0` samplers completely untouched (preventing decal/effect
///   shimmer and coarse material sampling).
/// - `MipBiasMode::Off`: disables both the engine's upscaler bias and any override.
/// - `MipBiasMode::AutoSoft` / `MipBiasMode::Offset`: explicit user override on all filtered
///   surface samplers (`looks(&d) && !point`), standing in place of `described[12]`.
fn apply_mip_bias(mut d: D3D12_SAMPLER_DESC, mode: MipBiasMode, scale: Option<f32>, second: f32) -> D3D12_SAMPLER_DESC {
    let upscaled = scale.filter(|s| s.is_finite() && *s > 0.0 && *s < 0.99);
    match mode {
        MipBiasMode::Off => d,
        MipBiasMode::Auto => {
            if !second.is_finite() || second == 0.0 {
                return d;
            }
            let delta = if second < 0.0 {
                // Engine flagged this material sampler for its upscaler. If an active live
                // upscaler scale is known, track it dynamically (e.g. live F10 quality switch,
                // or 0.0 when switched to Native AA); otherwise keep the engine's exact word.
                match scale.filter(|s| s.is_finite() && *s > 0.0) {
                    Some(s) if s >= 0.99 => 0.0,
                    Some(s) => (s.log2() - 1.0).clamp(-2.0, 31.0 / 16.0),
                    None => second.clamp(-2.0, 31.0 / 16.0),
                }
            } else {
                second.clamp(-2.0, 31.0 / 16.0)
            };
            if delta != 0.0 {
                d.MipLODBias = (d.MipLODBias + delta).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
            }
            d
        }
        MipBiasMode::AutoSoft => biased(d, upscaled.map_or(0.0, f32::log2)),
        MipBiasMode::Offset(v) => biased(d, v),
    }
}

/// Active sampler-bias key: whenever this changes (e.g. live F10 upscaler scale switch),
/// `Views::frame()` refreshes live slots in the sampler heap.
pub(super) fn goes_by() -> u32 {
    let mode = mip_bias_mode();
    let scale = crate::dlss::active_scale().filter(|s| s.is_finite() && *s > 0.0);
    match mode {
        MipBiasMode::Off => 0.0f32.to_bits(),
        MipBiasMode::Auto => scale.map_or(f32::NAN, |s| if s >= 0.99 { 0.0 } else { (s.log2() - 1.0).clamp(-2.0, 31.0 / 16.0) }).to_bits(),
        MipBiasMode::AutoSoft => scale.filter(|&s| s < 0.99).map_or(0.0, f32::log2).to_bits(),
        MipBiasMode::Offset(v) => v.to_bits(),
    }
}

fn active_bias(d: D3D12_SAMPLER_DESC, second: f32) -> D3D12_SAMPLER_DESC {
    let mode = mip_bias_mode();
    let scale = crate::dlss::active_scale();
    let key = goes_by();
    static LOGGED: AtomicU32 = AtomicU32::new(u32::MAX);
    if LOGGED.swap(key, Relaxed) != key {
        let material_delta = match mode {
            MipBiasMode::Off => 0.0,
            MipBiasMode::Auto => scale.filter(|s| s.is_finite() && *s > 0.0).map_or(0.0, |s| if s >= 0.99 { 0.0 } else { (s.log2() - 1.0).clamp(-2.0, 31.0 / 16.0) }),
            MipBiasMode::AutoSoft => scale.filter(|s| s.is_finite() && *s > 0.0 && *s < 0.99).map_or(0.0, f32::log2),
            MipBiasMode::Offset(v) => v,
        };
        tracing::info!(
            mode = ?mode,
            scale = ?scale,
            material_offset = format_args!("{material_delta:+.3}"),
            "PC renderer: texture mip-bias active"
        );
    }
    apply_mip_bias(d, mode, scale, second)
}

pub(super) struct Samplers {
    numbers: Numbers<Said>,
    /// Texels an anisotropic sampler takes at least, and whether those that only mix two levels become such ones.
    finer: (u32, bool),
    bias: fn(D3D12_SAMPLER_DESC, f32) -> D3D12_SAMPLER_DESC,
}

impl Samplers {
    pub(super) fn new() -> Samplers {
        Samplers { numbers: Numbers::new(ROOM), finer: finer(), bias: active_bias }
    }

    /// What the engine keeps for the sampler it describes. `None`: there is no room for another one.
    pub(super) fn record(&self, described: &[u32; 27]) -> Option<Record> {
        let d = sharpened(plain(described), self.finer);
        // SAFETY: 52 bytes of numbers.
        let words = unsafe { (&raw const d).cast::<Desc>().read() };
        let mut said = [described[12]; 14];
        said[..13].copy_from_slice(&words);
        Some([TAG, self.numbers.number(&said)?.into(), 0, 0])
    }

    /// What a record says, with the active upscaler mip-bias applied.
    pub(super) fn read(&self, r: &Record) -> Option<D3D12_SAMPLER_DESC> {
        let said = (r[0] == TAG).then(|| self.numbers.at(r[1] as usize)).flatten()?;
        // SAFETY: 52 bytes of `D3D12_SAMPLER_DESC` stored by `record`.
        let d = unsafe { (&raw const *said).cast::<D3D12_SAMPLER_DESC>().read() };
        Some((self.bias)(d, f32::from_bits(said[13])))
    }
}

/// `LARP_ANISO`: 16 texels unless it says otherwise (0: as the engine wants it, which is one).
/// `LARP_ANISO_ALL=0`: only upgrade samplers already requesting anisotropy (default ON for crisp grazing roads/walls).
fn finer() -> (u32, bool) {
    static SAID: OnceLock<(u32, bool)> = OnceLock::new();
    *SAID.get_or_init(|| {
        let var = |name| std::env::var(name).ok();
        let texels = var("LARP_ANISO").and_then(|v| v.trim().parse::<u32>().ok()).map_or(16, |n| n.min(16));
        (texels, var("LARP_ANISO_ALL").is_none_or(|v| v.trim() != "0"))
    })
}

/// The engine's description as the PC has it. Its words: flags; how it mixes texels when it magnifies and when it shrinks (0 not, 1 four of them,
/// 2 and 3 the same with several samples), levels (0: there is only the first, 1 not, 2 two of them) and depth; what it makes of the texels (0 their mix,
/// 1 the least, 2 the greatest); how it goes on past the edges, three words; the least and the greatest level and what is added to it (decimals);
/// another such; samples; two words on those; the comparison; the colour past the edges, four words; the rest is the console's.
fn plain(w: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    const COMPARES: std::ops::RangeInclusive<u32> = 2..=7;
    let number = |i: usize| f32::from_bits(w[i]);
    let mixes = |f: u32| u32::from(f == 1 || f == 3);
    // Anisotropic point with 1 tap reads a single texel: keep as point instead of forcing anisotropic.
    let one_tap = w[1] == 2 && w[2] == 2 && w[13] <= 1;
    let several = !one_tap && (w[1] >= 2 || w[2] >= 2);
    // (There the instruction says that it compares, and the sampler only how. Here a sampler that compares is another one.)
    let makes = match w[5] {
        1 => 2,
        2 => 3,
        _ => u32::from(COMPARES.contains(&w[16])),
    };
    let filter = if several { 0x55 } else { mixes(w[2]) << 4 | mixes(w[1]) << 2 | u32::from(w[3] == 2) };
    // Sanitize address modes to valid D3D12_TEXTURE_ADDRESS_MODE (1..=5, fallback CLAMP=3).
    let past = |i: usize| {
        let mode = if (1..=5).contains(&w[i]) { w[i] } else { 3 };
        D3D12_TEXTURE_ADDRESS_MODE(mode as i32)
    };
    let bias = number(11);
    let bias = if bias.is_finite() { bias.clamp(-16.0, 15.99) } else { 0.0 };
    let min_lod = number(9);
    let min_lod = if min_lod.is_finite() { min_lod } else { 0.0 };
    let raw_max_lod = number(if w[3] == 0 { 9 } else { 10 });
    let max_lod = if raw_max_lod.is_finite() { raw_max_lod.max(min_lod) } else { f32::MAX };
    let compare = if (1..=8).contains(&w[16]) { w[16] } else { 1 };
    let border = [17, 18, 19, 20].map(|i| {
        let c = number(i);
        if c.is_finite() { c.clamp(0.0, 1.0) } else { 0.0 }
    });
    D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER((makes << 7 | filter) as i32),
        AddressU: past(6),
        AddressV: past(7),
        AddressW: past(8),
        MipLODBias: bias,
        MaxAnisotropy: if several { w[13].clamp(1, 16) } else { 1 },
        ComparisonFunc: D3D12_COMPARISON_FUNC(compare as i32),
        BorderColor: border,
        MinLOD: min_lod,
        MaxLOD: max_lod,
    }
}

/// Whether a sampler reads surface textures to be looked at (not comparison, min/max reduction, or flat single-LOD).
fn looks(d: &D3D12_SAMPLER_DESC) -> bool {
    d.Filter.0 >> 7 == 0 && d.ComparisonFunc.0 <= 1 && d.MinLOD < d.MaxLOD
}

/// Adds `offset` to `MipLODBias` for filtered surface samplers (skipping point, comparison, reduction, and flat-LOD samplers).
fn biased(mut d: D3D12_SAMPLER_DESC, offset: f32) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let point = (filter & 0x54) == 0; // neither min nor mag linear nor anisotropic
    if offset != 0.0 && offset.is_finite() && looks(&d) && !point {
        d.MipLODBias = (d.MipLODBias + offset).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
    }
    d
}

/// The picture setting of every game on the PC: surfaces seen at a slant are read with up to `texels` samples. (Not where a sampler compares, or takes
/// the least or greatest, or reads one level alone: those are for calculations.)
fn sharpened(mut d: D3D12_SAMPLER_DESC, (texels, all): (u32, bool)) -> D3D12_SAMPLER_DESC {
    let filter = d.Filter.0;
    let (several, two_levels) = (filter & 0x40 != 0, filter & 0x15 == 0x15);
    if texels >= 2 && looks(&d) && (several || two_levels && all) {
        d.Filter = D3D12_FILTER_ANISOTROPIC;
        d.MaxAnisotropy = d.MaxAnisotropy.max(texels).min(16);
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn described(filters: [u32; 3], makes: u32, compares: u32) -> [u32; 27] {
        let mut w = [0; 27];
        w[1..4].copy_from_slice(&filters);
        (w[5], w[16]) = (makes, compares);
        w[6..9].copy_from_slice(&[1, 2, 3]);
        (w[9], w[10], w[11], w[13]) = (0, 8f32.to_bits(), (-0.5f32).to_bits(), 1);
        w[17..21].copy_from_slice(&[1f32, 0.5, 0.25, 1.0].map(f32::to_bits));
        w
    }

    #[test]
    fn a_sampler_is_the_same_on_the_pc() {
        let filter = |filters, makes, compares| plain(&described(filters, makes, compares)).Filter;
        assert_eq!(filter([0, 0, 1], 0, 0), D3D12_FILTER_MIN_MAG_MIP_POINT);
        assert_eq!(filter([1, 1, 2], 0, 0), D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([1, 0, 1], 0, 0), D3D12_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 4), D3D12_FILTER_COMPARISON_MIN_MAG_LINEAR_MIP_POINT);
        assert_eq!(filter([1, 1, 1], 0, 8), D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT, "always is no comparison");
        assert_eq!(filter([1, 1, 2], 1, 0), D3D12_FILTER_MINIMUM_MIN_MAG_MIP_LINEAR);
        assert_eq!(filter([0, 0, 1], 2, 0), D3D12_FILTER_MAXIMUM_MIN_MAG_MIP_POINT);
        assert_eq!(filter([3, 3, 2], 0, 0), D3D12_FILTER_ANISOTROPIC);
        let d = plain(&described([3, 3, 2], 0, 0));
        assert_eq!((d.AddressU.0, d.AddressV.0, d.AddressW.0, d.MaxAnisotropy, d.ComparisonFunc.0), (1, 2, 3, 1, 1));
        assert_eq!((d.MipLODBias, d.MinLOD, d.MaxLOD, d.BorderColor), (-0.5, 0.0, 8.0, [1.0, 0.5, 0.25, 1.0]));
        assert_eq!(plain(&described([1, 1, 0], 0, 0)).MaxLOD, 0.0, "only the first level");
    }

    #[test]
    fn slanted_surfaces_are_read_with_more_texels() {
        let of = |filters, makes, compares, finer| {
            let d = sharpened(plain(&described(filters, makes, compares)), finer);
            (d.Filter, d.MaxAnisotropy)
        };
        assert_eq!(of([3, 3, 2], 0, 0, (16, false)), (D3D12_FILTER_ANISOTROPIC, 16));
        assert_eq!(of([3, 3, 2], 0, 0, (0, false)), (D3D12_FILTER_ANISOTROPIC, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (16, false)), (D3D12_FILTER_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([1, 1, 2], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 8));
        assert_eq!(of([1, 1, 2], 0, 4, (8, true)), (D3D12_FILTER_COMPARISON_MIN_MAG_MIP_LINEAR, 1));
        assert_eq!(of([3, 3, 2], 2, 0, (8, true)), (D3D12_FILTER_MAXIMUM_ANISOTROPIC, 1));
        assert_eq!(of([3, 3, 0], 0, 0, (8, true)), (D3D12_FILTER_ANISOTROPIC, 1), "one level");
    }

    #[test]
    fn a_record_says_which_sampler_it_is() {
        let all = Samplers { numbers: Numbers::new(2), finer: (16, false), bias: |d, _| d };
        let (a, b) = (described([1, 1, 2], 0, 0), described([0, 0, 1], 0, 0));
        let (first, second) = (all.record(&a).unwrap(), all.record(&b).unwrap());
        assert_ne!(first, second);
        assert_eq!(all.record(&a), Some(first));
        let d = all.read(&second).unwrap();
        assert_eq!((d.Filter, d.MaxLOD), (D3D12_FILTER_MIN_MAG_MIP_POINT, 8.0));
        assert!(all.record(&described([3, 3, 2], 0, 0)).is_none(), "there is no room");
        assert!(all.read(&[0; 4]).is_none() && all.read(&[TAG, 7, 0, 0]).is_none());
    }

    #[test]
    fn mip_bias_auto_honours_engine_material_flag_and_leaves_decals_and_non_materials_unbiased() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let surface = plain(&described([1, 1, 2], 0, 0)); // base MipLODBias = -0.5
        // Engine-flagged material sampler (second < 0) receives upscaler bias on top of base (-0.5).
        assert!(close(apply_mip_bias(surface, MipBiasMode::Auto, Some(2.0 / 3.0), -1.585).MipLODBias, -2.085));
        assert!(close(apply_mip_bias(surface, MipBiasMode::Auto, Some(0.5), -2.0).MipLODBias, -2.5));
        assert!(close(apply_mip_bias(surface, MipBiasMode::Auto, None, -1.75).MipLODBias, -2.25));
        // Clamped to console card range [-2.0, 31/16].
        assert!(close(apply_mip_bias(surface, MipBiasMode::Auto, None, -9.0).MipLODBias, -2.5));
        // Live switch to Native AA (scale >= 0.99) clears engine upscaler bias cleanly.
        assert_eq!(apply_mip_bias(surface, MipBiasMode::Auto, Some(1.0), -1.5).MipLODBias, -0.5);
        // Non-material / decal / effect samplers (second == 0.0) are NEVER biased in Auto mode.
        assert_eq!(apply_mip_bias(surface, MipBiasMode::Auto, Some(0.5), 0.0).MipLODBias, -0.5);
        assert_eq!(apply_mip_bias(surface, MipBiasMode::Auto, Some(2.0 / 3.0), 0.0).MipLODBias, -0.5);
        assert_eq!(apply_mip_bias(surface, MipBiasMode::Auto, Some(0.5), f32::NAN).MipLODBias, -0.5);
        // Explicit Off disables both engine bias and override; explicit Offset replaces engine bias.
        assert_eq!(apply_mip_bias(surface, MipBiasMode::Off, Some(0.5), -1.75).MipLODBias, -0.5);
        assert!(close(apply_mip_bias(surface, MipBiasMode::Offset(-1.0), Some(0.5), -1.75).MipLODBias, -1.5));
        assert!(close(apply_mip_bias(surface, MipBiasMode::AutoSoft, Some(0.5), 0.0).MipLODBias, -1.5));
        assert_eq!(parse_mip_bias("off"), MipBiasMode::Off);
        assert_eq!(parse_mip_bias("auto"), MipBiasMode::Auto);
        assert_eq!(parse_mip_bias("auto-soft"), MipBiasMode::AutoSoft);
        // Point/comparison/reduction/flat-LOD stay untouched by explicit surface bias.
        for kept in [
            plain(&described([0, 0, 1], 0, 0)),
            plain(&described([1, 1, 2], 0, 4)),
            plain(&described([1, 1, 2], 0, 8)),
            plain(&described([1, 1, 2], 1, 0)),
            plain(&described([1, 1, 0], 0, 0)),
        ] {
            assert_eq!(biased(kept, -1.5).MipLODBias, kept.MipLODBias);
        }
    }

    #[test]
    fn sampler_descriptor_fields_are_sanitized_for_d3d12_drivers() {
        let mut w = described([2, 2, 1], 0, 0);
        w[6..9].copy_from_slice(&[0, 99, 3]);
        w[9] = f32::NAN.to_bits();
        w[10] = (-5.0f32).to_bits();
        w[11] = f32::INFINITY.to_bits();
        w[13] = 1; // 1-tap anisotropic point -> point filter
        w[16] = 99;
        w[17..21].copy_from_slice(&[f32::NAN, -2.0, 5.0, f32::NEG_INFINITY].map(f32::to_bits));
        let d = plain(&w);
        assert_eq!(d.Filter, D3D12_FILTER_MIN_MAG_MIP_POINT);
        assert_eq!((d.AddressU.0, d.AddressV.0, d.AddressW.0), (3, 3, 3));
        assert_eq!(d.MipLODBias, 0.0);
        assert_eq!(d.MinLOD, 0.0);
        assert_eq!(d.MaxLOD, 0.0);
        assert_eq!(d.ComparisonFunc.0, 1);
        assert_eq!(d.BorderColor, [0.0, 0.0, 1.0, 0.0]);
    }
}
