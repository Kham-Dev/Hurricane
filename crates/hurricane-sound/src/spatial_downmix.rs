//! Windows Spatial Audio COM vtable hook for opt-in 7.1.4→stereo downmix
//! (`LARP_AUDIO_STEREO_DOWNMIX=1`).
//!
//! Shared between Native DX12 (`hurricane-sound::endpoint`) and Classic Core
//! (`larp-hle::spatial_fallback`). When disabled (the default), [`install`]
//! returns immediately without touching any COM vtables.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_core::audio_downmix::{self, MAX_OBJECT_BYTES, StreamFormat};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{
    AudioObjectType, IMMDevice_Vtbl, ISpatialAudioClient, ISpatialAudioClient_Vtbl,
    ISpatialAudioObjectBase_Vtbl, ISpatialAudioObjectRenderStream,
    ISpatialAudioObjectRenderStream_Vtbl, ISpatialAudioObjectRenderStreamBase_Vtbl,
    SpatialAudioObjectRenderStreamActivationParams,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, Interface};
use windows_sys::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};

type Obj = *mut *mut usize;
type Activate =
    unsafe extern "system" fn(Obj, *const GUID, u32, *const PROPVARIANT, *mut Obj) -> i32;
type ActivateStream =
    unsafe extern "system" fn(Obj, *const PROPVARIANT, *const GUID, *mut Obj) -> i32;
type Begin = unsafe extern "system" fn(Obj, *mut u32, *mut u32) -> i32;
type End = unsafe extern "system" fn(Obj) -> i32;
type ActivateObject = unsafe extern "system" fn(Obj, i32, *mut Obj) -> i32;
type GetBuffer = unsafe extern "system" fn(Obj, *mut *mut u8, *mut u32) -> i32;
type AddRef = unsafe extern "system" fn(Obj) -> u32;
type Release = unsafe extern "system" fn(Obj) -> u32;

const ACTIVATE: usize = offset_of!(IMMDevice_Vtbl, Activate) / size_of::<usize>();
const ACTIVATE_STREAM: usize =
    offset_of!(ISpatialAudioClient_Vtbl, ActivateSpatialAudioStream) / size_of::<usize>();
const BEGIN: usize = offset_of!(
    ISpatialAudioObjectRenderStreamBase_Vtbl,
    BeginUpdatingAudioObjects
) / size_of::<usize>();
const END: usize = offset_of!(
    ISpatialAudioObjectRenderStreamBase_Vtbl,
    EndUpdatingAudioObjects
) / size_of::<usize>();
const ACTIVATE_OBJECT: usize = offset_of!(
    ISpatialAudioObjectRenderStream_Vtbl,
    ActivateSpatialAudioObject
) / size_of::<usize>();
const GET_BUFFER: usize = offset_of!(ISpatialAudioObjectBase_Vtbl, GetBuffer) / size_of::<usize>();

const MAX_TABLES: usize = 8;
const MAX_OBJECTS: usize = 64;

/// Lock-free read, mutex-serialized write COM vtable slot patcher.
struct VtableHook {
    install_lock: Mutex<()>,
    tables: [AtomicUsize; MAX_TABLES],
    originals: [AtomicUsize; MAX_TABLES],
}

impl VtableHook {
    const fn new() -> Self {
        Self {
            install_lock: Mutex::new(()),
            tables: [const { AtomicUsize::new(0) }; MAX_TABLES],
            originals: [const { AtomicUsize::new(0) }; MAX_TABLES],
        }
    }

    #[inline]
    fn original(&self, vt: *mut usize) -> Option<usize> {
        let key = vt as usize;
        for i in 0..MAX_TABLES {
            let stored = self.tables[i].load(Ordering::Acquire);
            if stored == key {
                return Some(self.originals[i].load(Ordering::Relaxed));
            }
            if stored == 0 {
                break;
            }
        }
        None
    }

