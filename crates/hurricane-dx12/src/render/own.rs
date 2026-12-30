//! Programs of ours in the place of a few of the engine's that `render.pack` does not have: what it ends a frame with on a screen in HDR
//! (`shaders/hdr_output.hlsl`). Without them such a screen stays black.
//!
//! The pack goes before: what it has is taken from there.
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};

use super::bindings::{Bindings, Constants, RawBuffer, StaticSampler};
use super::desc::Stage;
use super::plan::{Source, TableView};

#[path = "own_opt.rs"]
mod opt;

/// Kind, space, first and last register of every binding a DXIL container declares (`PSV0`), sorted.
fn declared_bindings(code: &[u8]) -> Option<Vec<[u32; 4]>> {
    let word = |bytes: &[u8], at: usize| Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?));
    let parts = word(code, 28)?.min(64) as usize;
    let part = (0..parts)
        .filter_map(|i| word(code, 32 + 4 * i))
        .map(|at| at as usize)
        .find(|&at| code.get(at..at + 4) == Some(b"PSV0"))?;
    let data = code.get(part + 8..part + 8 + word(code, part + 4)? as usize)?;
    let list = 4 + word(data, 0)? as usize;
    let count = word(data, list)? as usize;
    if count == 0 {
        return Some(Vec::new());
    }
    let size = word(data, list + 4)? as usize;
    let mut all = (0..count)
        .map(|n| {
            let at = list + 8 + n * size;
            Some([word(data, at)?, word(data, at + 4)?, word(data, at + 8)?, word(data, at + 12)?])
        })
        .collect::<Option<Vec<_>>>()?;
    all.sort_unstable();
    Some(all)
}

fn amd_own_override(default_on: bool) -> bool {
    match std::env::var("LARP_PC_RENDER_OWN").ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => default_on,
    }
}

/// Whether Pass 30 O(1) `WaveMatch` ray-binning histograms for the 6 Wave32 RT V-buffer
/// shaders are enabled (default ON on non-AMD Wave32 GPUs; set `LARP_RAY_BIN_OPT=0` to disable).
fn ray_bin_opt_for(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| {
        let s = v.trim();
        s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false")
    })
}

fn ray_bin_opt_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| ray_bin_opt_for(std::env::var("LARP_RAY_BIN_OPT").ok().as_deref()))
}

fn rdna2_bent_cones_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| ray_bin_opt_for(std::env::var("LARP_RDNA2_BENT_CONES").ok().as_deref()))
}

fn rdna2_night_shadows_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| ray_bin_opt_for(std::env::var("LARP_RDNA2_NIGHT_SHADOWS").ok().as_deref()))
}

pub(super) fn has_amd_override_for(hash: u64, stage: Stage, is_amd: bool, is_rdna2: bool, _supports_wave64: bool) -> bool {
    // Keep `be6c` and `922e` on `amd_shaders` (runtime `larp-shader` with `with_wide_tiles_disabled`)
    // so AMD gets native Wave64 0-barrier AND strict 8-bit tile decoding (`& 255` / `Ubfe(8, 8)`).
    // The static `shadow_{be6c,922e}_amd.dxil` blobs were built with 9-bit WIDE_TILES (`& 511` / `Ubfe(8, 9)`),
    // which leaves 16x16 bright unshadowed squares on odd tile rows when paired with `render.pack`'s 8-bit writer.
    match (stage, hash) {
        (Stage::Compute, 0xbad0_1f53_f532_48e5) => amd_own_override(is_amd),
        (Stage::Compute, 0x3e28_ebd6_128b_d351) => amd_own_override(is_rdna2),
        (Stage::Compute, 0x1171_43a2_78e9_a631) => is_rdna2 && rdna2_bent_cones_enabled(),
        (Stage::Pixel, 0x7c64_9c42_2f62_08e4) => is_rdna2 && rdna2_night_shadows_enabled(),
        _ => false,
    }
}

/// Returns true when `own::override_program` owns an AMD-native DXIL override for `(hash, stage)`
/// on this GPU (so `amd_shaders::lookup` yields to `own.rs` instead of shadowing the hang/Wave64 fix).
pub(super) fn has_amd_override(hash: u64, stage: Stage) -> bool {
    has_amd_override_for(
        hash,
        stage,
        super::card::is_amd(),
        super::card::is_rdna2(),
        super::card::supports_wave64(),
    )
}

