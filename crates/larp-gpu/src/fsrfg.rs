//! AMD FSR frame generation: the second of [`crate::dlssfg`]'s two
//! generators, through AMD's runtime ([`crate::ffx`]), which runs the newest
//! version the card has (FSR 4's frame generation on the cards that have
//! it, else FSR 3.1's frame interpolation). It generates one frame to each
//! of the title's.
//!
//! It is driven by hand (`frame-interpolation-api.md`, "Dispatch frame
//! generation"): AMD's replacement swap chain is not made, since
//! [`crate::dlssfg`] shows and paces the pictures itself. The configuration
//! and the preparation name `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`
//! (the generation has no flags), which keeps the
//! context off the swap chain, as AMD's sample does where it has no
//! replacement swap chain (`fsrapirendermodule.cpp`).
//!
//! A frame of the title's is given to it by three calls, in the order FSR 4
//! requires (`frame-interpolation-ml.md`, "Call order"), all recorded at the
//! title's present on [`crate::dlssfg`]'s list, on the graphics queue
//! (no asynchronous work): the configuration; the preparation, with the
//! frame's depth, motion vectors, jitter and camera, as the title gives
//! them to its own FidelityFX upscaler; and the generation, with the
//! title's picture in and the frame before it out. The three name one
//! frame number, one more than the last frame's: any other step, or a
//! reset, starts the generation anew.
//!
//! The context is not thread-safe (`frame-interpolation-api.md`, "Thread
//! safety"): it is made, used and destroyed under [`crate::dlssfg`]'s lock
//! of its presenting side.
//!
//! DittoSR's frame generation is the same three calls on its runtime
//! ([`ffx::Library::Ditto`]), which makes a context of its own (no
//! swap chain) and answers its preparation and generation with its warp.
//! It takes FSR 3.1's preparation (`ffxDispatchDescFrameGenerationPrepare`),
//! not FSR 4's second one: the first's fields are the start of the second's,
//! so the same description is passed with the first's type, and the camera's
//! axes after them are not read.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::core::Interface;

use crate::ffx::{self, Header, OK, Resource};

/// `FfxApiCreateContextFramegenerationFlags`.
const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

/// `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`.
const NO_SWAP_CHAIN: u32 = 1 << 3;

/// `FFX_FRAMEGENERATION_VERSION`: the headers these descriptions are from
/// (4.0.2).
const HEADERS_VERSION: u32 = (4 << 22) | 2;

/// `FfxApiBackbufferTransferFunction`.
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_SCRGB: u32 = 2;

/// `ffxCreateContextDescFrameGeneration`.
#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion`.
#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

/// `ffxConfigureDescFrameGeneration`.
#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

/// `ffxDispatchDescFrameGenerationPrepareV2`.
#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

/// `ffxDispatchDescFrameGeneration`.
#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

/// `FfxApiEffectMemoryUsage` and `ffxQueryDescFrameGenerationGetGPUMemoryUsage`.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

// The headers' layouts on x64.
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
};

