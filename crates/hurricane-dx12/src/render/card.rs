//! The card this renderer draws with (`docs/PC_RENDER.md`, "The card"): which one, what it has to be able to do, its device.
//!
//! A console has one chip, and the game was built for it. A PC has any card or several, so what the game takes for granted is asked here, once and
//! before anything is made: a card that is not enough is named together with all it lacks.
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR};

use super::{crash, driver_profile, sampler_places};
use crate::d3d::err;

#[path = "governor.rs"]
pub(super) mod governor;
#[path = "residency.rs"]
mod residency;

/// What this renderer cannot do without, as far as a device says it can.
#[derive(Clone, Copy, Debug, Default)]
struct Can {
    /// Shader models, 0x66 and so on; the tiers of the rest.
    model: i32,
    binding: i32,
    tiles: i32,
    mesh: i32,
    rays: i32,
    barriers: bool,
    in_place: bool,
}

/// What the device says about one group of what it can; noughts if it does not know the group.
///
/// # Safety
/// `T` is the structure for `group`.
unsafe fn asked<T: Default>(device: &ID3D12Device, group: D3D12_FEATURE) -> T {
    let mut said = T::default();
    // SAFETY: the caller's: a structure of the size the query writes.
    let known = unsafe { device.CheckFeatureSupport(group, (&raw mut said).cast(), size_of::<T>() as u32) }.is_ok();
    if known { said } else { T::default() }
}

impl Can {
    fn of(device: &ID3D12Device) -> Can {
        // (This one says how much of what it is asked for there is.)
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        // SAFETY: plain queries, each with the structure it is for.
        unsafe {
            let known = device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32).is_ok();
            let plain: D3D12_FEATURE_DATA_D3D12_OPTIONS = asked(device, D3D12_FEATURE_D3D12_OPTIONS);
            Can {
                model: if known { model.HighestShaderModel.0 } else { 0 },
                binding: plain.ResourceBindingTier.0,
                tiles: plain.TiledResourcesTier.0,
                mesh: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>(device, D3D12_FEATURE_D3D12_OPTIONS7).MeshShaderTier.0,
                rays: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>(device, D3D12_FEATURE_D3D12_OPTIONS5).RaytracingTier.0,
                barriers: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>(device, D3D12_FEATURE_D3D12_OPTIONS12).EnhancedBarriersSupported.as_bool(),
                in_place: asked::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>(device, D3D12_FEATURE_D3D12_OPTIONS16).GPUUploadHeapSupported.as_bool(),
            }
        }
    }

    fn lacks(&self) -> Vec<&'static str> {
        [
            (self.model >= D3D_SHADER_MODEL_6_6.0, "programs of shader model 6.6"),
            (self.binding >= D3D12_RESOURCE_BINDING_TIER_3.0, "room for a million views at once (resource binding tier 3)"),
            (self.tiles >= D3D12_TILED_RESOURCES_TIER_2.0, "memory filled in piece by piece (tiled resources tier 2)"),
            (self.mesh >= D3D12_MESH_SHADER_TIER_1.0, "mesh shaders"),
            (self.rays >= D3D12_RAYTRACING_TIER_1_1.0, "ray tracing out of ordinary programs (DXR 1.1)"),
            (self.barriers, "enhanced barriers"),
            (self.in_place, "memory the processor writes in place (is Resizable BAR on in the computer's firmware?)"),
        ]
        .into_iter()
        .filter(|(can, _)| !can)
        .map(|(_, what)| what)
        .collect()
    }
}

/// The card's device and the queue for graphics, once [`make`] has made them, and the bytes of memory it has.
pub(super) struct Card {
    pub(super) name: String,
    pub(super) device: ID3D12Device,
    pub(super) graphics: ID3D12CommandQueue,
    pub(super) memory: u64,
    pub(super) vendor_id: u32,
    pub(super) device_id: u32,
    pub(super) driver: u64,
    pub(super) wave64: bool,
    /// (Kept, so that the samplers keep their places.)
    _samplers: Vec<ID3D12RootSignature>,
}

static CARD: OnceLock<Card> = OnceLock::new();

pub(super) fn get() -> Option<&'static Card> {
    CARD.get()
}

