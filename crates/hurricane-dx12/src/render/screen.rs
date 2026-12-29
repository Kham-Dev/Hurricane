//! The screen: what the engine shows goes into the buffer its window shows next (`docs/PC_RENDER.md`, "Present").
//!
//! The engine presents its picture and, in most modes, a second one over it: the interface, in a size of its own, its colours multiplied by how
//! much they cover. The console's display lays one over the other. Here a draw does, straight into the swap chain's buffer, when the engine's
//! thread that feeds the queues comes to the present: what drew the pictures is on its way by then, on the same queue, and it is certain which
//! buffer is next.
//!
//! Over both lie the panels of ours that are open ([`crate::panels`]): the draw reads their texels from ordinary memory, as they were painted.
//!
//! The window is the engine's own ([`crate::system`] makes it); [`frames`] counts what it shows, and [`pictures`] of it are for whoever asks.
use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{BOOL, Interface};

use super::slow::{self, On};
use super::submit::lock;
use super::textures::{Tex, Textures};
use super::{bright, frames, pictures};
use crate::d3d::err;
use crate::panels::Pane;
use crate::system::{self, window};
use crate::title::get;

/// Presents the card may not be through with. The next one waits.
const IN_THE_AIR: usize = 8;
const CORNER: &[u8] = include_bytes!("../../shaders/screen_corner.dxil");
const TEXEL: &[u8] = include_bytes!("../../shaders/screen_texel.dxil");
const UI: &[u8] = include_bytes!("../../shaders/screen_ui.dxil");
const PANE: &[u8] = include_bytes!("../../shaders/screen_pane.dxil");

/// One of the pictures of a present, as the engine describes it. (Each covers the whole screen: it asks for nothing else.)
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const usize,
    part: [usize; 2],
    colours: u32,
    rest: [u32; 7],
}
const _: () = assert!(size_of::<Plane>() == 72);
/// The colours of a picture for a screen in HDR (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
const BRIGHT: u32 = 12;

/// Somebody who wants to have what the window shows.
pub(crate) trait Shots: Send {
    fn wants(&self, frame: u64) -> bool;
    fn take(&self, frame: u64, shot: Shot);
}

/// What the window showed.
pub(crate) struct Shot {
    pub(crate) size: [u32; 2],
    pub(crate) format: DXGI_FORMAT,
    /// From one row to the next.
    pub(crate) pitch: usize,
    pub(crate) rows: Vec<u8>,
    /// As [`Laid::white`].
    pub(crate) white: f32,
}

pub(crate) struct Screen(Mutex<State>);

/// Reusable scene-only (HUDless) render target tagged to Streamline DLSS-G so
/// frame interpolation excludes HUD planes and overlays.
struct Hudless {
    texture: ID3D12Resource,
    _views: ID3D12DescriptorHeap,
    view: D3D12_CPU_DESCRIPTOR_HANDLE,
    size: [u32; 2],
    format: DXGI_FORMAT,
}

impl Hudless {
    fn ensure<'a>(
        slot: &'a mut Option<Hudless>,
        device: &ID3D12Device,
        size: [u32; 2],
        format: DXGI_FORMAT,
    ) -> Result<&'a Hudless, String> {
        if slot.as_ref().is_some_and(|h| h.size == size && h.format == format) {
            return Ok(slot.as_ref().expect("checked above"));
        }
        let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: plain default-heap 2D render target matching swapchain dimensions & format.
        let (texture, views, view) = unsafe {
            device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut texture,
                )
                .map_err(err("the HUDless scene texture"))?;
            let texture = texture.ok_or("no memory for the HUDless scene texture")?;
            let rtv_heap = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            };
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&rtv_heap).map_err(err("the HUDless view"))?;
            let view = views.GetCPUDescriptorHandleForHeapStart();
            let rtv_desc = D3D12_RENDER_TARGET_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            device.CreateRenderTargetView(&texture, Some(&rtv_desc), view);
            (texture, views, view)
        };
        Ok(slot.insert(Hudless { texture, _views: views, view, size, format }))
    }
}

struct State {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    textures: Arc<Textures>,
    shots: Box<dyn Shots>,
    /// The window for pictures of a size, once there is one.
    window: fn([u32; 2]) -> Option<usize>,
    /// What of ours lies over a picture of a size.
    over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    sheets: Vec<Sheet>,
    pass: Pass,
    air: Air,
    chain: Option<Chain>,
    hudless: Option<Hudless>,
    /// Reusable swapchain-sized premultiplied RGBA8 UI plane tagged as
    /// `BUFFER_UI_COLOR_AND_ALPHA` for crisp DLSS-G HUD exclusion at any resolution.
    ui_plane: Option<Hudless>,
    /// The window is gone, and the run ends.
    lost: bool,
    shown: u64,
    covered: u64,
    microseconds: u64,
    whys: BTreeMap<String, u64>,
}

impl Screen {
    /// `queue`: the one the engine's graphics lists run on.
    pub(crate) fn new(
        device: &ID3D12Device,
        queue: ID3D12CommandQueue,
        textures: Arc<Textures>,
        shots: Box<dyn Shots>,
        window: fn([u32; 2]) -> Option<usize>,
        over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    ) -> Result<Screen, String> {
        Ok(Screen(Mutex::new(State {
            device: device.clone(),
            queue,
            textures,
            shots,
            window,
            over,
            sheets: Vec::new(),
            pass: Pass::new(device)?,
            air: Air::new(device)?,
            chain: None,
            hudless: None,
            ui_plane: None,
            lost: false,
            shown: 0,
            covered: 0,
            microseconds: 0,
            whys: BTreeMap::new(),
        })))
    }