/// Built-in DXIL (+ optional `VSH5` binding) overrides that supersede known-buggy
/// programs inside `render.pack` (env folder overrides still win).
///
/// 1. The six `CS_TraceShadowRays` passes (`Half`, `Quarter`, `Eighth`,
///    `FullAdaptive`, `Full` `07c9`, and `Checkerboard` `559d`) fix Wave32 shared-memory
///    races on per-tile atlas entries, tile flags, and checkerboard depth tiles that
///    produce blocky 8x8/16x16 or dotted local-light shadows.
/// 2. The sun-tile depth/pack pass (`2f03a2df10503cef`) and classifier
///    (`9991e29feaa26e3e`) supply validated unpromoted DXIL + `VSH5` bindings.
/// 3. The distant sun-shadow trace (`a1b20bc47e3c9597`) guards committed hits with
///    `[branch]` while keeping the 8-bit tile ABI, and `RTDistantLODLightShadow`
///    (`b0f711280e298008`) fences its culled light list across active Wave32 lanes.
/// 4. The two local-shadow filter passes (`b1eb5db361c10621`, `c07823591d4c66c0`)
///    fix dark 8x8 tiles / edge light leaks via `lit_byte` atlas packing and optionally
///    use the 49-tap smooth lamp shadow filter (`shadow_smoothing`) on `b1eb`.
/// 5. The material mask generator (`f0c91b4d2578f5bf`) decodes specular colour with
///    `specSq * (2.0 - specSq)`.
/// 6. The five tiled shadow passes (`ab5455fc6abb804f`, `31d703207b51549a`,
///    `1d44a723bdebbf27`, `ce79e9eba7ae0348`, `fa0bd10a35bfef3c`) replace the stripped
///    multi-barrier pack forms with validated 8-bit `LanePairs` (1-barrier) DXIL + `VSH5`
///    bindings, while the two Checkerboard sun-shadow passes (`be6ce5d849d51127`,
///    `922e1d0ee1e19a85`) use native `Wave64` 0-barrier DXILs on Wave64 GPUs (AMD RDNA 2/3/4,
///    avoiding conditional `s_barrier` deadlocks) and validated 8-bit stripped `Wave32` DXILs
///    on Wave32 GPUs (NVIDIA), preventing 16x16 dark tile blocks on pure-skin tiles on both.
/// 7. AMD-only GPU-hang overrides (`bad01f53f53248e5` on AMD GPUs, `3e28ebd6128bd351`
///    on RDNA 2 / RX 6000) prevent device hangs (`0x887A0006`) without touching NVIDIA.
///
/// Overrides that share the pack's binding table validate `PSV0` resource declarations
/// against `pack_code` before substituting so mismatched pack variants stay safe.
pub(super) fn override_program(hash: u64, stage: Stage, pack_code: &[u8]) -> Option<(&'static [u8], Option<Arc<Bindings>>)> {
    const RDNA2_NIGHT_7C64: &[u8] = include_bytes!("../../shaders/rdna2_night_7c64.dxil");
    let match_psv = |forms: &[&'static [u8]]| -> Option<&'static [u8]> {
        let pack_psv = declared_bindings(pack_code)?;
        forms.iter().copied().find(|cand| declared_bindings(cand).as_ref() == Some(&pack_psv))
    };
    if stage == Stage::Pixel {
        if hash == 0x7c64_9c42_2f62_08e4 && super::card::is_rdna2() && rdna2_night_shadows_enabled() {
            let code = match_psv(&[RDNA2_NIGHT_7C64])?;
            static LOGGED_NIGHT: AtomicU64 = AtomicU64::new(0);
            if LOGGED_NIGHT.swap(1, Relaxed) == 0 {
                tracing::info!(
                    hash = format_args!("{hash:016x}"),
                    pass = "Rdna2NightShadows",
                    kind = "AMD RDNA 2 dark night shadow exposure compensation",
                    bytes = code.len(),
                    custom_bindings = false,
                    "PC renderer: built-in shader override active"
                );
            }
            return Some((code, None));
        }
        return opt::lookup(hash, stage, pack_code, super::card::is_nvidia()).map(|code| (code, None));
    }
    if stage != Stage::Compute {
        return opt::lookup(hash, stage, pack_code, super::card::is_nvidia()).map(|code| (code, None));
    }
    const HALF: &[u8] = include_bytes!("../../shaders/shadow_002e.dxil");
    const FULL: &[u8] = include_bytes!("../../shaders/shadow_07c9.dxil");
    const QUARTER: &[u8] = include_bytes!("../../shaders/shadow_0e64.dxil");
    const CHECKERBOARD: &[u8] = include_bytes!("../../shaders/shadow_559d.dxil");
    const EIGHTH: &[u8] = include_bytes!("../../shaders/shadow_96cc.dxil");
    const FULL_ADAPTIVE: &[u8] = include_bytes!("../../shaders/shadow_dbdb.dxil");
    const SUN_TILE_DEPTH_CODE: &[u8] = include_bytes!("../../shaders/shadow_2f03.dxil");
    const SUN_TILE_DEPTH_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_2f03.vsh5");
    const SUN_TILE_CLASSIFY_CODE: &[u8] = include_bytes!("../../shaders/shadow_9991.dxil");
    const SUN_TILE_CLASSIFY_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_9991.vsh5");
    const SHADOW_CASCADES_ALPHA_CODE: &[u8] = include_bytes!("../../shaders/shadow_ab54.dxil");
    const SHADOW_CASCADES_ALPHA_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_ab54.vsh5");
    const SHADOW_CASCADES_ALPHA_FAST: &[u8] = include_bytes!("../../shaders/shadow_ab54_fast.dxil");
    const SHADOW_MISC_ALPHA_CODE: &[u8] = include_bytes!("../../shaders/shadow_31d7.dxil");
    const SHADOW_MISC_ALPHA_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_31d7.vsh5");
    const SHADOW_MISC_HAIR_ALPHA_CODE: &[u8] = include_bytes!("../../shaders/shadow_1d44.dxil");
    const SHADOW_MISC_HAIR_ALPHA_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_1d44.vsh5");
    const SHADOW_CASCADES_PPPC_CODE: &[u8] = include_bytes!("../../shaders/shadow_ce79.dxil");
    const SHADOW_CASCADES_PPPC_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_ce79.vsh5");
    const SHADOW_MISC_ALPHA_PPPC_CODE: &[u8] = include_bytes!("../../shaders/shadow_fa0b.dxil");
    const SHADOW_MISC_ALPHA_PPPC_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_fa0b.vsh5");
    const SHADOW_CASCADES_CB: &[u8] = include_bytes!("../../shaders/shadow_be6c.dxil");
    const SHADOW_CASCADES_ALPHA_CB: &[u8] = include_bytes!("../../shaders/shadow_922e.dxil");
    const RT_DISTANT_SHADOW_TILED: &[u8] = include_bytes!("../../shaders/shadow_a1b2.dxil");
    const RT_DISTANT_LOD_LIGHT: &[u8] = include_bytes!("../../shaders/shadow_b0f7.dxil");
    const SHADOW_FILTER_A: &[u8] = include_bytes!("../../shaders/shadow_b1eb.dxil");
    const SHADOW_FILTER_A_SMOOTH: &[u8] = include_bytes!("../../shaders/shadow_b1eb_smooth.dxil");
    const SHADOW_FILTER_A_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_b1eb.vsh5");
    const SHADOW_FILTER_B: &[u8] = include_bytes!("../../shaders/shadow_c078.dxil");
    const SHADOW_FILTER_B_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_c078.vsh5");
    const AMD_BAD0_CODE: &[u8] = include_bytes!("../../shaders/amd_bad0.dxil");
    const AMD_BAD0_BINDINGS: &[u8] = include_bytes!("../../shaders/amd_bad0.vsh5");
    const AMD_3E28_CODE: &[u8] = include_bytes!("../../shaders/amd_3e28.dxil");
    const AMD_3E28_BINDINGS: &[u8] = include_bytes!("../../shaders/amd_3e28.vsh5");
    const DECAL_CLASSIFY: &[u8] = include_bytes!("../../shaders/decal_0e90.dxil");
    const MATERIAL_MASKS: &[&[u8]] = &[include_bytes!("../../shaders/material_f0c9.dxil")];
    const RT_VBUF_08E5: &[u8] = include_bytes!("../../shaders/rt_08e5.dxil");
    const RT_VBUF_0FA0: &[u8] = include_bytes!("../../shaders/rt_0fa0.dxil");
    const RT_VBUF_381E: &[u8] = include_bytes!("../../shaders/rt_381e.dxil");
    const RT_VBUF_41D9: &[u8] = include_bytes!("../../shaders/rt_41d9.dxil");
    const RT_VBUF_6D7F: &[u8] = include_bytes!("../../shaders/rt_6d7f.dxil");
    const RT_VBUF_8E5D: &[u8] = include_bytes!("../../shaders/rt_8e5d.dxil");
    const RDNA2_CONES_1171: &[u8] = include_bytes!("../../shaders/rdna2_cones_1171.dxil");
    static SUN_TILE_DEPTH_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SUN_TILE_CLASSIFY_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SHADOW_CASCADES_ALPHA_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SHADOW_MISC_ALPHA_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SHADOW_MISC_HAIR_ALPHA_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SHADOW_CASCADES_PPPC_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SHADOW_MISC_ALPHA_PPPC_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SHADOW_FILTER_A_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SHADOW_FILTER_B_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static AMD_BAD0_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static AMD_3E28_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();

    let (bit, name, kind, code, bindings): (u64, &'static str, &'static str, &'static [u8], Option<Arc<Bindings>>) = match hash {
        0x002e_93a6_cc2a_a355 => (1 << 0, "Half", "Wave32 shadow-ray + atlas-byte fix", HALF, None),
        0x0e64_f14f_ae06_0d04 => (1 << 1, "Quarter", "Wave32 shadow-ray + atlas-byte fix", QUARTER, None),
        0x96cc_b14e_f981_fd85 => (1 << 2, "Eighth", "Wave32 shadow-ray + atlas-byte fix", EIGHTH, None),
        0xdbdb_f362_9872_7135 => (1 << 3, "FullAdaptive", "Wave32 shadow-ray + atlas-byte fix", FULL_ADAPTIVE, None),
        0x2f03_a2df_1050_3cef => {
            let b = SUN_TILE_DEPTH_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SUN_TILE_DEPTH_BINDINGS).expect("embedded 2f03 VSH5")))
                .clone();
            (1 << 4, "SunTileDepthPack", "sun-tile unpromoted + pack fix", SUN_TILE_DEPTH_CODE, Some(b))
        }
        0x9991_e29f_eaa2_6e3e => {
            let b = SUN_TILE_CLASSIFY_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SUN_TILE_CLASSIFY_BINDINGS).expect("embedded 9991 VSH5")))
                .clone();
            (1 << 5, "SunTileClassify", "sun-tile unpromoted fix", SUN_TILE_CLASSIFY_CODE, Some(b))
        }
        0xa1b2_0bc4_7e3c_9597 => (
            1 << 6,
            "RTDistantShadowTrace",
            "distant sun-shadow [branch] hit-guard fix (8-bit tiles)",
            RT_DISTANT_SHADOW_TILED,
            None,
        ),
        0x07c9_3bfb_77fe_cebb => (1 << 7, "Full", "local-light shadow tile-flags + atlas-byte fix", match_psv(&[FULL])?, None),
        0xb1eb_5db3_61c1_0621 => {
            let b = SHADOW_FILTER_A_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SHADOW_FILTER_A_BINDINGS).expect("embedded b1eb VSH5")))
                .clone();
            let smooth = crate::settings::shadow_smoothing();
            let (code, kind) = if smooth {
                (SHADOW_FILTER_A_SMOOTH, "49-tap smooth lamp shadows + atlas-byte fix")
            } else {
                (SHADOW_FILTER_A, "9-tap shadow filter mean + atlas-byte fix")
            };
            (1 << 8, "ShadowFilterA", kind, code, Some(b))
        }
        0xc078_2359_1d4c_66c0 => {
            let b = SHADOW_FILTER_B_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SHADOW_FILTER_B_BINDINGS).expect("embedded c078 VSH5")))
                .clone();
            (1 << 9, "ShadowFilterB", "9-tap shadow filter mean + atlas-byte fix", SHADOW_FILTER_B, Some(b))
        }
        0xf0c9_1b4d_2578_f5bf => (1 << 10, "GenerateMaterialMasks", "material mask specular curve fix", match_psv(MATERIAL_MASKS)?, None),
        0x559d_9f01_84e1_5fe3 => (
            1 << 11,
            "Checkerboard",
            "Wave32 checkerboard shadow-ray barrier + tile-entry fix",
            match_psv(&[CHECKERBOARD])?,
            None,
        ),
        0xb0f7_1128_0e29_8008 => (
            1 << 12,
            "RTDistantLODLightShadow",
            "Wave32 distant light-list shared-memory barrier fix",
            match_psv(&[RT_DISTANT_LOD_LIGHT])?,
            None,
        ),
        0xab54_55fc_6abb_804f => {
            if opt::enabled()
                && super::card::sun_fast_on_nvidia()
                && let Some(fast) = match_psv(&[SHADOW_CASCADES_ALPHA_FAST])
            {
                (1 << 30, "ShadowTiledCascadesAlphaFast", "8-bit fast NVIDIA sun-shadow override", fast, None)
            } else {
                let b = SHADOW_CASCADES_ALPHA_PARSED
                    .get_or_init(|| Arc::new(Bindings::read(SHADOW_CASCADES_ALPHA_BINDINGS).expect("embedded ab54 VSH5")))
                    .clone();
                (1 << 13, "ShadowTiledCascadesAlpha", "8-bit LanePairs tiled alpha shadow fix", SHADOW_CASCADES_ALPHA_CODE, Some(b))
            }
        }
        0x31d7_0320_7b51_549a => {
            let b = SHADOW_MISC_ALPHA_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SHADOW_MISC_ALPHA_BINDINGS).expect("embedded 31d7 VSH5")))
                .clone();
            (1 << 14, "ShadowTiledMiscAlpha", "8-bit LanePairs tiled misc alpha shadow fix", SHADOW_MISC_ALPHA_CODE, Some(b))
        }
        0x1d44_a723_bdeb_bf27 => {
            let b = SHADOW_MISC_HAIR_ALPHA_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SHADOW_MISC_HAIR_ALPHA_BINDINGS).expect("embedded 1d44 VSH5")))
                .clone();
            (1 << 15, "ShadowTiledMiscHairAlpha", "8-bit LanePairs tiled hair alpha shadow fix", SHADOW_MISC_HAIR_ALPHA_CODE, Some(b))
        }
        0xbad0_1f53_f532_48e5 if amd_own_override(super::card::is_amd()) => {
            let b = AMD_BAD0_PARSED
                .get_or_init(|| Arc::new(Bindings::read(AMD_BAD0_BINDINGS).expect("embedded bad0 VSH5")))
                .clone();
            (1 << 16, "AmdIdleLdsFix", "AMD RDNA uninitialized LDS hang fix", AMD_BAD0_CODE, Some(b))
        }
        0x3e28_ebd6_128b_d351 if amd_own_override(super::card::is_rdna2()) => {
            let b = AMD_3E28_PARSED
                .get_or_init(|| Arc::new(Bindings::read(AMD_3E28_BINDINGS).expect("embedded 3e28 VSH5")))
                .clone();
            (1 << 17, "AmdRdna2SafeFix", "AMD RDNA 2 / RX 6000 stability fix", AMD_3E28_CODE, Some(b))
        }
        0xce79_e9eb_a7ae_0348 => {
            let b = SHADOW_CASCADES_PPPC_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SHADOW_CASCADES_PPPC_BINDINGS).expect("embedded ce79 VSH5")))
                .clone();
            (1 << 18, "ShadowTiledCascadesPPPC", "8-bit LanePairs tiled cascade shadow fix", SHADOW_CASCADES_PPPC_CODE, Some(b))
        }
        0xfa0b_d10a_35bf_ef3c => {
            let b = SHADOW_MISC_ALPHA_PPPC_PARSED
                .get_or_init(|| Arc::new(Bindings::read(SHADOW_MISC_ALPHA_PPPC_BINDINGS).expect("embedded fa0b VSH5")))
                .clone();
            (1 << 19, "ShadowTiledMiscAlphaPPPC", "8-bit LanePairs tiled misc alpha shadow fix", SHADOW_MISC_ALPHA_PPPC_CODE, Some(b))
        }
        0xbe6c_e5d8_49d5_1127 => {
            if super::card::supports_wave64() {
                // Keep Wave64 GPUs (AMD) off the legacy 9-bit WIDE_TILES blob; runtime `amd_shaders`
                // translates native Wave64 0-barrier 8-bit tiles via `with_wide_tiles_disabled`.
                return None;
            }
            (1 << 20, "ShadowTiledCascadesCB", "8-bit stripped Wave32 checkerboard sun-shadow fix", match_psv(&[SHADOW_CASCADES_CB])?, None)
        }
        0x922e_1d0e_e1e1_9a85 => {
            if super::card::supports_wave64() {
                return None;
            }
            (1 << 21, "ShadowTiledCascadesAlphaCB", "8-bit stripped Wave32 checkerboard alpha sun-shadow fix", match_psv(&[SHADOW_CASCADES_ALPHA_CB])?, None)
        }
        0x0e90_505e_ff27_4aa4 if !super::card::supports_wave64() => (
            1 << 22,
            "ProjDecalClassify",
            "Wave32 8x8 tile shared-memory projected-decal fix",
            match_psv(&[DECAL_CLASSIFY])?,
            None,
        ),
        0x08e5_0a38_1bf0_a55d if !super::card::is_amd() && ray_bin_opt_enabled() => (
            1 << 23,
            "RtVBuffer08e5",
            "Wave32 O(1) WaveMatch ray-binning histogram",
            match_psv(&[RT_VBUF_08E5])?,
            None,
        ),
        0x0fa0_a1fc_b90a_8d21 if !super::card::is_amd() && ray_bin_opt_enabled() => (
            1 << 24,
            "RtVBuffer0fa0",
            "Wave32 O(1) WaveMatch ray-binning histogram",
            match_psv(&[RT_VBUF_0FA0])?,
            None,
        ),
        0x381e_f164_94cc_782d if !super::card::is_amd() && ray_bin_opt_enabled() => (
            1 << 25,
            "RtVBuffer381e",
            "Wave32 O(1) WaveMatch ray-binning histogram",
            match_psv(&[RT_VBUF_381E])?,
            None,
        ),
        0x41d9_4341_5588_0e8a if !super::card::is_amd() && ray_bin_opt_enabled() => (
            1 << 26,
            "RtVBuffer41d9",
            "Wave32 O(1) WaveMatch ray-binning histogram",
            match_psv(&[RT_VBUF_41D9])?,
            None,
        ),
        0x6d7f_e774_5ab9_c6d8 if !super::card::is_amd() && ray_bin_opt_enabled() => (
            1 << 27,
            "RtVBuffer6d7f",
            "Wave32 O(1) WaveMatch ray-binning histogram",
            match_psv(&[RT_VBUF_6D7F])?,
            None,
        ),
        0x8e5d_070d_8d47_93ea if !super::card::is_amd() && ray_bin_opt_enabled() => (
            1 << 28,
            "RtVBuffer8e5d",
            "Wave32 O(1) WaveMatch ray-binning histogram",
            match_psv(&[RT_VBUF_8E5D])?,
            None,
        ),
        0x1171_43a2_78e9_a631 if super::card::is_rdna2() && rdna2_bent_cones_enabled() => (
            1 << 29,
            "Rdna2BentCones",
            "AMD RDNA 2 branchless facing sign fix for bent cones",
            match_psv(&[RDNA2_CONES_1171])?,
            None,
        ),
        _ => return opt::lookup(hash, stage, pack_code, super::card::is_nvidia()).map(|code| (code, None)),
    };
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::info!(
            hash = format_args!("{hash:016x}"),
            pass = name,
            kind,
            bytes = code.len(),
            custom_bindings = bindings.is_some(),
            "PC renderer: built-in shader override active"
        );
    }
    Some((code, bindings))
}