/// The context's creation flags for these inputs and pictures; a context
/// is made again when they change.
pub(crate) fn flags(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool, picture: DXGI_FORMAT) -> u32 {
    let mut flags = 0;
    for (on, flag) in [
        (depth_inverted, DEPTH_INVERTED),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (hdr(picture), HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

/// The swap chain's colour space is left at DXGI's default, which for a
/// half-float picture is linear scRGB: the one picture format of ours that
/// is high dynamic range.
fn hdr(picture: DXGI_FORMAT) -> bool {
    picture == DXGI_FORMAT_R16G16B16A16_FLOAT
}

/// Rejects zero sizes, inputs larger than output pictures, or unknown formats
/// before calling into the FidelityFX DLL (ported from vodka-rdna 1d23ea2e).
fn unfit_context(size: [u32; 2], render: [u32; 2], format: u32) -> Option<String> {
    let [w, h] = size;
    let [rw, rh] = render;
    if w == 0 || h == 0 || rw == 0 || rh == 0 {
        return Some(format!("a size of nothing (pictures {w}x{h}, inputs {rw}x{rh})"));
    }
    if rw > w || rh > h {
        return Some(format!("inputs of {rw}x{rh}, larger than the pictures of {w}x{h}"));
    }
    if format == 0 {
        return Some("a picture format the runtime has no name for".to_owned());
    }
    None
}

/// Rejects frames whose picture/input/depth/motion-vector dimensions do not match
/// the created FidelityFX context.
#[allow(clippy::too_many_arguments)]
fn unfit_frame(
    size: [u32; 2],
    max_render: [u32; 2],
    frame: [u32; 2],
    render: [u32; 2],
    depth: [u32; 2],
    vectors: [u32; 2],
    picture: [u32; 2],
    output: [u32; 2],
) -> Option<String> {
    let fits = |inner: [u32; 2], outer: [u32; 2]| inner[0] <= outer[0] && inner[1] <= outer[1];
    let text = |s: [u32; 2]| format!("{}x{}", s[0], s[1]);
    if frame != size || picture != size || output != size {
        return Some(format!(
            "pictures of {} (ours {} and {}) given to a context made for {}",
            text(frame),
            text(picture),
            text(output),
            text(size)
        ));
    }
    if render[0] == 0 || render[1] == 0 || !fits(render, max_render) {
        return Some(format!("inputs of {} given to a context made for {} at most", text(render), text(max_render)));
    }
    if !fits(render, depth) || !fits(render, vectors) {
        return Some(format!(
            "inputs of {} in a depth texture of {} and a motion vector texture of {}",
            text(render),
            text(depth),
            text(vectors)
        ));
    }
    None
}

fn dims(texture: &ID3D12Resource) -> [u32; 2] {
    // SAFETY: a live D3D12 resource.
    let desc = unsafe { texture.GetDesc() };
    [u32::try_from(desc.Width).unwrap_or(u32::MAX), desc.Height]
}

/// A frame generation context of the runtime's.
pub(crate) struct Context {
    /// The runtime that made it.
    library: ffx::Library,
    handle: ffx::Context,
    /// The pictures' size and the largest inputs it was made for.
    size: [u32; 2],
    max_render: [u32; 2],
    /// The number of the next frame given to it.
    next: AtomicU64,
    /// The version the runtime runs for it, as it names it.
    pub(crate) provider: String,
    /// The card memory it took, in bytes (0: not said).
    pub(crate) memory: u64,
}

// SAFETY: the runtime's handle, used under [`crate::dlssfg`]'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        if ffx::device_removed() {
            return;
        }
        let _lifecycle = ffx::lifecycle_lock();
        // Every list of ours that named the context has run (as for NGX's
        // feature, `crate::dlssfg`). The SDK's shutdown configures the
        // context off first to flush its replacement swap chain's work,
        // which there is none of here.
        // SAFETY: a context the runtime made.
        let result = unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) };
        if result != OK {
            tracing::warn!(result, generator = self.library.name(), "frame generation: the context could not be destroyed");
        }
    }
}

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// The swap chain the pictures are shown on.
    pub swap_chain: *mut c_void,
    /// Our copies of the frame's depth and motion vectors, in the state of
    /// a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated one's
    /// texture, in the state of unordered access. Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    /// As the title gives them to its upscaler: jitter in render pixels,
    /// the motion vectors' scale to pixels, the two plane distances in its
    /// order and the vertical field of view in radians.
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    pub reset: bool,
    /// The camera in the world: its position and its unit axes.
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    /// The colour without the interface (`crate::hudless`), read by the
    /// configuration; none: the input stays empty.
    pub hudless: Option<&'a ID3D12Resource>,
}

impl Context {
    /// The runtime that made it.
    pub(crate) fn library(&self) -> ffx::Library {
        self.library
    }