/// What this process has of the card's own memory, and how much of it Windows gives it (beyond that, some of it is put away elsewhere).
pub(super) fn memory_used() -> Option<[u64; 2]> {
    memory_of(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)
}

/// Dedicated VRAM threshold (`9 GiB`) below which small-card margins apply (e.g. 6–8 GB GPUs).
const SMALL_VRAM_THRESHOLD: u64 = 9 << 30;
/// So much of what Windows gives us is left free, or the card's memory is short.
const SHORT: u64 = 768 << 20;
/// Larger short-VRAM threshold when frame generation is active, leaving headroom for optical-flow/history buffers.
const SHORT_FG: u64 = 1024 << 20;
/// Extra headroom required before exiting the short-VRAM state, preventing threshold oscillation.
const SHORT_HYSTERESIS: u64 = 256 << 20;
/// Tighter short-VRAM thresholds for <= 9 GiB GPUs so 8 GB cards are not permanently pinned in
/// short/emergency mode at ~5.7 GB while still keeping 512–640 MiB free before Windows eviction.
const SHORT_SMALL: u64 = 512 << 20;
const SHORT_FG_SMALL: u64 = 640 << 20;
const SHORT_HYSTERESIS_SMALL: u64 = 128 << 20;
static IS_SHORT: AtomicBool = AtomicBool::new(false);
static WAS_SHORT: AtomicBool = AtomicBool::new(false);

/// PCI vendor ID for AMD GPUs.
pub(super) const AMD: u32 = 0x1002;

/// Whether the active graphics adapter is AMD (`VendorId == 0x1002`).
pub(super) fn is_amd() -> bool {
    get().is_some_and(|c| c.vendor_id == AMD)
}

/// Whether the active graphics adapter is NVIDIA (`VendorId == 0x10DE`).
pub(super) fn is_nvidia() -> bool {
    get().is_some_and(|c| c.vendor_id == driver_profile::NVIDIA)
}

/// Whether an NVIDIA adapter description names a Blackwell GPU (RTX 50 series / Blackwell workstation,
/// excluding Ada Lovelace RTX 40 / RTX 5000 Ada / L40 cards).
pub(super) fn is_blackwell_name(description: &str) -> bool {
    let upper = description.to_ascii_uppercase();
    let has_ada = upper.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "ADA");
    if has_ada || upper.contains("L40") || (upper.contains("RTX 40") && !upper.contains("QUADRO")) {
        return false;
    }
    (upper.contains("RTX 50") && !upper.contains("QUADRO")) || upper.contains("BLACKWELL")
}

/// Returns true when the fast NVIDIA sun-shadow compute shader (`0xab54_55fc_6abb_804f`) is safe to use:
/// Windows native NVIDIA, excluding Blackwell GPUs on drivers 616.00..620.99 (or unknown version 0).
pub(super) fn sun_fast_on_nvidia_for(vendor: u32, name: &str, driver: u64, wine: bool) -> bool {
    let (build, revision) = ((driver >> 16) & 0xffff, driver & 0xffff);
    let bad_blackwell = driver == 0 || (61600..62100).contains(&((build % 10) * 10_000 + revision));
    vendor == driver_profile::NVIDIA && !wine && !(bad_blackwell && is_blackwell_name(name))
}

pub(super) fn sun_fast_on_nvidia() -> bool {
    get().is_some_and(|c| sun_fast_on_nvidia_for(c.vendor_id, &c.name, c.driver, super::wine::on_wine()))
}

/// Whether the active graphics adapter natively executes 64-lane waves (`WaveLaneCountMax >= 64`).
pub(super) fn supports_wave64() -> bool {
    get().is_some_and(|c| c.wave64)
}

/// Whether the active graphics adapter is AMD RDNA 2 (RX 6000 family + RDNA 2 APUs).
pub(super) fn is_rdna2() -> bool {
    get().is_some_and(|c| c.vendor_id == AMD && is_rdna2_device(c.device_id))
}

/// Whether the active graphics adapter is AMD RDNA 3 / 3.5 (RX 7000 + RDNA 3 APUs).
pub(super) fn is_rdna3() -> bool {
    get().is_some_and(|c| is_rdna3_device(c.vendor_id, c.device_id))
}