/// The code of program `hash` of `stage`, and what it reads.
pub(super) fn program(hash: u64, stage: Stage) -> Option<(&'static [u8], Bindings)> {
    const CORNERS: &[u8] = include_bytes!("../../shaders/hdr_corners.dxil");
    const PICTURE: &[u8] = include_bytes!("../../shaders/hdr_picture.dxil");
    const INTERFACE: &[u8] = include_bytes!("../../shaders/hdr_interface.dxil");
    const MARKS: &[u8] = include_bytes!("../../shaders/hdr_marks.dxil");
    // (Two shapes: a texture, and an array of them.)
    const ONE: u8 = 2;
    const MANY: u8 = 7;
    const POINT: u32 = 0;
    const LINEAR: u32 = 0x15;
    const WRAP: u32 = 1;
    const CLAMP: u32 = 3;
    Some(match (hash, stage) {
        // VS_Blit, for each of the three below: the same three lines.
        (0x8652_ce39_74dd_e3c4 | 0x88f4_3720_8de7_0cbf | 0xf272_259e_344b_d8d9, Stage::Vertex) => (CORNERS, nothing(Stage::Vertex)),
        // PS_BlitHDRACES
        (0x76cf_2130_6691_cd0c, Stage::Pixel) => {
            let screen = RawBuffer { register: 128, slot: 0, entry: 0, max_bytes: 104 };
            let reads = pixel(&[(2, ONE), (1, MANY)], &[3, 4], (POINT, CLAMP));
            (PICTURE, Bindings { words: vec![(0, Source::RawShifts)], raw_srvs: vec![screen], ..reads })
        }
        // PS_BlitUISDRToBackbuffer
        (0x6cf6_4d35_bc43_3830, Stage::Pixel) => (INTERFACE, pixel(&[(1, ONE), (0, MANY)], &[2, 3], (POINT, CLAMP))),
        // PS_BlitCalibration
        (0x8714_1c47_c344_3436, Stage::Pixel) => (MARKS, pixel(&[(0, ONE), (1, ONE)], &[2], (LINEAR, WRAP))),
        _ => return None,
    })
}