    /// Patches `vt[slot]` to `detour` once per unique vtable pointer.
    unsafe fn install(&self, vt: *mut usize, slot: usize, detour: usize) -> bool {
        if vt.is_null() {
            return false;
        }
        if self.original(vt).is_some() {
            return true;
        }
        let _guard = self.install_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.original(vt).is_some() {
            return true;
        }
        let Some(free) = (0..MAX_TABLES).find(|&i| self.tables[i].load(Ordering::Relaxed) == 0)
        else {
            return false;
        };
        // SAFETY: `vt` is a live COM vtable with at least `slot + 1` function pointers.
        unsafe {
            let entry = vt.add(slot);
            let current = entry.read();
            if current == detour {
                return false;
            }
            let mut old_prot: PAGE_PROTECTION_FLAGS = 0;
            if VirtualProtect(
                entry.cast(),
                size_of::<usize>(),
                PAGE_READWRITE,
                &mut old_prot,
            ) == 0
            {
                return false;
            }
            self.originals[free].store(current, Ordering::Relaxed);
            self.tables[free].store(vt as usize, Ordering::Release);
            entry.write(detour);
            let mut unused: PAGE_PROTECTION_FLAGS = 0;
            let _ = VirtualProtect(entry.cast(), size_of::<usize>(), old_prot, &mut unused);
            true
        }
    }
}

static DEVICE: VtableHook = VtableHook::new();
static CLIENT: VtableHook = VtableHook::new();
static STREAM_BEGIN: VtableHook = VtableHook::new();
static STREAM_END: VtableHook = VtableHook::new();
static STREAM_OBJECT: VtableHook = VtableHook::new();
static OBJECT_BUFFER: VtableHook = VtableHook::new();

struct RecentFlags {
    values: [(usize, bool); 8],
    next: usize,
}

impl RecentFlags {
    const fn new() -> Mutex<Self> {
        Mutex::new(Self { values: [(0, false); 8], next: 0 })
    }

    fn set(&mut self, obj: Obj, value: bool) {
        let key = obj as usize;
        if let Some(entry) = self.values.iter_mut().find(|(id, _)| *id == key) {
            entry.1 = value;
        } else {
            self.values[self.next] = (key, value);
            self.next = (self.next + 1) % self.values.len();
        }
    }

    fn get(&self, obj: Obj) -> bool {
        self.values.iter().find(|(id, _)| *id == obj as usize).is_some_and(|&(_, v)| v)
    }
}

static DOWNMIX_STREAMS: Mutex<RecentFlags> = RecentFlags::new();

#[inline]
unsafe fn table(obj: Obj) -> *mut usize {
    // SAFETY: `obj` is a valid COM interface pointer whose first word points to its vtable.
    unsafe { *obj }
}

#[inline]
unsafe fn add_ref(obj: Obj) {
    // SAFETY: IUnknown::AddRef is vtable slot 1 on every COM interface.
    unsafe {
        let f = std::mem::transmute::<usize, AddRef>(*table(obj).add(1));
        let _ = f(obj);
    }
}

#[inline]
unsafe fn release(obj: Obj) {
    // SAFETY: IUnknown::Release is vtable slot 2 on every COM interface.
    unsafe {
        let f = std::mem::transmute::<usize, Release>(*table(obj).add(2));
        let _ = f(obj);
    }
}

/// Installs the spatial-audio downmix hook on `device` (`IMMDevice*`) when
/// `LARP_AUDIO_STEREO_DOWNMIX=1` is enabled. No-op when disabled or `device` is null.
///
/// # Safety
/// `device`, if non-null, must be a live `IMMDevice*`.
pub unsafe fn install(device: *mut c_void) -> bool {
    if !audio_downmix::enabled() || device.is_null() {
        return false;
    }
    let obj = device.cast::<*mut usize>();
    // SAFETY: caller guarantees `device` is a live `IMMDevice*`.
    let ok = unsafe { DEVICE.install(table(obj), ACTIVATE, activate as Activate as usize) };
    if !ok {
        tracing::warn!("audio spatial downmix: IMMDevice::Activate hook unavailable");
    }
    ok
}

