//! AMD FSR 3.1 / FSR 4 Super Resolution backend for Hurricane Native DX12.
//!
//! Runs on AMD (auto-selecting FSR 4 on RDNA 4 / RX 9000, FSR 3.1 on RDNA 2/3),
//! NVIDIA, and Intel DX12 GPUs via `bin\fsr\amd_fidelityfx_loader_dx12.dll`.
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::ffx::Create;
use super::ffx_runtime::{self as rt, Header, OverrideVersion, Resource};

const AMD_VENDOR_ID: u32 = 0x1002;

type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

#[repr(C)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

#[repr(C)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency & composition, output.
    resources: [Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(size_of::<DispatchUpscale>() == 0x1B0);
};

unsafe extern "C" fn ffx_message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 32 {
        return;
    }
    let mut len = 0usize;
    // SAFETY: NUL-terminated UTF-16 message valid for the callback duration.
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    // SAFETY: `len` UTF-16 code units checked above.
    let msg = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    tracing::warn!(kind = if kind == 0 { "error" } else { "warning" }, "FSR: {}", msg.trim_end());
}

fn is_rdna4(vendor_id: u32, device_id: u32) -> bool {
    vendor_id == AMD_VENDOR_ID && matches!(device_id, 0x7550 | 0x7590)
}

fn default_major(vendor_device: Option<(u32, u32)>) -> Option<u32> {
    let (vendor, dev) = vendor_device?;
    if is_rdna4(vendor, dev) {
        Some(4)
    } else if vendor == AMD_VENDOR_ID {
        // RDNA 2/3: pin FSR 3.1 to avoid grainy shadows from FidelityFX 4.x fallback providers.
        Some(3)
    } else {
        None
    }
}

fn parse_asked_major(raw: Option<&str>) -> Option<u32> {
    let t = raw?.trim().to_ascii_lowercase();
    if t.is_empty() || t == "default" || t == "auto" {
        return None;
    }
    let t = t.strip_prefix("fsr").unwrap_or(&t).trim();
    if t == "4" || t.starts_with("4.") {
        Some(4)
    } else if t == "3" || t.starts_with("3.") {
        Some(3)
    } else {
        None
    }
}

fn version_key(name: &str) -> Vec<u32> {
    name.trim().split('.').map(|p| p.trim().parse().unwrap_or(0)).collect()
}

fn pick_version(offered: &[(u64, String)], major: u32) -> Option<(u64, String)> {
    let prefix = if major >= 4 { "4." } else { "3.1" };
    offered
        .iter()
        .filter(|(_, name)| name.trim().starts_with(prefix))
        .max_by(|(_, a), (_, b)| version_key(a).cmp(&version_key(b)))
        .cloned()
}

/// Loaded FidelityFX upscaler runtime handle.
pub(crate) struct Fsr {
    device: ID3D12Device,
    offered: Vec<(u64, String)>,
}

impl Fsr {
    pub(crate) fn start(device: &ID3D12Device, program_dir: &Path) -> Result<Fsr, String> {
        let _ = rt::load(program_dir)?;
        let offered = rt::versions(device, rt::CREATE_UPSCALE);
        if offered.is_empty() {
            return Err("FidelityFX runtime offers no upscaler on this GPU".into());
        }
        let list: Vec<_> = offered.iter().map(|(_, n)| n.as_str()).collect();
        tracing::info!(versions = ?list, "FSR: Super Resolution runtime ready");
        Ok(Fsr { device: device.clone(), offered })
    }

