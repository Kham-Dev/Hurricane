//! Accelerated AVX2 free-bin scanner for the engine's segregated-list heap allocator (`+0x69d80`).
//!
//! In retail profiles, the main heap mutex (`rva:0x71c27c0`, `[allocator + 0x1260]`) is the #1
//! steady-state contended lock (`1.10 ms/fr`, `112.9` contentions/fr, `max 3.27 ms`). Inside
//! `+0x69d80` (`0x69DD6..0x69E65`), while holding that global mutex:
//! 1. Small allocations (`size <= 4080`, `r13 <= 0xFFF`) linearly call `+0x55aa530` one bin at a
//!    time across `start..=0xFF` (up to 255 function calls checking `heads[b] == NULL`).
//! 2. When no small bin fits, `cmovae r15d, edx` at `+0x69E27` does **not** advance `r15d` for
//!    `r13 < 0x1000`, so the large-bin loop (`0x69E3C..0x69E63`) calls `+0x55aa580` across
//!    `start..=0x11F` — re-scanning all empty small bins `start..=0xFF` a second time (up to 540
//!    function calls under the global mutex on a single allocation!).
//!
//! Because `+0x55aa530` (first-fit) and `+0x55aa580` (best-fit) share the exact same block-fit
//! predicate (`end > start && end - start >= aligned_size`), a small bin returning `NULL` in the
//! first pass can never match in the second pass.
//!
//! This module replaces `0x69DD6..0x69E65` with a stateless AVX2 4-bin-per-cycle head scanner and
//! inlined first-fit / best-fit search (starting the large-bin fallback directly at `0x100`),
//! preserving exact block selection with zero side-table state. Set `LARP_FAST_HEAP_SCAN=0` to
//! keep the stock scan loop.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

const ALLOC_RVA: usize = 0x0006_9D80;
const ALLOC_PROLOGUE: [u8; 16] = [
    0x41, 0x57, // push r15
    0x41, 0x56, // push r14
    0x41, 0x55, // push r13
    0x41, 0x54, // push r12
    0x56, // push rsi
    0x57, // push rdi
    0x55, // push rbp
    0x53, // push rbx
    0x48, 0x83, 0xEC, 0x28, // sub rsp, 28h
];

const SCAN_START_RVA: usize = 0x0006_9DD6;
const JMP_PATCH_RVA: usize = 0x0006_9DDD;
const EXIT_RVA: usize = 0x0006_9E65;

const JMP_REL: usize = EXIT_RVA - (JMP_PATCH_RVA + 5);
const _: () = assert!(JMP_REL == 0x83);

const SCAN_ENTRY_7: [u8; 7] = [0x4D, 0x89, 0xEF, 0x49, 0xC1, 0xEF, 0x04];
const JMP_OLD_7: [u8; 7] = [0x49, 0x81, 0xFD, 0xFF, 0x0F, 0x00, 0x00];
const JMP_NEW_7: [u8; 7] = [0xE9, JMP_REL as u8, 0x00, 0x00, 0x00, 0x66, 0x90];

const EXPECTED_SCAN: [u8; 143] = [
    0x4D, 0x89, 0xEF, 0x49, 0xC1, 0xEF, 0x04, 0x49, 0x81, 0xFD, 0xFF, 0x0F, 0x00, 0x00, 0x77, 0x2C,
    0x45, 0x89, 0xFC, 0x48, 0x89, 0xF9, 0x44, 0x89, 0xE2, 0x49, 0x89, 0xD8, 0x4D, 0x89, 0xF1, 0xE8,
    0x36, 0x07, 0x54, 0x05, 0x48, 0x85, 0xC0, 0x75, 0x15, 0x41, 0x8D, 0x4C, 0x24, 0x01, 0x41, 0x81,
    0xFC, 0xFF, 0x00, 0x00, 0x00, 0x41, 0x89, 0xCC, 0x7C, 0xD9, 0xEB, 0x02, 0x31, 0xC0, 0xF3, 0x48,
    0x0F, 0xBD, 0xCB, 0xBA, 0x3F, 0x01, 0x00, 0x00, 0x29, 0xCA, 0x49, 0x81, 0xFD, 0x00, 0x10, 0x00,
    0x00, 0x44, 0x0F, 0x43, 0xFA, 0x48, 0x85, 0xC0, 0x0F, 0x94, 0xC1, 0x75, 0x32, 0x41, 0x81, 0xFF,
    0x1F, 0x01, 0x00, 0x00, 0x7F, 0x29, 0x48, 0x89, 0xF9, 0x44, 0x89, 0xFA, 0x49, 0x89, 0xD8, 0x4D,
    0x89, 0xF1, 0xE8, 0x33, 0x07, 0x54, 0x05, 0x48, 0x85, 0xC0, 0x0F, 0x94, 0xC1, 0x75, 0x10, 0x41,
    0x8D, 0x57, 0x01, 0x41, 0x81, 0xFF, 0x1F, 0x01, 0x00, 0x00, 0x41, 0x89, 0xD7, 0x7C, 0xD7,
];
const EXPECTED_EXIT: [u8; 11] = [0x84, 0xC9, 0x74, 0x07, 0x31, 0xFF, 0xE9, 0x2E, 0x02, 0x00, 0x00];