unsafe fn stream_format(params: *const PROPVARIANT) -> Option<StreamFormat> {
    if params.is_null() {
        return None;
    }
    // SAFETY: caller supplies the COM activation PROPVARIANT from ActivateSpatialAudioStream.
    unsafe {
        let inner = &(*params).Anonymous.Anonymous;
        if inner.vt != VT_BLOB {
            return None;
        }
        let blob = inner.Anonymous.blob;
        if (blob.cbSize as usize) < size_of::<SpatialAudioObjectRenderStreamActivationParams>()
            || blob.pBlobData.is_null()
        {
            return None;
        }
        let act = blob.pBlobData.cast::<SpatialAudioObjectRenderStreamActivationParams>();
        let wf = (*act).ObjectFormat;
        if wf.is_null() {
            return None;
        }
        let wave = *wf;
        Some(StreamFormat {
            rate: wave.nSamplesPerSec,
            channels: wave.nChannels,
            bits: wave.wBitsPerSample,
            tag: wave.wFormatTag,
            block_align: wave.nBlockAlign,
            static_mask: (*act).StaticObjectTypeMask.0 as u32,
            min_dynamic: (*act).MinDynamicObjectCount,
            max_dynamic: (*act).MaxDynamicObjectCount,
        })
    }
}

unsafe extern "system" fn activate(
    this: Obj,
    iid: *const GUID,
    context: u32,
    params: *const PROPVARIANT,
    out: *mut Obj,
) -> i32 {
    // SAFETY: installed only on IMMDevice::Activate.
    unsafe {
        let Some(address) = DEVICE.original(table(this)) else {
            return E_FAIL.0;
        };
        let original = std::mem::transmute::<usize, Activate>(address);
        let hr = original(this, iid, context, params, out);
        if hr >= 0
            && iid.as_ref() == Some(&ISpatialAudioClient::IID)
            && !out.is_null()
            && !(*out).is_null()
            && !CLIENT.install(table(*out), ACTIVATE_STREAM, activate_stream as ActivateStream as usize)
        {
            tracing::warn!("audio spatial downmix: ISpatialAudioClient::ActivateSpatialAudioStream hook unavailable");
        }
        hr
    }
}

unsafe extern "system" fn activate_stream(
    this: Obj,
    params: *const PROPVARIANT,
    iid: *const GUID,
    out: *mut Obj,
) -> i32 {
    // SAFETY: installed only on ISpatialAudioClient::ActivateSpatialAudioStream.
    unsafe {
        let Some(address) = CLIENT.original(table(this)) else {
            return E_FAIL.0;
        };
        let original = std::mem::transmute::<usize, ActivateStream>(address);
        let hr = original(this, params, iid, out);
        let is_render = iid.as_ref() == Some(&ISpatialAudioObjectRenderStream::IID);
        if hr >= 0 && is_render && !out.is_null() && !(*out).is_null() {
            let format = stream_format(params).unwrap_or_default();
            let supported = audio_downmix::supported(&format);
            let mut active = false;
            if supported {
                let end_ok = STREAM_END.install(table(*out), END, end as End as usize);
                let begin_ok =
                    end_ok && STREAM_BEGIN.install(table(*out), BEGIN, begin as Begin as usize);
                let obj_ok = begin_ok
                    && STREAM_OBJECT.install(
                        table(*out),
                        ACTIVATE_OBJECT,
                        activate_object as ActivateObject as usize,
                    );
                active = obj_ok;
            }
            DOWNMIX_STREAMS.lock().unwrap_or_else(|e| e.into_inner()).set(*out, active);
            tracing::info!(
                rate = format.rate,
                channels = format.channels,
                bits = format.bits,
                static_objects = format.static_mask.count_ones(),
                stereo_downmix = active,
                "audio spatial stream: 7.1.4->stereo downmix hook evaluated (LARP_AUDIO_STEREO_DOWNMIX=1)"
            );
        }
        hr
    }
}

unsafe extern "system" fn activate_object(this: Obj, kind: i32, out: *mut Obj) -> i32 {
    // SAFETY: installed only on ISpatialAudioObjectRenderStream::ActivateSpatialAudioObject.
    unsafe {
        let Some(address) = STREAM_OBJECT.original(table(this)) else {
            return E_FAIL.0;
        };
        let original = std::mem::transmute::<usize, ActivateObject>(address);
        let hr = original(this, kind, out);
        if hr >= 0
            && !out.is_null()
            && !(*out).is_null()
            && !OBJECT_BUFFER.install(table(*out), GET_BUFFER, get_buffer as GetBuffer as usize)
        {
            tracing::warn!("audio spatial downmix: ISpatialAudioObjectBase::GetBuffer hook unavailable");
        }
        hr
    }
}

struct ObjectBuffer {
    object: Obj,
    data: *mut u8,
    len: usize,
}