    /// The engine shows a frame of `count` pictures.
    ///
    /// # Safety
    /// So many of them are at `first`, as the engine describes them. What draws them was given to the queue.
    pub(crate) unsafe fn show(&self, count: u32, first: *const Plane) {
        let mut s = lock(&self.0);
        if s.lost || count == 0 || first.is_null() {
            return;
        }
        let began = Instant::now();
        // SAFETY: the caller's.
        let done = s.show(unsafe { std::slice::from_raw_parts(first, count as usize) });
        s.microseconds += began.elapsed().as_micros() as u64;
        slow::spent(On::Screen, began.elapsed());
        if let Err(why) = done {
            // (A device that is gone does not come back.)
            // SAFETY: a plain query.
            if unsafe { s.device.GetDeviceRemovedReason() }.is_err() {
                system::lost(&format!("a present: {why}{}", super::crash::told(&s.device)));
            }
            note(&mut s.whys, why);
        }
    }

    pub(crate) fn line(&self) -> String {
        let s = lock(&self.0);
        let chain = s.chain.as_ref().map_or("no window yet".into(), |c| {
            let white = if c.white > 0.0 { format!(", in HDR with white at {} nits", c.white) } else { String::new() };
            format!("{}x{} of format {}{}{white}", c.size[0], c.size[1], c.format.0, if c.tears { ", not held by the screen's refresh" } else { "" })
        });
        format!(
            "screen: {} frames shown, {} with something laid over the picture ({chain}); {:.1} ms in that; {} lists; not shown: {:?}",
            s.shown,
            s.covered,
            s.microseconds as f64 / 1000.0,
            s.air.all.len(),
            s.whys
        )
    }
}

/// Something was not shown. The log has it once.
fn note(whys: &mut BTreeMap<String, u64>, why: String) {
    if !whys.contains_key(&why) {
        tracing::warn!("PC renderer: not shown: {why}");
    }
    *whys.entry(why).or_default() += 1;
}