const HEADS_OFFSET: usize = 0x30;
const SMALL_BINS: usize = 0x100;
const TOTAL_BINS: usize = 0x120;

const REPORT_INTERVAL_MS: u64 = 5000;
static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);
static STAT_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_EXACT_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_SMALL_SCAN_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_LARGE_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_DOUBLE_SCANS_AVOIDED: AtomicU64 = AtomicU64::new(0);
static STAT_EMPTY_BINS_SKIPPED: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn maybe_report() {
    let now = now_ms();
    let last = LAST_REPORT_MS.load(Relaxed);
    if last == 0 {
        let _ = LAST_REPORT_MS.compare_exchange(0, now, Relaxed, Relaxed);
        return;
    }
    if now.saturating_sub(last) < REPORT_INTERVAL_MS {
        return;
    }
    if LAST_REPORT_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let calls = STAT_CALLS.swap(0, Relaxed);
    if calls == 0 {
        return;
    }
    let exact = STAT_EXACT_HITS.swap(0, Relaxed);
    let small_scan = STAT_SMALL_SCAN_HITS.swap(0, Relaxed);
    let large = STAT_LARGE_HITS.swap(0, Relaxed);
    let dbl = STAT_DOUBLE_SCANS_AVOIDED.swap(0, Relaxed);
    let skipped = STAT_EMPTY_BINS_SKIPPED.swap(0, Relaxed);
    tracing::info!(
        "heap_scan ({REPORT_INTERVAL_MS}ms): calls={calls} exact={exact} small_scan={small_scan} large={large} double_scans_avoided={dbl} empty_bins_skipped={skipped} ({:.1} bins/call)",
        skipped as f64 / calls as f64,
    );
}

/// First-fit scan of a single non-null bin list (exact match to retail `+0x55aa530`).
///
/// # Safety
/// `head` is a valid non-null free-node pointer inside the allocator locked by the caller.
#[inline(always)]
unsafe fn first_fit_bin(mut node: usize, aligned_size: u64, align_mask: u64, neg_align: u64) -> usize {
    while node != 0 {
        // SAFETY: free-list node owned by the locked allocator (`+0x04` size, `+0x18` next).
        let size_field = unsafe { ((node + 4) as *const u32).read() };
        let block_size = u64::from(size_field & !1u32);
        let payload = (node as u64).wrapping_add(16);
        let start = payload.wrapping_add(align_mask) & neg_align;
        let end = payload.wrapping_add(block_size);
        if end > start && end - start >= aligned_size {
            return node;
        }
        node = unsafe { ((node + 0x18) as *const usize).read() };
    }
    0
}

/// Best-fit scan of a single non-null bin list (exact match to retail `+0x55aa580`).
///
/// # Safety
/// `head` is a valid non-null free-node pointer inside the allocator locked by the caller.
#[inline(always)]
unsafe fn best_fit_bin(mut node: usize, aligned_size: u64, align_mask: u64, neg_align: u64) -> usize {
    let exact_plus_16 = aligned_size.wrapping_add(16);
    let mut best = 0usize;
    let mut best_avail = u64::MAX;
    while node != 0 {
        // SAFETY: free-list node owned by the locked allocator (`+0x04` size, `+0x18` next).
        let size_field = unsafe { ((node + 4) as *const u32).read() };
        let block_size = u64::from(size_field & !1u32);
        let payload = (node as u64).wrapping_add(16);
        let start = payload.wrapping_add(align_mask) & neg_align;
        let end = payload.wrapping_add(block_size);
        if end > start {
            let avail = end - start;
            if avail >= aligned_size {
                if avail == aligned_size || avail == exact_plus_16 {
                    return node;
                }
                if avail < best_avail {
                    best = node;
                    best_avail = avail;
                }
            }
        }
        node = unsafe { ((node + 0x18) as *const usize).read() };
    }
    best
}

