//! Programs of ours in the place of a few of the engine's that `render.pack` does not have: what it ends a frame with on a screen in HDR
//! (`shaders/hdr_output.hlsl`). Without them such a screen stays black.
//!
//! The pack goes before: what it has is taken from there.
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU8, Ordering::Relaxed},
};

use super::bindings::{Bindings, Constants, RawBuffer, StaticSampler};
use super::desc::Stage;
use super::plan::{Source, TableView};

/// Built-in DXIL (+ optional `VSH5` binding) overrides that supersede known-buggy
/// programs inside `render.pack` (env folder overrides still win).
///
/// 1. The four Wave32 `CS_TraceShadowRays` passes (`Half`, `Quarter`, `Eighth`,
///    `FullAdaptive`) in prebuilt `render.pack` archives publish their per-tile
///    shadow atlas entry through an unsynchronized `groupshared` store/load across
///    Wave32 lanes, producing coarse 16x16 blocky shadow tiles on Ada/Blackwell.
///    These replacements broadcast the entry directly via `WaveReadLaneAt`.
/// 2. The sun-tile depth/pack pass (`2f03a2df10503cef`) and classifier
///    (`9991e29feaa26e3e`) misclassify whole 16x16 shadow tiles when compiled
///    with promoted bindings (and `2f03` also needs the low-nibble sun-tile
///    pack mask + LDS wave-rendezvous barriers). These replacements supply
///    validated unpromoted DXIL together with matching unpromoted `VSH5` bindings.
pub(super) fn override_program(hash: u64, stage: Stage) -> Option<(&'static [u8], Option<Arc<Bindings>>)> {
    if stage != Stage::Compute {
        return None;
    }
    const HALF: &[u8] = include_bytes!("../../shaders/shadow_002e.dxil");
    const QUARTER: &[u8] = include_bytes!("../../shaders/shadow_0e64.dxil");
    const EIGHTH: &[u8] = include_bytes!("../../shaders/shadow_96cc.dxil");
    const FULL_ADAPTIVE: &[u8] = include_bytes!("../../shaders/shadow_dbdb.dxil");
    const SUN_TILE_DEPTH_CODE: &[u8] = include_bytes!("../../shaders/shadow_2f03.dxil");
    const SUN_TILE_DEPTH_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_2f03.vsh5");
    const SUN_TILE_CLASSIFY_CODE: &[u8] = include_bytes!("../../shaders/shadow_9991.dxil");
    const SUN_TILE_CLASSIFY_BINDINGS: &[u8] = include_bytes!("../../shaders/shadow_9991.vsh5");
    const RT_DISTANT_SHADOW_TILED: &[u8] = include_bytes!("../../shaders/shadow_a1b2.dxil");
    static SUN_TILE_DEPTH_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();
    static SUN_TILE_CLASSIFY_PARSED: OnceLock<Arc<Bindings>> = OnceLock::new();

    let (bit, name, kind, code, bindings): (u8, &'static str, &'static str, &'static [u8], Option<Arc<Bindings>>) = match hash {
        0x002e_93a6_cc2a_a355 => (1 << 0, "Half", "Wave32 shadow-ray tile-entry fix", HALF, None),
        0x0e64_f14f_ae06_0d04 => (1 << 1, "Quarter", "Wave32 shadow-ray tile-entry fix", QUARTER, None),
        0x96cc_b14e_f981_fd85 => (1 << 2, "Eighth", "Wave32 shadow-ray tile-entry fix", EIGHTH, None),
        0xdbdb_f362_9872_7135 => (1 << 3, "FullAdaptive", "Wave32 shadow-ray tile-entry fix", FULL_ADAPTIVE, None),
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
        _ => return None,
    };
    static LOGGED: AtomicU8 = AtomicU8::new(0);
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::info!(
            hash = format_args!("{hash:016x}"),
            pass = name,
            kind,
            bytes = code.len(),
            unpromoted_bindings = bindings.is_some(),
            "PC renderer: built-in shadow shader override active"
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
            let (code, bindings) = override_program(hash, Stage::Compute).expect("shadow override");
            let len = u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize;
            assert!(code.starts_with(b"DXBC") && len == code.len(), "{hash:016x}");
            assert!(bindings.is_none());
            assert!(override_program(hash, Stage::Pixel).is_none());
        }
        for hash in [0x2f03_a2df_1050_3cef, 0x9991_e29f_eaa2_6e3e] {
            let (code, bindings) = override_program(hash, Stage::Compute).expect("sun tile override");
            let len = u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize;
            assert!(code.starts_with(b"DXBC") && len == code.len(), "{hash:016x}");
            let b = bindings.expect("unpromoted VSH5 bindings");
            assert_eq!(b.stage, Stage::Compute);
            assert!(b.cbvs.is_empty() && b.raw_srvs.is_empty() && b.srvs.is_empty() && b.uavs.is_empty(), "{hash:016x} must be unpromoted");
            let sig = super::super::rootsig::build(&[(Stage::Compute, &b)], false).expect("root signature");
            assert!(!sig.bytes.is_empty(), "{hash:016x}");
            assert!(override_program(hash, Stage::Pixel).is_none());
        }
        assert!(override_program(0x07c9_3bfb_77fe_cebb, Stage::Compute).is_none());
    }

    #[test]
    fn sun_tile_overrides_compile_on_live_d3d12_device() {
        use windows::Win32::Graphics::Direct3D12::*;
        let Some(gpu) = super::super::testgpu::Gpu::get() else {
            return;
        };
        for hash in [0x2f03_a2df_1050_3cef, 0x9991_e29f_eaa2_6e3e] {
            let (code, bindings) = override_program(hash, Stage::Compute).expect("sun tile override");
            let b = bindings.expect("unpromoted VSH5 bindings");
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
        let live_pack = super::super::pack::Pack::open(&super::super::pack::tests::real()).ok();
        if let Some(ref pack) = live_pack {
            for hash in [0xa1b2_0bc4_7e3c_9597] {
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
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {complaints:?}");
    }
}