/// The formats a window shows, without what they say of how colours are kept: what the display is given is what lies in the texture.
fn shown_as(format: u32) -> Option<DXGI_FORMAT> {
    Some(match format {
        27..=29 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23 | 24 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9 | 10 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

impl State {
    fn show(&mut self, planes: &[Plane]) -> Result<(), String> {
        let frame = frames::so_far() + 1;
        // The picture is the one for a bright screen, if there is one (it comes second then); else the first.
        let under = planes.iter().position(|p| p.colours == BRIGHT).unwrap_or(0);
        let texture = |p: &Plane| -> Result<(Arc<Tex>, DXGI_FORMAT), String> {
            if p.count == 0 || p.resources.is_null() {
                return Err("a present without a picture".into());
            }
            // SAFETY: the engine's array of as many resources.
            let object = unsafe { get::<usize>(p.resources as usize) };
            let tex = self.textures.get(object).ok_or("nothing was drawn into its picture")?;
            let format = shown_as(tex.format).ok_or_else(|| format!("no window shows format {}", tex.format))?;
            Ok((tex, format))
        };
        let (picture, format) = texture(&planes[under])?;
        // (For a screen in HDR the window has one format, whichever the picture has: what is none for HDR is made one by the draw.)
        let shows = if bright::white() > 0.0 { bright::FORMAT } else { format };
        // (More than one over the picture never comes.)
        let over = planes.iter().enumerate().find(|&(i, _)| i != under).map(|(_, p)| texture(p).map(|(t, f)| (t, f, p.colours == BRIGHT))).transpose()?;
        let size = [picture.title.width as u32, picture.title.height];
        let window = match &self.chain {
            Some(chain) => chain.window,
            None => {
                let window = (self.window)(size).ok_or("there is no window")?;
                self.chain = Some(Chain::new(&self.device, &self.queue, window, size, shows)?);
                window
            }
        };
        if !window::lives(window) {
            self.lost = true;
            system::end("its window is gone");
            return Ok(());
        }
        if let Err(why) = crate::fsrfg::wait_pacer() {
            note(&mut self.whys, why);
        }
        let chain = self.chain.as_mut().ok_or("there is no window")?;
        if (chain.size, chain.format) != (size, shows) {
            crate::fsrfg::reset_resources();
            self.air.settle(&self.queue)?;
            self.hudless = None;
            self.ui_plane = None;
            chain.change(&self.device, size, shows)?;
        }
        let n = self.air.open(&self.device)?;
        let flight = &mut self.air.all[n];
        let list = flight.list.clone();
        // SAFETY: a plain query.
        let turn = unsafe { chain.swap.GetCurrentBackBufferIndex() } as usize;
        let (buffer, view) = &chain.targets[turn];
        let panes = (self.over)(size);
        let want_fsr_fg = crate::fsrfg::active_now();
        let want_dlss_fg = crate::streamline::generates_now();
        let want_hudless = want_dlss_fg || want_fsr_fg;
        let hudless_pair = if want_hudless {
            match Hudless::ensure(&mut self.hudless, &self.device, size, shows) {
                Ok(h) => Some((h.texture.clone(), h.view)),
                Err(why) => {
                    note(&mut self.whys, format!("hudless: {why}"));
                    None
                }
            }
        } else {
            None
        };
        let under_part = Part { texture: &picture.resource, format, bright: planes[under].colours == BRIGHT };
        let over_part = over.as_ref().map(|(t, f, bright)| Part { texture: &t.resource, format: *f, bright: *bright });
        let want_ui_tag = want_dlss_fg
            && !want_fsr_fg
            && chain.white == 0.0
            && ui_alpha_enabled()
            && over_part
                .as_ref()
                .is_some_and(|p| matches!(p.format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM));
        let ui_pair = if want_ui_tag {
            match Hudless::ensure(&mut self.ui_plane, &self.device, size, DXGI_FORMAT_R8G8B8A8_UNORM) {
                Ok(u) => Some((u.texture.clone(), u.view)),
                Err(why) => {
                    note(&mut self.whys, format!("ui plane: {why}"));
                    None
                }
            }
        } else {
            None
        };

        // First render scene-only HUDless target (and scaled SDR UI plane when DLSS-G is active).
        let fsr_interp = unsafe {
            if let Some((ref ui_tex, ui_view)) = ui_pair
                && let Some(ref ov) = over_part
            {
                barrier(&list, ui_tex, Use::Common, Use::Target);
                self.pass.draw_ui(&self.device, &list, n as u32, ui_view, size, DXGI_FORMAT_R8G8B8A8_UNORM, ov)?;
                barrier(&list, ui_tex, Use::Target, Use::Common);
            }
            if let Some((ref hud_tex, hud_view)) = hudless_pair {
                barrier(&list, hud_tex, Use::Common, Use::Target);
                let scene_only = Laid {
                    under: Part { texture: under_part.texture, format: under_part.format, bright: under_part.bright },
                    over: None,
                    white: chain.white,
                };
                self.pass.draw(&self.device, &list, n as u32, true, hud_view, size, shows, &scene_only)?;
                barrier(&list, hud_tex, Use::Target, Use::Common);
                if want_fsr_fg {
                    match crate::fsrfg::generate(&list, chain.swap.as_raw(), hud_tex, size, shows) {
                        Ok(interp) => interp,
                        Err(why) => {
                            note(&mut self.whys, format!("fsr fg: {why}"));
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(interp_tex) = fsr_interp {
            // Pass 1 (Generated frame): composite interpolated scene + crisp non-interpolated HUD & overlays, present immediately.
            unsafe {
                barrier(&list, buffer, Use::Shown, Use::Target);
                let gen_laid = Laid {
                    under: Part { texture: &interp_tex, format: shows, bright: chain.white > 0.0 },
                    over: over_part.as_ref().map(|p| Part { texture: p.texture, format: p.format, bright: p.bright }),
                    white: chain.white,
                };
                self.pass.draw(&self.device, &list, n as u32, false, *view, size, shows, &gen_laid)?;
                for pane in &panes {
                    let sheet = Sheet::of(&mut self.sheets, &self.device, pane, self.air.fence.GetCompletedValue());
                    let laid = sheet.and_then(|at| self.pass.lay(&self.device, &list, shows, pane, at, chain.white));
                    if let Err(why) = laid {
                        note(&mut self.whys, format!("a panel: {why}"));
                    }
                }
                barrier(&list, buffer, Use::Target, Use::Shown);
            }
            flight.pictures.push(picture.clone());
            if let Some((ref ov, ..)) = over {
                flight.pictures.push(ov.clone());
            }
            self.air.fly(n, &self.queue)?;
            self.sheets.iter_mut().filter(|s| s.until == u64::MAX).for_each(|s| s.until = self.air.n);
            chain.present()?;

            // Pass 2 (Real frame): composite real scene + HUD + overlays into next backbuffer and pace at T + period/2.
            let n2 = self.air.open(&self.device)?;
            let flight2 = &mut self.air.all[n2];
            let list2 = flight2.list.clone();
            let turn2 = unsafe { chain.swap.GetCurrentBackBufferIndex() } as usize;
            let (buffer2, view2) = &chain.targets[turn2];
            let read = unsafe {
                barrier(&list2, buffer2, Use::Shown, Use::Target);
                let real_laid = Laid {
                    under: under_part,
                    over: over_part,
                    white: chain.white,
                };
                self.pass.draw(&self.device, &list2, n2 as u32, false, *view2, size, shows, &real_laid)?;
                for pane in &panes {
                    let sheet = Sheet::of(&mut self.sheets, &self.device, pane, self.air.fence.GetCompletedValue());
                    let laid = sheet.and_then(|at| self.pass.lay(&self.device, &list2, shows, pane, at, chain.white));
                    if let Err(why) = laid {
                        note(&mut self.whys, format!("a panel: {why}"));
                    }
                }
                let mut now = Use::Target;
                let read = if self.shots.wants(frame) {
                    barrier(&list2, buffer2, now, Use::CopiedFrom);
                    now = Use::CopiedFrom;
                    Some(read_back(&self.device, &list2, buffer2)?)
                } else {
                    None
                };
                barrier(&list2, buffer2, now, Use::Shown);
                read
            };
            flight2.pictures.push(picture);
            self.covered += u64::from(over.is_some());
            flight2.pictures.extend(over.map(|(t, ..)| t));
            self.air.fly(n2, &self.queue)?;
            self.sheets.iter_mut().filter(|s| s.until == u64::MAX).for_each(|s| s.until = self.air.n);
            if let Some((bytes, footprint)) = read {
                self.air.settle(&self.queue)?;
                let shot = Shot { size, format: shows, pitch: footprint.RowPitch as usize, rows: mapped(&bytes)?, white: chain.white };
                self.shots.take(frame, shot);
                chain.present()?;
            } else {
                let (interval, how) = chain.present_params();
                crate::fsrfg::schedule_real_present(chain.swap.clone(), interval, how);
            }
            self.shown += 1;
            frames::shown();
            return Ok(());
        }

        // Standard / Streamline DLSS-G path.
        // SAFETY: an open list of ours; the buffer, the pictures (kept with the list) and the panels' sheets live until it has run.
        let (read, (number, described, has_hudless)) = unsafe {
            barrier(&list, buffer, Use::Shown, Use::Target);
            let laid = Laid {
                under: under_part,
                over: over_part,
                white: chain.white,
            };
            self.pass.draw(&self.device, &list, n as u32, false, *view, size, shows, &laid)?;
            for pane in &panes {
                let sheet = Sheet::of(&mut self.sheets, &self.device, pane, self.air.fence.GetCompletedValue());
                let laid = sheet.and_then(|at| self.pass.lay(&self.device, &list, shows, pane, at, chain.white));
                // (The picture is shown without it, then.)
                if let Err(why) = laid {
                    note(&mut self.whys, format!("a panel: {why}"));
                }
            }
            let mut now = Use::Target;
            let read = if self.shots.wants(frame) {
                barrier(&list, buffer, now, Use::CopiedFrom);
                now = Use::CopiedFrom;
                Some(read_back(&self.device, &list, buffer)?)
            } else {
                None
            };
            barrier(&list, buffer, now, Use::Shown);
            let sl_present = crate::streamline::begin_present(
                &list,
                hudless_pair.as_ref().map(|(tex, _)| tex),
                ui_pair.as_ref().map(|(tex, _)| tex),
                chain.size,
            );
            (read, sl_present)
        };
        flight.pictures.push(picture);
        self.covered += u64::from(over.is_some());
        flight.pictures.extend(over.map(|(t, ..)| t));
        self.air.fly(n, &self.queue)?;
        self.sheets.iter_mut().filter(|s| s.until == u64::MAX).for_each(|s| s.until = self.air.n);
        if let Some((bytes, footprint)) = read {
            self.air.settle(&self.queue)?;
            let shot = Shot { size, format: shows, pitch: footprint.RowPitch as usize, rows: mapped(&bytes)?, white: chain.white };
            self.shots.take(frame, shot);
        }
        let number = crate::streamline::finish_present_setup(number, described, has_hudless, chain.size, chain.format, chain.buffers);
        chain.present()?;
        crate::streamline::after_present(number);
        self.shown += 1;
        frames::shown();
        Ok(())
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // (Nothing goes while the card has it. Of a device that is gone nobody has anything.)
        crate::fsrfg::reset_resources();
        let _ = self.air.settle(&self.queue);
    }
}

/// What a buffer of the window's is used for.
#[derive(Clone, Copy)]
enum Use {
    Common,
    Shown,
    Target,
    CopiedFrom,
}

impl Use {
    fn api(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
        match self {
            Use::Common => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON),
            Use::Shown => (D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_LAYOUT_PRESENT),
            Use::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET),
            Use::CopiedFrom => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE),
        }
    }
}

/// # Safety
/// An open list; `buffer` lives until it has run.
unsafe fn barrier(list: &ID3D12GraphicsCommandList7, buffer: &ID3D12Resource, from: Use, to: Use) {
    let ((sync, access, layout), (next, wants, then)) = (from.api(), to.api());
    let one = [D3D12_TEXTURE_BARRIER {
        SyncBefore: sync,
        SyncAfter: next,
        AccessBefore: access,
        AccessAfter: wants,
        LayoutBefore: layout,
        LayoutAfter: then,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }];
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: one.as_ptr() },
    }];
    // SAFETY: the caller's.
    unsafe { list.Barrier(&group) };
}

/// Records a copy of `buffer`, which is to be copied from, into memory of the processor's.
///
/// # Safety
/// As [`barrier`].
unsafe fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    buffer: &ID3D12Resource,
) -> Result<(ID3D12Resource, D3D12_SUBRESOURCE_FOOTPRINT), String> {
    let (mut at, mut bytes) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
    let mut to: Option<ID3D12Resource> = None;
    // SAFETY: questions about a live texture, a plain creation, and a copy of all of it into a buffer made for that.
    unsafe {
        device.GetCopyableFootprints(&buffer.GetDesc(), 0, 1, 0, Some(&mut at), None, None, Some(&mut bytes));
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to)
            .map_err(err("memory for a picture of the window"))?;
        let to = to.as_ref().ok_or("no memory for a picture of the window")?;
        let place = |r: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(r),
            Type: kind,
            Anonymous: what,
        };
        let from = place(buffer, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
        let into = place(to, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: at });
        list.CopyTextureRegion(&into, 0, 0, 0, &from, None);
    }
    Ok((to.ok_or("no memory for a picture of the window")?, at.Footprint))
}

