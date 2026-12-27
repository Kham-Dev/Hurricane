//! Patched AMD FidelityFX Frame Generation passes for reducing vehicle ghosting and optional edge trails.
//!
//! AMD's default frame generator treats a chase-camera vehicle that stays stationary in screen space
//! while the road scrolls underneath as a background disocclusion source, producing a ghost bumper,
//! exhaust, and doubled shadow on interpolated frames.
//!
//! Instead of modifying AMD's signed DLL on disk or in memory, [`making`] temporarily intercepts
//! `ID3D12Device::CreateComputePipelineState` while `ffxCreateContext` compiles its internal passes,
//! identifies the disocclusion and interpolation passes by their DXBC container checksums (SDK v2.4.0,
//! `amd_fidelityfx_framegeneration_dx12.dll` `4.0.2.4555`), and substitutes our patched DXIL blobs.
//! Unknown DLL versions retain AMD's stock pipelines cleanly.
//!
//! `LARP_FG_CAR_FIX=0` disables the vehicle ghosting fix (ON by default when FSR FG is active).
//! `LARP_FG_EDGE_FIX=1` additionally enables the screen-edge clamp pass (OFF by default).
use std::cell::Cell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::core::{GUID, HRESULT, Interface};

use super::submit::lock;

/// DXBC checksums of the FidelityFX disocclusion pass variants (`4.0.2.4555`, SDK v2.4.0).
const DISOCCLUSION: [u128; 8] = [
    0x65ea28952e20124c42d0b201d611f697,
    0x69066bbea278225532180a1ba949bc87,
    0x5083f9e65fa2b31cbfd747e42eac194a,
    0x965cde2b6e2c1a2c8ed242273a8d0c3e,
    0x6c946cbe30564cf4b25f560b8d1b24ff,
    0xaacc252bfd9144d0c612990c36bc794b,
    0xb6f7960897972fe0b433c3bade10d412,
    0x40500befd1463504f09f589f7c3f93de,
];

/// DXBC checksums of the FidelityFX interpolation pass variants.
const INTERPOLATION: [u128; 4] = [
    0x42087d2125b40d15faf70440a3b81524,
    0xb95690a05f2a575a6b8dc591b5f24ee4,
    0x857e089c7bff8ca919a3ef6d20f5458c,
    0x28d8b64d8cde6d69353fda45537b1c44,
];

static HIDDEN: &[u8] = include_bytes!("../../shaders/between_disocclusion.dxil");
static HIDDEN_INVERTED: &[u8] = include_bytes!("../../shaders/between_disocclusion_inverted.dxil");
static MIXED: &[u8] = include_bytes!("../../shaders/between_interpolation.dxil");
static MIXED_PLAIN: &[u8] = include_bytes!("../../shaders/between_interpolation_no_edge.dxil");

/// Requested FSR FG pass overrides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) car: bool,
    pub(crate) edge: bool,
}

/// Active FSR FG pass override configuration (car fix ON by default, opt-out via `LARP_FG_CAR_FIX=0`).
pub(crate) fn wanted() -> Wanted {
    static ASKED: OnceLock<Wanted> = OnceLock::new();
    let car = || std::env::var_os("LARP_FG_CAR_FIX").is_none() || larp_core::switch::on("LARP_FG_CAR_FIX");
    *ASKED.get_or_init(|| Wanted { car: car(), edge: larp_core::switch::on("LARP_FG_EDGE_FIX") })
}

/// Which FidelityFX passes were successfully substituted during context creation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ours {
    pub(crate) hidden: bool,
    pub(crate) mixed: bool,
}

impl Ours {
    /// Both patched passes must be active before passing the vehicle mask via the distortion field slot.
    pub(crate) fn car(self) -> bool {
        self.hidden && self.mixed
    }
}

#[derive(Clone, Copy)]
struct Making {
    inverted: bool,
    wanted: Wanted,
    ours: Ours,
}

thread_local! {
    static MAKING: Cell<Option<Making>> = const { Cell::new(None) };
}

type Create = unsafe extern "system" fn(*mut c_void, *const D3D12_COMPUTE_PIPELINE_STATE_DESC, *const GUID, *mut *mut c_void) -> HRESULT;
static THEIRS: AtomicUsize = AtomicUsize::new(0);

