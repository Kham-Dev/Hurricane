//! Dirty-range buffer upload diffing: recurring read-only GPU buffers (16 KiB–4 MiB) are
//! compared against a CPU shadow copy in 4 KiB pages with AVX2 so only modified ranges cross PCIe.
//!
//! `LARP_PC_RENDER_CHANGED=0` disables diffing.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

const LEAST: usize = 8 << 10;
const MOST: usize = 16 << 20;
const ROOM: usize = 192 << 20;
const PART: usize = 4096;
const RUN: usize = 256 << 10;
const LOOKS: u32 = 16;
const TOO_MANY: u64 = 85;

#[inline]
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_PC_RENDER_CHANGED")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

#[derive(Default)]
struct Kept {
    times: u32,
    looks: u32,
    other: u64,
    place: u64,
    vain: bool,
    was: Vec<u8>,
}

/// Per-buffer entry stored in `All::kept`. `evicted` lets `write()` detect invalidation with a
/// single atomic load instead of re-acquiring the global map lock.
#[derive(Default)]
struct Entry {
    evicted: AtomicBool,
    state: Mutex<Kept>,
}

/// Disjoint intervals `[address, address + len)` currently tracked for dirty-range diffing.
#[derive(Default)]
struct All {
    kept: BTreeMap<u64, (usize, Arc<Entry>)>,
    longest: usize,
}

impl All {
    #[inline]
    fn has_overlap(&self, address: u64, len: u64, but: Option<u64>) -> bool {
        let from = address.saturating_sub(self.longest as u64);
        let to = address.saturating_add(len.max(1));
        self.kept
            .range(from..to)
            .any(|(&at, &(n, _))| at.saturating_add(n as u64) > address && Some(at) != but)
    }
}

#[derive(Default)]
pub(super) struct Changed {
    all: RwLock<All>,
    count: AtomicUsize,
    room: AtomicUsize,
    pub(super) looks: AtomicU64,
    pub(super) sent: AtomicU64,
    pub(super) spared: AtomicU64,
    pub(super) vain: AtomicU64,
    pub(super) unfit: AtomicU64,
}

