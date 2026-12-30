//! Direct zero-staging asynchronous `COPY`-queue offload for `rows_in_place` texture readbacks.
//!
//! Normally `Recorder::rows_in_place` records `CopyTextureRegion` from VRAM into CPU-cached
//! `WRITE_BACK` `L0` system memory directly on the Graphics queue, costing `~0.41 ms/fr` plus a
//! `~0.51 ms/fr` drain gap (`~0.93 ms/fr` combined).
//!
//! With direct zero-staging v3:
//! 1. The Graphics queue transitions the written `in_place` textures to `COMMON` (`Layout::Home`)
//!    and records **zero** `CopyTextureRegion` calls — no VRAM staging buffer, no double copy.
//! 2. After `ExecuteCommandLists`, `flush()` signals `trigger` on `gfx_queue` and sends the batch
//!    down a lock-free channel to the dedicated `pc-readback` thread (`~1 µs` inside `card.going`).
//! 3. `pc-readback` waits on `trigger`, records `CopyTextureRegion(host_buf, COMMON_tex)` directly
//!    on the `D3D12_COMMAND_LIST_TYPE_COPY` queue (D3D12 auto-promotes `COMMON -> COPY_SOURCE` and
//!    decays back to `COMMON` on execute finish), executes it over DMA, and signals `done`.
//! 4. `Submission::land()` holds `Word::reached()` until `done >= l.readback_done`, preserving
//!    zero-race CPU visibility while keeping `rows_in_place` 100% off the Graphics queue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, INFINITE, SetThreadPriority, THREAD_PRIORITY_HIGHEST, WaitForSingleObject,
};

use super::submit::lock;
use super::textures::Tex;
use crate::d3d::err;

const MAX_SLOTS: usize = 6;

/// Whether direct zero-staging async `COPY`-queue readback offload is enabled (default ON; `LARP_ASYNC_READBACK=0` opts out).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_ASYNC_READBACK")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

pub(super) fn defer_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_RB_DEFER_WAIT").is_ok_and(|v| v.trim() == "0"))
}

/// Opt-in diagnostic (`LARP_RB_DIAG=1`): logs async readback volume (MiB/fr, entries/fr,
/// top `(WxH fmt=F)` buckets) and deferred-wait overlap stats.
pub(super) fn diag_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_RB_DIAG")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

#[derive(Default)]
pub(super) struct RbDiag {
    batches: AtomicU64,
    entries: AtomicU64,
    bytes: AtomicU64,
    gfx_submits: AtomicU64,
    waits_issued: AtomicU64,
    waits_deferred: AtomicU64,
    buckets: Mutex<std::collections::HashMap<(u32, u32, u32), (u64, u64)>>,
}

static RB_DIAG: OnceLock<RbDiag> = OnceLock::new();

impl RbDiag {
    pub(super) fn record_entries(&self, items: &[(u32, u32, u32, u64)]) {
        if items.is_empty() {
            return;
        }
        self.batches.fetch_add(1, Relaxed);
        self.entries.fetch_add(items.len() as u64, Relaxed);
        let mut total_bytes = 0u64;
        {
            let mut map = lock(&self.buckets);
            for &(w, h, fmt, bytes) in items {
                total_bytes += bytes;
                let entry = map.entry((w, h, fmt)).or_insert((0, 0));
                entry.0 += 1;
                entry.1 += bytes;
            }
        }
        self.bytes.fetch_add(total_bytes, Relaxed);
    }

    pub(super) fn record_submit(&self, had_pending: bool, waited: bool) {
        self.gfx_submits.fetch_add(1, Relaxed);
        if waited {
            self.waits_issued.fetch_add(1, Relaxed);
        } else if had_pending {
            self.waits_deferred.fetch_add(1, Relaxed);
        }
    }