/// DXBC container digest (bytes 4..20).
fn checksum(code: &[u8]) -> Option<u128> {
    let sum: [u8; 16] = code.get(4..20)?.try_into().ok()?;
    code.starts_with(b"DXBC").then(|| u128::from_be_bytes(sum))
}

fn ours_for(sum: u128, inverted: bool, wanted: Wanted) -> Option<(&'static [u8], Ours)> {
    if wanted.car && DISOCCLUSION.contains(&sum) {
        Some((if inverted { HIDDEN_INVERTED } else { HIDDEN }, Ours { hidden: true, mixed: false }))
    } else if (wanted.car || wanted.edge) && INTERPOLATION.contains(&sum) {
        Some((if wanted.edge { MIXED } else { MIXED_PLAIN }, Ours { hidden: false, mixed: true }))
    } else {
        None
    }
}

/// Slot in `ID3D12Device`'s vtable holding `CreateComputePipelineState`.
struct Method(*mut usize);

impl Method {
    fn of(device: &ID3D12Device) -> Method {
        // SAFETY: COM interface begins with vtable pointer; only computing the slot address.
        unsafe { Method((&raw mut (*(*(device.as_raw() as *const *mut ID3D12Device_Vtbl))).CreateComputePipelineState).cast()) }
    }

    fn now(&self) -> usize {
        // SAFETY: aligned pointer inside the device vtable, alive as long as the device.
        unsafe { AtomicUsize::from_ptr(self.0) }.load(SeqCst)
    }

    fn set(&self, to: usize) -> Result<(), String> {
        let mut was = PAGE_PROTECTION_FLAGS::default();
        // SAFETY: page remains readable throughout and its original protection is restored.
        unsafe {
            VirtualProtect(self.0.cast(), size_of::<usize>(), PAGE_READWRITE, &mut was).map_err(|e| format!("the device's methods: {e}"))?;
            AtomicUsize::from_ptr(self.0).store(to, SeqCst);
            let _ = VirtualProtect(self.0.cast(), size_of::<usize>(), was, &mut was);
        }
        Ok(())
    }
}

/// Executes `make` (creating an FSR FG context on `device`) while substituting matching passes.
pub(crate) fn making<T>(device: &ID3D12Device, inverted: bool, wanted: Wanted, make: impl FnOnce() -> T) -> (T, Ours) {
    struct Back(Method, usize);
    impl Drop for Back {
        fn drop(&mut self) {
            MAKING.with(|m| m.set(None));
            if let Err(why) = self.0.set(self.1) {
                tracing::warn!("FSR FG: {why}");
            }
        }
    }
    if wanted == Wanted::default() {
        return (make(), Ours::default());
    }
    static ONE: Mutex<()> = Mutex::new(());
    let _one = lock(&ONE);
    let method = Method::of(device);
    let theirs = method.now();
    THEIRS.store(theirs, SeqCst);
    let hook: Create = create;
    if let Err(why) = method.set(hook as usize) {
        tracing::warn!("FSR FG: keeping stock passes: {why}");
        return (make(), Ours::default());
    }
    let back = Back(method, theirs);
    MAKING.with(|m| m.set(Some(Making { inverted, wanted, ours: Ours::default() })));
    let made = make();
    let ours = MAKING.with(Cell::get).map_or(Ours::default(), |m| m.ours);
    drop(back);
    (made, ours)
}