impl Changed {
    #[inline]
    fn read(&self) -> RwLockReadGuard<'_, All> {
        self.all.read().unwrap_or_else(PoisonError::into_inner)
    }

    #[inline]
    fn write_map(&self) -> RwLockWriteGuard<'_, All> {
        self.all.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn takes(len: usize) -> bool {
        (LEAST..=MOST).contains(&len)
    }

    /// Invalidates shadow copies overlapping `[address, address + len)`.
    ///
    /// Fast path takes only a shared read lock and exits with zero allocations when no tracked
    /// interval overlaps (the common case for >99% of buffer creates, releases, and non-diffed puts).
    pub(super) fn other(&self, address: u64, len: u64) {
        if self.count.load(Relaxed) == 0 {
            return;
        }
        {
            let all = self.read();
            if !all.has_overlap(address, len, None) {
                return;
            }
        }
        self.forget(&mut self.write_map(), address, len, None);
    }

    fn forget(&self, all: &mut All, address: u64, len: u64, but: Option<u64>) {
        let from = address.saturating_sub(all.longest as u64);
        let to = address.saturating_add(len.max(1));
        let mut stack = [0u64; 8];
        let mut stack_len = 0usize;
        let mut spill = Vec::new();
        for (&at, &(n, _)) in all.kept.range(from..to) {
            if at.saturating_add(n as u64) > address && Some(at) != but {
                if stack_len < stack.len() {
                    stack[stack_len] = at;
                    stack_len += 1;
                } else {
                    spill.push(at);
                }
            }
        }
        if stack_len == 0 {
            return;
        }
        for at in stack[..stack_len].iter().copied().chain(spill) {
            let Some((_, entry)) = all.kept.remove(&at) else { continue };
            entry.evicted.store(true, Release);
            if let Ok(mut kept) = entry.state.try_lock() {
                self.room.fetch_sub(std::mem::take(&mut kept.was).len(), Relaxed);
                kept.vain = true;
            }
        }
        self.count.store(all.kept.len(), Relaxed);
    }

    /// Diffs `from[..len]` against the shadow copy for `address` in backing `place` and invokes
    /// `put(offset, ptr, bytes)` only for modified 4 KiB ranges.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes for the duration of this call.
    pub(super) unsafe fn write(
        &self,
        address: u64,
        place: u64,
        from: *const u8,
        len: usize,
        mut put: impl FnMut(usize, *const u8, usize) -> bool,
    ) {
        let mut arrived = true;
        let mut put = |at, from, len| arrived &= put(at, from, len);
        // Fast path: intervals in `all.kept` are strictly pairwise disjoint, so an exact
        // `(address, len)` hit cannot overlap any other entry and needs only a shared read lock.
        let entry = {
            let hit = {
                let all = self.read();
                all.kept
                    .get(&address)
                    .filter(|(n, _)| *n == len)
                    .map(|(_, entry)| entry.clone())
            };
            match hit {
                Some(entry) => entry,
                None => {
                    let mut all = self.write_map();
                    if let Some((n, entry)) = all.kept.get(&address)
                        && *n == len
                    {
                        entry.clone()
                    } else {
                        self.forget(&mut all, address, len as u64, None);
                        all.longest = all.longest.max(len);
                        let entry = Arc::new(Entry::default());
                        all.kept.insert(address, (len, entry.clone()));
                        self.count.store(all.kept.len(), Relaxed);
                        entry
                    }
                }
            }
        };
        let mut k = entry.state.lock().unwrap_or_else(PoisonError::into_inner);
        k.times = k.times.saturating_add(1);
        if k.place != place {
            self.room.fetch_sub(std::mem::take(&mut k.was).len(), Relaxed);
            k.place = place;
        }
        if k.was.is_empty() {
            let room = !k.vain && k.times > 2 && self.room.fetch_add(len, Relaxed) + len <= ROOM;
            if !k.vain && k.times > 2 && !room {
                self.room.fetch_sub(len, Relaxed);
            }
            if room {
                // SAFETY: caller guarantees `from` is readable for `len` bytes.
                k.was = unsafe { std::slice::from_raw_parts(from, len) }.to_vec();
            }
            put(0, if room { k.was.as_ptr() } else { from }, len);
        } else {
            // SAFETY: caller guarantees `from` is readable for `k.was.len()` bytes.
            let other = unsafe { differ(from, &mut k.was, &mut put) };
            self.looks.fetch_add(1, Relaxed);
            self.sent.fetch_add(other as u64, Relaxed);
            self.spared.fetch_add((len - other) as u64, Relaxed);
            (k.looks, k.other) = (k.looks + 1, k.other + other as u64);
            if k.looks == LOOKS {
                if k.other * 100 > len as u64 * u64::from(LOOKS) * TOO_MANY {
                    k.vain = true;
                    self.room.fetch_sub(std::mem::take(&mut k.was).len(), Relaxed);
                    self.vain.fetch_add(1, Relaxed);
                }
                (k.looks, k.other) = (0, 0);
            }
        }
        if !arrived || entry.evicted.load(Acquire) {
            self.room.fetch_sub(std::mem::take(&mut k.was).len(), Relaxed);
        }
    }

    pub(super) fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "diff: {} checks ({} MiB sent, {} MiB spared, {} skipped, {} MiB unfit, {} MiB shadows)",
            n(&self.looks),
            n(&self.sent) >> 20,
            n(&self.spared) >> 20,
            n(&self.vain),
            n(&self.unfit) >> 20,
            self.room.load(Relaxed) >> 20,
        )
    }
}

#[cfg(target_arch = "x86_64")]
fn avx512_opt() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::is_x86_feature_detected!("avx512f")
            && !std::env::var("LARP_PC_AVX512")
                .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