/// AMD RDNA 2 (Navi 21 / 22 / 23 / 24 + RDNA 2 APUs) PCI device IDs (excludes `0x73f0` = RX 7600M XT, RDNA 3).
pub(super) fn is_rdna2_device(device: u32) -> bool {
    device != 0x73f0
        && matches!(
            device,
            0x73a0..=0x73ff | 0x7420..=0x743f | 0x163f | 0x1435 | 0x1681 | 0x164e | 0x13c0 | 0x1506
        )
}

/// AMD RDNA 3 (Navi 31 / 32 / 33 + RX 7600M XT) and RDNA 3 / 3.5 APU
/// (Phoenix 740M-780M, Hawk Point, Strix 880M/890M, Strix Halo 8060S, Krackan) PCI device IDs.
pub(super) fn is_rdna3_device(vendor: u32, device: u32) -> bool {
    vendor == AMD
        && matches!(
            device,
            0x73f0 | 0x7440..=0x749f | 0x15bf | 0x15c8 | 0x164f | 0x1900 | 0x1901 | 0x150e | 0x1586 | 0x1114 | 0x1902
        )
}

/// Whether any frame generator (Streamline DLSS-G or FSR FG) is currently active.
pub(super) fn framegen_active() -> bool {
    crate::streamline::generates_now() || crate::fsrfg::active_now()
}

/// Whether the active graphics adapter has <= 9 GiB dedicated VRAM (e.g. 6–8 GB cards).
pub(super) fn is_small_vram() -> bool {
    get().is_some_and(|c| c.memory > 0 && c.memory <= SMALL_VRAM_THRESHOLD)
}

/// Minimum DXGI local-VRAM headroom before caches and empty heaps shed aggressively.
pub(super) fn short_margin_for(dedicated_vram: u64, fg: bool) -> u64 {
    let small = dedicated_vram > 0 && dedicated_vram <= SMALL_VRAM_THRESHOLD;
    match (small, fg) {
        (true, true) => SHORT_FG_SMALL,
        (true, false) => SHORT_SMALL,
        (false, true) => SHORT_FG,
        (false, false) => SHORT,
    }
}

/// Hysteresis added to `short_margin` before exiting the short-VRAM state.
pub(super) fn short_hysteresis_for(dedicated_vram: u64) -> u64 {
    if dedicated_vram > 0 && dedicated_vram <= SMALL_VRAM_THRESHOLD {
        SHORT_HYSTERESIS_SMALL
    } else {
        SHORT_HYSTERESIS
    }
}

/// Minimum DXGI local-VRAM headroom before caches and empty heaps shed aggressively.
pub(super) fn short_margin() -> u64 {
    let vram = get().map_or(0, |c| c.memory);
    short_margin_for(vram, framegen_active())
}

/// Updates short-VRAM state with hysteresis so caches do not thrash near the threshold.
pub(super) fn is_short_now(was_short: bool, used: u64, room: u64) -> bool {
    let vram = get().map_or(0, |c| c.memory);
    let margin = short_margin_for(vram, framegen_active()) + if was_short { short_hysteresis_for(vram) } else { 0 };
    used + margin > room
}

/// A frame ended: whether the card's memory is short is looked at anew.
pub(super) fn look() {
    let was = IS_SHORT.load(Relaxed);
    let now = Instant::now();
    let memory = memory_used();
    governor::frame(now, memory);
    let short = memory.is_some_and(|[used, room]| is_short_now(was, used, room));
    if short {
        WAS_SHORT.store(true, Relaxed);
    }
    IS_SHORT.store(short, Relaxed);
    super::rr::has_room(memory.map_or(0, |[_, room]| room), short);
}

/// Whether the card's memory is short: what is only kept for the next one who might want it goes back at once then.
pub(super) fn short() -> bool {
    IS_SHORT.load(Relaxed)
}

/// Whether the card's memory has been short at any point since the renderer started.
pub(super) fn was_short() -> bool {
    WAS_SHORT.load(Relaxed)
}

/// Returns `(was_short_ever, currently_short_or_urgent)` for streaming mip-distance throttling.
pub(super) fn pressure() -> (bool, bool) {
    (was_short(), short() || governor::urgent())
}

/// What is kept for so long with nothing in it is not wanted any more.
const KEPT: Duration = Duration::from_secs(5);

