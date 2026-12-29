//! Double-glass reflection normal unification (`LARP_GLASS_PANES=0` disables).
//!
//! When the engine draws two nearly-coplanar glass panes in alternating checkerboard or
//! 1-in-4 patterns with slightly mismatched surface normals, ray-traced reflection
//! prepass classification alternates between the two normals across temporal frames,
//! causing reflections in double-pane windows and doors to jump back and forth.
//!
//! This compute pass runs immediately before `CS_RayPrePass_Alpha` (`0xd2b169b82f67ec5b`)
//! and harmonizes opposing pane normals within ~2 degrees to one deterministic normal
//! while leaving single panes, curved glass, and separated layers untouched.
use std::mem::{ManuallyDrop, transmute_copy};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R32G32_UINT, DXGI_SAMPLE_DESC};

use super::textures::Tex;
use crate::d3d::err;

/// `CS_RayPrePass_Alpha` shader hash.
pub(super) const RAYS: u64 = 0xd2b1_69b8_2f67_ec5b;

const PROGRAM: &[u8] = include_bytes!("../../shaders/glass_panes.dxil");

/// Descriptor ring turns and descriptors per pass (1 SRV + 1 UAV).
const TURNS: u32 = 64;
const VIEWS: u32 = 2;

pub(super) struct Panes {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    program: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    step: u32,
    next: AtomicU32,
    ours: Mutex<Vec<([u32; 2], ID3D12Resource)>>,
}

// SAFETY: D3D12 objects are free-threaded; each dispatch writes to its own ring slice.
unsafe impl Send for Panes {}
// SAFETY: as above.
unsafe impl Sync for Panes {}

static PANES: OnceLock<Panes> = OnceLock::new();

#[inline]
pub(super) fn panes() -> Option<&'static Panes> {
    PANES.get()
}

pub(super) fn install(device: &ID3D12Device) {
    if std::env::var("LARP_GLASS_PANES").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")) {
        return;
    }
    match Panes::new(device) {
        Ok(p) => drop(PANES.set(p)),
        Err(why) => tracing::warn!("reflections: double-glass pass disabled: {why}"),
    }
}

/// Whether `t` matches the single-sample, single-mip `R32G32_UINT` glass surface target.
pub(super) fn known(t: &Tex) -> bool {
    const TYPELESS: u32 = 15;
    let of = &t.title;
    [TYPELESS, DXGI_FORMAT_R32G32_UINT.0 as u32].contains(&t.format) && of.samples <= 1 && of.mips <= 1 && of.depth <= 1
}

fn turn(list: &ID3D12GraphicsCommandList7, t: &ID3D12Resource, from: Home, to: Home) {
    let barrier = D3D12_TEXTURE_BARRIER {
        SyncBefore: from.0,
        SyncAfter: to.0,
        AccessBefore: from.1,
        AccessAfter: to.1,
        LayoutBefore: from.2,
        LayoutAfter: to.2,
        // SAFETY: borrowed for the duration of the barrier call.
        pResource: unsafe { transmute_copy(t) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &barrier },
    };
    // SAFETY: open command list; barrier descriptor lives for the call.
    unsafe { list.Barrier(&[group]) };
}

type Home = (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT);
const HOME: Home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
const WRITTEN: Home = (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS);
const FROM: Home = (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE);
const TO: Home = (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST);

impl Panes {
    fn new(device: &ID3D12Device) -> Result<Panes, String> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let views = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: VIEWS * TURNS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        // SAFETY: embedded signed DXIL with matching embedded root signature.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, PROGRAM).map_err(err("the root signature for double glass"))?;
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: PROGRAM.as_ptr().cast(), BytecodeLength: PROGRAM.len() },
                ..Default::default()
            };
            let made = device.CreateComputePipelineState(&desc);
            ManuallyDrop::drop(&mut desc.pRootSignature);
            let program = made.map_err(err("the program for double glass"))?;
            let heap = device.CreateDescriptorHeap(&views).map_err(err("the views for double glass"))?;
            let step = device.GetDescriptorHandleIncrementSize(kind);
            Ok(Panes { device: device.clone(), root, program, heap, step, next: AtomicU32::new(0), ours: Mutex::default() })
        }
    }

    fn ours(&self, size: [u32; 2]) -> Option<ID3D12Resource> {
        let mut ours = self.ours.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, t)) = ours.iter().find(|(of, _)| *of == size) {
            return Some(t.clone());
        }
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size[0].into(),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        let device: ID3D12Device10 = windows::core::Interface::cast(&self.device).ok()?;
        // SAFETY: standard default-heap 2D UAV creation with Enhanced Barrier layout.
        unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made) }.ok()?;
        tracing::info!("reflections: double-glass normal unification active ({}x{})", size[0], size[1]);
        ours.push((size, made.clone()?));
        made
    }

    /// Records the normal-unification compute pass and copies the result back into `surfaces`.
    ///
    /// # Safety
    /// `list` is open, `surfaces` is [`known`] in `COMMON` layout, and stays alive until GPU completion.
    pub(super) unsafe fn record(&self, list: &ID3D12GraphicsCommandList7, surfaces: &Arc<Tex>) {
        let size = [surfaces.title.width as u32, surfaces.title.height];
        let Some(ours) = self.ours(size) else { return };
        let first = self.next.fetch_add(1, Relaxed) % TURNS * VIEWS;
        let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
        };
        let written = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT(DXGI_FORMAT_R32G32_UINT.0),
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        // SAFETY: borrowed resource pointers live for the copy call.
        let whole = |t: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { transmute_copy(t) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: open command list and unique ring descriptor slice.
        unsafe {
            let start = self.heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + ((first + i) * self.step) as usize };
            self.device.CreateShaderResourceView(&surfaces.resource, Some(&read), at(0));
            self.device.CreateUnorderedAccessView(&ours, None::<&ID3D12Resource>, Some(&written), at(1));
            turn(list, &ours, HOME, WRITTEN);
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.program);
            list.SetComputeRoot32BitConstants(0, 2, size.as_ptr().cast(), 0);
            let table = self.heap.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(first * self.step);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table });
            list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
            turn(list, &ours, WRITTEN, FROM);
            turn(list, &surfaces.resource, HOME, TO);
            list.CopyTextureRegion(&whole(&surfaces.resource), 0, 0, 0, &whole(&ours), None);
            turn(list, &surfaces.resource, TO, HOME);
            turn(list, &ours, FROM, HOME);
        }
    }
}

#[cfg(test)]
#[path = "panes_tests.rs"]
mod tests;