/// What is in memory of the processor's that the card wrote.
fn mapped(from: &ID3D12Resource) -> Result<Vec<u8>, String> {
    let mut p = std::ptr::null_mut();
    // SAFETY: the card is through with it (the caller waited); read within its size.
    unsafe {
        from.Map(0, None, Some(&mut p)).map_err(err("a picture of the window"))?;
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), from.GetDesc().Width as usize).to_vec();
        from.Unmap(0, None);
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// The panels
// ---------------------------------------------------------------------------

/// Memory of the processor's that the card reads a panel from.
struct Sheet {
    buffer: ID3D12Resource,
    /// Where it lies for the processor, and how many texels fit.
    at: *mut u32,
    texels: usize,
    has: Arc<Pane>,
    /// The present that read it last ([`Air`]); [`u64::MAX`]: the one that is made now.
    until: u64,
}

// SAFETY: `at` is the buffer's own memory, which anybody may write who has the sheet.
unsafe impl Send for Sheet {}

impl Sheet {
    /// Where the card finds `pane`; the card is through with every present up to `done`. A sheet has a panel for as long as that is shown; then
    /// another gets it.
    fn of(all: &mut Vec<Sheet>, device: &ID3D12Device, pane: &Arc<Pane>, done: u64) -> Result<u64, String> {
        // (The card reads as many as the size says, whether they are there or not.)
        if pane.texels.len() != pane.size.iter().map(|&n| n as usize).product::<usize>() {
            return Err(format!("{} texels for {:?}", pane.texels.len(), pane.size));
        }
        let i = match all.iter().position(|s| Arc::ptr_eq(&s.has, pane)) {
            Some(i) => i,
            None => {
                let texels = pane.texels.len();
                let free = all.iter().position(|s| s.until <= done && s.texels >= texels);
                let i = match free {
                    Some(i) => i,
                    None => {
                        // (One that is too small is of no use any more.)
                        all.retain(|s| s.until > done);
                        all.push(Sheet::new(device, texels, pane.clone())?);
                        all.len() - 1
                    }
                };
                // SAFETY: there is room for as many; nobody reads it now.
                unsafe { std::ptr::copy_nonoverlapping(pane.texels.as_ptr(), all[i].at, texels) };
                all[i].has = pane.clone();
                i
            }
        };
        all[i].until = u64::MAX;
        // SAFETY: a plain question.
        Ok(unsafe { all[i].buffer.GetGPUVirtualAddress() })
    }