/// Scans `heads[start..end]` (`end` is a multiple of 4, `<= TOTAL_BINS`) skipping NULL entries
/// four pointers at a time with AVX2, calling `first_fit_bin`/`best_fit_bin` on each non-null
/// bin head in ascending bin order. Returns `(found_node, empty_bins_skipped)`.
///
/// # Safety
/// `heads` points to an array of at least `end` `usize` bin-head pointers guarded by the caller's lock.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn scan_range_avx2<const BEST_FIT: bool>(
    heads: *const usize,
    start: usize,
    end: usize,
    aligned_size: u64,
    align_mask: u64,
    neg_align: u64,
) -> (usize, u64) {
    use std::arch::x86_64::{
        __m256i, _mm256_castsi256_pd, _mm256_cmpeq_epi64, _mm256_loadu_si256, _mm256_movemask_pd,
        _mm256_setzero_si256,
    };
    let mut b = start;
    let mut skipped = 0u64;

    // Scalar prefix up to 4-pointer boundary.
    let aligned_b = (start + 3) & !3;
    let prefix_end = aligned_b.min(end);
    while b < prefix_end {
        // SAFETY: `b < end <= TOTAL_BINS`.
        let head = unsafe { heads.add(b).read() };
        if head != 0 {
            let found = if BEST_FIT {
                unsafe { best_fit_bin(head, aligned_size, align_mask, neg_align) }
            } else {
                unsafe { first_fit_bin(head, aligned_size, align_mask, neg_align) }
            };
            if found != 0 {
                return (found, skipped);
            }
        } else {
            skipped += 1;
        }
        b += 1;
    }

    let zero = _mm256_setzero_si256();
    while b + 4 <= end {
        // SAFETY: `b + 4 <= end <= TOTAL_BINS` and 64-bit `usize` == `u64`.
        let vec = unsafe { _mm256_loadu_si256(heads.add(b).cast::<__m256i>()) };
        let is_zero = _mm256_cmpeq_epi64(vec, zero);
        let mut non_null = ((!_mm256_movemask_pd(_mm256_castsi256_pd(is_zero))) & 0xF) as u32;
        if non_null == 0 {
            skipped += 4;
            b += 4;
            continue;
        }
        skipped += u64::from(4 - non_null.count_ones());
        while non_null != 0 {
            let lane = non_null.trailing_zeros() as usize;
            non_null &= non_null - 1;
            let head = unsafe { heads.add(b + lane).read() };
            let found = if BEST_FIT {
                unsafe { best_fit_bin(head, aligned_size, align_mask, neg_align) }
            } else {
                unsafe { first_fit_bin(head, aligned_size, align_mask, neg_align) }
            };
            if found != 0 {
                return (found, skipped);
            }
        }
        b += 4;
    }

    while b < end {
        // SAFETY: `b < end <= TOTAL_BINS`.
        let head = unsafe { heads.add(b).read() };
        if head != 0 {
            let found = if BEST_FIT {
                unsafe { best_fit_bin(head, aligned_size, align_mask, neg_align) }
            } else {
                unsafe { first_fit_bin(head, aligned_size, align_mask, neg_align) }
            };
            if found != 0 {
                return (found, skipped);
            }
        } else {
            skipped += 1;
        }
        b += 1;
    }

    (0, skipped)
}