impl ObjectBuffer {
    fn kind(&self) -> u32 {
        let mut kind = AudioObjectType(0);
        // SAFETY: retained object implements ISpatialAudioObjectBase.
        unsafe {
            let vt = table(self.object).cast::<ISpatialAudioObjectBase_Vtbl>();
            if ((*vt).GetAudioObjectType)(self.object.cast(), &mut kind).is_err() {
                return 0;
            }
        }
        kind.0 as u32
    }
}

impl Drop for ObjectBuffer {
    fn drop(&mut self) {
        // SAFETY: retained with AddRef in get_buffer.
        unsafe { release(self.object) };
    }
}

struct PcmUpdate {
    downmix: bool,
    frames: u32,
    stream: Obj,
    buffers: [Option<ObjectBuffer>; MAX_OBJECTS],
    incomplete: bool,
}

thread_local! {
    static PCM_UPDATE: RefCell<Option<PcmUpdate>> = const { RefCell::new(None) };
}

unsafe extern "system" fn begin(this: Obj, available: *mut u32, frames: *mut u32) -> i32 {
    // SAFETY: installed only on BeginUpdatingAudioObjects.
    unsafe {
        let Some(address) = STREAM_BEGIN.original(table(this)) else {
            return E_FAIL.0;
        };
        let original = std::mem::transmute::<usize, Begin>(address);
        let hr = original(this, available, frames);
        if hr < 0 {
            return hr;
        }
        let frame_count = if frames.is_null() { 0 } else { *frames };
        // Never block on the audio callback thread; skip this update on lock contention.
        let downmix = DOWNMIX_STREAMS.try_lock().is_ok_and(|streams| streams.get(this));
        if downmix && frame_count > 0 {
            PCM_UPDATE.with(|cell| {
                *cell.borrow_mut() = Some(PcmUpdate {
                    downmix: true,
                    frames: frame_count,
                    stream: this,
                    buffers: [const { None }; MAX_OBJECTS],
                    incomplete: false,
                });
            });
        }
        hr
    }
}

unsafe extern "system" fn get_buffer(this: Obj, data: *mut *mut u8, len: *mut u32) -> i32 {
    // SAFETY: installed only on ISpatialAudioObjectBase::GetBuffer.
    unsafe {
        let Some(address) = OBJECT_BUFFER.original(table(this)) else {
            return E_FAIL.0;
        };
        let original = std::mem::transmute::<usize, GetBuffer>(address);
        let hr = original(this, data, len);
        if hr < 0 || data.is_null() || len.is_null() {
            return hr;
        }
        let ptr = *data;
        let bytes = *len as usize;
        PCM_UPDATE.with(|cell| {
            let mut slot = cell.borrow_mut();
            let Some(update) = slot.as_mut().filter(|u| u.downmix && !u.incomplete) else {
                return;
            };
            if ptr.is_null() || bytes == 0 || bytes > MAX_OBJECT_BYTES {
                update.incomplete = true;
                return;
            }
            if let Some(empty) = update.buffers.iter_mut().find(|b| b.is_none()) {
                add_ref(this);
                *empty = Some(ObjectBuffer { object: this, data: ptr, len: bytes });
            } else {
                update.incomplete = true;
            }
        });
        hr
    }
}

unsafe extern "system" fn end(this: Obj) -> i32 {
    let pcm = PCM_UPDATE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_some_and(|u| u.stream == this) {
            slot.take()
        } else {
            None
        }
    });
    if let Some(update) = pcm.as_ref().filter(|u| u.downmix && !u.incomplete) {
        let buffers = update.buffers.iter().flatten().map(|b| (b.kind(), b.data, b.len));
        // SAFETY: retained objects are live until EndUpdatingAudioObjects and writes have finished.
        if unsafe { audio_downmix::fold(update.frames, buffers) } {
            static FOLDED_ONCE: AtomicBool = AtomicBool::new(false);
            if !FOLDED_ONCE.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    frames = update.frames,
                    "audio spatial downmix: folded first 7.1.4 frame to stereo (FL/FR)"
                );
            }
        }
    }
    // SAFETY: installed only on EndUpdatingAudioObjects.
    unsafe {
        let Some(address) = STREAM_END.original(table(this)) else {
            return E_FAIL.0;
        };
        let original = std::mem::transmute::<usize, End>(address);
        original(this)
    }
}
