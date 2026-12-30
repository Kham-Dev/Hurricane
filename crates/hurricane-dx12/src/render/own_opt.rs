//! Verified built-in optimized native shader overrides (`shaders/opt/*.dxil`).
//!
//! Every entry is checked at runtime against the incoming `render.pack` shader's `PSV0`
//! resource declarations (exact match) and `SFI0` ray-tracing feature requirement before
//! substitution. On AMD GPUs, `Pack::program` runs `amd_shaders` ahead of `own::override_program`,
//! so native Wave64 translation retains precedence automatically.
//!
//! Set `LARP_PC_NATIVE_SHADERS=0` to disable all optimized overrides, or
//! `LARP_PC_ROAD_NORMALS=0` to disable the road-normal override alone.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::super::desc::Stage;

pub(super) struct OptShader {
    pub(super) hash: u64,
    pub(super) stage: Stage,
    pub(super) nvidia_only: bool,
    pub(super) dxil: &'static [u8],
}

const ROAD: u64 = 0xd4f7_cbbb_f181_e452;

pub(super) static OPT_SHADERS: &[OptShader] = &[
    OptShader { hash: 0x0c02_8454_b585_43f0, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/0c028454b58543f0.compute.dxil") },
    OptShader { hash: 0x3711_fdad_4565_38a1, stage: Stage::Pixel, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/3711fdad456538a1.pixel.dxil") },
    OptShader { hash: 0x3711_fdad_4565_38a1, stage: Stage::Quad, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/3711fdad456538a1.quad-mask-pixel.dxil") },
    OptShader { hash: 0x422b_8982_321f_5205, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/422b8982321f5205.compute.dxil") },
    OptShader { hash: 0x4e65_e428_0be4_7b4b, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/4e65e4280be47b4b.compute.dxil") },
    OptShader { hash: 0x565c_c0b3_8920_b229, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/565cc0b38920b229.compute.dxil") },
    OptShader { hash: 0x84ca_b312_955c_0693, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/84cab312955c0693.compute.dxil") },
    OptShader { hash: 0x84fa_3f0e_36ec_63f4, stage: Stage::Pixel, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/84fa3f0e36ec63f4.pixel.dxil") },
    OptShader { hash: 0x84fa_3f0e_36ec_63f4, stage: Stage::Quad, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/84fa3f0e36ec63f4.quad-mask-pixel.dxil") },
    OptShader { hash: 0x93cb_d0fb_e56c_13e3, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/93cbd0fbe56c13e3.compute.dxil") },
    OptShader { hash: 0xadb3_ace5_98f9_5ee2, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/adb3ace598f95ee2.mesh.dxil") },
    OptShader { hash: 0xb7a8_1f5b_96f4_ca93, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/b7a81f5b96f4ca93.mesh.dxil") },
    OptShader { hash: 0xc962_201c_ddbd_d7dd, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/c962201cddbdd7dd.mesh.dxil") },
    OptShader { hash: 0xda22_b2ad_fd4f_76d3, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/da22b2adfd4f76d3.mesh.dxil") },
    OptShader { hash: 0xe535_cfd7_baac_93b8, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/e535cfd7baac93b8.compute.dxil") },
    OptShader { hash: 0xe5e9_af2b_bd2c_006a, stage: Stage::Pixel, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/e5e9af2bbd2c006a.pixel.dxil") },
    OptShader { hash: 0xe5e9_af2b_bd2c_006a, stage: Stage::Quad, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/e5e9af2bbd2c006a.quad-mask-pixel.dxil") },
    OptShader { hash: 0xe6d8_226a_6870_f577, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/e6d8226a6870f577.compute.dxil") },
    OptShader { hash: 0xea2e_adde_5509_0b27, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/ea2eadde55090b27.mesh.dxil") },
    OptShader { hash: 0x983a_4ff5_b7f5_e8b6, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/983a4ff5b7f5e8b6.pixel.dxil") },
    OptShader { hash: 0x983a_4ff5_b7f5_e8b6, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/983a4ff5b7f5e8b6.quad-mask-pixel.dxil") },
    OptShader { hash: 0x9c4c_292a_e0e2_57c9, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/9c4c292ae0e257c9.pixel.dxil") },
    OptShader { hash: 0x9c4c_292a_e0e2_57c9, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/9c4c292ae0e257c9.quad-mask-pixel.dxil") },
    OptShader { hash: 0xdf11_dcd0_12cd_7382, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/df11dcd012cd7382.compute.dxil") },
    OptShader { hash: 0x8cb2_7ccf_2d50_c606, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/8cb27ccf2d50c606.compute.dxil") },
    OptShader { hash: 0xb2b1_ea29_bc39_87db, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/b2b1ea29bc3987db.compute.dxil") },
    OptShader { hash: 0x6578_e645_5aa7_bedc, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/6578e6455aa7bedc.pixel.dxil") },
    OptShader { hash: 0x6578_e645_5aa7_bedc, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/6578e6455aa7bedc.quad-mask-pixel.dxil") },
    OptShader { hash: 0x6800_ca45_31a4_15e8, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/6800ca4531a415e8.quad-mask-pixel.dxil") },
    OptShader { hash: 0x6e3d_d0a7_22db_7fbd, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/6e3dd0a722db7fbd.pixel.dxil") },
    OptShader { hash: 0x6e3d_d0a7_22db_7fbd, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/6e3dd0a722db7fbd.quad-mask-pixel.dxil") },
    OptShader { hash: 0x7923_14ea_e4f7_da77, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/792314eae4f7da77.mesh.dxil") },
    OptShader { hash: 0x7bde_fdfd_e461_f6e3, stage: Stage::Pixel, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/7bdefdfde461f6e3.pixel.dxil") },
    OptShader { hash: 0x7bde_fdfd_e461_f6e3, stage: Stage::Quad, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/7bdefdfde461f6e3.quad-mask-pixel.dxil") },
    OptShader { hash: 0x6bb4_93a3_9685_ddcc, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/6bb493a39685ddcc.compute.dxil") },
    OptShader { hash: 0x731a_3917_1b56_8298, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/731a39171b568298.compute.dxil") },
    OptShader { hash: 0x0a5e_cfee_6b79_e13b, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/0a5ecfee6b79e13b.compute.dxil") },
    OptShader { hash: 0x5cf0_0dc3_9042_edaf, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/5cf00dc39042edaf.compute.dxil") },
    OptShader { hash: 0x9146_291b_38ea_9ce1, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/9146291b38ea9ce1.compute.dxil") },
    OptShader { hash: 0xb36c_288f_ccc7_67b0, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/b36c288fccc767b0.pixel.dxil") },
    OptShader { hash: 0xb36c_288f_ccc7_67b0, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/b36c288fccc767b0.quad-mask-pixel.dxil") },
    OptShader { hash: 0xd4f7_cbbb_f181_e452, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/d4f7cbbbf181e452.pixel.dxil") },
    OptShader { hash: 0xd4f7_cbbb_f181_e452, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/d4f7cbbbf181e452.quad-mask-pixel.dxil") },
    OptShader { hash: 0x488b_12f5_81b3_7bfc, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/488b12f581b37bfc.compute.dxil") },
    OptShader { hash: 0x5b6e_ed17_c131_f881, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/5b6eed17c131f881.compute.dxil") },
    OptShader { hash: 0x59b1_ba49_4f18_c894, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/59b1ba494f18c894.pixel.dxil") },
    OptShader { hash: 0x59b1_ba49_4f18_c894, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/59b1ba494f18c894.quad-mask-pixel.dxil") },
    OptShader { hash: 0xb8ca_32a6_899b_87fb, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/b8ca32a6899b87fb.pixel.dxil") },
    OptShader { hash: 0xb8ca_32a6_899b_87fb, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/b8ca32a6899b87fb.quad-mask-pixel.dxil") },
    OptShader { hash: 0x9037_76ba_469c_8bac, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/903776ba469c8bac.mesh.dxil") },
    OptShader { hash: 0x39f0_e9ae_b156_a61c, stage: Stage::Compute, nvidia_only: true, dxil: include_bytes!("../../shaders/opt/39f0e9aeb156a61c.compute.dxil") },
    OptShader { hash: 0x321d_411b_20a3_5ef9, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/321d411b20a35ef9.mesh.dxil") },
    OptShader { hash: 0x573d_1857_e903_fab5, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/573d1857e903fab5.pixel.dxil") },
    OptShader { hash: 0x573d_1857_e903_fab5, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/573d1857e903fab5.quad-mask-pixel.dxil") },
    OptShader { hash: 0x5cde_73a5_84c9_955a, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/5cde73a584c9955a.mesh.dxil") },
    OptShader { hash: 0x6802_9c67_dca0_1425, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/68029c67dca01425.compute.dxil") },
    OptShader { hash: 0x9e67_b86c_ed35_7358, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/9e67b86ced357358.pixel.dxil") },
    OptShader { hash: 0x9e67_b86c_ed35_7358, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/9e67b86ced357358.quad-mask-pixel.dxil") },
    OptShader { hash: 0xbfad_8c67_43ac_5977, stage: Stage::Compute, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/bfad8c6743ac5977.compute.dxil") },
    OptShader { hash: 0xc944_3dc5_23f5_1e29, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/c9443dc523f51e29.pixel.dxil") },
    OptShader { hash: 0xc944_3dc5_23f5_1e29, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/c9443dc523f51e29.quad-mask-pixel.dxil") },
    OptShader { hash: 0xc94c_4c7b_5775_cc2b, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/c94c4c7b5775cc2b.pixel.dxil") },
    OptShader { hash: 0xc94c_4c7b_5775_cc2b, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/c94c4c7b5775cc2b.quad-mask-pixel.dxil") },
    OptShader { hash: 0xca2e_b17e_bc82_d5bf, stage: Stage::Mesh, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/ca2eb17ebc82d5bf.mesh.dxil") },
    OptShader { hash: 0xe819_d0b3_1c21_3166, stage: Stage::Pixel, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/e819d0b31c213166.pixel.dxil") },
    OptShader { hash: 0xe819_d0b3_1c21_3166, stage: Stage::Quad, nvidia_only: false, dxil: include_bytes!("../../shaders/opt/e819d0b31c213166.quad-mask-pixel.dxil") },
];

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_PC_NATIVE_SHADERS")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

fn road_normals_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_PC_ROAD_NORMALS")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

fn dxil_part<'a>(code: &'a [u8], tag: &[u8; 4]) -> Option<&'a [u8]> {
    let word = |at: usize| Some(u32::from_le_bytes(code.get(at..at.checked_add(4)?)?.try_into().ok()?));
    let parts = word(28)?.min(64) as usize;
    let at = (0..parts)
        .filter_map(|i| word(32 + 4 * i))
        .map(|at| at as usize)
        .find(|&at| code.get(at..at + 4) == Some(tag))?;
    code.get(at + 8..at + 8 + word(at + 4)? as usize)
}

fn traces_rays(code: &[u8]) -> bool {
    dxil_part(code, b"SFI0")
        .and_then(|s| s.get(..4))
        .and_then(|w| w.try_into().ok())
        .is_some_and(|w| u32::from_le_bytes(w) & 0x10_0000 != 0)
}

pub(super) fn lookup(hash: u64, stage: Stage, pack_code: &[u8], is_nvidia: bool) -> Option<&'static [u8]> {
    if !enabled() || (hash == ROAD && !road_normals_enabled()) {
        return None;
    }
    lookup_for(hash, stage, pack_code, is_nvidia)
}

pub(super) fn lookup_for(hash: u64, stage: Stage, pack_code: &[u8], is_nvidia: bool) -> Option<&'static [u8]> {
    let entry = OPT_SHADERS
        .iter()
        .find(|s| s.hash == hash && s.stage == stage && (!s.nvidia_only || is_nvidia))?;
    let pack_psv = super::declared_bindings(pack_code)?;
    let cand_psv = super::declared_bindings(entry.dxil)?;
    if cand_psv.is_empty() || cand_psv != pack_psv {
        return None;
    }
    if traces_rays(entry.dxil) && !traces_rays(pack_code) {
        return None;
    }
    static ACTIVATED: AtomicU64 = AtomicU64::new(0);
    if ACTIVATED.fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            count = OPT_SHADERS.len(),
            "PC renderer: optimized native shader overrides active (LARP_PC_NATIVE_SHADERS=0 disables)"
        );
    }
    Some(entry.dxil)
}
