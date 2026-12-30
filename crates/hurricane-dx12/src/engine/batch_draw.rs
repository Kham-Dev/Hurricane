//! Batch-claiming replacement for the engine's parallel draw/bucket worker (`+0x4eea9a0`).
//!
//! In retail profiles, all 13 worker threads enter `+0x26777b0` -> `+0x4eea9a0` every frame
//! (10-13 ms/fr summed across threads), hammering `lock xadd dword ptr [rcx], 1` one 32-byte
//! entry at a time across 28 buckets and even re-executing `lock xadd` on already-drained
//! buckets during the steal pass.
//!
//! This hook early-exits drained buckets without an atomic write, batch-claims disjoint ranges
//! of up to `BATCH_SIZE` items per `lock xadd`, preserves the exact devirtualized fast paths
//! (`+0x792d0`, `+0x8eee0`, `+0x4eeaa70`), and logs periodic RDTSC breakdown metrics so callee
//! costs stay visible on disk. Set `LARP_BATCH_4EEA9A0=0` to fall back to the stock function.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const WORKER_RVA: usize = 0x04EE_A9A0;
const WORKER_ENTRY: [u8; 18] = [
    0x41, 0x57, // push r15
    0x41, 0x56, // push r14
    0x41, 0x54, // push r12
    0x56, // push rsi
    0x57, // push rdi
    0x53, // push rbx
    0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
    0xB8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1
];

const GLOBAL_ARG3_RVA: usize = 0x077A_E494;
const GLOBAL_ENTRIES_RVA: usize = 0x077A_E168;
const FN_792D0_RVA: usize = 0x0007_92D0;
const FN_8EEE0_RVA: usize = 0x0008_EEE0;
const FN_4EEAA70_RVA: usize = 0x04EE_AA70;

const BATCH_SIZE: u32 = 16;
const REPORT_INTERVAL_MS: u64 = 5000;

type WorkerFn = unsafe extern "system" fn(usize);
type EntryFn = unsafe extern "system" fn(usize, usize, u32, u64);

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG: AtomicUsize = AtomicUsize::new(0);
static HEARTBEAT: AtomicBool = AtomicBool::new(false);
static TICKS_PER_MS: AtomicU64 = AtomicU64::new(3_600_000);
static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);

static CALLS: AtomicU64 = AtomicU64::new(0);
static EMPTY_SKIPS: AtomicU64 = AtomicU64::new(0);
static XADDS: AtomicU64 = AtomicU64::new(0);
static ITEMS: AtomicU64 = AtomicU64::new(0);
static FLAG_SKIPS: AtomicU64 = AtomicU64::new(0);
static TICKS_792D0: AtomicU64 = AtomicU64::new(0);
static TICKS_8EEE0: AtomicU64 = AtomicU64::new(0);
static TICKS_4EEAA70: AtomicU64 = AtomicU64::new(0);
static TICKS_OTHER: AtomicU64 = AtomicU64::new(0);
static CNT_792D0: AtomicU64 = AtomicU64::new(0);
static CNT_8EEE0: AtomicU64 = AtomicU64::new(0);
static CNT_4EEAA70: AtomicU64 = AtomicU64::new(0);
static CNT_OTHER: AtomicU64 = AtomicU64::new(0);

const OTHER_SLOTS: usize = 8;
static OTHER_RVA: [AtomicU64; OTHER_SLOTS] = [const { AtomicU64::new(0) }; OTHER_SLOTS];
static OTHER_TICKS: [AtomicU64; OTHER_SLOTS] = [const { AtomicU64::new(0) }; OTHER_SLOTS];
static OTHER_CNT: [AtomicU64; OTHER_SLOTS] = [const { AtomicU64::new(0) }; OTHER_SLOTS];

fn record_other(rva: u64, dt: u64) {
    let start = ((rva >> 4) as usize) & (OTHER_SLOTS - 1);
    for off in 0..OTHER_SLOTS {
        let i = (start + off) & (OTHER_SLOTS - 1);
        let cur = OTHER_RVA[i].load(Relaxed);
        if cur == rva || (cur == 0 && OTHER_RVA[i].compare_exchange(0, rva, Relaxed, Relaxed).is_ok()) {
            OTHER_TICKS[i].fetch_add(dt, Relaxed);
            OTHER_CNT[i].fetch_add(1, Relaxed);
            return;
        }
    }
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("LARP_BATCH_4EEA9A0").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")))
}

fn prof_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LARP_BATCH_PROFILE").ok().as_deref().map(str::trim) {
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") => false,
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes") => true,
        _ => crate::env_flag_with_xray("LARP_JOB_PROFILE"),
    })
}

