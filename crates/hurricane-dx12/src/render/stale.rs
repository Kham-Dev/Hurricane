//! Tracks render-target textures that are no longer written to so forgotten targets
//! (loading-screen duplicates, old map/photo/scope buffers) are deprioritized first
//! under VRAM pressure and reclaimed when VRAM is short.
//!
//! By default Windows ranks any render-target texture above streamed world/clothing
//! textures, so forgotten targets could force live clothing textures out of an 8 GB
//! card. Targets whose engine memory was overwritten (`OLD` frames) or duplicate
//! frame-sized buffers untouched for `OLD_PICTURE` frames are demoted to
//! `D3D12_RESIDENCY_PRIORITY_MINIMUM` (and restored immediately if ever written again).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Frames without a write before an overwritten render target counts as stale (~2 min at 30 fps).
pub(super) const OLD: u32 = 3600;
/// Frames without a write before a duplicate frame-sized render target counts as stale.
pub(super) const OLD_PICTURE: u32 = 1200;
/// Scan cadence in frames.
const EVERY: u32 = 600;
/// Recent-write window used to identify the active frame's render-target dimensions.
const LATELY: u32 = 600;
/// Minimum count of recently written non-square targets of one size to qualify as frame buffers.
const PICTURES: usize = 8;
const WIDE: u64 = 640;

static NOW: AtomicU32 = AtomicU32::new(0);

/// Advances the frame counter and returns `Some(now)` whenever it is time to scan for stale targets.
pub(super) fn frame() -> Option<u32> {
    let now = NOW.fetch_add(1, Relaxed) + 1;
    now.is_multiple_of(EVERY).then_some(now)
}

/// Rounds dimensions up to 32 px so aligned duplicate buffers (e.g. 1920x1088 vs 1920x1080) match.
fn rounded(size: [u64; 2]) -> [u64; 2] {
    size.map(|n| n.next_multiple_of(32))
}

/// Last-written frame and residency demotion state for a render-target texture.
pub(super) struct Used {
    last: AtomicU32,
    least: AtomicBool,
}

impl Used {
    pub(super) fn now() -> Used {
        Used { last: AtomicU32::new(NOW.load(Relaxed)), least: AtomicBool::new(false) }
    }

    /// Marks the target active on this frame. Returns `true` if it had been demoted and needs priority restored.
    #[inline]
    pub(super) fn again(&self) -> bool {
        let now = NOW.load(Relaxed);
        if self.last.load(Relaxed) != now {
            self.last.store(now, Relaxed);
        }
        self.least.load(Relaxed) && self.least.swap(false, Relaxed)
    }

    pub(super) fn last(&self) -> u32 {
        self.last.load(Relaxed)
    }

    pub(super) fn is_least(&self) -> bool {
        self.least.load(Relaxed)
    }

    /// Marks the target demoted. Returns `true` on the transition `false -> true`.
    pub(super) fn goes_first(&self) -> bool {
        !self.least.swap(true, Relaxed)
    }

    #[cfg(test)]
    pub(super) fn was(&self, frame: u32) {
        self.last.store(frame, Relaxed);
    }
}

pub(super) fn is_old(last: u32, now: u32) -> bool {
    now.saturating_sub(last) >= OLD
}

/// Snapshot of a render target's engine address, size, dimensions, and last-written frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lies {
    pub(super) at: u64,
    pub(super) bytes: u64,
    pub(super) size: [u64; 2],
    pub(super) last: u32,
}

/// Identifies targets that are no longer part of any active frame:
/// - untouched for `OLD` frames and overlapped in engine memory by a more recently written target;
/// - untouched for `OLD_PICTURE` frames and matching the rounded non-square frame buffer size.
pub(super) fn over_with(all: &[Lies], now: u32) -> Vec<bool> {
    let mut sizes: Vec<([u64; 2], usize)> = Vec::new();
    for l in all.iter().filter(|l| l.size[0] >= WIDE && l.size[0] != l.size[1] && now.saturating_sub(l.last) < LATELY) {
        match sizes.iter_mut().find(|(size, _)| *size == rounded(l.size)) {
            Some((_, n)) => *n += 1,
            None => sizes.push((rounded(l.size), 1)),
        }
    }
    let picture = |l: &Lies| l.size[0] != l.size[1] && sizes.iter().any(|&(size, n)| size == rounded(l.size) && n >= PICTURES);
    let over = |l: &Lies| l.at != 0 && all.iter().any(|o| o.last > l.last && o.at != 0 && o.at < l.at.saturating_add(l.bytes) && l.at < o.at.saturating_add(o.bytes));
    all.iter().map(|l| (now.saturating_sub(l.last) >= OLD_PICTURE && picture(l)) || (is_old(l.last, now) && over(l))).collect()
}

