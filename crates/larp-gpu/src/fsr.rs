//! AMD FSR in place of the title's FidelityFX upscaler: the second answer
//! of [`crate::dlss`], whose four entry points pass a context made for FSR
//! here. The title's descriptions are FidelityFX's public API, the same
//! structures AMD's PC runtime takes ([`crate::ffx`]), so FSR is the title's
//! own calls passed on with what names the console replaced by the host's:
//! the backend description, the command list and the resources.
//!
//! The runtime picks the newest upscaler the card has (FSR 4 on the AMD
//! cards that have it, else FSR 3.1); [`version`] says which.
//!
//! The third answer of [`crate::dlss`], DittoSR, is the same path on its
//! own runtime ([`ffx::Library::Ditto`]): a context remembers the runtime
//! that made it, and its queries and dispatches go to that one.
//!
//! AMD's documents ask that every input be readable by a compute shader
//! when the dispatch is recorded, and the output writable
//! (`super-resolution-upscaler.md`, "Input resources"). A title texture's
//! host texture is driven by enhanced barriers alone (`crate::barriers`),
//! and is in the layout the title's barriers leave it in: the state the
//! title states in the description. So each resource is stated as the
//! title states it where that holds the read or unordered access the
//! runtime needs; one stated without (the title's reactive and
//! transparency masks, left as its mask pass wrote them,
//! `gctx_ffx_dispatch_pass_q`) is moved for the
//! dispatch and back by a transition of the title's kind
//! ([`crate::barriers::title_transition`]). Not known, the SDK having no
//! backend source: whether the runtime records barriers of its own on what
//! it is handed.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

/// `ffxCreateContextDescUpscaleVersion`: the version of the headers the
/// descriptions' layout is from.
#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

/// `ffxApiMessage`.
type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

/// `ffxDispatchDescUpscale` (its booleans as bytes, as the title writes
/// them).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; RESOURCE_COUNT],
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
    assert!(std::mem::size_of::<ffx::Resource>() == 0x30);
    assert!(std::mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const RESOURCE_COUNT: usize = 7;
const OUTPUT: usize = 6;
/// Colour, depth, motion vectors and output must all have host resources.
const REQUIRED: [usize; 4] = [0, 1, 2, OUTPUT];

fn missing_slots<'a, T>(
    host: &[Option<T>; RESOURCE_COUNT],
    slots: &'a mut [usize; REQUIRED.len()],
) -> &'a [usize] {
    let mut count = 0;
    for i in REQUIRED {
        if host[i].is_none() {
            slots[count] = i;
            count += 1;
        }
    }
    &slots[..count]
}

fn dims(texture: &ID3D12Resource) -> [u32; 2] {
    // SAFETY: a live D3D12 resource.
    let desc = unsafe { texture.GetDesc() };
    [u32::try_from(desc.Width).unwrap_or(u32::MAX), desc.Height]
}

/// Rejects zero sizes or `max_render > max_upscale` before calling into the
/// FidelityFX upscaler DLL (prevents AMD FFX access violations / device loss).
fn unfit_context(max_render: [u32; 2], max_upscale: [u32; 2]) -> Option<String> {
    let [rw, rh] = max_render;
    let [uw, uh] = max_upscale;
    if rw == 0 || rh == 0 || uw == 0 || uh == 0 {
        return Some(format!("zero size (max_render {rw}x{rh}, max_upscale {uw}x{uh})"));
    }
    if rw > uw || rh > uh {
        return Some(format!("max_render {rw}x{rh} exceeds max_upscale {uw}x{uh}"));
    }
    None
}