#[inline]
fn rdtsc() -> u64 {
    // SAFETY: RDTSC has no preconditions on x86_64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[inline]
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn calibrate_tsc() -> u64 {
    let t0 = std::time::Instant::now();
    let c0 = rdtsc();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let dt_us = t0.elapsed().as_micros() as u64;
    let dc = rdtsc().saturating_sub(c0);
    if dt_us > 0 && dc > 0 {
        (dc * 1000 / dt_us).max(1)
    } else {
        3_600_000
    }
}

/// Computes the next disjoint batch `[start, stop)` from `(cur, end)` with at most `BATCH_SIZE` items.
#[inline]
fn claim_count(cur: u32, end: u32, batch: u32) -> Option<u32> {
    if cur >= end {
        None
    } else {
        Some((end - cur).min(batch.max(1)))
    }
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
    let calls = CALLS.swap(0, Relaxed);
    let items = ITEMS.swap(0, Relaxed);
    if calls == 0 || items == 0 {
        return;
    }
    let empty = EMPTY_SKIPS.swap(0, Relaxed);
    let xadds = XADDS.swap(0, Relaxed);
    let fskips = FLAG_SKIPS.swap(0, Relaxed);
    let tpms = TICKS_PER_MS.load(Relaxed).max(1) as f64;
    let ms = |a: &AtomicU64| a.swap(0, Relaxed) as f64 / tpms;
    let t79 = ms(&TICKS_792D0);
    let t8e = ms(&TICKS_8EEE0);
    let t4e = ms(&TICKS_4EEAA70);
    let tot = ms(&TICKS_OTHER);
    let c79 = CNT_792D0.swap(0, Relaxed);
    let c8e = CNT_8EEE0.swap(0, Relaxed);
    let c4e = CNT_4EEAA70.swap(0, Relaxed);
    let cot = CNT_OTHER.swap(0, Relaxed);
    let mut others = [(0u64, 0u64, 0u64); OTHER_SLOTS];
    for i in 0..OTHER_SLOTS {
        let rva = OTHER_RVA[i].swap(0, Relaxed);
        let ticks = OTHER_TICKS[i].swap(0, Relaxed);
        let cnt = OTHER_CNT[i].swap(0, Relaxed);
        if rva != 0 && cnt != 0 {
            others[i] = (ticks, rva, cnt);
        }
    }
    others.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let other_top = others
        .iter()
        .filter(|e| e.1 != 0)
        .take(4)
        .map(|&(ticks, rva, cnt)| format!("{rva:#x}:{:.1}ms({cnt})", ticks as f64 / tpms))
        .collect::<Vec<_>>()
        .join(", ");
    tracing::info!(
        "batch_4eea9a0 ({REPORT_INTERVAL_MS}ms): calls={calls} empty={empty} xadds={xadds} items={items} ({:.2} items/xadd) flag_skip={fskips} | 792d0={t79:.1}ms({c79}) 8eee0={t8e:.1}ms({c8e}) 4eeaa70={t4e:.1}ms({c4e}) other={tot:.1}ms({cot}) [{other_top}]",
        items as f64 / xadds.max(1) as f64,
    );
}

unsafe extern "system" fn worker_4eea9a0(bucket: usize) {
    if !enabled() {
        // SAFETY: `ORIG` holds the verified stock trampoline.
        let orig: WorkerFn = unsafe { std::mem::transmute(ORIG.load(Relaxed)) };
        return unsafe { orig(bucket) };
    }
    let base = BASE.load(Relaxed);
    if !HEARTBEAT.swap(true, Relaxed) {
        tracing::info!(
            batch = BATCH_SIZE,
            "the engine: batch_4eea9a0 active (LARP_BATCH_4EEA9A0=0 disables)"
        );
    }
    let prof = prof_enabled();
    // SAFETY: `bucket` points to a live bucket header `{ cursor: AtomicU32, end: u32 }`.
    let (cursor, end) = unsafe { (&*(bucket as *const AtomicU32), *((bucket + 4) as *const u32)) };
    if prof {
        CALLS.fetch_add(1, Relaxed);
    }
    let mut cur = cursor.load(Relaxed);
    let Some(mut take) = claim_count(cur, end, BATCH_SIZE) else {
        if prof {
            EMPTY_SKIPS.fetch_add(1, Relaxed);
            maybe_report();
        }
        return;
    };

    // SAFETY: verified globals read identically to retail `+0x4eea9b2` / `+0x4eea9b8`.
    let (arg3, entries) = unsafe {
        (
            *((base + GLOBAL_ARG3_RVA) as *const u32),
            *((base + GLOBAL_ENTRIES_RVA) as *const *const u8),
        )
    };
    let fn_792d0 = base + FN_792D0_RVA;
    let fn_8eee0 = base + FN_8EEE0_RVA;
    let fn_4eeaa70 = base + FN_4EEAA70_RVA;

    let mut local_xadds = 0u64;
    let mut local_items = 0u64;
    let mut local_flag_skips = 0u64;
    let mut lt79 = 0u64;
    let mut lt8e = 0u64;
    let mut lt4e = 0u64;
    let mut ltot = 0u64;
    let mut lc79 = 0u64;
    let mut lc8e = 0u64;
    let mut lc4e = 0u64;
    let mut lcot = 0u64;

    loop {
        let start = cursor.fetch_add(take, Relaxed);
        local_xadds += 1;
        if start >= end {
            break;
        }
        let stop = start.saturating_add(take).min(end);
        for idx in start..stop {
            local_items += 1;
            // SAFETY: `idx < end` indexes the live 32-byte entry array in `entries`.
            unsafe {
                let entry = entries.add((idx as usize) << 5);
                if (*entry.add(0x0C) & 1) == 0 {
                    local_flag_skips += 1;
                    continue;
                }
                let rdx = *(entry as *const usize);
                let rcx = *((rdx + 0x28) as *const usize);
                let r9 = *((entry.add(0x10)) as *const u64) >> 8;
                let vtbl = *(rcx as *const usize);
                let target = *((vtbl + 0x10) as *const usize);
                let f: EntryFn = std::mem::transmute(target);
                if prof {
                    let t0 = rdtsc();
                    f(rcx, rdx, arg3, r9);
                    let dt = rdtsc().saturating_sub(t0);
                    if target == fn_792d0 {
                        lt79 += dt;
                        lc79 += 1;
                    } else if target == fn_8eee0 {
                        lt8e += dt;
                        lc8e += 1;
                    } else if target == fn_4eeaa70 {
                        lt4e += dt;
                        lc4e += 1;
                    } else {
                        ltot += dt;
                        lcot += 1;
                        record_other(target.wrapping_sub(base) as u64, dt);
                    }
                } else {
                    f(rcx, rdx, arg3, r9);
                }
            }
        }
        cur = cursor.load(Relaxed);
        let Some(next_take) = claim_count(cur, end, BATCH_SIZE) else {
            break;
        };
        take = next_take;
    }

    if prof {
        XADDS.fetch_add(local_xadds, Relaxed);
        ITEMS.fetch_add(local_items, Relaxed);
        if local_flag_skips != 0 {
            FLAG_SKIPS.fetch_add(local_flag_skips, Relaxed);
        }
        if lc79 != 0 {
            TICKS_792D0.fetch_add(lt79, Relaxed);
            CNT_792D0.fetch_add(lc79, Relaxed);
        }
        if lc8e != 0 {
            TICKS_8EEE0.fetch_add(lt8e, Relaxed);
            CNT_8EEE0.fetch_add(lc8e, Relaxed);
        }
        if lc4e != 0 {
            TICKS_4EEAA70.fetch_add(lt4e, Relaxed);
            CNT_4EEAA70.fetch_add(lc4e, Relaxed);
        }
        if lcot != 0 {
            TICKS_OTHER.fetch_add(ltot, Relaxed);
            CNT_OTHER.fetch_add(lcot, Relaxed);
        }
        maybe_report();
    }
}

/// Installs the batch-claim hook on `+0x4eea9a0` if its prologue bytes match retail.
///
/// # Safety
/// `base` is the mapped title image before execution starts.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !enabled() {
        tracing::info!("the engine: batch_4eea9a0 disabled via LARP_BATCH_4EEA9A0=0");
        return Ok(());
    }
    BASE.store(base, Relaxed);
    TICKS_PER_MS.store(calibrate_tsc(), Relaxed);
    // SAFETY: byte comparison inside `detour` verifies the exact 18-byte prologue before patching.
    unsafe { larp_loader::detour(base + WORKER_RVA, &WORKER_ENTRY, &[], worker_4eea9a0 as *const () as usize, &ORIG) }
        .map_err(|e| format!("the engine: batch_4eea9a0 at +{WORKER_RVA:#x}: {e}"))?;
    tracing::info!(batch = BATCH_SIZE, "the engine: batch_4eea9a0 installed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_count_bounds_and_disjoint_ranges() {
        assert_eq!(claim_count(10, 10, 8), None);
        assert_eq!(claim_count(12, 10, 8), None);
        assert_eq!(claim_count(0, 3, 8), Some(3));
        assert_eq!(claim_count(0, 20, 8), Some(8));
        // Concurrent simulation over 100 items ensures every index executes exactly once.
        let cursor = AtomicU32::new(0);
        let seen = (0..100).map(|_| AtomicU32::new(0)).collect::<Vec<_>>();
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| loop {
                    let cur = cursor.load(Relaxed);
                    let Some(take) = claim_count(cur, 100, BATCH_SIZE) else {
                        break;
                    };
                    let start = cursor.fetch_add(take, Relaxed);
                    if start >= 100 {
                        break;
                    }
                    let stop = start.saturating_add(take).min(100);
                    for i in start..stop {
                        seen[i as usize].fetch_add(1, Relaxed);
                    }
                });
            }
        });
        assert!(seen.iter().all(|c| c.load(Relaxed) == 1));
    }
}