    pub(crate) fn feature(
        &self,
        create: &Create,
        max_render: [u32; 2],
        output: [u32; 2],
    ) -> Result<FsrFeature, String> {
        let api = rt::api().ok_or("FidelityFX runtime not loaded")?;
        if rt::device_removed(&self.device) {
            return Err("D3D12 device removed".into());
        }
        let env_major = parse_asked_major(std::env::var("LARP_FSR_VERSION").ok().as_deref());
        let wanted_major = env_major.or_else(|| default_major(crate::render::card_vendor_device()));
        let pinned = wanted_major.and_then(|m| pick_version(&self.offered, m));

        let try_create = |pin_id: Option<u64>| -> Result<rt::Context, u32> {
            let mut backend = rt::backend(&self.device);
            let mut ov = OverrideVersion {
                header: Header::new(rt::OVERRIDE_VERSION),
                id: pin_id.unwrap_or(0),
            };
            // Match Classic (`larp-gpu::fsr`): do not chain a hardcoded 3.1.4
            // `CREATE_UPSCALE_VERSION` struct, which AMD's FSR 4.1.x driver provider
            // rejects with `FFX_API_RETURN_ERROR_PARAMETER` (6).
            if pin_id.is_some() {
                backend.header.next = &mut ov.header;
            }
            let mut desc = CreateUpscale {
                header: Header { kind: rt::CREATE_UPSCALE, next: &mut backend.header },
                flags: create.raw_flags,
                max_render,
                max_upscale: output,
                message: Some(ffx_message),
            };
            let mut handle: rt::Context = std::ptr::null_mut();
            // SAFETY: chain lives for duration of call; null allocator uses default heap.
            let res = unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) };
            if res == rt::OK && !handle.is_null() {
                Ok(handle)
            } else {
                if !handle.is_null() {
                    // SAFETY: clean up partial context returned alongside error.
                    unsafe { (api.destroy)(&mut handle, std::ptr::null()) };
                }
                Err(res)
            }
        };

        let mut candidates: Vec<(Option<u64>, String)> = Vec::with_capacity(3);
        if let Some((id, ref name)) = pinned {
            candidates.push((Some(id), name.clone()));
            if wanted_major == Some(4)
                && let Some((id3, name3)) = pick_version(&self.offered, 3)
                && id3 != id
            {
                candidates.push((Some(id3), name3));
            }
        }
        candidates.push((None, "runtime default".into()));

        let mut handle = std::ptr::null_mut();
        let mut last_err = 0u32;
        for (idx, (pin_id, label)) in candidates.iter().enumerate() {
            if rt::device_removed(&self.device) {
                return Err("D3D12 device removed".into());
            }
            match try_create(*pin_id) {
                Ok(h) => {
                    handle = h;
                    break;
                }
                Err(code) => {
                    last_err = code;
                    if idx + 1 < candidates.len() {
                        tracing::warn!(
                            code,
                            tried = %label,
                            next = %candidates[idx + 1].1,
                            "FSR: upscaler version refused; trying fallback"
                        );
                    }
                }
            }
        }
        if handle.is_null() {
            return Err(format!("ffxCreateContext failed ({last_err})"));
        }

        let provider = rt::provider(&mut handle).unwrap_or_else(|| "3.1".into());
        static HEARTBEAT: AtomicBool = AtomicBool::new(false);
        if !HEARTBEAT.swap(true, Relaxed) {
            tracing::info!(
                version = %provider,
                max_render = ?max_render,
                output = ?output,
                flags = format_args!("{:#x}", create.raw_flags),
                "FSR: Super Resolution context active"
            );
        }
        Ok(FsrFeature {
            handle,
            max_render,
            output,
            provider,
            device: self.device.clone(),
        })
    }
}

pub(crate) struct FsrFeature {
    handle: rt::Context,
    pub(crate) max_render: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) provider: String,
    device: ID3D12Device,
}

// SAFETY: accessed exclusively under the upscaler context mutex.
unsafe impl Send for FsrFeature {}
unsafe impl Sync for FsrFeature {}

impl Drop for FsrFeature {
    fn drop(&mut self) {
        if let Some(api) = rt::api()
            && !self.handle.is_null()
        {
            // SAFETY: context retired after GPU work completes via `leave()`.
            let _ = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
            self.handle = std::ptr::null_mut();
        }
    }
}

pub(crate) struct FsrPicture<'a> {
    pub colour: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub motion: &'a ID3D12Resource,
    pub exposure: Option<&'a ID3D12Resource>,
    pub reactive: Option<&'a ID3D12Resource>,
    pub transparency: Option<&'a ID3D12Resource>,
    pub output: &'a ID3D12Resource,
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub frame_ms: f32,
    pub pre_exposure: f32,
    pub reset: bool,
    pub planes: [f32; 2],
    pub fov: f32,
}