#[inline(always)]
unsafe fn scan_range<const BEST_FIT: bool>(
    heads: *const usize,
    start: usize,
    end: usize,
    aligned_size: u64,
    align_mask: u64,
    neg_align: u64,
) -> (usize, u64) {
    #[cfg(target_arch = "x86_64")]
    if cfg!(target_feature = "avx2") || std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 availability verified at compile time (`x86-64-v3`) or runtime.
        return unsafe { scan_range_avx2::<BEST_FIT>(heads, start, end, aligned_size, align_mask, neg_align) };
    }
    let mut b = start;
    let mut skipped = 0u64;
    while b < end {
        // SAFETY: `b < end <= TOTAL_BINS`.
        let head = unsafe { heads.add(b).read() };
        if head != 0 {
            let found = if BEST_FIT {
                unsafe { best_fit_bin(head, aligned_size, align_mask, neg_align) }
            } else {
                unsafe { first_fit_bin(head, aligned_size, align_mask, neg_align) }
            };
            if found != 0 {
                return (found, skipped);
            }
        } else {
            skipped += 1;
        }
        b += 1;
    }
    (0, skipped)
}

#[inline(always)]
unsafe fn find_free_block_impl<const PROF: bool>(
    allocator: usize,
    aligned_size: u64,
    align: u64,
    raw_plus_15: u64,
) -> usize {
    let heads = (allocator + HEADS_OFFSET) as *const usize;
    let align_mask = align.wrapping_sub(1);
    let neg_align = align.wrapping_neg();

    if raw_plus_15 <= 0xFFF {
        let start = (raw_plus_15 >> 4) as usize;
        // Fast exact-bin check before scanning forward.
        // SAFETY: `start <= 0xFF < TOTAL_BINS`.
        let first_head = unsafe { heads.add(start).read() };
        if first_head != 0 {
            let found = unsafe { first_fit_bin(first_head, aligned_size, align_mask, neg_align) };
            if found != 0 {
                if PROF {
                    let c = STAT_CALLS.fetch_add(1, Relaxed) + 1;
                    STAT_EXACT_HITS.fetch_add(1, Relaxed);
                    if (c & 0x3FFF) == 0 {
                        maybe_report();
                    }
                }
                return found;
            }
        }
        let mut skipped = u64::from(first_head == 0);
        if start + 1 < SMALL_BINS {
            let (found, s) = unsafe { scan_range::<false>(heads, start + 1, SMALL_BINS, aligned_size, align_mask, neg_align) };
            skipped += s;
            if found != 0 {
                if PROF {
                    let c = STAT_CALLS.fetch_add(1, Relaxed) + 1;
                    STAT_SMALL_SCAN_HITS.fetch_add(1, Relaxed);
                    STAT_EMPTY_BINS_SKIPPED.fetch_add(skipped, Relaxed);
                    if (c & 0x3FFF) == 0 {
                        maybe_report();
                    }
                }
                return found;
            }
        }
        // Small bins `start..=0xFF` all missed. Unlike stock `+0x69E27` (which failed to advance
        // `r15d` and re-scanned `start..=0xFF` a second time), jump straight to large bin `0x100`.
        let (found, s) = unsafe { scan_range::<true>(heads, SMALL_BINS, TOTAL_BINS, aligned_size, align_mask, neg_align) };
        skipped += s;
        if PROF {
            let c = STAT_CALLS.fetch_add(1, Relaxed) + 1;
            if found != 0 {
                STAT_LARGE_HITS.fetch_add(1, Relaxed);
            }
            STAT_DOUBLE_SCANS_AVOIDED.fetch_add(1, Relaxed);
            STAT_EMPTY_BINS_SKIPPED.fetch_add(skipped, Relaxed);
            if (c & 0x3FFF) == 0 {
                maybe_report();
            }
        }
        return found;
    }

    let large_start = 0x13Fusize.wrapping_sub(aligned_size.leading_zeros() as usize);
    if large_start >= TOTAL_BINS {
        if PROF {
            STAT_CALLS.fetch_add(1, Relaxed);
        }
        return 0;
    }
    let (found, skipped) = unsafe { scan_range::<true>(heads, large_start, TOTAL_BINS, aligned_size, align_mask, neg_align) };
    if PROF {
        let c = STAT_CALLS.fetch_add(1, Relaxed) + 1;
        if found != 0 {
            STAT_LARGE_HITS.fetch_add(1, Relaxed);
        }
        STAT_EMPTY_BINS_SKIPPED.fetch_add(skipped, Relaxed);
        if (c & 0x3FFF) == 0 {
            maybe_report();
        }
    }
    found
}