/// Whether memory nothing has been in since then goes back to the card. (By the clock and not by frames alone: those are longest when there is not
/// enough memory.)
pub(super) fn is_done_with(since: Instant) -> bool {
    short() || governor::urgent() || since.elapsed() >= KEPT
}

/// This memory of the card's is to stay there when there is not enough for everybody. Windows puts away what counts least, and what it put away lies
/// in ordinary memory then, which the card reads fifty times slower, long after there is room again. By itself it holds textures that are drawn to
/// above all the rest; what a frame cannot do without comes to them or above them (`above`), and the textures of the files are the first to go.
pub(super) fn stays(device: &ID3D12Device, heap: &ID3D12Heap, above: bool) {
    let how = if above { D3D12_RESIDENCY_PRIORITY_MAXIMUM } else { D3D12_RESIDENCY_PRIORITY_HIGH };
    // SAFETY: a live heap; both lists live for the call. (If it fails the heap counts as others do.)
    let _ = unsafe { device.cast::<ID3D12Device1>().and_then(|d| d.SetResidencyPriority(1, &heap.cast().ok(), &how)) };
}

/// Restores picture-tier residency priority for committed render-target resources.
pub(super) fn stays_as_pictures(device: &ID3D12Device, these: &[&ID3D12Resource]) {
    let how: Vec<_> = these
        .iter()
        // SAFETY: plain allocation-info query on live resources.
        .map(|r| unsafe { device.GetResourceAllocationInfo(0, &[r.GetDesc()]) }.SizeInBytes)
        .map(|bytes| {
            let size = if bytes == u64::MAX { 0 } else { (bytes / (10 << 20)).min(0xFFFF) as i32 };
            D3D12_RESIDENCY_PRIORITY(D3D12_RESIDENCY_PRIORITY_HIGH.0 | size)
        })
        .collect();
    let all: Vec<Option<ID3D12Pageable>> = these.iter().map(|r| r.cast().ok()).collect();
    // SAFETY: live objects; both slices live for the call.
    let _ = unsafe { device.cast::<ID3D12Device1>().and_then(|d| d.SetResidencyPriority(all.len() as u32, all.as_ptr(), how.as_ptr())) };
}

/// DXGI local and non-local `[budget, usage]` pairs for this adapter.
pub(super) fn groups() -> Option<[[u64; 2]; 2]> {
    let [used, room] = memory_of(DXGI_MEMORY_SEGMENT_GROUP_LOCAL)?;
    let [beside, non_local_room] = memory_of(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?;
    Some([[room, used], [non_local_room, beside]])
}

/// Whether the adapter shares host system RAM (`UMA`, or DXGI exposes no separate non-local segment).
pub(super) fn shares_memory(uma: bool, groups: Option<[[u64; 2]; 2]>) -> bool {
    uma || groups.is_some_and(|[_, [non_local_room, _]]| non_local_room == 0)
}

/// Whether the active graphics adapter uses unified host/GPU memory (including BIOS-carveout APUs).
pub(super) fn is_uma() -> bool {
    let uma = get().is_some_and(|card| {
        let mut arch = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
        // SAFETY: a plain query for node 0 into a structure of the size given.
        unsafe {
            card.device.CheckFeatureSupport(
                D3D12_FEATURE_ARCHITECTURE1,
                (&raw mut arch).cast(),
                size_of_val(&arch) as u32,
            )
        }
        .is_ok()
            && arch.UMA.as_bool()
    });
    shares_memory(uma, groups())
}

/// The bytes in the card's memory, how many there is room for, and how many lie beside it: ordinary memory the card reads, slowly. Some are there on
/// purpose, and what was put away for want of room comes on top.
pub(super) fn memory() -> Option<[u64; 3]> {
    let ([used, room], [beside, _]) = (memory_used()?, memory_of(DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL)?);
    Some([used, room, beside])
}

/// The same in a few words, for the log.
pub(super) fn memory_line([used, room, beside]: [u64; 3]) -> String {
    if let Some(line) = governor::line() {
        return format!("{} of {} MiB on the card, {} beside it (DXGI); {line}", used >> 20, room >> 20, beside >> 20);
    }
    let strayed = super::strayed::bytes();
    let moved = if strayed < super::strayed::WORTH_A_WORD { String::new() } else { format!(" ({} MiB evicted by Windows)", strayed >> 20) };
    format!("{} of {} MiB on the card, {} beside it{moved}", used >> 20, room >> 20, beside >> 20)
}

/// What this process has of one kind of memory, and what Windows gives it.
fn memory_of(kind: DXGI_MEMORY_SEGMENT_GROUP) -> Option<[u64; 2]> {
    static ADAPTER: OnceLock<Option<IDXGIAdapter3>> = OnceLock::new();
    let device = &get()?.device;
    // SAFETY: plain creations and questions.
    let adapter = ADAPTER.get_or_init(|| unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()
    });
    let mut said = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: as above.
    unsafe { adapter.as_ref()?.QueryVideoMemoryInfo(0, kind, &mut said) }.ok()?;
    Some([said.CurrentUsage, said.Budget])
}