    fn new(device: &ID3D12Device, texels: usize, has: Arc<Pane>) -> Result<Sheet, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 4 * texels.max(1) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let (mut buffer, mut at): (Option<ID3D12Resource>, _) = (None, std::ptr::null_mut());
        // Prefer ReBAR GPU_UPLOAD VRAM so the present shader reads overlay texels locally on-card
        // rather than over PCIe every frame; fall back to system UPLOAD heap if unavailable.
        let gpu_upload = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() };
        let sys_upload = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        // SAFETY: a plain creation; it stays mapped as long as it lives.
        unsafe {
            let gpu_ok = device
                .CreateCommittedResource(&gpu_upload, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
                .is_ok();
            if !gpu_ok {
                buffer = None;
                device
                    .CreateCommittedResource(&sys_upload, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer)
                    .map_err(err("memory for a panel"))?;
            }
            let buffer = buffer.ok_or("no memory for a panel")?;
            buffer.Map(0, Some(&D3D12_RANGE::default()), Some(&mut at)).map_err(err("memory for a panel"))?;
            Ok(Sheet { buffer, at: at.cast(), texels, has, until: 0 })
        }
    }
}

// ---------------------------------------------------------------------------
// The lists
// ---------------------------------------------------------------------------

/// One list, and what it needs until it has run.
struct Flight {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    until: u64,
    pictures: Vec<Arc<Tex>>,
}

/// The present's lists.
struct Air {
    fence: ID3D12Fence,
    n: u64,
    all: Vec<Flight>,
}

impl Air {
    fn new(device: &ID3D12Device) -> Result<Air, String> {
        // SAFETY: a plain creation.
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(err("a fence for the present"))?;
        Ok(Air { fence, n: 0, all: Vec::new() })
    }

    /// Until the card has come to `n`.
    fn wait(&self, n: u64) -> Result<(), String> {
        // SAFETY: a fence of ours. (Without an event the call itself waits.)
        unsafe {
            if self.fence.GetCompletedValue() < n {
                self.fence.SetEventOnCompletion(n, Default::default()).map_err(err("a present"))?;
            }
        }
        Ok(())
    }

    /// Until the card is through with all, the last present as well: it comes after its list, and has the window's buffer until it is done.
    fn settle(&mut self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        self.n += 1;
        // SAFETY: a fence of ours.
        unsafe { queue.Signal(&self.fence, self.n) }.map_err(err("a present"))?;
        self.wait(self.n)
    }

    /// An open list: its place.
    fn open(&mut self, device: &ID3D12Device) -> Result<usize, String> {
        // SAFETY: a plain query.
        let done = unsafe { self.fence.GetCompletedValue() };
        let oldest = (0..self.all.len()).min_by_key(|&i| self.all[i].until);
        let i = match oldest {
            Some(i) if self.all[i].until <= done || self.all.len() >= IN_THE_AIR => i,
            _ => {
                // SAFETY: plain creations. (A new list is open; it is closed so that both kinds begin alike.)
                let (allocator, list) = unsafe {
                    let allocator: ID3D12CommandAllocator =
                        device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("memory for the present's list"))?;
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("the present's list"))?;
                    list.Close().map_err(err("the present's list"))?;
                    (allocator, list.cast::<ID3D12GraphicsCommandList7>().map_err(err("a list that knows barriers"))?)
                };
                self.all.push(Flight { allocator, list, until: 0, pictures: Vec::new() });
                self.all.len() - 1
            }
        };
        self.wait(self.all[i].until)?;
        let f = &mut self.all[i];
        f.pictures.clear();
        // SAFETY: the card is through with both.
        unsafe {
            f.allocator.Reset().map_err(err("the present's list again"))?;
            f.list.Reset(&f.allocator, None).map_err(err("the present's list again"))?;
        }
        Ok(i)
    }

    /// The list at `i` goes to the card.
    fn fly(&mut self, i: usize, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let f = &mut self.all[i];
        self.n += 1;
        f.until = self.n;
        // SAFETY: a list of ours, closed here; what it uses is kept with it.
        unsafe {
            f.list.Close().map_err(err("the present's list closes"))?;
            queue.ExecuteCommandLists(&[Some(f.list.cast().map_err(err("the present's list"))?)]);
            queue.Signal(&self.fence, self.n).map_err(err("a present"))
        }
    }
}