unsafe fn differ(from: *const u8, was: &mut [u8], put: &mut impl FnMut(usize, *const u8, usize)) -> usize {
    #[cfg(target_arch = "x86_64")]
    let avx512 = avx512_opt();
    #[cfg(not(target_arch = "x86_64"))]
    let avx512 = false;
    let avx2 = std::is_x86_feature_detected!("avx2");
    let (len, mut sent, mut begin) = (was.len(), 0, None);
    let mut send = |was: &[u8], a: usize, b: usize| {
        put(a, was[a..b].as_ptr(), b - a);
        sent += b - a;
    };
    for at in (0..len).step_by(PART) {
        let to = (at + PART).min(len);
        // SAFETY: caller guarantees `from` is readable for `len` bytes.
        let now = unsafe { std::slice::from_raw_parts(from.add(at), to - at) };
        let equal = if avx512 && now.len() >= 256 {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: CPU supports AVX-512F and both slices have equal length >= 256.
            unsafe { same_wide_avx512(now, &was[at..to]) }
            #[cfg(not(target_arch = "x86_64"))]
            { now == &was[at..to] }
        } else if avx2 && now.len() >= 128 {
            // SAFETY: CPU supports AVX2 and both slices have equal length >= 128.
            unsafe { same_wide(now, &was[at..to]) }
        } else {
            now == &was[at..to]
        };
        if equal {
            if let Some(a) = begin.take() {
                send(was, a, at);
            }
            continue;
        }
        was[at..to].copy_from_slice(now);
        let a = *begin.get_or_insert(at);
        if to - a >= RUN {
            send(was, a, to);
            begin = None;
        }
    }
    if let Some(a) = begin {
        send(was, a, len);
    }
    sent
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn same_wide_avx512(a: &[u8], b: &[u8]) -> bool {
    use std::arch::x86_64::*;
    let ((a, a_rest), (b, b_rest)) = (a.as_chunks::<256>(), b.as_chunks::<256>());
    a.iter().zip(b).all(|(a, b)| {
        let other = |n: usize| unsafe {
            _mm512_xor_si512(
                _mm512_loadu_si512(a.as_ptr().add(64 * n).cast()),
                _mm512_loadu_si512(b.as_ptr().add(64 * n).cast()),
            )
        };
        let any = _mm512_or_si512(_mm512_or_si512(other(0), other(1)), _mm512_or_si512(other(2), other(3)));
        _mm512_test_epi64_mask(any, any) == 0
    }) && a_rest == b_rest
}

#[target_feature(enable = "avx2")]
unsafe fn same_wide(a: &[u8], b: &[u8]) -> bool {
    use std::arch::x86_64::*;
    let ((a, a_rest), (b, b_rest)) = (a.as_chunks::<128>(), b.as_chunks::<128>());
    a.iter().zip(b).all(|(a, b)| {
        let other = |n: usize| unsafe {
            _mm256_xor_si256(
                _mm256_loadu_si256(a.as_ptr().add(32 * n).cast()),
                _mm256_loadu_si256(b.as_ptr().add(32 * n).cast()),
            )
        };
        let any = _mm256_or_si256(_mm256_or_si256(other(0), other(1)), _mm256_or_si256(other(2), other(3)));
        _mm256_testz_si256(any, any) == 1
    }) && a_rest == b_rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(c: &Changed, at: u64, now: &[u8], card: &mut [u8]) -> usize {
        let mut sent = 0;
        unsafe {
            c.write(at, 1, now.as_ptr(), now.len(), |to, from, n| {
                card[to..to + n].copy_from_slice(std::slice::from_raw_parts(from, n));
                sent += n;
                true
            })
        };
        assert_eq!(now, card);
        sent
    }

    #[test]
    fn only_dirty_pages_are_sent_and_invalidation_resets_shadow() {
        const LEN: usize = 200_000;
        let (c, mut now) = (Changed::default(), (0..LEN).map(|i| (i * 7 / 3) as u8).collect::<Vec<_>>());
        let mut card = vec![0; LEN];
        assert_eq!([(); 4].map(|()| write(&c, 4096, &now, &mut card)), [LEN, LEN, LEN, 0]);
        now[0] ^= 1;
        assert_eq!(write(&c, 4096, &now, &mut card), PART);
        now[LEN - 1] ^= 1;
        assert_eq!(write(&c, 4096, &now, &mut card), LEN % PART);
        c.other(4096, 16);
        assert_eq!(write(&c, 4096, &now, &mut card), LEN);
    }

    #[test]
    fn non_overlapping_other_keeps_shadow_intact() {
        const LEN: usize = 32_768;
        let (c, now) = (Changed::default(), vec![0x5Au8; LEN]);
        let mut card = vec![0u8; LEN];
        assert_eq!([(); 4].map(|()| write(&c, 0x10_0000, &now, &mut card)), [LEN, LEN, LEN, 0]);
        c.other(0x20_0000, 65_536);
        assert_eq!(write(&c, 0x10_0000, &now, &mut card), 0);
        c.other(0x10_4000, 4096);
        assert_eq!(write(&c, 0x10_0000, &now, &mut card), LEN);
    }
}