/// The cards of this PC, the one Windows (or the player, in its settings) wants for a game first.
fn cards() -> Result<Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)>, String> {
    // SAFETY: plain creations and queries.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err("the list of graphics cards"))?;
        let all = (0..).map_while(|i| factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).ok());
        Ok(all
            .filter_map(|card| card.GetDesc1().ok().map(|said| (card, said)))
            // (Windows lists a program that draws on the processor among them.)
            .filter(|(_, said)| said.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
            .collect())
    }
}

/// What is to watch over the device has to be there before it: the debug layer (`LARP_D3D12_DEBUG`) and the record of what the card was at when
/// it stopped (`LARP_D3D12_DRED`, [`crash`]). Both cost speed.
fn watched() {
    // SAFETY: plain calls, before there is a device.
    unsafe {
        if std::env::var_os("LARP_D3D12_DEBUG").is_some() {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, "PC renderer: there is no debug layer of Direct3D on this PC (LARP_D3D12_DEBUG)"),
            }
        }
        if crash::watched() {
            let mut record: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            match D3D12GetDebugInterface(&mut record) {
                Ok(()) => record.iter().for_each(|r| {
                    if crash::on() {
                        r.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                    }
                    r.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }),
                Err(e) => tracing::warn!(error = %e, "PC renderer: there is no record of what the card does (LARP_D3D12_DRED)"),
            }
        }
    }
}

/// A message of the debug layer's without its numbers: one says the same of many objects.
fn kind(text: &str) -> String {
    let number = |word: &str| word.starts_with("0x") || word.bytes().all(|c| c.is_ascii_digit());
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !number(word)).collect::<Vec<_>>().join(" ")
}

/// What the debug layer says goes into the log: what it says of many objects for the first two of them, and so many different things at the most.
fn hear(device: &ID3D12Device) {
    const TIMES: usize = 2;
    const KINDS: usize = 500;
    unsafe extern "system" fn said(_: D3D12_MESSAGE_CATEGORY, severity: D3D12_MESSAGE_SEVERITY, id: D3D12_MESSAGE_ID, text: PCSTR, _: *mut c_void) {
        static HEARD: Mutex<BTreeMap<(i32, String), usize>> = Mutex::new(BTreeMap::new());
        if severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0 {
            return;
        }
        // SAFETY: the layer's text, there until this returns.
        let text = unsafe { text.to_string() }.unwrap_or_default();
        let mut heard = HEARD.lock().unwrap_or_else(PoisonError::into_inner);
        let kinds = heard.len();
        let times = heard.entry((id.0, kind(&text))).or_default();
        *times += 1;
        if *times <= TIMES && kinds < KINDS {
            drop(heard);
            // (It also has something to say while a thread goes, which can write no log any more.)
            let _ = std::panic::catch_unwind(|| tracing::warn!("PC renderer: Direct3D's debug layer ({}): {text}", id.0));
        }
    }
    if std::env::var_os("LARP_D3D12_DEBUG").is_some()
        && let Ok(messages) = device.cast::<ID3D12InfoQueue1>()
    {
        let mut kept = 0;
        // SAFETY: a function that is always there.
        let heard = unsafe { messages.RegisterMessageCallback(Some(said), D3D12_MESSAGE_CALLBACK_FLAG_NONE, std::ptr::null_mut(), &mut kept) };
        tracing::info!("PC renderer: Direct3D's debug layer watches{}", if heard.is_ok() { "; what it says stands here" } else { "" });
    }
}