/// Transitions `texture` between `COMMON` and compute SRV/UAV via Enhanced Barriers
/// (`ID3D12GraphicsCommandList7::Barrier`), matching `dlss::ngx` and Classic `larp-gpu::fsr`.
/// All Native DX12 textures are created via `CreateCommittedResource3` and managed inside
/// `Recorder::aside` using Enhanced Barriers; mixing legacy `ResourceBarrier` on the same
/// command list/resources is invalid D3D12 usage.
fn texture_barrier(
    texture: &ID3D12Resource,
    layout: D3D12_BARRIER_LAYOUT,
    access: D3D12_BARRIER_ACCESS,
    to_away: bool,
) -> D3D12_TEXTURE_BARRIER {
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    let away = (D3D12_BARRIER_SYNC_COMPUTE_SHADING, access, layout);
    let (before, after) = if to_away { (home, away) } else { (away, home) };
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before.0,
        SyncAfter: after.0,
        AccessBefore: before.1,
        AccessAfter: after.1,
        LayoutBefore: before.2,
        LayoutAfter: after.2,
        // SAFETY: borrowed pointer alive for the command list recording.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

fn emit_barriers(list: &ID3D12GraphicsCommandList7, p: &FsrPicture<'_>, to_away: bool) {
    let mut b = Vec::with_capacity(7);
    for tex in [Some(p.colour), Some(p.depth), Some(p.motion), p.exposure, p.reactive, p.transparency]
        .into_iter()
        .flatten()
    {
        b.push(texture_barrier(
            tex,
            D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            to_away,
        ));
    }
    b.push(texture_barrier(
        p.output,
        D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        to_away,
    ));
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: b.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() },
    };
    // SAFETY: valid open command list and non-empty enhanced barrier group.
    unsafe { list.Barrier(&[group]) };
}

impl FsrFeature {
    /// Forwards jitter phase count / jitter offset / GPU memory queries to the FidelityFX runtime.
    pub(crate) unsafe fn query(&mut self, desc: *mut u8) -> Option<u32> {
        let api = rt::api()?;
        // SAFETY: caller passes a valid FidelityFX query descriptor starting with `Header`.
        let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
        let size = match kind {
            rt::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
            rt::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
            rt::QUERY_UPSCALE_GPU_MEMORY => 0x18,
            _ => return None,
        };
        let mut copy = [0u64; 5];
        // SAFETY: `size <= 40` bytes.
        unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
        copy[1] = 0; // clear `next` pointer
        // SAFETY: live FSR context and properly sized query copy.
        Some(unsafe { (api.query)(&mut self.handle, copy.as_mut_ptr().cast()) })
    }