extern "system" fn find_free_block_fast(allocator: usize, aligned_size: u64, align: u64, raw_plus_15: u64) -> usize {
    // SAFETY: called from `+0x69DD6` while holding `[allocator + 0x1260]`.
    unsafe { find_free_block_impl::<false>(allocator, aligned_size, align, raw_plus_15) }
}

extern "system" fn find_free_block_prof(allocator: usize, aligned_size: u64, align: u64, raw_plus_15: u64) -> usize {
    // SAFETY: called from `+0x69DD6` while holding `[allocator + 0x1260]`.
    unsafe { find_free_block_impl::<true>(allocator, aligned_size, align, raw_plus_15) }
}

/// Builds the 39-byte Win64 stub invoked from `+0x69DD6`:
/// forwards `(rdi, rbx, r14, r13)` -> `(rcx, rdx, r8, r9)`, calls `target`, sets `cl = (rax == 0)`.
fn make_stub(target: usize) -> Vec<u8> {
    let mut s = Vec::with_capacity(40);
    s.extend_from_slice(&[
        0x48, 0x89, 0xF9, // mov rcx, rdi
        0x48, 0x89, 0xDA, // mov rdx, rbx
        0x4D, 0x89, 0xF0, // mov r8, r14
        0x4D, 0x89, 0xE9, // mov r9, r13
        0x48, 0x83, 0xEC, 0x28, // sub rsp, 28h
        0x48, 0xB8, // mov rax, imm64
    ]);
    s.extend_from_slice(&(target as u64).to_le_bytes());
    s.extend_from_slice(&[
        0xFF, 0xD0, // call rax
        0x48, 0x83, 0xC4, 0x28, // add rsp, 28h
        0x48, 0x85, 0xC0, // test rax, rax
        0x0F, 0x94, 0xC1, // sete cl
        0xC3, // ret
    ]);
    debug_assert_eq!(s.len(), 39);
    s
}

