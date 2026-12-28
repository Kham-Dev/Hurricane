//! Dirty-range buffer upload diffing: recurring read-only GPU buffers (16 KiB–4 MiB) are
//! compared against a CPU shadow copy in 4 KiB pages with AVX2 so only modified ranges cross PCIe.
//!
//! `LARP_PC_RENDER_CHANGED=0` disables diffing.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

const LEAST: usize = 16 << 10;
const MOST: usize = 4 << 20;
const ROOM: usize = 96 << 20;
const PART: usize = 4096;
const RUN: usize = 64 << 10;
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

#[derive(Default)]
struct All {
    kept: BTreeMap<u64, (usize, Arc<Mutex<Kept>>)>,
    longest: usize,
}

#[derive(Default)]
pub(super) struct Changed {
    all: Mutex<All>,
    count: AtomicUsize,
    room: AtomicUsize,
    pub(super) looks: AtomicU64,
    pub(super) sent: AtomicU64,
    pub(super) spared: AtomicU64,
    pub(super) vain: AtomicU64,
    pub(super) unfit: AtomicU64,
}

impl Changed {
    fn all(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn takes(len: usize) -> bool {
        (LEAST..=MOST).contains(&len)
    }

    /// Invalidates shadow copies overlapping `[address, address + len)`.
    pub(super) fn other(&self, address: u64, len: u64) {
        if self.count.load(Relaxed) != 0 {
            self.forget(&mut self.all(), address, len, None);
        }
    }

    fn forget(&self, all: &mut All, address: u64, len: u64, but: Option<u64>) {
        let (from, to) = (address.saturating_sub(all.longest as u64), address.saturating_add(len.max(1)));
        let gone: Vec<u64> = all
            .kept
            .range(from..to)
            .filter(|(at, (n, _))| **at + *n as u64 > address && Some(**at) != but)
            .map(|(at, _)| *at)
            .collect();
        for at in gone {
            let Some((_, kept)) = all.kept.remove(&at) else { continue };
            if let Ok(mut kept) = kept.try_lock() {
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
    pub(super) unsafe fn write(&self, address: u64, place: u64, from: *const u8, len: usize, mut put: impl FnMut(usize, *const u8, usize) -> bool) {
        let mut arrived = true;
        let mut put = |at, from, len| arrived &= put(at, from, len);
        let kept = {
            let mut all = self.all();
            if all.kept.get(&address).is_none_or(|(n, _)| *n != len) {
                self.forget(&mut all, address, len as u64, None);
                all.longest = all.longest.max(len);
                all.kept.insert(address, (len, Arc::default()));
            } else {
                self.forget(&mut all, address, len as u64, Some(address));
            }
            self.count.store(all.kept.len(), Relaxed);
            all.kept[&address].1.clone()
        };
        let mut k = kept.lock().unwrap_or_else(PoisonError::into_inner);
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
        if !arrived {
            self.room.fetch_sub(std::mem::take(&mut k.was).len(), Relaxed);
        }
        self.has(address, &kept, &mut k);
    }

    fn has(&self, address: u64, kept: &Arc<Mutex<Kept>>, k: &mut Kept) {
        let there = self.all().kept.get(&address).is_some_and(|(_, now)| Arc::ptr_eq(now, kept));
        if !there {
            self.room.fetch_sub(std::mem::take(&mut k.was).len(), Relaxed);
        }
    }

    pub(super) fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "diff: {} checks ({} MiB sent, {} MiB spared, {} skipped, {} MiB shadows)",
            n(&self.looks),
            n(&self.sent) >> 20,
            n(&self.spared) >> 20,
            n(&self.vain),
            self.room.load(Relaxed) >> 20,
        )
    }
}

unsafe fn differ(from: *const u8, was: &mut [u8], put: &mut impl FnMut(usize, *const u8, usize)) -> usize {
    let (len, mut sent, mut begin) = (was.len(), 0, None);
    let mut send = |was: &[u8], a: usize, b: usize| {
        put(a, was[a..b].as_ptr(), b - a);
        sent += b - a;
    };
    for at in (0..len).step_by(PART) {
        let to = (at + PART).min(len);
        // SAFETY: caller guarantees `from` is readable for `len` bytes.
        let now = unsafe { std::slice::from_raw_parts(from.add(at), to - at) };
        if same(now, &was[at..to]) {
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

fn same(a: &[u8], b: &[u8]) -> bool {
    if a.len() == b.len() && a.len() >= 128 && std::is_x86_feature_detected!("avx2") {
        // SAFETY: CPU supports AVX2 and both slices have equal length >= 128.
        return unsafe { same_wide(a, b) };
    }
    a == b
}

#[target_feature(enable = "avx2")]
unsafe fn same_wide(a: &[u8], b: &[u8]) -> bool {
    use std::arch::x86_64::*;
    let ((a, a_rest), (b, b_rest)) = (a.as_chunks::<128>(), b.as_chunks::<128>());
    a.iter().zip(b).all(|(a, b)| {
        let other = |n: usize| unsafe {
            _mm256_xor_si256(_mm256_loadu_si256(a.as_ptr().add(32 * n).cast()), _mm256_loadu_si256(b.as_ptr().add(32 * n).cast()))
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
}
