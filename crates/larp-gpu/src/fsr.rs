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
    resources: [ffx::Resource; 7],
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

const OUTPUT: usize = 6;
/// The inputs the dispatch cannot do without: colour, depth, motion
/// vectors.
const REQUIRED: [usize; 3] = [0, 1, 2];
/// Optional reactive (4) and transparency & composition (5) masks.
const MASK_SLOTS: [usize; 2] = [4, 5];
const MAX_DIM: u32 = 16_384;

fn parse_masks_enabled(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn masks_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_masks_enabled(std::env::var("LARP_FSR_MASKS").ok().as_deref());
        if !on {
            tracing::info!("FSR: title reactive and transparency masks disabled (LARP_FSR_MASKS=0)");
        }
        on
    })
}

fn valid_dims(render: [u32; 2], upscale: [u32; 2]) -> bool {
    !render.contains(&0)
        && !upscale.contains(&0)
        && render[0] <= MAX_DIM
        && render[1] <= MAX_DIM
        && upscale[0] <= MAX_DIM
        && upscale[1] <= MAX_DIM
}

/// `FFX_UPSCALE_ENABLE_*` create flags for sharpening and frame generation.
const HIGH_DYNAMIC_RANGE: u32 = 1 << 0;
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;

/// The runtime's answer, at the first ask.
static PREPARED: OnceLock<Result<String, String>> = OnceLock::new();