    pub(super) fn line(&self, frames: u64) -> String {
        let frames = frames.max(1) as f64;
        let batches = self.batches.load(Relaxed);
        let entries = self.entries.load(Relaxed);
        let bytes = self.bytes.load(Relaxed);
        let submits = self.gfx_submits.load(Relaxed);
        let issued = self.waits_issued.load(Relaxed);
        let deferred = self.waits_deferred.load(Relaxed);
        let mut top: Vec<((u32, u32, u32), (u64, u64))> = lock(&self.buckets).iter().map(|(&k, &v)| (k, v)).collect();
        top.sort_by(|a, b| b.1.1.cmp(&a.1.1).then_with(|| b.1.0.cmp(&a.1.0)));
        let top_str = if top.is_empty() {
            "none".to_owned()
        } else {
            top.into_iter()
                .take(5)
                .map(|((w, h, fmt), (cnt, b))| format!("{w}x{h} fmt={fmt} ({cnt}x, {:.1}MiB)", b as f64 / (1024.0 * 1024.0)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "readback diag: batches={batches} entries={entries} ({:.2}/fr) {:.2}MiB/fr | gfx_submits={submits} waits_issued={issued} waits_deferred={deferred} | top: {top_str}",
            entries as f64 / frames,
            bytes as f64 / (1024.0 * 1024.0) / frames,
        )
    }
}

pub(super) fn diag_record_batch(entries: &[ReadbackEntry]) {
    if !diag_enabled() || entries.is_empty() {
        return;
    }
    let items: Vec<(u32, u32, u32, u64)> =
        entries.iter().map(|e| (e.footprint.Width, e.footprint.Height, e.footprint.Format.0 as u32, e.bytes)).collect();
    RB_DIAG.get_or_init(RbDiag::default).record_entries(&items);
}

pub(super) fn diag_record_submit(had_pending: bool, waited: bool) {
    if !diag_enabled() {
        return;
    }
    RB_DIAG.get_or_init(RbDiag::default).record_submit(had_pending, waited);
}

pub(super) fn diag_line(frames: u64) -> Option<String> {
    diag_enabled().then(|| RB_DIAG.get_or_init(RbDiag::default).line(frames))
}

/// Only InPlace textures can be read by the DMA queue. Tex::id names the live
/// texture, not a recyclable engine object address. An opaque list poisons the group.
#[derive(Default)]
pub(crate) struct Uses {
    ids: Vec<u32>,
    pub(super) unknown: bool,
}

impl Uses {
    #[cfg(test)]
    pub(super) fn known(ids: &[u32]) -> Self {
        Self { ids: ids.to_vec(), unknown: false }
    }

    pub(super) fn texture(&mut self, t: &Tex) {
        if t.in_place.is_some() && !self.ids.contains(&t.id) {
            self.ids.push(t.id);
        }
    }

    pub(super) fn merge(&mut self, other: Option<&Self>) {
        match other {
            Some(other) if !other.unknown => self.ids.extend_from_slice(&other.ids),
            _ => self.unknown = true,
        }
    }

    pub(super) fn clear(&mut self) {
        self.ids.clear();
        self.unknown = false;
    }
}

/// Published at enqueue, not when the worker happens to pick up the job. Later
/// non-conflicting submissions must NOT consume the obligation to wait.
#[derive(Default)]
pub(super) struct Pending(VecDeque<(u64, Vec<u32>)>);

impl Pending {
    pub(super) fn push(&mut self, value: u64, ids: Vec<u32>) {
        self.0.push_back((value, ids));
    }

    pub(super) fn required(&mut self, uses: &Uses, through: u64) -> Option<u64> {
        while self.0.front().is_some_and(|(val, _)| *val <= through) {
            self.0.pop_front();
        }
        self.0.iter().rev().find_map(|(val, ids)| {
            (uses.unknown || ids.iter().any(|id| uses.ids.contains(id))).then_some(*val)
        })
    }

    pub(super) fn latest(&self) -> u64 {
        self.0.back().map_or(0, |(v, _)| *v)
    }
}

pub(crate) struct ReadbackEntry {
    pub(crate) dst: ID3D12Resource,
    pub(crate) dst_off: u64,
    pub(crate) footprint: D3D12_SUBRESOURCE_FOOTPRINT,
    pub(crate) bytes: u64,
    /// Keeps the source texture (and its `InPlace` backing) alive until the DMA finishes.
    pub(crate) tex: Arc<Tex>,
}

pub(crate) struct ReadbackBatch {
    pub(crate) slot: usize,
    pub(crate) entries: Vec<ReadbackEntry>,
}

struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    done_val: u64,
    in_use: bool,
    held: Vec<ReadbackEntry>,
}

// SAFETY: D3D12 resources, allocators, and command lists are protected by the `slots` mutex.
unsafe impl Send for Slot {}

struct Shared {
    queue: ID3D12CommandQueue,
    trigger: ID3D12Fence,
    done: ID3D12Fence,
    slots: Mutex<Vec<Slot>>,
    batches: AtomicU64,
    bytes: AtomicU64,
    slot_waits: AtomicU64,
}

// SAFETY: D3D12 queue and fences are thread-safe; `slots` is mutex-protected.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

struct WaitEvent(HANDLE);

impl WaitEvent {
    fn new() -> Result<Self, String> {
        // SAFETY: anonymous auto-reset Win32 event.
        let h = unsafe { CreateEventW(None, false, false, None) }.map_err(err("an event for async readback waits"))?;
        Ok(Self(h))
    }
}

impl Drop for WaitEvent {
    fn drop(&mut self) {
        // SAFETY: owned Win32 handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

// SAFETY: Win32 event handles can be shared across threads.
unsafe impl Send for WaitEvent {}
unsafe impl Sync for WaitEvent {}

pub(crate) struct ReadbackQueue {
    device: ID3D12Device,
    shared: Arc<Shared>,
    next_val: AtomicU64,
    wait_ev: WaitEvent,
    tx: Option<Sender<(u64, Vec<ReadbackBatch>)>>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for ReadbackQueue {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl ReadbackQueue {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Self, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        };
        // SAFETY: plain D3D12 creations.
        let (queue, trigger, done) = unsafe {
            let queue = device.CreateCommandQueue(&desc).map_err(err("a copy queue for readbacks"))?;
            let trigger = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a trigger fence for readbacks"))?;
            let done = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a done fence for readbacks"))?;
            (queue, trigger, done)
        };
        let wait_ev = WaitEvent::new()?;
        let shared = Arc::new(Shared {
            queue,
            trigger,
            done,
            slots: Mutex::new(Vec::with_capacity(MAX_SLOTS)),
            batches: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            slot_waits: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::channel::<(u64, Vec<ReadbackBatch>)>();
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("pc-readback".into())
            .spawn(move || {
                // SAFETY: raises only this worker thread's priority so DMA submission stays prompt.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                while let Ok((val, batches)) = rx.recv() {
                    if let Err(why) = Self::dispatch_on_copy(&worker_shared, val, batches) {
                        tracing::warn!("PC renderer: async readback copy dispatch failed: {why}");
                        // A CPU signal could falsely complete older DMA still in flight.
                        // SAFETY: the worker owns the COPY queue and signals in enqueue order.
                        let _ = unsafe { worker_shared.queue.Signal(&worker_shared.done, val) };
                    }
                }
            })
            .map_err(|e| format!("starting async readback worker: {e}"))?;
        Ok(ReadbackQueue {
            device: device.clone(),
            shared,
            next_val: AtomicU64::new(0),
            wait_ev,
            tx: Some(tx),
            worker: Some(worker),
        })
    }

    pub(crate) fn done_fence(&self) -> &ID3D12Fence {
        &self.shared.done
    }

    pub(crate) fn completed(&self) -> u64 {
        // SAFETY: plain query.
        unsafe { self.shared.done.GetCompletedValue() }
    }

    /// Acquires a free ring slot (only allocator + closed copy list; zero staging VRAM!).
    pub(crate) fn acquire(&self) -> Result<usize, String> {
        loop {
            let wait_for = {
                let mut slots = lock(&self.shared.slots);
                let completed = self.completed();
                for s in slots.iter_mut() {
                    if s.in_use && s.done_val <= completed {
                        s.in_use = false;
                        s.done_val = 0;
                        s.held.clear();
                    }
                }
                if let Some((i, s)) = slots.iter_mut().enumerate().find(|(_, s)| !s.in_use) {
                    s.in_use = true;
                    s.done_val = u64::MAX;
                    return Ok(i);
                }
                if slots.len() < MAX_SLOTS {
                    // SAFETY: plain D3D12 creations; list starts closed.
                    let (allocator, list) = unsafe {
                        let a: ID3D12CommandAllocator = self
                            .device
                            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)
                            .map_err(err("a copy allocator for readbacks"))?;
                        let l: ID3D12GraphicsCommandList = self
                            .device
                            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None)
                            .map_err(err("a copy list for readbacks"))?;
                        l.Close().map_err(err("closing a new copy list"))?;
                        (a, l)
                    };
                    let i = slots.len();
                    slots.push(Slot { allocator, list, done_val: u64::MAX, in_use: true, held: Vec::new() });
                    return Ok(i);
                }
                slots.iter().map(|s| s.done_val).filter(|&v| v != u64::MAX).min()
            };
            self.shared.slot_waits.fetch_add(1, Relaxed);
            if let Some(target) = wait_for {
                // SAFETY: waits on our persistent auto-reset Win32 event until `done >= target`.
                unsafe {
                    if self.shared.done.GetCompletedValue() < target
                        && self.shared.done.SetEventOnCompletion(target, self.wait_ev.0).is_ok()
                    {
                        WaitForSingleObject(self.wait_ev.0, INFINITE);
                    }
                }
            } else {
                std::thread::yield_now();
            }
        }
    }

    /// Releases a slot whose Graphics list was discarded before submission.
    pub(crate) fn release(&self, slot: usize) {
        let mut slots = lock(&self.shared.slots);
        if let Some(s) = slots.get_mut(slot) {
            s.in_use = false;
            s.done_val = 0;
            s.held.clear();
        }
    }

    /// Fast hot-path enqueue called while holding `card.going`: only signals `trigger` on `gfx_queue`
    /// and sends the batch to the dedicated `pc-readback` worker thread (~1 µs).
    pub(crate) fn enqueue(&self, gfx_queue: &ID3D12CommandQueue, batches: Vec<ReadbackBatch>) -> Result<u64, String> {
        if batches.is_empty() {
            return Ok(0);
        }
        let val = self.next_val.fetch_add(1, Relaxed) + 1;
        // SAFETY: queue and fence live as long as `self`.
        unsafe {
            gfx_queue.Signal(&self.shared.trigger, val).map_err(err("signalling readback trigger"))?;
        }
        let tx = self.tx.as_ref().ok_or("async readback worker stopped")?;
        if tx.send((val, batches)).is_err() {
            return Err("async readback worker channel closed".into());
        }
        Ok(val)
    }

    fn dispatch_on_copy(shared: &Shared, val: u64, batches: Vec<ReadbackBatch>) -> Result<(), String> {
        // SAFETY: trigger fence is already queued on `gfx_queue`.
        unsafe {
            shared.queue.Wait(&shared.trigger, val).map_err(err("waiting for readback trigger"))?;
        }
        let mut cmd_lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(batches.len());
        let mut total_bytes = 0u64;
        {
            let mut slots = lock(&shared.slots);
            for batch in batches {
                let s = &mut slots[batch.slot];
                // SAFETY: slot is owned exclusively by this batch; allocator & list are idle.
                // Source textures were transitioned to `COMMON` on the Graphics queue before `trigger`;
                // D3D12 auto-promotes `COMMON -> COPY_SOURCE` and decays back to `COMMON` on execute end.
                unsafe {
                    s.allocator.Reset().map_err(err("resetting readback copy allocator"))?;
                    s.list.Reset(&s.allocator, None).map_err(err("resetting readback copy list"))?;
                    for e in &batch.entries {
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::ManuallyDrop::new(Some(e.dst.clone())),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                    Offset: e.dst_off,
                                    Footprint: e.footprint,
                                },
                            },
                        };
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::ManuallyDrop::new(Some(e.tex.resource.clone())),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                        };
                        s.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                        std::mem::ManuallyDrop::drop(&mut { to }.pResource);
                        std::mem::ManuallyDrop::drop(&mut { from }.pResource);
                        total_bytes += e.bytes;
                    }
                    s.list.Close().map_err(err("closing readback copy list"))?;
                }
                let raw: ID3D12CommandList =
                    windows::core::Interface::cast(&s.list).map_err(err("casting readback copy list"))?;
                cmd_lists.push(Some(raw));
                s.done_val = val;
                s.held = batch.entries;
            }
        }
        if !cmd_lists.is_empty() {
            // SAFETY: closed copy lists referencing resources held in `slot.held` until `done >= val`.
            unsafe {
                shared.queue.ExecuteCommandLists(&cmd_lists);
                shared.queue.Signal(&shared.done, val).map_err(err("signalling readback done"))?;
            }
            shared.batches.fetch_add(cmd_lists.len() as u64, Relaxed);
            shared.bytes.fetch_add(total_bytes, Relaxed);
        } else {
            // SAFETY: keep the signal ordered behind all earlier copies.
            unsafe { shared.queue.Signal(&shared.done, val).map_err(err("signalling empty readback done"))? };
        }
        Ok(())
    }

    pub(crate) fn line(&self) -> String {
        let slots = lock(&self.shared.slots);
        format!(
            "async readback (direct zero-staging): {} batches, {} MiB, {} slot waits, {} slots",
            self.shared.batches.load(Relaxed),
            self.shared.bytes.load(Relaxed) >> 20,
            self.shared.slot_waits.load(Relaxed),
            slots.len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

    #[test]
    fn direct_copy_queue_readback_matches_source_bytes() {
        let Some(gpu) = Gpu::get() else { return };
        let rq = ReadbackQueue::new(&gpu.device).expect("readback queue");
        let w = 128u32;
        let h = 64u32;
        let row_bytes = (w * 4) as usize;
        let pitch = (row_bytes.next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize)) as u32;
        let total = u64::from(pitch) * u64::from(h);

        let pattern: Vec<u8> = (0..total as usize).map(|i| ((i.wrapping_mul(37)) ^ (i >> 8)) as u8).collect();
        let make_buf = |heap_type: D3D12_HEAP_TYPE, cpu: D3D12_CPU_PAGE_PROPERTY, pool: D3D12_MEMORY_POOL| -> ID3D12Resource {
            let hp = D3D12_HEAP_PROPERTIES { Type: heap_type, CPUPageProperty: cpu, MemoryPoolPreference: pool, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: total,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut r = None;
            // SAFETY: test buffer creation.
            unsafe { gpu.device.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r).unwrap() };
            r.unwrap()
        };

        let upload = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_MEMORY_POOL_UNKNOWN);
        let host = make_buf(D3D12_HEAP_TYPE_CUSTOM, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_MEMORY_POOL_L0);
        // SAFETY: mapping upload buffer for test fill.
        unsafe {
            let mut p = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(pattern.as_ptr(), p.cast::<u8>(), pattern.len());
            upload.Unmap(0, None);
        }

        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(w),
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let mut tex_res: Option<ID3D12Resource> = None;
        let def_hp = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        // SAFETY: test texture creation.
        unsafe { gpu.device.CreateCommittedResource(&def_hp, D3D12_HEAP_FLAG_NONE, &tex_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut tex_res).unwrap() };
        let tex_res = tex_res.unwrap();
        let tex = Arc::new(Tex {
            resource: tex_res.clone(),
            near: false,
            id: 1,
            title: super::super::textures::Shape {
                dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32,
                width: u64::from(w),
                height: h,
                depth: 1,
                mips: 1,
                format: DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
                samples: 1,
                flags: 0,
            },
            format: DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
            casts: Vec::new(),
            flags: 0,
            planes: 1,
            twins: [None, None],
            bytes: total,
            in_place: None,
            laid: 0,
            used: super::super::stale::Used::now(),
        });

        let fp = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: w, Height: h, Depth: 1, RowPitch: pitch };
        // Graphics queue fills texture and transitions back to COMMON (zero CopyTextureRegion readback!).
        gpu.run(|list| {
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(upload.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: fp } },
            };
            let tex_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(tex_res.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            // SAFETY: valid test copy locations; transition tex COPY_DEST -> COMMON before trigger.
            unsafe {
                list.CopyTextureRegion(&tex_loc, 0, 0, 0, &src_loc, None);
                let mut barrier = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                            pResource: std::mem::ManuallyDrop::new(Some(tex_res.clone())),
                            Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                            StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                            StateAfter: D3D12_RESOURCE_STATE_COMMON,
                        }),
                    },
                };
                list.ResourceBarrier(std::slice::from_ref(&barrier));
                let mut tr = std::mem::ManuallyDrop::take(&mut barrier.Anonymous.Transition);
                std::mem::ManuallyDrop::drop(&mut tr.pResource);
                std::mem::ManuallyDrop::drop(&mut { src_loc }.pResource);
                std::mem::ManuallyDrop::drop(&mut { tex_loc }.pResource);
            }
        });
        let slot = rq.acquire().expect("acquire slot");
        let batch = ReadbackBatch {
            slot,
            entries: vec![ReadbackEntry { dst: host.clone(), dst_off: 0, footprint: fp, bytes: total, tex }],
        };
        let done_val = rq.enqueue(&gpu.queue, vec![batch]).expect("enqueue direct readback");
        assert!(done_val > 0);
        // SAFETY: wait for copy queue completion and verify every row byte-for-byte.
        unsafe {
            if rq.done_fence().GetCompletedValue() < done_val {
                let ev = WaitEvent::new().unwrap();
                rq.done_fence().SetEventOnCompletion(done_val, ev.0).unwrap();
                WaitForSingleObject(ev.0, INFINITE);
            }
            let mut p = std::ptr::null_mut();
            host.Map(0, None, Some(&mut p)).unwrap();
            let got = std::slice::from_raw_parts(p.cast::<u8>(), total as usize);
            for y in 0..h as usize {
                let off = y * pitch as usize;
                assert_eq!(&got[off..off + row_bytes], &pattern[off..off + row_bytes], "row {y} mismatch");
            }
            host.Unmap(0, None);
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "{}", complaints.join(" | "));
    }

    #[test]
    fn rb_diag_aggregates_volume_and_wait_overlap() {
        let diag = RbDiag::default();
        diag.record_entries(&[(256, 256, 28, 1 << 20), (128, 128, 28, 2 << 19)]);
        diag.record_entries(&[(256, 256, 28, 1 << 20)]);
        diag.record_submit(true, false);
        diag.record_submit(true, true);
        diag.record_submit(false, false);
        let line = diag.line(2);
        assert!(line.contains("batches=2 entries=3 (1.50/fr) 1.50MiB/fr"), "{line}");
        assert!(line.contains("gfx_submits=3 waits_issued=1 waits_deferred=1"), "{line}");
        assert!(line.contains("256x256 fmt=28 (2x, 2.0MiB)"), "{line}");
    }
}