    /// A context for pictures of `size` and `format`, from inputs of
    /// `render` at most, with creation `flags` ([`flags`]).
    pub(crate) fn make(
        library: ffx::Library,
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        flags: u32,
    ) -> Result<Context, String> {
        let api = ffx::api(library).ok_or("no FidelityFX runtime")?;
        if ffx::device_removed() {
            return Err("the host device is removed".to_owned());
        }
        if let Some(why) = unfit_context(size, render, ffx::surface_format(format)) {
            return Err(format!("the context is not asked for: {why}"));
        }
        let mut backend = ffx::backend().ok_or("no host device")?;
        let mut version =
            CreateVersion { header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: &mut backend.header }, version: HEADERS_VERSION };
        let mut desc = CreateDesc {
            header: Header { kind: ffx::CREATE_FRAMEGENERATION, next: &mut version.header },
            flags,
            display: size,
            max_render: render,
            format: ffx::surface_format(format),
        };
        let offered = if library == ffx::Library::Amd {
            ffx::versions(library, ffx::CREATE_FRAMEGENERATION)
        } else {
            Vec::new()
        };
        let requested = std::env::var("LARP_FSR_FG_VERSION").ok();
        let pinned = resolve_fg_version_override(library, requested.as_deref(), &offered);
        let (handle, provider, memory) = {
            let _lifecycle = ffx::lifecycle_lock();
            let mut handle = create_fg_context_with_fallback(library, pinned.as_ref(), &offered, |override_id| {
                let mut ov = override_id.map(|id| ffx::OverrideVersion {
                    header: Header::new(ffx::OVERRIDE_VERSION),
                    version: id,
                });
                backend.header.next = ov.as_mut().map_or(std::ptr::null_mut(), |o| &mut o.header);
                let mut h: ffx::Context = std::ptr::null_mut();
                // SAFETY: a chain of descriptions that live until the call returns;
                // no allocation callbacks, serialized by `ffx::lifecycle_lock()`.
                let result = unsafe { (api.create)(&mut h, &mut desc.header, std::ptr::null()) };
                backend.header.next = std::ptr::null_mut();
                if result != OK || h.is_null() {
                    Err(format!("the context could not be made (FidelityFX {result})"))
                } else {
                    Ok(h)
                }
            })?;
            // (DittoSR's own context answers no version query.)
            let provider = ffx::provider(library, &mut handle).unwrap_or_else(|| match library {
                ffx::Library::Amd => "?".to_owned(),
                ffx::Library::Ditto => "DittoSR".to_owned(),
            });
            let mut usage = MemoryUsage::default();
            let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
            // SAFETY: a context the runtime made; it writes the usage.
            let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
            (handle, provider, memory)
        };
        Ok(Context { library, handle, size, max_render: render, next: AtomicU64::new(0), provider, memory })
    }

    /// Records the generation of the frame before `f`'s picture on `list`;
    /// Err: the call that failed and its code.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        let api = ffx::api(self.library).ok_or("no FidelityFX runtime")?;
        if ffx::device_removed() {
            return Err("the host device is removed".to_owned());
        }
        if let Some(why) = unfit_frame(
            self.size,
            self.max_render,
            f.size,
            f.render,
            dims(f.depth),
            dims(f.vectors),
            dims(f.picture),
            dims(f.output),
        ) {
            return Err(format!("the frame is not given to the context: {why}"));
        }
        let frame = self.next.fetch_add(1, Relaxed);
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let mut handle = self.handle;
        let configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: std::ptr::null(),
            generation_callback_context: std::ptr::null_mut(),
            enabled: true,
            allow_async: false,
            hudless: f.hudless.map_or(Resource::NONE, |t| ffx::resource(t, ffx::STATE_COMPUTE_READ)),
            flags: NO_SWAP_CHAIN,
            only_generated: false,
            rect,
            frame,
        };
        // SAFETY: a context the runtime made and a description that lives
        // until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        let prepare = Prepare {
            header: Header::new(match self.library {
                ffx::Library::Amd => ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2,
                // The first preparation's fields: the start of this one
                // (module comment).
                ffx::Library::Ditto => ffx::DISPATCH_FRAMEGENERATION_PREPARE,
            }),
            frame,
            flags: NO_SWAP_CHAIN,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            vectors_scale: f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
            frame_ms: f.frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            // As AMD's sample: the runtime's own unit.
            meters: 0.0,
            depth: ffx::resource(f.depth, ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(f.vectors, ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        // SAFETY: as above; an open list of ours and live textures.
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        let mut outputs = [Resource::NONE; 4];
        outputs[0] = ffx::resource(f.output, ffx::STATE_UNORDERED_ACCESS);
        let hdr = hdr(f.format);
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: 1,
            reset: f.reset,
            // scRGB's 1.0 is 80 nits: a range of 0 to 80 leaves its values
            // as they are in the runtime's linear colour.
            transfer: if hdr { TRANSFER_SCRGB } else { TRANSFER_SRGB },
            luminance: if hdr { [0.0, 80.0] } else { [0.0, 0.0] },
            rect,
            frame,
        };
        // SAFETY: as above.
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}

fn parse_version_tuple(name: &str) -> Vec<u32> {
    name.trim()
        .split('.')
        .map(|part| part.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().unwrap_or(0))
        .collect()
}

fn version_matches(requested: &str, offered: &str) -> bool {
    let req = requested.trim();
    let off = offered.trim();
    if req.is_empty() {
        return false;
    }
    off.eq_ignore_ascii_case(req)
        || (off.len() > req.len()
            && off.get(..req.len()).is_some_and(|p| p.eq_ignore_ascii_case(req))
            && off.as_bytes().get(req.len()) == Some(&b'.'))
}