unsafe extern "system" fn create(this: *mut c_void, desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: stored by `making` before this hook could run.
    let theirs = unsafe { std::mem::transmute::<usize, Create>(THEIRS.load(SeqCst)) };
    // SAFETY: valid D3D12 CreateComputePipelineState call; bytecode slice is bounded by BytecodeLength.
    unsafe {
        // Guard against amdxc64.dll null-pointer crash (`0xc0000005` at `+0x141c5a`) when the GPU
        // device is removed mid-`ffxCreateContext` while FidelityFX loops creating internal PSOs.
        if !this.is_null() {
            let dev = ManuallyDrop::new(ID3D12Device::from_raw(this));
            if let Err(err) = dev.GetDeviceRemovedReason() {
                if !out.is_null() {
                    *out = std::ptr::null_mut();
                }
                return err.code();
            }
        }
        let making = MAKING.with(Cell::get);
        let found = making.zip(desc.as_ref()).and_then(|(m, desc)| {
            let (at, bytes) = (desc.CS.pShaderBytecode.cast::<u8>(), desc.CS.BytecodeLength);
            (!at.is_null() && bytes >= 20).then(|| std::slice::from_raw_parts(at, 20)).and_then(checksum).and_then(|sum| ours_for(sum, m.inverted, m.wanted))
        });
        let (Some(making), Some((code, which))) = (making, found) else { return theirs(this, desc, iid, out) };
        let mut with_ours = ManuallyDrop::new(desc.read());
        with_ours.CS = D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() };
        let answer = theirs(this, &*with_ours, iid, out);
        if answer.is_err() {
            tracing::warn!("FSR FG: driver rejected patched pass ({which:?}, {answer:?}); falling back to stock");
            return theirs(this, desc, iid, out);
        }
        let ours = Ours { hidden: making.ours.hidden || which.hidden, mixed: making.ours.mixed || which.mixed };
        MAKING.with(|m| m.set(Some(Making { ours, ..making })));
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;

    const CAR: Wanted = Wanted { car: true, edge: false };
    const EDGE: Wanted = Wanted { car: false, edge: true };
    const BOTH: Wanted = Wanted { car: true, edge: true };

    #[test]
    fn ours_are_signed_programs() {
        for code in [HIDDEN, HIDDEN_INVERTED, MIXED, MIXED_PLAIN] {
            assert_eq!(u32::from_le_bytes(code[24..28].try_into().unwrap()) as usize, code.len());
            assert!(checksum(code).is_some_and(|sum| sum != 0));
        }
        assert_eq!(checksum(b"DXBC"), None);
        assert_eq!(checksum(&[7; 32]), None);
    }

    #[test]
    fn a_pass_is_ours_only_where_it_is_wanted() {
        let ours = |sum, inverted, wanted| ours_for(sum, inverted, wanted).map(|(code, which)| (code.as_ptr(), which.hidden));
        let (hidden, mixed) = (DISOCCLUSION[3], INTERPOLATION[2]);
        assert_eq!(ours(hidden, true, CAR), Some((HIDDEN_INVERTED.as_ptr(), true)));
        assert_eq!(ours(hidden, false, BOTH), Some((HIDDEN.as_ptr(), true)));
        assert_eq!(ours(hidden, false, EDGE), None);
        assert_eq!(ours(mixed, true, CAR), Some((MIXED_PLAIN.as_ptr(), false)));
        assert_eq!(ours(mixed, true, EDGE), Some((MIXED.as_ptr(), false)));
        assert_eq!(ours(mixed, false, BOTH), Some((MIXED.as_ptr(), false)));
        assert_eq!(ours(mixed, false, Wanted::default()), None);
        assert_eq!(ours(0x1234, false, BOTH), None);
    }

    #[test]
    fn as_it_comes_only_the_car_is_put_right() {
        assert_eq!(wanted(), CAR);
    }

    #[test]
    fn the_car_needs_both_passes() {
        let ours = |hidden, mixed| Ours { hidden, mixed }.car();
        assert_eq!([ours(true, true), ours(true, false), ours(false, true), ours(false, false)], [true, false, false, false]);
    }

    #[test]
    fn the_device_has_its_own_method_back_afterwards() {
        let Some(gpu) = Gpu::get() else { return };
        let before = Method::of(&gpu.device).now();
        let (during, ours) = making(&gpu.device, true, BOTH, || Method::of(&gpu.device).now());
        assert_ne!(during, before);
        assert_eq!((Method::of(&gpu.device).now(), ours), (before, Ours::default()));
        let fell = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| making(&gpu.device, true, BOTH, || panic!("on purpose"))));
        assert!(fell.is_err() && Method::of(&gpu.device).now() == before && MAKING.with(Cell::get).is_none());
        assert_eq!(making(&gpu.device, true, Wanted::default(), || Method::of(&gpu.device).now()).0, before);
    }
}