/// Rejects per-frame dispatches whose render/upscale dimensions exceed the
/// created FidelityFX context or backing D3D12 texture bounds (especially
/// critical during live `upscaler_mode` transitions such as Balanced -> Native).
#[allow(clippy::too_many_arguments)]
fn unfit_dispatch(
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    color: [u32; 2],
    depth: [u32; 2],
    vectors: [u32; 2],
    output: [u32; 2],
) -> Option<String> {
    let fits = |inner: [u32; 2], outer: [u32; 2]| inner[0] <= outer[0] && inner[1] <= outer[1];
    if render[0] == 0 || render[1] == 0 || upscale[0] == 0 || upscale[1] == 0 {
        return Some(format!(
            "zero dispatch size (render {}x{}, upscale {}x{})",
            render[0], render[1], upscale[0], upscale[1]
        ));
    }
    if !fits(render, max_render) || !fits(upscale, max_upscale) || !fits(render, upscale) {
        return Some(format!(
            "dispatch {}x{} -> {}x{} exceeds context bounds {}x{} -> {}x{}",
            render[0], render[1], upscale[0], upscale[1],
            max_render[0], max_render[1], max_upscale[0], max_upscale[1]
        ));
    }
    if !fits(render, color) || !fits(render, depth) || !fits(render, vectors) || !fits(upscale, output) {
        return Some(format!(
            "dispatch {}x{} -> {}x{} exceeds textures (color {}x{}, depth {}x{}, mv {}x{}, out {}x{})",
            render[0], render[1], upscale[0], upscale[1],
            color[0], color[1], depth[0], depth[1], vectors[0], vectors[1], output[0], output[1]
        ));
    }
    None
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

fn parse_version_tuple(name: &str) -> Vec<u32> {
    name.trim()
        .split('.')
        .map(|part| part.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse::<u32>().unwrap_or(0))
        .collect()
}

/// Resolves `LARP_FSR_VERSION` against AMD's offered upscaler providers.
fn resolve_upscaler_override(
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
    if best.is_none() {
        static SAID: std::sync::Once = std::sync::Once::new();
        let names: Vec<&str> = offered.iter().map(|(_, name)| name.as_str()).collect();
        SAID.call_once(|| {
            tracing::warn!(
                requested = req,
                ?names,
                "FSR: LARP_FSR_VERSION names no version the runtime offers; its own pick is made (said once)"
            );
        });
    }
    best
}

/// Attempts `create_once` using the pinned version (if set) or the runtime's
/// default pick, and on AMD automatically falls back through older offered
/// providers (e.g. FSR 4.1.2 -> 3.1.6) if creation fails.
fn create_upscaler_with_fallback<T>(
    library: ffx::Library,
    pinned: Option<&(u64, String)>,
    offered: &[(u64, String)],
    mut create_once: impl FnMut(Option<u64>) -> Result<T, u32>,
) -> Result<(T, bool), u32> {
    if let Some((id, name)) = pinned {
        tracing::info!(selected = %name, id = format_args!("{id:#x}"), "FSR: overriding upscaler version (LARP_FSR_VERSION)");
        return create_once(Some(*id)).map(|v| (v, false));
    }
    let first_err = match create_once(None) {
        Ok(v) => return Ok((v, false)),
        Err(e) => e,
    };
    if library != ffx::Library::Amd || offered.len() <= 1 {
        return Err(first_err);
    }
    // Sort offered providers newest-first and skip index 0 (the default that just failed).
    let mut fallbacks: Vec<(u64, String)> = offered.to_vec();
    fallbacks.sort_by(|(_, a), (_, b)| parse_version_tuple(b).cmp(&parse_version_tuple(a)));
    for (id, name) in fallbacks.into_iter().skip(1) {
        tracing::warn!(
            primary_result = first_err,
            fallback = %name,
            id = format_args!("{id:#x}"),
            "FSR: primary upscaler provider refused context; retrying with older FidelityFX provider"
        );
        if let Ok(v) = create_once(Some(id)) {
            return Ok((v, true));
        }
    }
    Err(first_err)
}

/// `FFX_UPSCALE_ENABLE_*` create flags the frame generation is told.
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;

/// FSR's optional automatic exposure adjustment.
const AUTO_EXPOSURE: u32 = 1 << 5;

static WITHOUT_AUTO_EXPOSURE: OnceLock<bool> = OnceLock::new();
static PRE_EXPOSURE: OnceLock<Option<f32>> = OnceLock::new();

fn parse_without_auto_exposure(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn without_auto_exposure() -> bool {
    *WITHOUT_AUTO_EXPOSURE.get_or_init(|| {
        parse_without_auto_exposure(std::env::var("LARP_FSR_AUTO_EXPOSURE").ok().as_deref())
    })
}

fn parse_pre_exposure(value: Option<&str>) -> Option<f32> {
    value?
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn pre_exposure_override() -> Option<f32> {
    *PRE_EXPOSURE
        .get_or_init(|| parse_pre_exposure(std::env::var("LARP_FSR_PRE_EXPOSURE").ok().as_deref()))
}

/// Each runtime's answer ([`ffx::Library`]), at the first ask.
static PREPARED: [OnceLock<Result<String, String>>; 2] = [const { OnceLock::new() }; 2];

/// Makes a runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// it is not used.
pub fn prepare(library: ffx::Library) -> Result<String, String> {
    PREPARED[library as usize]
        .get_or_init(|| {
            let line = ffx::prepare(library)?;
            if ffx::versions(library, ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            Ok(line)
        })
        .clone()
}

/// The runtime can answer: [`prepare`] found it and an upscaler.
pub fn ready(library: ffx::Library) -> bool {
    PREPARED[library as usize].get().is_some_and(Result::is_ok)
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: [Mutex<Option<String>>; 2] = [const { Mutex::new(None) }; 2];

/// The version that answers: the one the last context made runs, else the
/// newest the runtime offers (the one it picks).
pub fn version(library: ffx::Library) -> Option<String> {
    let running = RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| {
        if ready(library) { ffx::versions(library, ffx::CREATE_UPSCALE).into_iter().next().map(|v| v.1) } else { None }
    })
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// The runtime that made it.
    library: ffx::Library,
    /// Context creation bounds, checked before every dispatch.
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<ffx::Context>,
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api(self.library) else { return };
        if ffx::device_removed() {
            DESTROYED.fetch_add(1, Relaxed);
            return;
        }
        let _lifecycle = ffx::lifecycle_lock();
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a context the runtime made, used by nothing still to run.
        let result = unsafe { (api.destroy)(context, std::ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(result, upscaler = self.library.name(), "upscaler: a FidelityFX context could not be destroyed");
        }
        DESTROYED.fetch_add(1, Relaxed);
    }
}

/// The FSR side of a context the title made: the runtime's, if it made one.
pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
}

/// Since the start: contexts made and destroyed, and refused.
static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: dispatches recorded, failed, and with nothing
/// recorded (no host list, resource or context).
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The runtime's messages, the first 50.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut len = 0;
    // SAFETY: the runtime passes a terminated string, valid for the call.
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters, read above.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(kind, "upscaler: the FidelityFX runtime says: {}", text.trim_end());
}

/// The version description in the chain of the title's creation, if it has
/// one.
fn title_version(desc: *const u8) -> Option<u32> {
    // SAFETY: the title's description, its header first.
    let mut next = unsafe { desc.cast::<Header>().read_unaligned() }.next;
    // (The title chains two: its console backend's and the version.)
    for _ in 0..8 {
        if next.is_null() {
            return None;
        }
        // SAFETY: a description of the title's chain.
        let header = unsafe { next.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            // SAFETY: `ffxCreateContextDescUpscaleVersion`.
            return Some(unsafe { next.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        next = header.next;
    }
    None
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing.
pub(crate) fn create(library: ffx::Library, desc: *const u8) -> (Context, u32) {
    let _zone = larp_tracy::zone!("upscaler: FidelityFX context");
    let name = library.name();
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "{name}: the title's upscaler context was not made: {why}; its dispatches record nothing and the output \
             keeps what it had"
        );
        (Context { runtime: None }, if result == ffx::OK { ffx::ERROR } else { result })
    };
    let Some(api) = ffx::api(library) else { return refused("no FidelityFX runtime", ffx::ERROR) };
    if ffx::device_removed() {
        return refused("the host device is removed", ffx::ERROR);
    }
    if let Some(why) = unfit_context(title.max_render, title.max_upscale) {
        return refused(&why, ffx::PARAMETER);
    }
    let Some(mut backend) = ffx::backend() else { return refused("no host device", ffx::ERROR) };
    let version = title_version(desc);
    let mut version_desc = UpscaleVersion { header: Header::new(ffx::CREATE_UPSCALE_VERSION), version: version.unwrap_or(0) };
    let mut create = CreateUpscale {
        header: Header { kind: ffx::CREATE_UPSCALE, next: &mut backend.header },
        flags: if library == ffx::Library::Amd && without_auto_exposure() {
            title.flags & !AUTO_EXPOSURE
        } else {
            title.flags
        },
        max_render: title.max_render,
        max_upscale: title.max_upscale,
        message: Some(message as Message),
    };
    let offered = if library == ffx::Library::Amd {
        ffx::versions(library, ffx::CREATE_UPSCALE)
    } else {
        Vec::new()
    };
    let requested = std::env::var("LARP_FSR_VERSION").ok();
    let pinned = resolve_upscaler_override(library, requested.as_deref(), &offered);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the upscaler's FidelityFX context is made");
    let (mut context, used_fallback) = {
        let _lifecycle = ffx::lifecycle_lock();
        let created = create_upscaler_with_fallback(library, pinned.as_ref(), &offered, |override_id| {
            let mut ov = override_id.map(|id| ffx::OverrideVersion {
                header: Header::new(ffx::OVERRIDE_VERSION),
                version: id,
            });
            if version.is_some() {
                version_desc.header.next = ov.as_mut().map_or(std::ptr::null_mut(), |o| &mut o.header);
                backend.header.next = &mut version_desc.header;
            } else {
                backend.header.next = ov.as_mut().map_or(std::ptr::null_mut(), |o| &mut o.header);
            }
            let mut ctx_handle: ffx::Context = std::ptr::null_mut();
            // SAFETY: the runtime's call with a chain of our descriptions, alive
            // for the call, serialized by `ffx::lifecycle_lock()`.
            let result = unsafe { (api.create)(&mut ctx_handle, &mut create.header, std::ptr::null()) };
            backend.header.next = std::ptr::null_mut();
            version_desc.header.next = std::ptr::null_mut();
            if result != ffx::OK || ctx_handle.is_null() {
                Err(if result == ffx::OK { ffx::ERROR } else { result })
            } else {
                Ok(ctx_handle)
            }
        });
        match created {
            Ok(pair) => pair,
            Err(result) => {
                memory("right after the upscaler's FidelityFX context is made");
                return refused("the runtime refused it", result);
            }
        }
    };
    memory("right after the upscaler's FidelityFX context is made");
    CREATED.fetch_add(1, Relaxed);
    let running = {
        let _lifecycle = ffx::lifecycle_lock();
        ffx::provider(library, &mut context)
    };
    tracing::info!(
        flags = format_args!("{:#x}", create.flags),
        title_flags = format_args!("{:#x}", title.flags),
        auto_exposure = create.flags & AUTO_EXPOSURE != 0,
        pre_exposure = if library == ffx::Library::Amd {
            pre_exposure_override()
        } else {
            None
        },
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        runs = running.as_deref().unwrap_or("?"),
        fallback = used_fallback,
        "{name}: the title's upscaler context made"
    );
    *RUNNING[library as usize].lock().unwrap_or_else(|e| e.into_inner()) = running;
    (
        Context {
            runtime: Some(Arc::new(Runtime {
                library,
                max_render: title.max_render,
                max_upscale: title.max_upscale,
                context: Mutex::new(context),
            })),
        },
        ffx::OK,
    )
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api(runtime.library)?;
    // SAFETY: the title's description, its header first.
    let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
    let size = match kind {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    // SAFETY: the title's description of `size` bytes, into ours of 40.
    unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
    copy[1] = 0;
    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the runtime's context and a description of the type it names.
    Some(unsafe { (api.query)(&mut *context, copy.as_mut_ptr().cast()) })
}

/// `FfxApiResourceState` bits as the legacy D3D12 states the runtime's
/// barriers give them (`ffxGetDX12StateFromResourceState`).
pub(crate) fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (ffx::STATE_UNORDERED_ACCESS, 0x8),
        (ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),   // pixel read
        (1 << 4, 0x800),  // copy source
        (1 << 5, 0x400),  // copy destination
        (1 << 6, 0x200),  // indirect argument
        (1 << 8, 0x4),    // render target
        (1 << 9, 0x10),   // depth attachment
        (1 << 0, 0),      // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "upscaler (FidelityFX): a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// What the card's time in a dispatch of `library`'s upscaler goes under
/// (`crate::cardzones`).
pub(crate) fn card_name(library: ffx::Library) -> &'static str {
    match library {
        ffx::Library::Amd => "layer: FSR upscaling",
        ffx::Library::Ditto => "layer: DittoSR upscaling",
    }
}

/// `ffxDispatch` on an FSR context: the title's description recorded by the
/// runtime into the title's host list where the dispatch stands, with the
/// host list and host resources in place of the title's (each described as
/// the host texture is, the runtime's views being made of it), and the
/// layer's sharpening ([`crate::sharpen`]; the title asks none).
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: FSR dispatch");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let Some(runtime) = ctx.runtime.clone() else {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };
    let Some(api) = ffx::api(runtime.library) else { return ffx::ERROR };
    if ffx::device_removed() {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    }
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        // Time the dispatch as its own zone in the `LARP_CARD_TIMES` sums.
        crate::cardzones::own(list, "layer: upscaler (FSR)");
        let named = title.resources.map(|r| r.resource as This);
        // Resolve aliased host resources BEFORE recording COMPUTE_READ/UAV transitions
        // so barriers always target the active host texture (vodka-rdna v1.4.1-pre.2).
        let host = std::array::from_fn(|i| match i {
            OUTPUT => crate::dlss::output_resource(list, named[i]),
            _ => crate::dlss::input_resource(list, named[i]),
        });
        // Each resource stated as the title states it, where that holds
        // the runtime's use; else moved for the dispatch (module comment).
        let needs = |i: usize| if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
        let mut transitions = [(0usize, 0u32, 0u32); RESOURCE_COUNT];
        let mut count = 0usize;
        for (i, &resource) in named.iter().enumerate() {
            if !resource.is_null()
                && host[i].is_some()
                && title.resources[i].state & needs(i) == 0
            {
                transitions[count] = (i, legacy_state(title.resources[i].state), legacy_state(needs(i)));
                count += 1;
            }
        }
        let moved = &transitions[..count];
        for &(i, from, to) in moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
        }
        let mut slots = [0usize; REQUIRED.len()];
        let missing = missing_slots(&host, &mut slots);
        let mut result = None;
        if missing.is_empty() {
            let color_dims = dims(host[0].expect("checked required slot 0"));
            let depth_dims = dims(host[1].expect("checked required slot 1"));
            let mv_dims = dims(host[2].expect("checked required slot 2"));
            let out_dims = dims(host[OUTPUT].expect("checked required output slot"));
            if let Some(why) = unfit_dispatch(
                runtime.max_render,
                runtime.max_upscale,
                title.render,
                title.upscale,
                color_dims,
                depth_dims,
                mv_dims,
                out_dims,
            ) {
                SKIPPED.fetch_add(1, Relaxed);
                static SAID_UNFIT: AtomicBool = AtomicBool::new(false);
                if !SAID_UNFIT.swap(true, Relaxed) {
                    tracing::warn!(
                        why = %why,
                        "upscaler (FidelityFX): skipped mismatched dispatch before DLL call to prevent crash (said once; counted)"
                    );
                }
            } else {
                let sharpness = crate::sharpen::strength();
                static GUARD_ACTIVE: std::sync::Once = std::sync::Once::new();
                GUARD_ACTIVE.call_once(|| {
                    tracing::info!(
                        render = format_args!("{}x{}", title.render[0], title.render[1]),
                        upscale = format_args!("{}x{}", title.upscale[0], title.upscale[1]),
                        sharpen = sharpness > 0.0,
                        sharpness,
                        "upscaler (FidelityFX): bounds-validated dispatch & lifecycle lock active (first)"
                    );
                });
                let mut d = title;
                d.header.next = std::ptr::null_mut();
                d.command_list = list.list.as_raw();
                for (i, resource) in d.resources.iter_mut().enumerate() {
                    let stated = if moved.iter().any(|m| m.0 == i) { needs(i) } else { title.resources[i].state };
                    *resource = match host[i] {
                        Some(h) => ffx::resource(h, stated),
                        None => ffx::Resource::NONE,
                    };
                }
                crate::cardzones::own(list, card_name(runtime.library));
                d.sharpen = u8::from(sharpness > 0.0);
                d.sharpness = sharpness;
                if runtime.library == ffx::Library::Amd {
                    if let Some(pre_exposure) = pre_exposure_override() {
                        d.pre_exposure = pre_exposure;
                    }
                }
                let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: the runtime's context, an open host list and live
                // host resources validated against `runtime.max_render/max_upscale`.
                result = Some(unsafe { (api.dispatch)(&mut *context, &d.header) });
            }
        } else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "upscaler (FidelityFX): a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
        }
        for &(i, from, to) in moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
        }
        let Some(result) = result else { return };
        // The runtime left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            once_failed("dispatching", result);
            crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
        // The frame's depth, motion vectors and camera, for the frame
        // generated at its present.
        crate::dlssfg::dispatched(
            list,
            title_list,
            &crate::dlssfg::Dispatched {
                depth: named[1],
                vectors: named[2],
                render: title.render,
                upscale: title.upscale,
                vectors_scale: title.vectors_scale,
                jitter: title.jitter,
                reset: title.reset != 0,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
                vectors_jittered: ctx_flags & MV_JITTERED != 0,
                vectors_at_output: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
            },
        );
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FidelityFX (FSR, DittoSR) {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}


#[cfg(test)]
mod tests {
    use super::{
        REQUIRED, RESOURCE_COUNT, create_upscaler_with_fallback, missing_slots, parse_pre_exposure,
        parse_without_auto_exposure, resolve_upscaler_override, unfit_context, unfit_dispatch,
    };
    use crate::ffx::Library;

    #[test]
    fn missing_slots_report_only_absent_required_resources_in_dispatch_order() {
        let mut slots = [0; REQUIRED.len()];
        for mask in 0u8..128 {
            let host: [_; RESOURCE_COUNT] = std::array::from_fn(|i| (mask & (1 << i) != 0).then_some(()));
            let expected: Vec<_> = [0, 1, 2, 6].into_iter().filter(|&i| host[i].is_none()).collect();
            assert_eq!(missing_slots(&host, &mut slots), expected, "presence mask {mask:#09b}");
        }
    }

    #[test]
    fn unfit_context_and_dispatch_guard_bounds_and_native_transitions() {
        // 1080p Native AA (1920x1072 -> 1920x1080) and 1440p Native AA (2560x1440 -> 2560x1440) pass.
        assert_eq!(unfit_context([1920, 1072], [1920, 1080]), None);
        assert_eq!(unfit_context([2560, 1440], [2560, 1440]), None);
        assert!(unfit_context([0, 1072], [1920, 1080]).is_some());
        assert!(unfit_context([1920, 1088], [1920, 1080]).is_some());

        // Valid Native dispatch fits context and backing textures.
        assert_eq!(
            unfit_dispatch(
                [1920, 1072], [1920, 1080],
                [1920, 1072], [1920, 1080],
                [1920, 1072], [1920, 1072], [1920, 1072], [1920, 1080],
            ),
            None
        );
        // Transitional frame where Native (1920x1072) hits an older Balanced (1120x624) context is blocked.
        assert!(
            unfit_dispatch(
                [1120, 624], [1920, 1080],
                [1920, 1072], [1920, 1080],
                [1920, 1072], [1920, 1072], [1920, 1072], [1920, 1080],
            )
            .is_some()
        );
        // Undersized depth/MV texture is blocked before FFX DLL call.
        assert!(
            unfit_dispatch(
                [1920, 1072], [1920, 1080],
                [1920, 1072], [1920, 1080],
                [1920, 1072], [1120, 624], [1920, 1072], [1920, 1080],
            )
            .is_some()
        );
    }

    #[test]
    fn amd_upscaler_override_and_provider_fallback_order() {
        let offered = vec![
            (100, "4.1.2".to_owned()),
            (200, "3.1.6".to_owned()),
            (300, "2.3.4".to_owned()),
        ];
        assert_eq!(resolve_upscaler_override(Library::Amd, Some("3.1"), &offered), Some((200, "3.1.6".to_owned())));
        assert_eq!(resolve_upscaler_override(Library::Ditto, Some("3.1"), &offered), None);
        assert_eq!(resolve_upscaler_override(Library::Amd, Some("9.9"), &offered), None);

        let mut tried = Vec::new();
        let res = create_upscaler_with_fallback(Library::Amd, None, &offered, |ov| {
            tried.push(ov);
            if ov == Some(200) { Ok("fsr3.1.6") } else { Err(1) }
        });
        assert_eq!(res, Ok(("fsr3.1.6", true)));
        assert_eq!(tried, vec![None, Some(200)]);
    }

    #[test]
    fn auto_exposure_override_only_disables_explicitly() {
        assert!(!parse_without_auto_exposure(None));
        assert!(!parse_without_auto_exposure(Some("1")));
        assert!(!parse_without_auto_exposure(Some("on")));
        assert!(!parse_without_auto_exposure(Some(" true ")));
        assert!(parse_without_auto_exposure(Some("0")));
        assert!(parse_without_auto_exposure(Some(" off ")));
        assert!(parse_without_auto_exposure(Some("FALSE")));
        assert!(parse_without_auto_exposure(Some("no")));
    }

    #[test]
    fn pre_exposure_override_accepts_only_positive_finite_floats() {
        assert_eq!(parse_pre_exposure(None), None);
        assert_eq!(parse_pre_exposure(Some("0.25")), Some(0.25));
        assert_eq!(parse_pre_exposure(Some(" 1.0 ")), Some(1.0));
        assert_eq!(parse_pre_exposure(Some("0")), None);
        assert_eq!(parse_pre_exposure(Some("-0.25")), None);
        assert_eq!(parse_pre_exposure(Some("NaN")), None);
        assert_eq!(parse_pre_exposure(Some("inf")), None);
        assert_eq!(parse_pre_exposure(Some("invalid")), None);
    }
}