/// Installs the AVX2 free-bin scanner inside `+0x69d80` before any title threads start.
///
/// # Safety
/// The retail image is mapped at `base` and no thread is executing `+0x69d80`.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off("LARP_FAST_HEAP_SCAN") {
        tracing::info!("the engine: heap bin scanner left as stock (LARP_FAST_HEAP_SCAN=0)");
        return Ok(());
    }
    // Verify prologue, entire 143-byte scan span, and exit sequence before modifying any byte.
    for (rva, expected, what) in [
        (ALLOC_RVA, &ALLOC_PROLOGUE[..], "allocator prologue"),
        (SCAN_START_RVA, &EXPECTED_SCAN[..], "allocator bin-scan span"),
        (EXIT_RVA, &EXPECTED_EXIT[..], "allocator bin-scan exit"),
    ] {
        // SAFETY: mapped `.text` bytes read before patching.
        let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
        if found != expected {
            return Err(format!("heap_scan: {what} at +{rva:#x} did not match retail bytes"));
        }
    }
    let prof = crate::perf_xray_enabled();
    let target = if prof {
        find_free_block_prof as *const () as usize
    } else {
        find_free_block_fast as *const () as usize
    };
    let stub = make_stub(target);
    // Patch the tail jump (`+0x69DDD -> +0x69E65`) first, then replace `+0x69DD6` with `call stub`.
    // SAFETY: verified whole instructions with zero external or intra-function jumps into `0x69DD7..0x69E64`.
    unsafe {
        super::change(base, JMP_PATCH_RVA, &JMP_OLD_7, &JMP_NEW_7, "heap bin-scan exit jump")?;
        larp_loader::call_stub(base + SCAN_START_RVA, &SCAN_ENTRY_7, &stub)
            .map_err(|e| format!("heap_scan: call_stub at +{SCAN_START_RVA:#x}: {e}"))?;
    }
    tracing::info!(prof, "the engine: AVX2 heap bin scanner installed on +0x69d80 (LARP_FAST_HEAP_SCAN=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C, align(64))]
    struct FakeAllocator {
        pad: [u8; HEADS_OFFSET],
        heads: [usize; TOTAL_BINS],
    }

    #[repr(C, align(32))]
    struct FakeNode {
        guard: u32,
        size: u32,
        prev_off: u32,
        flags: u32,
        prev: usize,
        next: usize,
    }

    impl FakeNode {
        fn new(size: u32, next: usize) -> Self {
            Self { guard: 0, size, prev_off: 0, flags: 0, prev: 0, next }
        }
    }

    /// Reference implementation matching stock `+0x69DD6..0x69E65` -> `+0x55aa530`/`+0x55aa580`.
    unsafe fn reference_find(allocator: &FakeAllocator, aligned_size: u64, align: u64, raw_plus_15: u64) -> usize {
        let align_mask = align.wrapping_sub(1);
        let neg_align = align.wrapping_neg();
        let mut r15 = (raw_plus_15 >> 4) as usize;
        let mut found = 0usize;
        if raw_plus_15 <= 0xFFF {
            for b in r15..SMALL_BINS {
                let head = allocator.heads[b];
                if head != 0 {
                    found = unsafe { first_fit_bin(head, aligned_size, align_mask, neg_align) };
                    if found != 0 {
                        break;
                    }
                }
            }
        }
        if raw_plus_15 >= 0x1000 {
            r15 = 0x13Fusize.wrapping_sub(aligned_size.leading_zeros() as usize);
        }
        if found == 0 && r15 < TOTAL_BINS {
            for b in r15..TOTAL_BINS {
                let head = allocator.heads[b];
                if head != 0 {
                    found = unsafe { best_fit_bin(head, aligned_size, align_mask, neg_align) };
                    if found != 0 {
                        break;
                    }
                }
            }
        }
        found
    }

    #[test]
    fn small_exact_and_fallback_match_reference() {
        let mut alloc = FakeAllocator { pad: [0; HEADS_OFFSET], heads: [0; TOTAL_BINS] };
        let n_exact = FakeNode::new(48, 0);
        let n_higher = FakeNode::new(256, 0);
        let n_large_big = FakeNode::new(16384, 0);
        let n_large_tight = FakeNode::new(4112, &raw const n_large_big as usize);

        // Exact hit in bin 3 (size 48).
        alloc.heads[3] = &raw const n_exact as usize;
        alloc.heads[16] = &raw const n_higher as usize;
        alloc.heads[0x10C] = &raw const n_large_tight as usize;

        let base = &raw const alloc as usize;
        for (req, align) in [(32u64, 16u64), (48, 16), (64, 16), (64, 64), (512, 16), (4096, 16), (4096, 64), (8192, 16), (32768, 16)] {
            let raw_plus_15 = req.max(16) + 15;
            let aligned_size = raw_plus_15 & !15;
            let got = unsafe { find_free_block_impl::<false>(base, aligned_size, align, raw_plus_15) };
            let want = unsafe { reference_find(&alloc, aligned_size, align, raw_plus_15) };
            assert_eq!(got, want, "mismatch for req={req} align={align}");
        }
    }

    #[test]
    fn large_bin_best_fit_and_alignment_rejection_match_reference() {
        let mut alloc = FakeAllocator { pad: [0; HEADS_OFFSET], heads: [0; TOTAL_BINS] };
        let n3 = FakeNode::new(65536, 0);
        let n2 = FakeNode::new(8208, &raw const n3 as usize); // exact+16 for 8192 if 16B aligned
        let n1 = FakeNode::new(12288, &raw const n2 as usize);
        alloc.heads[0x10D] = &raw const n1 as usize;

        let base = &raw const alloc as usize;
        // Small request with all small bins empty -> skips directly to 0x100..0x11F and picks best fit.
        for (req, align) in [(16u64, 16u64), (64, 256), (4080, 16), (8192, 16), (8192, 128), (16384, 16), (100_000, 16)] {
            let raw_plus_15 = req.max(16) + 15;
            let aligned_size = raw_plus_15 & !15;
            let got = unsafe { find_free_block_impl::<false>(base, aligned_size, align, raw_plus_15) };
            let want = unsafe { reference_find(&alloc, aligned_size, align, raw_plus_15) };
            assert_eq!(got, want, "mismatch for req={req} align={align}");
        }
    }

    #[test]
    fn stub_fits_detour_slot_and_encoding_is_valid() {
        let stub = make_stub(0x1122_3344_5566_7788);
        assert_eq!(stub.len(), 39);
        assert!(stub.len() <= 48);
        assert_eq!(&stub[18..26], &0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(stub[38], 0xC3);
    }
}