// ---------------------------------------------------------------------------
// The window's buffers
// ---------------------------------------------------------------------------

struct Chain {
    swap: IDXGISwapChain3,
    window: usize,
    size: [u32; 2],
    format: DXGI_FORMAT,
    buffers: u32,
    /// A present need not wait for the screen's refresh (one of variable refresh follows it).
    tears: bool,
    views: ID3D12DescriptorHeap,
    targets: Vec<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE)>,
    /// As [`Laid::white`].
    white: f32,
}

impl Chain {
    fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue, window: usize, size: [u32; 2], format: DXGI_FORMAT) -> Result<Chain, String> {
        let hwnd = HWND(window as *mut _);
        let buffers = crate::streamline::swap_chain_buffers();
        // SAFETY: plain creations for a window of this process.
        let mut chain = unsafe {
            let factory: IDXGIFactory5 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err("a window's buffers"))?;
            let mut can = BOOL(0);
            let asked = factory.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, (&raw mut can).cast(), size_of::<BOOL>() as u32);
            let tears = asked.is_ok() && can.as_bool() && !on("LARP_NO_TEARING");
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size[0],
                Height: size[1],
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: buffers,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: flags(tears).0 as u32,
                ..Default::default()
            };
            // (With frame generation the window's buffers are not Windows' own.)
            let usual = factory.cast::<IDXGIFactory2>().map_err(err("a window's buffers"))?;
            let (factory, swap_queue, proxied) = crate::streamline::window_factory(&usual, queue);
            let swap = match factory.CreateSwapChainForHwnd(&swap_queue, hwnd, &desc, None, None) {
                Ok(swap) => {
                    crate::streamline::swap_chain_made(proxied, None);
                    swap
                }
                Err(e) => {
                    crate::streamline::swap_chain_made(false, Some(&e));
                    return Err(err("a window's buffers")(e));
                }
            };
            // (Alt+Enter is the window's own affair: what DXGI makes of it shows nothing of a chain like this.)
            if let Err(e) = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) {
                tracing::warn!("PC renderer: DXGI still handles Alt+Enter: {e}");
            }
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: buffers, ..Default::default() };
            let views = device.CreateDescriptorHeap(&desc).map_err(err("views of a window's buffers"))?;
            let swap = swap.cast::<IDXGISwapChain3>().map_err(err("a window's buffers"))?;
            Chain { swap, window, size, format, buffers, tears, views, targets: Vec::new(), white: 0.0 }
        };
        chain.take(device)?;
        tracing::info!(
            "PC renderer: the window shows {}x{} of format {} ({} buffers){}",
            size[0],
            size[1],
            format.0,
            chain.buffers,
            if chain.past_refresh() { ", not held by the screen's refresh" } else { "" }
        );
        Ok(chain)
    }

    /// The buffers as they are now.
    fn take(&mut self, device: &ID3D12Device) -> Result<(), String> {
        // SAFETY: views of live buffers in a heap that has room for them.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            for i in 0..self.buffers {
                let buffer: ID3D12Resource = self.swap.GetBuffer(i).map_err(err("a window's buffer"))?;
                let view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * i as usize };
                let desc = D3D12_RENDER_TARGET_VIEW_DESC { Format: self.format, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
                device.CreateRenderTargetView(&buffer, Some(&desc), view);
                self.targets.push((buffer, view));
            }
        }
        self.white = 0.0;
        if self.format == bright::FORMAT && bright::white() > 0.0 {
            match bright::tell(&self.swap) {
                Ok(()) => {
                    self.white = bright::white();
                    tracing::info!("HDR: the window shows it");
                }
                Err(why) => tracing::warn!("HDR: the window does not show it: {why}"),
            }
        }
        window::shows(self.size);
        Ok(())
    }

    /// The engine's picture has another size or format. (The card is through with every present.)
    fn change(&mut self, device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<(), String> {
        self.targets.clear();
        crate::streamline::resizing();
        // SAFETY: nobody has a buffer any more.
        unsafe { self.swap.ResizeBuffers(self.buffers, size[0], size[1], format, flags(self.tears)) }.map_err(err("a window's buffers in another size"))?;
        (self.size, self.format) = (size, format);
        self.take(device)?;
        tracing::info!("PC renderer: the window shows {}x{} of format {} now", size[0], size[1], format.0);
        Ok(())
    }

    /// Whether a present goes past the screen's refresh. Pictures larger than the screen the window is on now are left to the desktop, which makes them
    /// smaller.
    fn past_refresh(&self) -> bool {
        self.tears && !window::larger_than_screen(self.size)
    }

    fn present_params(&self) -> (u32, DXGI_PRESENT) {
        match (wants_refresh(), self.past_refresh()) {
            (true, _) => (1, DXGI_PRESENT(0)),
            (false, true) => (0, DXGI_PRESENT_ALLOW_TEARING),
            (false, false) => (0, DXGI_PRESENT(0)),
        }
    }

    fn present(&self) -> Result<(), String> {
        let (interval, how) = self.present_params();
        // SAFETY: the window's own buffers, which nothing draws into now but what was sent.
        unsafe { self.swap.Present(interval, how) }.ok().map_err(err("a present"))
    }
}

fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

/// Whether SDR `BUFFER_UI_COLOR_AND_ALPHA` tagging is enabled for DLSS Frame Generation
/// (default ON; opt-out via `LARP_FG_UI_ALPHA=0|off|false|no`).
fn ui_alpha_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !std::env::var("LARP_FG_UI_ALPHA")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Every present waits for the screen's refresh (`LARP_VSYNC=1`).
fn wants_refresh() -> bool {
    static WANTS: OnceLock<bool> = OnceLock::new();
    *WANTS.get_or_init(|| on("LARP_VSYNC"))
}

fn flags(tears: bool) -> DXGI_SWAP_CHAIN_FLAG {
    if tears { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

// ---------------------------------------------------------------------------
// The draw
// ---------------------------------------------------------------------------

/// A picture of the engine's.
struct Part<'a> {
    texture: &'a ID3D12Resource,
    format: DXGI_FORMAT,
    /// It is made for a screen in HDR.
    bright: bool,
}

/// What the window is to show.
struct Laid<'a> {
    /// As large as the window's buffer.
    under: Part<'a>,
    over: Option<Part<'a>>,
    /// On a screen in HDR: how bright white is that nobody made for it (nits). 0: the screen is none.
    white: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Picture,
    Ui,
    Pane,
}

struct Pass {
    signature: ID3D12RootSignature,
    /// Four SRV slots for each in-flight list: `[0]` HUDless, `[1]` UI plane, `[2]` backbuffer under, `[3]` backbuffer over.
    views: ID3D12DescriptorHeap,
    /// Cached pipelines keyed by `(rtv_format, stage)`.
    made: Vec<((DXGI_FORMAT, Stage), ID3D12PipelineState)>,
}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Pass, String> {
        let parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: 6, ..Default::default() } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            // A panel's texels.
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1::default() },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let stretch = [D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: D3D12_FLOAT32_MAX,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: parameters.len() as u32,
                    pParameters: parameters.as_ptr(),
                    NumStaticSamplers: 1,
                    pStaticSamplers: stretch.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                },
            },
        };
        // SAFETY: descriptions that live for the calls.
        unsafe {
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("the present's root signature"))?;
            let blob = blob.ok_or("no root signature for the present")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let heap = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                // 4 slots per in-flight list: [0] = HUDless scene-only SRV, [1] = UI plane SRV,
                // [2] = backbuffer under SRV, [3] = backbuffer over SRV.
                NumDescriptors: 4 * IN_THE_AIR as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            };
            Ok(Pass {
                signature: device.CreateRootSignature(0, bytes).map_err(err("the present's root signature"))?,
                views: device.CreateDescriptorHeap(&heap).map_err(err("views for the present"))?,
                made: Vec::new(),
            })
        }
    }

    fn pipeline(&mut self, device: &ID3D12Device, format: DXGI_FORMAT, stage: Stage) -> Result<ID3D12PipelineState, String> {
        if let Some((_, p)) = self.made.iter().find(|(of, _)| *of == (format, stage)) {
            return Ok(p.clone());
        }
        let code = |c: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: c.as_ptr().cast(), BytecodeLength: c.len() };
        let ps = match stage {
            Stage::Picture => TEXEL,
            Stage::Ui => UI,
            Stage::Pane => PANE,
        };
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(self.signature.clone())),
            VS: code(CORNER),
            PS: code(ps),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        desc.RTVFormats[0] = format;
        let blend = &mut desc.BlendState.RenderTarget[0];
        blend.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        if stage == Stage::Pane {
            // (Its colours are multiplied by how much it covers.)
            blend.BlendEnable = true.into();
            (blend.SrcBlend, blend.DestBlend, blend.BlendOp) = (D3D12_BLEND_ONE, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_OP_ADD);
            (blend.SrcBlendAlpha, blend.DestBlendAlpha, blend.BlendOpAlpha) = (D3D12_BLEND_ZERO, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD);
        }
        // SAFETY: a description that lives for the call, with programs of ours.
        let made = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
        // SAFETY: the reference it took above, once.
        unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
        let made = made.map_err(err("the present's pipeline"))?;
        self.made.push(((format, stage), made.clone()));
        Ok(made)
    }

    /// Lays a panel over what [`Self::draw`] has drawn; its texels are at `sheet` for the card. `white`: as [`Laid::white`].
    ///
    /// # Safety
    /// The list [`Self::draw`] was called with last, still open; the sheet lives until it has run.
    unsafe fn lay(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        format: DXGI_FORMAT,
        pane: &Pane,
        sheet: u64,
        white: f32,
    ) -> Result<(), String> {
        let pipeline = self.pipeline(device, format, Stage::Pane)?;
        let ([x, y], [width, height]) = (pane.at, pane.size);
        let constants = [x, y, width, height, white.to_bits(), 0];
        let room = RECT { left: x as i32, top: y as i32, right: (x + width) as i32, bottom: (y + height) as i32 };
        // SAFETY: the caller's.
        unsafe {
            list.SetGraphicsRootSignature(&self.signature);
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.SetGraphicsRootShaderResourceView(1, sheet);
            list.RSSetScissorRects(&[room]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }

    /// Scales and copies the engine's premultiplied interface plane (`over`) into `target`
    /// at the swap chain's exact `size` while preserving RGBA alpha for Streamline `UI_COLOR_AND_ALPHA`.
    ///
    /// # Safety
    /// An open list; `over.texture` is in `COMMON` layout and lives until `list` has run.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_ui(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        n: u32,
        target: D3D12_CPU_DESCRIPTOR_HANDLE,
        size: [u32; 2],
        format: DXGI_FORMAT,
        over: &Part,
    ) -> Result<(), String> {
        let pipeline = self.pipeline(device, format, Stage::Ui)?;
        let slot = 4 * (n % IN_THE_AIR as u32) + 1;
        // SAFETY: the caller's; slot `+ 1` is reserved exclusively for this list's UI plane pass.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: over.format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * slot as usize };
            device.CreateShaderResourceView(over.texture, Some(&desc), at);
            let constants = [slot, 0, 0, 0, (size[0] as f32).to_bits(), (size[1] as f32).to_bits()];
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetGraphicsRootSignature(&self.signature);
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.RSSetViewports(&[D3D12_VIEWPORT { Width: size[0] as f32, Height: size[1] as f32, MaxDepth: 1.0, ..Default::default() }]);
            list.RSSetScissorRects(&[RECT { right: size[0] as i32, bottom: size[1] as i32, ..Default::default() }]);
            list.OMSetRenderTargets(1, Some(&target), false, None);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }

    /// Draws it into `target`, a buffer of `size` and `format`. `n`: the list's place.
    ///
    /// # Safety
    /// An open list; the pictures lie as the renderer leaves them (`layouts.rs`), and live until it has run.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        n: u32,
        hudless: bool,
        target: D3D12_CPU_DESCRIPTOR_HANDLE,
        size: [u32; 2],
        format: DXGI_FORMAT,
        laid: &Laid,
    ) -> Result<(), String> {
        const COVERED: u32 = 1;
        const UNDER_IS_PLAIN: u32 = 2;
        const OVER_IS_PLAIN: u32 = 4;
        let pipeline = self.pipeline(device, format, Stage::Picture)?;
        let slot = 4 * (n % IN_THE_AIR as u32) + if hudless { 0 } else { 2 };
        // SAFETY: the caller's; the slots are this list's alone.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            for (i, part) in [Some(&laid.under), laid.over.as_ref()].into_iter().enumerate() {
                let Some(part) = part else { continue };
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: part.format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * (slot as usize + i) };
                device.CreateShaderResourceView(part.texture, Some(&desc), at);
            }
            let bright = laid.white > 0.0;
            let mut what = 0;
            if bright && !laid.under.bright {
                what |= UNDER_IS_PLAIN;
            }
            if let Some(over) = &laid.over {
                what |= COVERED | if bright && !over.bright { OVER_IS_PLAIN } else { 0 };
            }
            let constants = [slot, slot + 1, what, laid.white.to_bits(), (size[0] as f32).to_bits(), (size[1] as f32).to_bits()];
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetGraphicsRootSignature(&self.signature);
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.RSSetViewports(&[D3D12_VIEWPORT { Width: size[0] as f32, Height: size[1] as f32, MaxDepth: 1.0, ..Default::default() }]);
            list.RSSetScissorRects(&[RECT { right: size[0] as i32, bottom: size[1] as i32, ..Default::default() }]);
            list.OMSetRenderTargets(1, Some(&target), false, None);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Pictures of the window for the test scenes