/// `D3D12_ERROR_INVALID_REDIST`: the runtime that the program names is not where it says.
const NO_RUNTIME: i32 = 0x887E_0003_u32 as i32;

fn device_of(card: &IDXGIAdapter1) -> Result<ID3D12Device, String> {
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a plain creation.
    unsafe { D3D12CreateDevice(card, D3D_FEATURE_LEVEL_12_0, &mut device) }.map_err(|e| {
        let why = err("no Direct3D 12 device")(e.clone());
        // (The program names the runtime it wants: `system::program`.)
        if e.code().0 == NO_RUNTIME { format!("{why} (the folder D3D12 with Microsoft's D3D12Core.dll belongs beside the program)") } else { why }
    })?;
    device.ok_or_else(|| "no Direct3D 12 device".into())
}

/// Makes the device of the first card that can do all it takes. An error says what each card lacks. Call once.
pub(super) fn make() -> Result<(), String> {
    watched();
    let mut refused = Vec::new();
    for (card, said) in cards()? {
        let name = String::from_utf16_lossy(&said.Description).trim_end_matches('\0').to_owned();
        if said.VendorId == driver_profile::NVIDIA {
            driver_profile::ask_for_room();
        }
        let device = match device_of(&card) {
            Ok(device) => device,
            Err(why) => {
                refused.push(format!("{name}: {why}"));
                continue;
            }
        };
        let can = Can::of(&device);
        let lacks = can.lacks();
        if !lacks.is_empty() {
            refused.push(format!("{name} does not have {}", lacks.join(", ")));
            continue;
        }
        hear(&device);
        // (What the game's heaps are made of is opened from here on, before the game has it.)
        crate::system::pieces::open_with(&device)?;
        // (Before anything else is made with the device.)
        let samplers = sampler_places::take(&device)?;
        // SAFETY: plain creations and queries.
        let (graphics, driver) = unsafe {
            let graphics: ID3D12CommandQueue = match crate::streamline::device_made(&device) {
                Some(queue) => queue,
                None => device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .map_err(err("the queue for graphics"))?,
            };
            (graphics, card.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0) as u64)
        };
        let opts1: D3D12_FEATURE_DATA_D3D12_OPTIONS1 = unsafe { asked(&device, D3D12_FEATURE_D3D12_OPTIONS1) };
        let wave64 = opts1.WaveOps.as_bool() && opts1.WaveLaneCountMax >= 64;
        let version: Vec<_> = (0..4).rev().map(|i| (driver >> (16 * i) & 0xffff).to_string()).collect();
        tracing::info!("PC renderer: the card: {name}, {} MiB, driver {}; {can:x?}", said.DedicatedVideoMemory >> 20, version.join("."));
        let _ = CARD.set(Card {
            name,
            device,
            graphics,
            memory: said.DedicatedVideoMemory as u64,
            vendor_id: said.VendorId,
            device_id: said.DeviceId,
            driver,
            wave64,
            _samplers: samplers,
        });
        super::created::for_card([said.VendorId, said.DeviceId]);
        if said.VendorId == AMD {
            super::amd_shaders::configure_host(said.VendorId, said.DeviceId, is_rdna2_device(said.DeviceId), wave64);
        }
        return Ok(());
    }
    Err(if refused.is_empty() { "this PC has no graphics card".into() } else { refused.join("; ") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_that_is_not_enough_is_told_all_it_lacks() {
        assert_eq!(Can::default().lacks().len(), 7);
        let enough = Can { model: 0x66, binding: 3, tiles: 2, mesh: 10, rays: 11, barriers: true, in_place: true };
        assert_eq!(enough.lacks(), Vec::<&str>::new());
        assert_eq!(Can { rays: 10, in_place: false, ..enough }.lacks().iter().map(|l| &l[..6]).collect::<Vec<_>>(), ["ray tr", "memory"]);
    }

    #[test]
    fn what_is_said_of_many_objects_is_one_kind() {
        let said = |object, slot| kind(&format!("ID3D12Device::CreateView: Resource (0x{object:016X}:'window {object:#x}') in slot {slot} is no 2D texture"));
        assert_eq!(said(0x255_B8B8_5D10_u64, 7), said(0x9, 341_573));
        assert_ne!(said(9, 7), kind("ID3D12Device::CreateView: Resource (0x9:'window 0x9') in slot 7 is no 3D texture"));
    }

    #[test]
    fn rdna3_includes_discrete_and_apu_ids() {
        assert!([0x744c, 0x747e, 0x7480, 0x73f0].iter().all(|&d| is_rdna3_device(AMD, d)));
        assert!([0x150e, 0x1586, 0x1114, 0x15bf, 0x1900, 0x15c8, 0x164f, 0x1901, 0x1902].iter().all(|&d| is_rdna3_device(AMD, d)));
        assert!([0x163f, 0x1681, 0x164e, 0x73bf, 0x7550].iter().all(|&d| !is_rdna3_device(AMD, d)));
        assert!(!is_rdna3_device(0x10de, 0x744c));
        assert!(is_rdna2_device(0x73bf));
        assert!(!is_rdna2_device(0x73f0));
    }

    #[test]
    fn unified_memory_cards_are_detected_with_or_without_a_bios_carveout() {
        assert!(!shares_memory(false, Some([[7 << 30, 2 << 30], [15 << 30, 1 << 30]])));
        assert!(!shares_memory(false, None));
        assert!(shares_memory(true, None));
        assert!(shares_memory(true, Some([[2 << 30, 1 << 30], [14 << 30, 0]])));
        assert!(shares_memory(false, Some([[8 << 30, 5 << 30], [0, 0]])));
    }

    #[test]
    fn small_vram_cards_use_proportional_short_margins() {
        let mib = |n: u64| n << 20;
        // 8 GB RTX 4060 / RX 7600: 512 MiB without FG, 640 MiB with FG, 128 MiB hysteresis.
        assert_eq!(short_margin_for(mib(7956), false), mib(512));
        assert_eq!(short_margin_for(mib(7956), true), mib(640));
        assert_eq!(short_hysteresis_for(mib(7956)), mib(128));
        // 12–24 GB cards retain 768 / 1024 MiB and 256 MiB hysteresis.
        assert_eq!(short_margin_for(mib(12_288), false), mib(768));
        assert_eq!(short_margin_for(mib(12_288), true), mib(1024));
        assert_eq!(short_hysteresis_for(mib(12_288)), mib(256));
    }

    #[test]
    fn blackwell_driver_616_to_620_is_guarded_from_fast_sun_shadow() {
        let nv = driver_profile::NVIDIA;
        let of = |n: u64| 32 << 48 | (10 + n / 10_000) << 16 | n % 10_000;
        for (vendor, name, drv, wine, ok) in [
            (nv, "NVIDIA GeForce RTX 4090", of(61742), false, true),
            (nv, "NVIDIA GeForce RTX 3080", of(61742), false, true),
            (nv, "NVIDIA RTX 5000 Ada Generation", of(61742), false, true),
            (nv, "NVIDIA GeForce RTX 5090", of(61599), false, true),
            (nv, "NVIDIA GeForce RTX 5090", of(61600), false, false),
            (nv, "NVIDIA GeForce RTX 5070", of(61742), false, false),
            (nv, "NVIDIA RTX PRO 6000 Blackwell Workstation Edition", of(62099), false, false),
            (nv, "NVIDIA GeForce RTX 5090", of(62100), false, true),
            (nv, "NVIDIA GeForce RTX 5090", 0, false, false),
            (nv, "NVIDIA GeForce RTX 4090", of(62100), true, false),
            (AMD, "AMD Radeon RX 9070 XT", of(62100), false, false),
        ] {
            assert_eq!(sun_fast_on_nvidia_for(vendor, name, drv, wine), ok, "{name} {drv:#x} wine={wine}");
        }
    }

    #[test]
    fn the_card_the_tests_draw_with_is_enough() {
        if crate::render::testgpu::Gpu::get().is_none() {
            return;
        }
        let all = cards().unwrap();
        let enough = all.iter().any(|(card, _)| device_of(card).is_ok_and(|device| Can::of(&device).lacks().is_empty()));
        assert!(enough, "{:?}", all.iter().map(|(card, _)| device_of(card).map(|d| Can::of(&d))).collect::<Vec<_>>());
    }
}