/// Makes the runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// FSR is not used.
pub fn prepare() -> Result<String, String> {
    PREPARED
        .get_or_init(|| {
            let line = ffx::prepare()?;
            if ffx::versions(ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            Ok(line)
        })
        .clone()
}

/// FSR can answer: [`prepare`] found the runtime and an upscaler.
pub fn ready() -> bool {
    PREPARED.get().is_some_and(Result::is_ok)
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: Mutex<Option<String>> = Mutex::new(None);

/// The FSR version that answers: the one the last context made runs, else
/// the newest the runtime offers (the one it picks).
pub fn version() -> Option<String> {
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| if ready() { ffx::versions(ffx::CREATE_UPSCALE).into_iter().next().map(|v| v.1) } else { None })
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<Upscaler>,
}

// Only a successful dispatch can consume a pending reset. Keep it per
// context and order it with dispatch under the existing runtime lock.
struct Upscaler {
    handle: ffx::Context,
    gap: bool,
    last_us: u64,
}

impl Upscaler {
    fn record(&mut self, requested: bool, dispatch: impl FnOnce(&mut ffx::Context, bool) -> u32) -> (u32, bool) {
        self.record_at(requested, crate::host::now_us(), dispatch)
    }

    fn record_at(
        &mut self,
        requested: bool,
        now_us: u64,
        dispatch: impl FnOnce(&mut ffx::Context, bool) -> u32,
    ) -> (u32, bool) {
        let gap_reset = self.last_us != 0 && now_us.saturating_sub(self.last_us) > crate::dlss::MAX_HISTORY_GAP_US;
        let reset = requested || self.gap || gap_reset;
        let result = dispatch(&mut self.handle, reset);
        if result == ffx::OK {
            self.gap = false;
            self.last_us = now_us;
        } else {
            self.gap = true;
            self.last_us = 0;
        }
        (result, reset)
    }
}

impl Runtime {
    fn missed(&self) {
        let mut ctx = self.context.lock().unwrap_or_else(|e| e.into_inner());
        ctx.gap = true;
        ctx.last_us = 0;
    }
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api() else { return };
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a context the runtime made, used by nothing still to run.
        let result = unsafe { (api.destroy)(&mut context.handle, std::ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(result, "FSR: a context could not be destroyed");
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
    tracing::warn!(kind, "FSR: the runtime says: {}", text.trim_end());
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

/// `ffxOverrideVersion`.
#[repr(C)]
struct OverrideVersion {
    header: Header,
    id: u64,
}

/// Default FSR upscaler major version by GPU: FSR 4 on RX 9000 (RDNA 4),
/// FSR 3.1 on older AMD cards (RDNA 2/3, where FidelityFX's 4.1.2 provider
/// causes grainy shadows and dark patches), and the newest offered elsewhere.
pub(crate) fn default_major(is_amd: bool, is_rdna4: bool) -> Option<u32> {
    if is_rdna4 {
        Some(4)
    } else if is_amd {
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

fn pinned_version() -> Option<(u64, String)> {
    let env_val = std::env::var("LARP_FSR_VERSION").ok();
    let asked = parse_asked_major(env_val.as_deref());
    let major = asked.or_else(crate::vendor::default_fsr_major)?;
    let offered = ffx::versions(ffx::CREATE_UPSCALE);
    let found = pick_version(&offered, major);
    match &found {
        Some((_, name)) => tracing::info!(
            version = %name,
            by = if asked.is_some() { "LARP_FSR_VERSION" } else { "the card's default" },
            "FSR: upscaler version picked"
        ),
        None => tracing::warn!(
            major,
            offered = ?offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
            "FSR: runtime offers no matching upscaler version; taking newest"
        ),
    }
    found
}

fn create_with_fallback<H: Copy>(
    pinned: Option<u64>,
    is_null: impl Fn(H) -> bool,
    mut attempt: impl FnMut(Option<u64>) -> (u32, H),
    mut destroy: impl FnMut(H),
    on_fallback: impl FnOnce(u32),
) -> (u32, H) {
    let (result, handle) = attempt(pinned);
    if pinned.is_some() && (result != ffx::OK || is_null(handle)) {
        if !is_null(handle) {
            destroy(handle);
        }
        on_fallback(result);
        return attempt(None);
    }
    (result, handle)
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing.
pub(crate) fn create(desc: *const u8) -> (Context, u32) {
    let _zone = larp_tracy::zone!("upscaler: FSR context");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "FSR: the title's upscaler context was not made: {why}; its dispatches record nothing and the output keeps \
             what it had"
        );
        (Context { runtime: None }, if result == ffx::OK { ffx::ERROR } else { result })
    };
    let Some(api) = ffx::api() else { return refused("no FidelityFX runtime", ffx::ERROR) };
    if ffx::device_removed() {
        return refused("the host device is removed", ffx::ERROR);
    }
    if ffx::backend().is_none() {
        return refused("no host device", ffx::ERROR);
    }
    let version = title_version(desc);
    let pinned = pinned_version();
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the FSR context is made");
    let (result, mut context) = create_with_fallback(
        pinned.as_ref().map(|(id, _)| *id),
        |h: ffx::Context| h.is_null(),
        |pin| {
            let Some(mut backend) = ffx::backend() else {
                return (ffx::ERROR, std::ptr::null_mut());
            };
            let mut version_desc =
                UpscaleVersion { header: Header::new(ffx::CREATE_UPSCALE_VERSION), version: version.unwrap_or(0) };
            let mut override_desc = OverrideVersion { header: Header::new(ffx::OVERRIDE_VERSION), id: pin.unwrap_or(0) };
            if version.is_some() {
                if pin.is_some() {
                    version_desc.header.next = &mut override_desc.header;
                }
                backend.header.next = &mut version_desc.header;
            } else if pin.is_some() {
                backend.header.next = &mut override_desc.header;
            }
            let mut create = CreateUpscale {
                header: Header { kind: ffx::CREATE_UPSCALE, next: &mut backend.header },
                flags: title.flags,
                max_render: title.max_render,
                max_upscale: title.max_upscale,
                message: Some(message as Message),
            };
            let mut handle: ffx::Context = std::ptr::null_mut();
            // SAFETY: the runtime's call with a chain of our descriptions, alive
            // for the call.
            let res = unsafe { (api.create)(&mut handle, &mut create.header, std::ptr::null()) };
            (res, handle)
        },
        |mut handle| {
            // SAFETY: non-null partial handle returned from a failed `api.create`.
            unsafe { (api.destroy)(&mut handle, std::ptr::null()) };
        },
        |err| {
            tracing::warn!(
                result = err,
                version = pinned.as_ref().map_or("?", |(_, name)| name.as_str()),
                "FSR: pinned upscaler version was refused; retrying with runtime default"
            );
        },
    );
    memory("right after the FSR context is made");
    if result != ffx::OK || context.is_null() {
        if !context.is_null() {
            // SAFETY: non-null handle returned alongside non-OK status.
            unsafe { (api.destroy)(&mut context, std::ptr::null()) };
        }
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    let running = ffx::provider(&mut context);
    tracing::info!(
        flags = format_args!("{:#x}", title.flags),
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        runs = running.as_deref().unwrap_or("?"),
        "FSR: the title's upscaler context made"
    );
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = running;
    let upscaler = Upscaler { handle: context, gap: false, last_us: 0 };
    (Context { runtime: Some(Arc::new(Runtime { context: Mutex::new(upscaler) })) }, ffx::OK)
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api()?;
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
    Some(unsafe { (api.query)(&mut context.handle, copy.as_mut_ptr().cast()) })
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "FSR: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

// Resolving a mask can record an alias copy from another input. Complete
// every copy in the original layouts before moving any resource for FSR.
// Placed format-alias copies rest in `D3D12_BARRIER_LAYOUT_COMMON`: never
// transition them with the producer's title layout; report `STATE_COMMON`
// to FidelityFX instead (matching `dlss::reactive_input`).
fn with_dispatch_resources<T, R>(
    keys: [usize; 7],
    original: [u32; 7],
    placed_alias: [bool; 7],
    resolve: impl FnMut(usize) -> Option<T>,
    tracked: impl Fn(usize) -> bool,
    mut transition: impl FnMut(usize, u32, u32),
    record: impl FnOnce([Option<T>; 7], [u32; 7]) -> R,
) -> R {
    let host: [_; 7] = std::array::from_fn(resolve);
    let mut stated = original;
    let mut moved: Vec<(usize, u32, u32)> = Vec::new();
    for i in 0..7 {
        if host[i].is_none() {
            continue;
        }
        if i != OUTPUT && placed_alias[i] {
            stated[i] = ffx::STATE_COMMON;
            continue;
        }
        let need = if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
        if original[i] & need != 0 || !tracked(i) {
            continue;
        }
        let to = ffx::legacy_state(need);
        if keys[i] != 0 && moved.iter().any(|&(prev, _, prev_to)| keys[prev] == keys[i] && prev_to == to) {
            stated[i] = need;
            continue;
        }
        let Some(from) = ffx::texture_legacy_state(original[i]) else {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    slot = i,
                    state = format_args!("{:#x}", original[i]),
                    "FSR: skipping transition for resource with unsupported FidelityFX state (said once)"
                );
            }
            continue;
        };
        transition(i, from, to);
        moved.push((i, from, to));
        stated[i] = need;
    }
    let result = record(host, stated);
    // Restore exactly the layouts we changed, even for a skipped or failed dispatch.
    for &(i, from, to) in moved.iter().rev() {
        transition(i, to, from);
    }
    result
}

// Keep FSR's native RCAS for existing profiles and as a fallback if NIS
// cannot prepare its output. Never sharpen twice or redirect a disabled pass.
fn fsr_sharpening<T>(mode: crate::sharpen::Mode, strength: f32, prepare: impl FnOnce() -> Option<T>) -> (f32, Option<T>) {
    if mode == crate::sharpen::Mode::Nis && strength > 0.0 && let Some(target) = prepare() {
        return (0.0, Some(target));
    }
    (strength, None)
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
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        // A refused context can still receive dispatches. Resolve the list
        // first so its miss is attached to the correct deferred recording.
        // Match frame generation's device-loss guard. Keep the miss on this
        // list and skip resource transitions as well as the SDK dispatch.
        let api = ffx::api().filter(|_| !ffx::device_removed());
        let (Some(api), Some(runtime)) = (api, ctx.runtime.as_ref()) else {
            if let Some(runtime) = &ctx.runtime {
                runtime.missed();
            }
            SKIPPED.fetch_add(1, Relaxed);
            crate::dlssfg::missed_upscale(Some(title_list));
            return;
        };
        let use_masks = masks_enabled();
        let named: [This; 7] = std::array::from_fn(|i| {
            if !use_masks && MASK_SLOTS.contains(&i) {
                std::ptr::null_mut()
            } else {
                title.resources[i].resource as This
            }
        });
        let placed_alias: [bool; 7] = std::array::from_fn(|i| {
            i != OUTPUT && !named[i].is_null() && crate::resource::alias_of(named[i]).is_some()
        });
        if !valid_dims(title.render, title.upscale) {
            runtime.missed();
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    render = format_args!("{}x{}", title.render[0], title.render[1]),
                    upscale = format_args!("{}x{}", title.upscale[0], title.upscale[1]),
                    "FSR: a dispatch asked out-of-range dimensions; nothing recorded (said once; counted)"
                );
            }
            crate::dlssfg::missed_upscale(Some(title_list));
            return;
        }
        let result = with_dispatch_resources(
            named.map(|r| r as usize),
            title.resources.map(|r| r.state),
            placed_alias,
            |i| match i {
                OUTPUT => crate::dlss::output_resource(list, named[i]),
                _ => crate::dlss::input_resource(list, named[i]),
            },
            |i| !named[i].is_null() && crate::resource::host_side(named[i]).is_some(),
            |i, from, to| crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to),
            |host, stated| {
                let missing: Vec<usize> = REQUIRED.into_iter().chain([OUTPUT]).filter(|&i| host[i].is_none()).collect();
                if missing.is_empty() {
                    let mut d = title;
                    d.header.next = std::ptr::null_mut();
                    d.command_list = list.list.as_raw();
                    d.pre_exposure = crate::dlss::sanitize_pre_exposure(d.pre_exposure);
                    for (i, resource) in d.resources.iter_mut().enumerate() {
                        *resource = match host[i] {
                            Some(h) => ffx::resource(h, stated[i]),
                            None => ffx::Resource::NONE,
                        };
                    }
                    static HEARTBEAT: AtomicBool = AtomicBool::new(false);
                    if !HEARTBEAT.swap(true, Relaxed) {
                        tracing::info!(
                            depth_usage = format_args!("{:#x}", d.resources[1].description.usage),
                            masks_enabled = use_masks,
                            reactive = host[4].is_some(),
                            reactive_alias = placed_alias[4],
                            reactive_state = format_args!("{:#x}", stated[4]),
                            transparency = host[5].is_some(),
                            transparency_alias = placed_alias[5],
                            transparency_state = format_args!("{:#x}", stated[5]),
                            "FSR: first dispatch prepared with depth usage and alias-safe mask handling"
                        );
                    }
                    let output = d.resources[OUTPUT].resource;
                    let hdr = ctx_flags & HIGH_DYNAMIC_RANGE != 0;
                    let mode = crate::sharpen::mode();
                    let strength = crate::sharpen::strength();
                    let (sharpness, external) = fsr_sharpening(mode, strength, || {
                        crate::sharpen::prepare_target(output, hdr, strength, mode)
                    });
                    if let Some((src, _, _)) = &external {
                        // Keep even a failed SDK dispatch's scratch alive until retirement.
                        list.keep(src);
                        d.resources[OUTPUT] = ffx::resource(src, ffx::STATE_UNORDERED_ACCESS);
                    }
                    d.sharpen = u8::from(sharpness > 0.0);
                    d.sharpness = sharpness;
                    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
                    let result = context.record(title.reset != 0, |handle, reset| {
                        d.reset = u8::from(reset);
                        // SAFETY: the runtime's context, an open host list and live host resources.
                        unsafe { (api.dispatch)(handle, &d.header) }
                    });
                    drop(context);
                    // Write the real UAV before with_dispatch_resources restores its layout.
                    if result.0 == ffx::OK && let Some((src, strength, mode)) = external {
                        crate::sharpen::record_from(list, state, &src, output, hdr, strength, mode);
                    }
                    if result.0 == ffx::OK && crate::coarse::enabled() {
                        if crate::coarse::make_map(list, host[OUTPUT], title.render) {
                            state.after_foreign(list);
                        }
                    }
                    Some(result)
                } else {
                    runtime.missed();
                    SKIPPED.fetch_add(1, Relaxed);
                    static SAID: AtomicBool = AtomicBool::new(false);
                    if !SAID.swap(true, Relaxed) {
                        tracing::warn!(
                            missing = ?missing,
                            "FSR: a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                             motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                        );
                    }
                    None
                }
            },
        );
        let Some((result, reset)) = result else {
            crate::dlssfg::missed_upscale(Some(title_list));
            return;
        };
        // The runtime left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            crate::dlssfg::missed_upscale(Some(title_list));
            once_failed("dispatching", result);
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
                reset,
                planes: title.planes,
                fov: title.fov,
                depth_inverted: ctx_flags & DEPTH_INVERTED != 0,
                vectors_jittered: ctx_flags & MV_JITTERED != 0,
                vectors_at_output: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
            },
        );
    });
    if !ran {
        if let Some(runtime) = &ctx.runtime {
            runtime.missed();
        }
        crate::dlssfg::missed_upscale(None);
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FSR {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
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
mod history_tests;

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use ffx::{STATE_COMPUTE_READ as READ, STATE_UNORDERED_ACCESS as UAV};
    use std::cell::RefCell;

    #[test]
    fn fsr_sharpening_redirects_only_ready_nis_and_never_double_sharpens() {
        use crate::sharpen::Mode;
        for mode in [Mode::Rcas, Mode::Cas] {
            assert_eq!(fsr_sharpening(mode, 0.5, || panic!()), (0.5, None::<()>));
        }
        assert_eq!(fsr_sharpening(Mode::Nis, 0.0, || panic!()), (0.0, None::<()>));
        assert_eq!(fsr_sharpening(Mode::Nis, 0.5, || None::<()>), (0.5, None));
        assert_eq!(fsr_sharpening(Mode::Nis, 0.5, || Some(())), (0.0, Some(())));
    }

    #[test]
    fn both_mask_alias_copies_precede_transitions_and_failure_restores_in_reverse() {
        let events = RefCell::new(Vec::new());
        let result = with_dispatch_resources(
            [1, 2, 3, 4, 5, 6, 7],
            [UAV, READ, READ, READ, UAV, UAV, READ],
            [false; 7],
            |i| {
                // Both mask views depend on the original colour layout.
                if matches!(i, 4 | 5) {
                    assert!(events.borrow().is_empty());
                }
                Some(i)
            },
            |_| true,
            |i, from, to| events.borrow_mut().push((i, from, to)),
            |host, stated| {
                assert_eq!(host, std::array::from_fn(Some));
                assert_eq!(stated, [READ, READ, READ, READ, READ, READ, UAV]);
                assert_eq!(events.borrow().len(), 4);
                ffx::ERROR
            },
        );
        assert_eq!(result, ffx::ERROR);
        let (read, uav) = (ffx::legacy_state(READ), ffx::legacy_state(UAV));
        assert_eq!(*events.borrow(), [
            (0, uav, read), (4, uav, read), (5, uav, read), (6, read, uav),
            (6, uav, read), (5, read, uav), (4, read, uav), (0, read, uav),
        ]);
    }

    #[test]
    fn unresolved_optional_inputs_and_untracked_resources_are_never_moved() {
        let mut moved = Vec::new();
        let result = with_dispatch_resources(
            [1, 2, 3, 4, 5, 6, 7],
            [READ, READ, READ, UAV, UAV, UAV, UAV],
            [false; 7],
            |i| (!matches!(i, 3 | 5)).then_some(i),
            |i| i != 4,
            |i, _, _| moved.push(i),
            |host, stated| {
                assert_eq!(&host[3..6], &[None, Some(4), None]);
                assert_eq!(&stated[3..6], &[UAV; 3]);
                ffx::OK
            },
        );
        assert_eq!(result, ffx::OK);
        assert!(moved.is_empty());
    }

    #[test]
    fn placed_alias_inputs_stay_in_common_and_shared_or_invalid_states_are_handled_safely() {
        let mut events = Vec::new();
        let result = with_dispatch_resources(
            [10, 20, 30, 40, 50, 50, 60],
            [UAV, READ, READ, (1 << 8) | UAV, UAV, UAV, READ],
            [true, false, false, false, false, false, false],
            Some,
            |_| true,
            |i, from, to| events.push((i, from, to)),
            |_, stated| {
                assert_eq!(stated[0], ffx::STATE_COMMON);
                assert_eq!(stated[3], (1 << 8) | UAV);
                assert_eq!(stated[4], READ);
                assert_eq!(stated[5], READ);
                assert_eq!(stated[6], UAV);
                ffx::OK
            },
        );
        assert_eq!(result, ffx::OK);
        let (read, uav) = (ffx::legacy_state(READ), ffx::legacy_state(UAV));
        assert_eq!(events, [(4, uav, read), (6, read, uav), (6, uav, read), (4, read, uav)]);
    }

    #[test]
    fn masks_switch_dims_guard_and_pinned_fallback_behave_cleanly() {
        assert!(parse_masks_enabled(None));
        assert!(parse_masks_enabled(Some("1")));
        assert!(!parse_masks_enabled(Some("0")));
        assert!(!parse_masks_enabled(Some(" off ")));
        assert!(!parse_masks_enabled(Some("FALSE")));
        assert!(!parse_masks_enabled(Some("no")));

        assert!(valid_dims([2288, 960], [3440, 1440]));
        assert!(!valid_dims([0, 960], [3440, 1440]));
        assert!(!valid_dims([2288, 960], [3440, 0]));
        assert!(!valid_dims([16_385, 960], [3440, 1440]));

        let mut destroyed = Vec::new();
        let mut fallback_err = None;
        let mut calls = Vec::new();
        let (res, handle) = create_with_fallback(
            Some(42),
            |h: usize| h == 0,
            |pin| {
                calls.push(pin);
                if pin.is_some() { (ffx::ERROR, 99) } else { (ffx::OK, 7) }
            },
            |h| destroyed.push(h),
            |err| fallback_err = Some(err),
        );
        assert_eq!((res, handle), (ffx::OK, 7));
        assert_eq!(calls, [Some(42), None]);
        assert_eq!(destroyed, [99]);
        assert_eq!(fallback_err, Some(ffx::ERROR));
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn picks_newest_matching_major_and_defaults_by_gpu() {
        let offered = vec![
            (1, "4.1.2".to_owned()),
            (2, "3.1.6".to_owned()),
            (3, "2.3.4".to_owned()),
            (4, "3.1.10".to_owned()),
        ];
        assert_eq!(pick_version(&offered, 4).map(|v| v.1).as_deref(), Some("4.1.2"));
        assert_eq!(pick_version(&offered, 3).map(|v| v.1).as_deref(), Some("3.1.10"));
        assert_eq!(pick_version(&offered[1..3], 4), None);
        assert_eq!(pick_version(&[(3, "2.3.4".to_owned())], 3), None);
        assert_eq!(default_major(true, true), Some(4));
        assert_eq!(default_major(true, false), Some(3));
        assert_eq!(default_major(false, false), None);
        assert_eq!(parse_asked_major(Some("3.1")), Some(3));
        assert_eq!(parse_asked_major(Some("fsr4")), Some(4));
        assert_eq!(parse_asked_major(Some("auto")), None);
        assert_eq!(parse_asked_major(None), None);
    }
}