/// Resolves `LARP_FSR_FG_VERSION` against AMD's offered frame-generation providers.
fn resolve_fg_version_override(
    library: ffx::Library,
    requested: Option<&str>,
    offered: &[(u64, String)],
) -> Option<(u64, String)> {
    if library != ffx::Library::Amd {
        return None;
    }
    let req = requested.map(str::trim).filter(|s| !s.is_empty())?;
    let best = offered
        .iter()
        .filter(|(_, name)| version_matches(req, name))
        .max_by(|(_, a), (_, b)| parse_version_tuple(a).cmp(&parse_version_tuple(b)))
        .cloned();
    if let Some((id, name)) = best {
        tracing::info!(requested = req, selected = %name, id, "FSR frame generation: LARP_FSR_FG_VERSION selected provider");
        Some((id, name))
    } else {
        static SAID: std::sync::Once = std::sync::Once::new();
        let names: Vec<&str> = offered.iter().map(|(_, n)| n.as_str()).collect();
        SAID.call_once(|| {
            tracing::warn!(requested = req, ?names, "FSR frame generation: LARP_FSR_FG_VERSION matched no offered provider; using default");
        });
        None
    }
}

/// Attempts `create_once` using the pinned version (if set) or runtime default,
/// and on AMD falls back through older offered providers (e.g. 4.0.2 -> 3.1.6)
/// if creation fails.
fn create_fg_context_with_fallback<T>(
    library: ffx::Library,
    pinned: Option<&(u64, String)>,
    offered: &[(u64, String)],
    mut create_once: impl FnMut(Option<u64>) -> Result<T, String>,
) -> Result<T, String> {
    if let Some((id, _)) = pinned {
        return create_once(Some(*id));
    }
    let first_err = match create_once(None) {
        Ok(v) => return Ok(v),
        Err(e) => e,
    };
    if library != ffx::Library::Amd || offered.len() <= 1 {
        return Err(first_err);
    }
    let mut fallbacks: Vec<(u64, String)> = offered.to_vec();
    fallbacks.sort_by(|(_, a), (_, b)| parse_version_tuple(b).cmp(&parse_version_tuple(a)));
    for (id, name) in fallbacks.into_iter().skip(1) {
        tracing::warn!(
            primary_error = %first_err,
            fallback = %name,
            "FSR frame generation: primary provider failed; retrying older FidelityFX FG provider"
        );
        if let Ok(v) = create_once(Some(id)) {
            return Ok(v);
        }
    }
    Err(first_err)
}

#[cfg(test)]
mod tests {
    use super::{create_fg_context_with_fallback, resolve_fg_version_override, unfit_context, unfit_frame};
    use crate::ffx::Library;

    #[test]
    fn fsr_fg_version_override_and_fallback_work_for_amd() {
        let offered = vec![(1, "4.0.2".to_owned()), (2, "3.1.6".to_owned())];
        assert_eq!(resolve_fg_version_override(Library::Amd, Some("3.1"), &offered), Some((2, "3.1.6".to_owned())));
        assert_eq!(resolve_fg_version_override(Library::Ditto, Some("3.1"), &offered), None);
        let mut tried = Vec::new();
        let ok = create_fg_context_with_fallback(Library::Amd, None, &offered, |ov| {
            tried.push(ov);
            if ov == Some(2) { Ok("3.1.6") } else { Err("failed".to_owned()) }
        });
        assert_eq!(ok, Ok("3.1.6"));
        assert_eq!(tried, vec![None, Some(2)]);
    }

    #[test]
    fn a_context_is_asked_only_for_sizes_and_a_format_it_can_take() {
        assert_eq!(unfit_context([2560, 1440], [1712, 960], 10), None);
        assert_eq!(unfit_context([2560, 1440], [2560, 1440], 10), None);
        assert!(unfit_context([0, 1440], [1712, 960], 10).is_some());
        assert!(unfit_context([2560, 1440], [1712, 0], 10).is_some());
        assert!(unfit_context([1712, 960], [2560, 1440], 10).is_some());
        assert!(unfit_context([2560, 1440], [1712, 960], 0).is_some());
    }

    #[test]
    fn a_frame_is_given_only_as_the_context_was_made() {
        let (size, render) = ([2560, 1440], [1712, 960]);
        assert_eq!(unfit_frame(size, render, size, render, render, render, size, size), None);
        assert_eq!(unfit_frame(size, render, size, render, size, size, size, size), None);
        assert_eq!(unfit_frame(size, render, size, [1280, 720], render, render, size, size), None);
        assert!(unfit_frame(size, render, [3840, 2160], render, render, render, size, size).is_some());
        assert!(unfit_frame(size, render, size, render, render, render, [3840, 2160], size).is_some());
        assert!(unfit_frame(size, render, size, render, render, render, size, render).is_some());
        assert!(unfit_frame(size, render, size, [1968, 1104], size, size, size, size).is_some());
        assert!(unfit_frame(size, render, size, [0, 960], render, render, size, size).is_some());
        assert!(unfit_frame(size, render, size, render, [1280, 720], render, size, size).is_some());
        assert!(unfit_frame(size, render, size, render, render, [1712, 720], size, size).is_some());
    }
}