fn nothing(stage: Stage) -> Bindings {
    Bindings {
        stage,
        words: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        system: false,
        cbvs: Vec::new(),
        raw_srvs: Vec::new(),
        structures: Vec::new(),
        srvs: Vec::new(),
        bundle: 0,
        uavs: Vec::new(),
        samplers: Vec::new(),
        halves: Vec::new(),
        slot_entries: Vec::new(),
    }
}

/// `t0..`, space 2: textures at these entries of the engine's first table, with their shapes. `b128..`, space 1: constants at these.
fn pixel(textures: &[(u32, u8)], constants: &[u32], (filter, address): (u32, u32)) -> Bindings {
    let sampler = StaticSampler { filter, address: [address; 3], lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 };
    Bindings {
        static_samplers: vec![sampler],
        srvs: (0..).zip(textures).map(|(t, &(entry, shape))| (t, TableView { shift_index: u8::MAX, slot: 0, entry, shape })).collect(),
        cbvs: (128..).zip(constants).map(|(register, &entry)| Constants { register, slot: 0, entry }).collect(),
        ..nothing(Stage::Pixel)
    }
}

/// All of them, for tests.
#[cfg(test)]
pub(super) const PAIRS: [[u64; 2]; 3] =
    [[0x8652_ce39_74dd_e3c4, 0x76cf_2130_6691_cd0c], [0x88f4_3720_8de7_0cbf, 0x6cf6_4d35_bc43_3830], [0xf272_259e_344b_d8d9, 0x8714_1c47_c344_3436]];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_is_there_for_its_stage_only() {
        for [vertex, pixel] in PAIRS {
            assert!(program(vertex, Stage::Vertex).is_some_and(|(code, _)| code.starts_with(b"DXBC")));
            assert!(program(pixel, Stage::Pixel).is_some_and(|(code, _)| code.starts_with(b"DXBC")));
            assert!(program(vertex, Stage::Pixel).is_none() && program(pixel, Stage::Vertex).is_none() && program(pixel, Stage::Quad).is_none());
        }
        assert!(program(1, Stage::Pixel).is_none());
    }

    #[test]
    fn shadow_overrides_are_valid_dxil_and_unpromoted_bindings_build_rootsigs() {
        for hash in [
            0x002e_93a6_cc2a_a355,
            0x0e64_f14f_ae06_0d04,
            0x96cc_b14e_f981_fd85,
            0xdbdb_f362_9872_7135,
            0xa1b2_0bc4_7e3c_9597,
        ] {
            let (code, bindings) = override_program(hash, Stage::Compute, &[]).expect("shadow override");
            let len = u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize;
            assert!(code.starts_with(b"DXBC") && len == code.len(), "{hash:016x}");
            assert!(bindings.is_none());
            assert!(override_program(hash, Stage::Pixel, &[]).is_none());
        }
        for hash in [
            0x2f03_a2df_1050_3cef,
            0x9991_e29f_eaa2_6e3e,
            0xb1eb_5db3_61c1_0621,
            0xc078_2359_1d4c_66c0,
        ] {
            let (code, bindings) = override_program(hash, Stage::Compute, &[]).expect("unpromoted override");
            let len = u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize;
            assert!(code.starts_with(b"DXBC") && len == code.len(), "{hash:016x}");
            let b = bindings.expect("unpromoted VSH5 bindings");
            assert_eq!(b.stage, Stage::Compute);
            assert!(b.cbvs.is_empty() && b.raw_srvs.is_empty() && b.srvs.is_empty() && b.uavs.is_empty(), "{hash:016x} must be unpromoted");
            let sig = super::super::rootsig::build(&[(Stage::Compute, &b)], false).expect("root signature");
            assert!(!sig.bytes.is_empty(), "{hash:016x}");
            assert!(override_program(hash, Stage::Pixel, &[]).is_none());
        }
        // Validate 49-tap smooth lamp shadows DXIL + AMD GPU-hang overrides + root signatures.
        for (name, code, vsh5) in [
            ("shadow_b1eb_smooth", include_bytes!("../../shaders/shadow_b1eb_smooth.dxil").as_slice(), include_bytes!("../../shaders/shadow_b1eb.vsh5").as_slice()),
            ("amd_bad0", include_bytes!("../../shaders/amd_bad0.dxil").as_slice(), include_bytes!("../../shaders/amd_bad0.vsh5").as_slice()),
            ("amd_3e28", include_bytes!("../../shaders/amd_3e28.dxil").as_slice(), include_bytes!("../../shaders/amd_3e28.vsh5").as_slice()),
        ] {
            let len = u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize;
            assert!(code.starts_with(b"DXBC") && len == code.len(), "{name}");
            let b = Bindings::read(vsh5).expect(name);
            assert_eq!(b.stage, Stage::Compute, "{name}");
            let sig = super::super::rootsig::build(&[(Stage::Compute, &b)], false).expect("root signature");
            assert!(!sig.bytes.is_empty(), "{name}");
        }
        for hash in [
            0xab54_55fc_6abb_804f,
            0x31d7_0320_7b51_549a,
            0x1d44_a723_bdeb_bf27,
            0xce79_e9eb_a7ae_0348,
            0xfa0b_d10a_35bf_ef3c,
        ] {
            let (code, bindings) = override_program(hash, Stage::Compute, &[]).expect("tiled shadow override");
            let len = u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize;
            assert!(code.starts_with(b"DXBC") && len == code.len(), "{hash:016x}");
            let b = bindings.expect("embedded VSH5 bindings");
            assert_eq!(b.stage, Stage::Compute);
            let sig = super::super::rootsig::build(&[(Stage::Compute, &b)], false).expect("root signature");
            assert!(!sig.bytes.is_empty(), "{hash:016x}");
            assert!(override_program(hash, Stage::Pixel, &[]).is_none());
        }
        // PSV0-checked overrides refuse empty/mismatched pack code and match their own PSV0 forms.
        let psv_cases: [(u64, &[&[u8]]); 5] = [
            (0x07c9_3bfb_77fe_cebb, &[include_bytes!("../../shaders/shadow_07c9.dxil")]),
            (0x559d_9f01_84e1_5fe3, &[include_bytes!("../../shaders/shadow_559d.dxil")]),
            (0xb0f7_1128_0e29_8008, &[include_bytes!("../../shaders/shadow_b0f7.dxil")]),
            (0xf0c9_1b4d_2578_f5bf, &[include_bytes!("../../shaders/material_f0c9.dxil")]),
            (0x0e90_505e_ff27_4aa4, &[include_bytes!("../../shaders/decal_0e90.dxil")]),
        ];
        for (hash, forms) in psv_cases {
            assert!(override_program(hash, Stage::Compute, &[]).is_none(), "{hash:016x} must reject empty pack code");
            for &form in forms {
                let len = u32::from_le_bytes(form[24..28].try_into().unwrap()) as usize;
                assert!(form.starts_with(b"DXBC") && len == form.len(), "{hash:016x}");
                let (code, bindings) = override_program(hash, Stage::Compute, form).expect("matching PSV0 override");
                assert_eq!(code, form, "{hash:016x}");
                assert!(bindings.is_none());
                assert!(override_program(hash, Stage::Pixel, form).is_none());
            }
        }
    }

    #[test]
    fn sun_tile_overrides_compile_on_live_d3d12_device() {
        use windows::Win32::Graphics::Direct3D12::*;
        let Some(gpu) = super::super::testgpu::Gpu::get() else {
            return;
        };
        for hash in [
            0x2f03_a2df_1050_3cef,
            0x9991_e29f_eaa2_6e3e,
            0xb1eb_5db3_61c1_0621,
            0xc078_2359_1d4c_66c0,
            0xab54_55fc_6abb_804f,
            0x31d7_0320_7b51_549a,
            0x1d44_a723_bdeb_bf27,
            0xce79_e9eb_a7ae_0348,
            0xfa0b_d10a_35bf_ef3c,
        ] {
            let (code, bindings) = override_program(hash, Stage::Compute, &[]).expect("embedded override");
            let b = bindings.expect("embedded VSH5 bindings");
            let sig = super::super::rootsig::build(&[(Stage::Compute, &b)], false).expect("rootsig");
            let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }.expect("CreateRootSignature");
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(rs)),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso: Result<ID3D12PipelineState, _> = unsafe { gpu.device.CreateComputePipelineState(&desc) };
            let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
            pso.unwrap_or_else(|e| panic!("CreateComputePipelineState failed for {hash:016x}: {e}"));
        }
        // Also verify 49-tap smooth lamp shadows and RDNA 2 safe shader compile cleanly on live D3D12 device.
        for (name, code, vsh5) in [
            ("shadow_b1eb_smooth", include_bytes!("../../shaders/shadow_b1eb_smooth.dxil").as_slice(), include_bytes!("../../shaders/shadow_b1eb.vsh5").as_slice()),
            ("amd_3e28", include_bytes!("../../shaders/amd_3e28.dxil").as_slice(), include_bytes!("../../shaders/amd_3e28.vsh5").as_slice()),
        ] {
            let b = Bindings::read(vsh5).expect(name);
            let sig = super::super::rootsig::build(&[(Stage::Compute, &b)], false).expect("rootsig");
            let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }.expect("CreateRootSignature");
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(rs)),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso: Result<ID3D12PipelineState, _> = unsafe { gpu.device.CreateComputePipelineState(&desc) };
            let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
            pso.unwrap_or_else(|e| panic!("CreateComputePipelineState failed for {name}: {e}"));
        }
        let live_pack = super::super::pack::Pack::open(&super::super::pack::tests::real()).ok();
        if let Some(ref pack) = live_pack {
            for (name, hash, stage, dxil) in [
                ("be6c_amd", 0xbe6c_e5d8_49d5_1127, Stage::Compute, include_bytes!("../../shaders/shadow_be6c_amd.dxil").as_slice()),
                ("922e_amd", 0x922e_1d0e_e1e1_9a85, Stage::Compute, include_bytes!("../../shaders/shadow_922e_amd.dxil").as_slice()),
                ("rdna2_cones_1171", 0x1171_43a2_78e9_a631, Stage::Compute, include_bytes!("../../shaders/rdna2_cones_1171.dxil").as_slice()),
                ("rdna2_night_7c64", 0x7c64_9c42_2f62_08e4, Stage::Pixel, include_bytes!("../../shaders/rdna2_night_7c64.dxil").as_slice()),
            ] {
                let len = u32::from_le_bytes(dxil[24..28].try_into().unwrap()) as usize;
                assert_eq!(len, dxil.len(), "{name} DXBC length mismatch");
                let prog = pack.program(hash, stage).expect("pack program for PSV check");
                assert_eq!(
                    declared_bindings(dxil),
                    declared_bindings(&prog.code),
                    "{name} PSV0 bindings must match render.pack"
                );
                if stage == Stage::Compute && !name.ends_with("_amd") {
                    let sig = super::super::rootsig::build(&[(Stage::Compute, &prog.bindings)], false).expect("rootsig");
                    let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }.expect("CreateRootSignature");
                    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::ManuallyDrop::new(Some(rs)),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() },
                        ..Default::default()
                    };
                    let pso: Result<ID3D12PipelineState, _> = unsafe { gpu.device.CreateComputePipelineState(&desc) };
                    let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
                    pso.unwrap_or_else(|e| panic!("CreateComputePipelineState failed for {name}: {e}"));
                }
            }
            for hash in [
                0x002e_93a6_cc2a_a355,
                0x07c9_3bfb_77fe_cebb,
                0x0e64_f14f_ae06_0d04,
                0x559d_9f01_84e1_5fe3,
                0x96cc_b14e_f981_fd85,
                0xdbdb_f362_9872_7135,
                0xa1b2_0bc4_7e3c_9597,
                0xb0f7_1128_0e29_8008,
                0xb1eb_5db3_61c1_0621,
                0xc078_2359_1d4c_66c0,
                0xf0c9_1b4d_2578_f5bf,
                0xab54_55fc_6abb_804f,
                0x31d7_0320_7b51_549a,
                0x1d44_a723_bdeb_bf27,
                0xce79_e9eb_a7ae_0348,
                0xfa0b_d10a_35bf_ef3c,
                0xbe6c_e5d8_49d5_1127,
                0x922e_1d0e_e1e1_9a85,
                0x0e90_505e_ff27_4aa4,
                0x08e5_0a38_1bf0_a55d,
                0x0fa0_a1fc_b90a_8d21,
                0x381e_f164_94cc_782d,
                0x41d9_4341_5588_0e8a,
                0x6d7f_e774_5ab9_c6d8,
                0x8e5d_070d_8d47_93ea,
            ] {
                let prog = pack.program(hash, Stage::Compute).expect("pack + override program");
                assert!(prog.code.is_own(), "{hash:016x} must come from override_program");
                let sig = super::super::rootsig::build(&[(Stage::Compute, &prog.bindings)], false).expect("rootsig");
                let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }.expect("CreateRootSignature");
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(rs)),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: prog.code.as_ptr().cast(), BytecodeLength: prog.code.len() },
                    ..Default::default()
                };
                let pso: Result<ID3D12PipelineState, _> = unsafe { gpu.device.CreateComputePipelineState(&desc) };
                let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
                pso.unwrap_or_else(|e| panic!("CreateComputePipelineState failed for {hash:016x}: {e}"));
            }
            // Verify fast 8-bit NVIDIA sun-shadow override compiles against live render.pack bindings.
            {
                const FAST_AB54: &[u8] = include_bytes!("../../shaders/shadow_ab54_fast.dxil");
                let pack_ab54 = pack.program(0xab54_55fc_6abb_804f, Stage::Compute).expect("ab54");
                assert_eq!(
                    declared_bindings(FAST_AB54),
                    declared_bindings(&pack_ab54.code),
                    "shadow_ab54_fast PSV0 must match ab54 bindings"
                );
                let sig = super::super::rootsig::build(&[(Stage::Compute, &pack_ab54.bindings)], false).expect("rootsig");
                let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }.expect("CreateRootSignature");
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(rs)),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: FAST_AB54.as_ptr().cast(), BytecodeLength: FAST_AB54.len() },
                    ..Default::default()
                };
                let pso: Result<ID3D12PipelineState, _> = unsafe { gpu.device.CreateComputePipelineState(&desc) };
                let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
                pso.unwrap_or_else(|e| panic!("CreateComputePipelineState failed for shadow_ab54_fast: {e}"));
            }
            // Verify all 66 optimized native shader overrides match live render.pack PSV0 exactly and compile on D3D12.
            for s in opt::OPT_SHADERS {
                let len = u32::from_le_bytes(s.dxil[24..28].try_into().unwrap()) as usize;
                assert!(s.dxil.starts_with(b"DXBC") && len == s.dxil.len(), "opt {:016x} {:?}", s.hash, s.stage);
                let prog = pack.program(s.hash, s.stage).expect("pack program for opt shader");
                if !s.nvidia_only || super::super::card::is_nvidia() {
                    assert!(prog.code.is_own(), "opt {:016x} {:?} must override live render.pack", s.hash, s.stage);
                    assert_eq!(&*prog.code, s.dxil, "opt {:016x} {:?} bytes mismatch", s.hash, s.stage);
                } else {
                    assert_eq!(opt::lookup_for(s.hash, s.stage, &prog.code, true), Some(s.dxil), "opt PSV0 mismatch {:016x} {:?}", s.hash, s.stage);
                }
                if s.nvidia_only {
                    assert!(opt::lookup_for(s.hash, s.stage, &prog.code, false).is_none(), "nvidia_only gate {:016x}", s.hash);
                }
                if s.stage == Stage::Compute {
                    let sig = super::super::rootsig::build(&[(Stage::Compute, &prog.bindings)], false).expect("rootsig");
                    let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }.expect("CreateRootSignature");
                    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::ManuallyDrop::new(Some(rs)),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: s.dxil.as_ptr().cast(), BytecodeLength: s.dxil.len() },
                        ..Default::default()
                    };
                    let pso: Result<ID3D12PipelineState, _> = unsafe { gpu.device.CreateComputePipelineState(&desc) };
                    let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
                    pso.unwrap_or_else(|e| panic!("CreateComputePipelineState failed for opt {:016x}: {e}", s.hash));
                }
            }
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {complaints:?}");
    }

    #[test]
    fn amd_own_overrides_are_not_shadowed_and_respect_gpu_family() {
        // RDNA 3 / 4: bad0 active; 3e28 and Wave64 checkerboard shadows stay on larp-shader (8-bit tile ABI).
        assert!(has_amd_override_for(0xbad0_1f53_f532_48e5, Stage::Compute, true, false, true));
        assert!(!has_amd_override_for(0x3e28_ebd6_128b_d351, Stage::Compute, true, false, true));
        assert!(!has_amd_override_for(0xbe6c_e5d8_49d5_1127, Stage::Compute, true, false, true));
        assert!(!has_amd_override_for(0x922e_1d0e_e1e1_9a85, Stage::Compute, true, false, true));
        // RDNA 2: 3e28, bent cones (1171), and night shadows (7c64 pixel) also route to own.rs.
        assert!(has_amd_override_for(0x3e28_ebd6_128b_d351, Stage::Compute, true, true, true));
        assert!(has_amd_override_for(0x1171_43a2_78e9_a631, Stage::Compute, true, true, true));
        assert!(has_amd_override_for(0x7c64_9c42_2f62_08e4, Stage::Pixel, true, true, true));
        assert!(!has_amd_override_for(0x1171_43a2_78e9_a631, Stage::Compute, true, false, true));
        assert!(!has_amd_override_for(0x7c64_9c42_2f62_08e4, Stage::Pixel, true, false, true));
        // Non-compute stage or unrelated compute shader must stay on larp-shader on AMD.
        assert!(!has_amd_override_for(0xbad0_1f53_f532_48e5, Stage::Pixel, true, true, true));
        assert!(!has_amd_override_for(0x9991_e29f_eaa2_6e3e, Stage::Compute, true, true, true));
        assert!(!has_amd_override_for(0xab54_55fc_6abb_804f, Stage::Compute, true, true, true));
        assert!(ray_bin_opt_for(None));
        assert!(ray_bin_opt_for(Some("1")));
        assert!(!ray_bin_opt_for(Some("0")));
        assert!(!ray_bin_opt_for(Some("off")));
        assert!(!ray_bin_opt_for(Some("false")));
    }

    #[test]
    fn opt_lookup_requires_exact_psv0_match_not_subset() {
        // Synthesize a minimal DXBC container with a PSV0 part containing the given sorted bindings.
        fn fake_dxbc_with_psv0(bindings: &[[u32; 4]]) -> Vec<u8> {
            let mut psv = Vec::new();
            psv.extend_from_slice(&0u32.to_le_bytes()); // RuntimeInfo size = 0 -> list starts at offset 4
            psv.extend_from_slice(&(bindings.len() as u32).to_le_bytes());
            psv.extend_from_slice(&16u32.to_le_bytes());
            for b in bindings {
                for w in b {
                    psv.extend_from_slice(&w.to_le_bytes());
                }
            }
            let part_offset = 36u32;
            let total = 36 + 8 + psv.len();
            let mut out = Vec::with_capacity(total);
            out.extend_from_slice(b"DXBC");
            out.extend_from_slice(&[0u8; 16]); // hash
            out.extend_from_slice(&1u32.to_le_bytes()); // version
            out.extend_from_slice(&(total as u32).to_le_bytes());
            out.extend_from_slice(&1u32.to_le_bytes()); // part count
            out.extend_from_slice(&part_offset.to_le_bytes());
            out.extend_from_slice(b"PSV0");
            out.extend_from_slice(&(psv.len() as u32).to_le_bytes());
            out.extend_from_slice(&psv);
            out
        }

        let sample = &opt::OPT_SHADERS[0];
        let exact_bindings = declared_bindings(sample.dxil).expect("sample PSV0");
        assert!(!exact_bindings.is_empty());

        // Exact PSV0 match succeeds (for non-RT candidate or matching SFI0).
        let exact_pack = fake_dxbc_with_psv0(&exact_bindings);
        assert_eq!(opt::lookup_for(sample.hash, sample.stage, &exact_pack, true), Some(sample.dxil));

        // Strict superset pack (candidate is a strict subset — e.g. unpromoted cb128 shifting cb128..cb134) MUST be rejected.
        let mut superset = exact_bindings.clone();
        superset.push([0, 1, 134, 134]);
        let superset_pack = fake_dxbc_with_psv0(&superset);
        assert_eq!(opt::lookup_for(sample.hash, sample.stage, &superset_pack, true), None);

        // Empty / invalid pack code is rejected.
        assert_eq!(opt::lookup_for(sample.hash, sample.stage, &[], true), None);
    }
}