/// Sets D3D12 residency priority for `these` to `MINIMUM` (`least = true`) or restores picture priority (`least = false`).
pub(super) fn count(these: &[&ID3D12Resource], least: bool) {
    let Some(one) = these.first() else { return };
    if !least {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain COM device query on a live resource.
        if unsafe { one.GetDevice(&mut device) }.is_ok()
            && let Some(device) = device
        {
            super::card::stays_as_pictures(&device, these);
        }
        return;
    }
    let how = vec![D3D12_RESIDENCY_PRIORITY_MINIMUM; these.len()];
    let all: Vec<Option<ID3D12Pageable>> = these.iter().map(|r| r.cast().ok()).collect();
    let mut device: Option<ID3D12Device1> = None;
    // SAFETY: live committed resources; both slices outlive the call.
    unsafe {
        if one.GetDevice(&mut device).is_ok()
            && let Some(device) = device
        {
            let _ = device.SetResidencyPriority(all.len() as u32, all.as_ptr(), how.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_IS: u32 = 10 * OLD;

    fn lies(at: u64, size: [u64; 2], ago: u32) -> Lies {
        Lies { at, bytes: size[0] * size[1] * 4, size, last: NOW_IS - ago }
    }

    #[test]
    fn overwritten_old_target_is_detected() {
        let map = [1024, 1024];
        let all = [
            lies(0x1000_0000, map, OLD),
            lies(0x1000_0000 + (4 << 20) - 0x1000, map, 5),
            lies(0x1100_0000, map, 5 * OLD),
            lies(0x1200_0000, map, 3 * OLD),
            lies(0x1200_0000, map, 2 * OLD),
            lies(0x1000_0000, map, OLD - 1),
            lies(0, map, 5 * OLD),
        ];
        assert_eq!(over_with(&all, NOW_IS), [true, false, false, true, false, false, false]);
    }

    #[test]
    fn duplicate_frame_sized_target_is_detected() {
        let (frame, other, map) = ([2560, 1440], [1920, 1080], [2048, 2048]);
        let mut all: Vec<Lies> = (0..PICTURES as u64).flat_map(|i| [lies(0, frame, 1), lies(0, map, 1), lies(0x10_0000 * i, [64, 32], 1)]).collect();
        all.extend((1..PICTURES).map(|_| lies(0, other, 1)));
        let n = all.len();
        all.extend([lies(0, frame, OLD_PICTURE), lies(0, frame, OLD_PICTURE - 1), lies(0, map, 9 * OLD), lies(0, other, 9 * OLD), lies(0, [64, 32], 9 * OLD)]);
        let found = over_with(&all, NOW_IS);
        assert!(!found[..n].contains(&true));
        assert_eq!(found[n..], [true, false, false, false, false]);
    }

    #[test]
    fn rounded_duplicate_frame_sizes_match() {
        for (frame, set, other) in [([3840, 2160], [3840, 2176], [3840, 2208]), ([1920, 1080], [1920, 1088], [1920, 1024]), ([2560, 1440], [2560, 1440], [2560, 1472])] {
            let mut all = vec![lies(0, frame, 1); PICTURES];
            all.extend([lies(0, set, OLD_PICTURE), lies(0, set, 1), lies(0, other, OLD_PICTURE)]);
            assert_eq!(over_with(&all, NOW_IS)[PICTURES..], [true, false, false], "{frame:?}");
        }
    }

    #[test]
    fn used_restores_priority_when_touched() {
        let used = Used::now();
        assert!(!used.again() && !used.is_least());
        assert!(used.goes_first() && !used.goes_first() && used.is_least());
        assert!(used.again() && !used.again() && !used.is_least());
    }
}