    /// Records one FSR upscale pass. All textures must be in `COMMON` before and are returned in `COMMON`.
    pub(crate) fn evaluate(&mut self, list: &ID3D12GraphicsCommandList7, p: &FsrPicture<'_>) -> Result<(), String> {
        let api = rt::api().ok_or("FidelityFX runtime not loaded")?;
        if rt::device_removed(&self.device) {
            return Err("D3D12 device removed".into());
        }
        emit_barriers(list, p, true);
        let opt_srv = |t: Option<&ID3D12Resource>| {
            t.map_or(Resource::NONE, |r| rt::resource(r, rt::STATE_COMPUTE_READ))
        };
        let desc = DispatchUpscale {
            header: Header::new(rt::DISPATCH_UPSCALE),
            command_list: list.as_raw(),
            resources: [
                rt::resource(p.colour, rt::STATE_COMPUTE_READ),
                rt::resource(p.depth, rt::STATE_COMPUTE_READ),
                rt::resource(p.motion, rt::STATE_COMPUTE_READ),
                opt_srv(p.exposure),
                opt_srv(p.reactive),
                opt_srv(p.transparency),
                rt::resource(p.output, rt::STATE_UNORDERED_ACCESS),
            ],
            jitter: p.jitter,
            vectors_scale: p.motion_scale,
            render: p.render,
            upscale: p.upscale,
            sharpen: 0,
            sharpness: 0.0,
            frame_ms: p.frame_ms,
            pre_exposure: p.pre_exposure,
            reset: u8::from(p.reset),
            planes: p.planes,
            fov: p.fov,
            meters: 0.0,
            flags: 0,
        };
        // SAFETY: open command list, live FSR context, resources in matching SRV/UAV layouts.
        let code = unsafe { (api.dispatch)(&mut self.handle, &desc.header) };
        emit_barriers(list, p, false);
        if code != rt::OK {
            return Err(format!("FSR dispatch returned FidelityFX {code}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn amd_version_policy_picks_fsr4_on_rdna4_and_fsr31_on_rdna23() {
        assert_eq!(default_major(Some((AMD_VENDOR_ID, 0x7550))), Some(4));
        assert_eq!(default_major(Some((AMD_VENDOR_ID, 0x744C))), Some(3));
        assert_eq!(default_major(Some((0x10DE, 0x2684))), None);
        let offered = vec![(1, "4.0.2".into()), (2, "3.1.4".into()), (3, "3.1.5".into())];
        assert_eq!(pick_version(&offered, 4).unwrap().1, "4.0.2");
        assert_eq!(pick_version(&offered, 3).unwrap().1, "3.1.5");
    }

    #[test]
    fn fsr_upscales_live_on_d3d12_device() {
        let Some(folder) = std::env::var_os("HURRICANE_FSR_TEST") else { return };
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let fsr = Fsr::start(&gpu.device, Path::new(&folder)).expect("Fsr::start");
        let tex = |w, h, fmt, flags| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: w,
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            let dev10: ID3D12Device10 = gpu.device.cast().unwrap();
            unsafe {
                dev10.CreateCommittedResource3(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_BARRIER_LAYOUT_COMMON,
                    None,
                    None,
                    None,
                    &mut r,
                )
            }
            .expect("texture");
            r.unwrap()
        };
        let colour = tex(640, 360, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let depth = tex(640, 360, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let motion = tex(640, 360, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let output = tex(960, 540, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let create = Create {
            raw_flags: (1 << 0) | (1 << 3) | (1 << 5), // HDR | DEPTH_INVERTED | AUTO_EXPOSURE
            hdr: true,
            full_size_motion: false,
            jittered_motion: false,
            depth_inverted: true,
            auto_exposure: true,
            most_render: [640, 360],
            most_output: [960, 540],
        };
        let mut feat = fsr.feature(&create, [640, 360], [960, 540]).expect("Fsr::feature");
        gpu.run(|list| {
            let mk = |res: &ID3D12Resource, sb, sa, ab, aa, lb, la| D3D12_TEXTURE_BARRIER {
                SyncBefore: sb,
                SyncAfter: sa,
                AccessBefore: ab,
                AccessAfter: aa,
                LayoutBefore: lb,
                LayoutAfter: la,
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            };
            // Simulate Recorder::aside(): resources transition RENDER_TARGET / DEPTH_STENCIL_WRITE -> COMMON
            // via Enhanced Barriers right before FSR runs, then COMMON -> SHADER_RESOURCE after.
            let setup = [
                mk(
                    &colour,
                    D3D12_BARRIER_SYNC_NONE,
                    D3D12_BARRIER_SYNC_RENDER_TARGET,
                    D3D12_BARRIER_ACCESS_NO_ACCESS,
                    D3D12_BARRIER_ACCESS_RENDER_TARGET,
                    D3D12_BARRIER_LAYOUT_COMMON,
                    D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                ),
                mk(
                    &depth,
                    D3D12_BARRIER_SYNC_NONE,
                    D3D12_BARRIER_SYNC_DEPTH_STENCIL,
                    D3D12_BARRIER_ACCESS_NO_ACCESS,
                    D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE,
                    D3D12_BARRIER_LAYOUT_COMMON,
                    D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
                ),
            ];
            let setup_group = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: setup.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: setup.as_ptr() },
            }];
            unsafe { list.Barrier(&setup_group) };

            let pre = [
                mk(
                    &colour,
                    D3D12_BARRIER_SYNC_RENDER_TARGET,
                    D3D12_BARRIER_SYNC_ALL,
                    D3D12_BARRIER_ACCESS_RENDER_TARGET,
                    D3D12_BARRIER_ACCESS_COMMON,
                    D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                    D3D12_BARRIER_LAYOUT_COMMON,
                ),
                mk(
                    &depth,
                    D3D12_BARRIER_SYNC_DEPTH_STENCIL,
                    D3D12_BARRIER_SYNC_ALL,
                    D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE,
                    D3D12_BARRIER_ACCESS_COMMON,
                    D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
                    D3D12_BARRIER_LAYOUT_COMMON,
                ),
            ];
            let pre_group = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: pre.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: pre.as_ptr() },
            }];
            unsafe { list.Barrier(&pre_group) };

            let pic = FsrPicture {
                colour: &colour,
                depth: &depth,
                motion: &motion,
                exposure: None,
                reactive: None,
                transparency: None,
                output: &output,
                jitter: [0.0, 0.0],
                motion_scale: [640.0, 360.0],
                render: [640, 360],
                upscale: [960, 540],
                frame_ms: 16.6,
                pre_exposure: 1.0,
                reset: true,
                planes: [7000.0, 0.15],
                fov: 1.0,
            };
            feat.evaluate(list, &pic).expect("FsrFeature::evaluate");

            let post = [mk(
                &output,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_COMMON,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                D3D12_BARRIER_LAYOUT_COMMON,
                D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
            )];
            let post_group = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: post.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: post.as_ptr() },
            }];
            unsafe { list.Barrier(&post_group) };
        });
        drop(feat);
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 debug complaints: {complaints:?}");
    }
}