// ---------------------------------------------------------------------------

/// For whoever asked for one ([`pictures`]).
pub(super) struct Asked;

impl Shots for Asked {
    fn wants(&self, frame: u64) -> bool {
        pictures::wanted(frame)
    }

    fn take(&self, frame: u64, shot: Shot) {
        let [width, height] = shot.size.map(|n| n as usize);
        let order = if shot.format == DXGI_FORMAT_B8G8R8A8_UNORM { [2, 1, 0] } else { [0, 1, 2] };
        let texels = plain(&shot).map(|rows| {
            let rows = rows.chunks(shot.pitch).take(height).flat_map(|row| row[..4 * width].chunks_exact(4));
            rows.flat_map(|t| order.map(|c| t[c])).collect()
        });
        let why = || format!("a picture of format {} is not written down", shot.format.0);
        pictures::give(frame, texels.map(|texels| (shot.size, texels)).ok_or_else(why));
    }
}

/// The picture with eight bits a colour, as an ordinary screen would show it.
fn plain(shot: &Shot) -> Option<Vec<u8>> {
    match shot.format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => Some(shot.rows.clone()),
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let word = |w: &[u8]| {
                let w = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
                let c = [w & 1023, w >> 10 & 1023, w >> 20 & 1023].map(|c| f64::from(c) / 1023.0);
                let [r, g, b] = if shot.white > 0.0 { dimmed(c, f64::from(shot.white)) } else { c }.map(|c| (c * 255.0).round() as u8);
                [r, g, b, 255]
            };
            Some(shot.rows.chunks_exact(4).flat_map(word).collect())
        }
        _ => None,
    }
}

/// A colour for a screen in HDR as an ordinary one shows it, where white is `white` nits: brighter ones are white.
fn dimmed(c: [f64; 3], white: f64) -> [f64; 3] {
    let nits = c.map(|c| {
        let p = c.powf(1.0 / 78.84375);
        10000.0 * ((p - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * p)).powf(1.0 / 0.1593017578125)
    });
    // BT.2020 to BT.709.
    const NARROW: [[f64; 3]; 3] = [[1.6604910, -0.5876411, -0.0728499], [-0.1245505, 1.1328999, -0.0083494], [-0.0181508, -0.1005789, 1.1187297]];
    NARROW.map(|row| (row.iter().zip(nits).map(|(m, n)| m * n).sum::<f64>() / white).clamp(0.0, 1.0).powf(1.0 / 2.2))
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
