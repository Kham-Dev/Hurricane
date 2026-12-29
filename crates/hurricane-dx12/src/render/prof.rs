//! Zero-contention thread-local RDTSC breakdown separating DX12 translation overhead from game x86 CPU time.
//! Flushes TLS accumulators once per command list end (`flush_thread()`) so global atomics never bounce.
//! Opt-in via `LARP_RENDER_PROF=1` (disabled by default in release builds).

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

pub(crate) const DRAW: usize = 0;
pub(crate) const DRAW_BARRIERS: usize = 1;
pub(crate) const DRAW_PSO: usize = 2;
pub(crate) const DRAW_ARGS: usize = 3;
pub(crate) const DRAW_D3D: usize = 4;
pub(crate) const DISP: usize = 5;
pub(crate) const DISP_BARRIERS: usize = 6;
pub(crate) const DISP_PSO: usize = 7;
pub(crate) const DISP_ARGS: usize = 8;
pub(crate) const DISP_D3D: usize = 9;
pub(crate) const STRUCT_PREP: usize = 10;
pub(crate) const STRUCT_FIN: usize = 11;
pub(crate) const COPY_DESC: usize = 12;
pub(crate) const CREATE_VIEW: usize = 13;
pub(crate) const BUFFERS: usize = 14;
pub(crate) const SUBMIT: usize = 15;
pub(crate) const STRUCT_TOP: usize = 16;
pub(crate) const ARG_TABLE: usize = 17;
pub(crate) const ARG_STATE: usize = 18;
pub(crate) const ARG_RAW: usize = 19;
pub(crate) const ARG_RUNS: usize = 20;
pub(crate) const ARG_WORDS: usize = 21;
pub(crate) const ARG_SET: usize = 22;
pub(crate) const ARG_LOOKUP: usize = 23;
pub(crate) const ARG_SLOTFOR: usize = 24;
pub(crate) const W_GATHER: usize = 25;
pub(crate) const W_HINT: usize = 26;
pub(crate) const W_ROOM: usize = 27;
pub(crate) const W_C32: usize = 28;
pub(crate) const R_LOOKUP: usize = 29;
pub(crate) const R_GATHER: usize = 30;
pub(crate) const R_COPY: usize = 31;
const SLOTS: usize = 32;

pub(crate) const C_SET: usize = 0;
pub(crate) const C_CONST: usize = 1;
pub(crate) const C_TABLE_MISS: usize = 2;
pub(crate) const C_RUN_HIT: usize = 3;
pub(crate) const C_RUN_MISS: usize = 4;
pub(crate) const C_PSO: usize = 5;
pub(crate) const C_RS: usize = 6;
pub(crate) const C_LOOKUP: usize = 7;
pub(crate) const C_SLOTFOR: usize = 8;
pub(crate) const C_WORDS: usize = 9;
pub(crate) const C_DRAWS: usize = 10;
pub(crate) const C_DISPS: usize = 11;
pub(crate) const C_PHIT: usize = 12;
pub(crate) const C_PMISS: usize = 13;
const COUNTS: usize = 14;

pub(crate) const PHASE_SLOTS: usize = 8; // 0=p78_rt 1=B 2=p67 3=p69 4=p25 5=A1 6=A2 7=C
const PHASE_NAMES: [&str; PHASE_SLOTS] = ["p78_rt", "B", "p67", "p69", "p25", "A1", "A2", "C"];

static TICKS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static CTRS: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static PHASE_WALL: [AtomicU64; PHASE_SLOTS] = [const { AtomicU64::new(0) }; PHASE_SLOTS];
static PHASE_RENDER: [AtomicU64; PHASE_SLOTS] = [const { AtomicU64::new(0) }; PHASE_SLOTS];
static PHASE_CALLS: [AtomicU64; PHASE_SLOTS] = [const { AtomicU64::new(0) }; PHASE_SLOTS];
static FRAMES: AtomicU64 = AtomicU64::new(0);
static CALIB: OnceLock<(Instant, u64)> = OnceLock::new();
static TSC_PER_MS: AtomicU64 = AtomicU64::new(3_600_000);

#[derive(Default)]
struct TlAccum {
    ticks: [u64; SLOTS],
    ctrs: [u64; COUNTS],
}

thread_local! {
    static TL_DEPTH: Cell<u32> = const { Cell::new(0) };
    static TL_RENDER_TICKS: Cell<u64> = const { Cell::new(0) };
    static TL_ACCUM: RefCell<TlAccum> = RefCell::new(TlAccum { ticks: [0; SLOTS], ctrs: [0; COUNTS] });
}

#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_RENDER_PROF").ok().is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

#[inline]
pub(crate) fn now() -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: RDTSC is always present on x86_64.
    unsafe {
        std::arch::x86_64::_rdtsc()
    }
    #[cfg(not(target_arch = "x86_64"))]
    0
}

#[inline]
pub(crate) fn enter_top() -> u64 {
    if !enabled() {
        return 0;
    }
    TL_DEPTH.with(|d| d.set(d.get().wrapping_add(1)));
    now()
}

#[inline]
pub(crate) fn exit_top(slot: usize, t0: u64) {
    if t0 == 0 {
        return;
    }
    let dt = now().saturating_sub(t0);
    let _ = TL_ACCUM.try_with(|a| {
        let mut a = a.borrow_mut();
        a.ticks[slot] = a.ticks[slot].wrapping_add(dt);
        if slot == DRAW {
            a.ctrs[C_DRAWS] += 1;
        } else if slot == DISP {
            a.ctrs[C_DISPS] += 1;
        }
    });
    TL_DEPTH.with(|d| {
        let prev = d.get().saturating_sub(1);
        d.set(prev);
        if prev == 0 {
            TL_RENDER_TICKS.with(|r| r.set(r.get().wrapping_add(dt)));
        }
    });
}

#[inline]
pub(crate) fn sub_begin() -> u64 {
    if enabled() { now() } else { 0 }
}

#[inline]
pub(crate) fn sub_end(slot: usize, t0: u64) {
    if t0 != 0 {
        let dt = now().saturating_sub(t0);
        let _ = TL_ACCUM.try_with(|a| {
            let mut a = a.borrow_mut();
            a.ticks[slot] = a.ticks[slot].wrapping_add(dt);
        });
    }
}

#[inline]
pub(crate) fn sub_end_count(slot: usize, cslot: usize, t0: u64) {
    if t0 != 0 {
        let dt = now().saturating_sub(t0);
        let _ = TL_ACCUM.try_with(|a| {
            let mut a = a.borrow_mut();
            a.ticks[slot] = a.ticks[slot].wrapping_add(dt);
            a.ctrs[cslot] += 1;
        });
    }
}

#[inline]
pub(crate) fn count(cslot: usize) {
    if enabled() {
        let _ = TL_ACCUM.try_with(|a| a.borrow_mut().ctrs[cslot] += 1);
    }
}

/// Flush thread-local timings & counters into globals (called once per command list end).
pub(crate) fn flush_thread() {
    if !enabled() {
        return;
    }
    let _ = TL_ACCUM.try_with(|a| {
        let mut a = a.borrow_mut();
        for (i, v) in a.ticks.iter_mut().enumerate() {
            let x = std::mem::take(v);
            if x != 0 {
                TICKS[i].fetch_add(x, Relaxed);
            }
        }
        for (i, v) in a.ctrs.iter_mut().enumerate() {
            let x = std::mem::take(v);
            if x != 0 {
                CTRS[i].fetch_add(x, Relaxed);
            }
        }
    });
}

#[inline]
pub(crate) fn thread_render_ticks() -> u64 {
    TL_RENDER_TICKS.with(Cell::get)
}

#[inline]
pub(crate) fn record_phase(slot: usize, wall_ticks: u64, render_ticks: u64) {
    if slot < PHASE_SLOTS {
        PHASE_WALL[slot].fetch_add(wall_ticks, Relaxed);
        PHASE_RENDER[slot].fetch_add(render_ticks, Relaxed);
        PHASE_CALLS[slot].fetch_add(1, Relaxed);
    }
}

pub(crate) fn frame() {
    if !enabled() {
        return;
    }
    flush_thread();
    let (i0, t0) = *CALIB.get_or_init(|| (Instant::now(), now()));
    let el = i0.elapsed();
    if el.as_millis() >= 250 {
        let dt = now().saturating_sub(t0) as f64;
        let ms = el.as_secs_f64() * 1000.0;
        if ms > 1.0 && dt > 1000.0 {
            TSC_PER_MS.store((dt / ms) as u64, Relaxed);
        }
    }
    let f = FRAMES.fetch_add(1, Relaxed) + 1;
    if f % 300 != 0 {
        return;
    }
    let per_ms = TSC_PER_MS.load(Relaxed).max(1) as f64 * 300.0;
    let ms = |i: usize| TICKS[i].swap(0, Relaxed) as f64 / per_ms;
    let c = |i: usize| CTRS[i].swap(0, Relaxed) as f64 / 300.0;
    tracing::info!(
        "render prof (300fr): draw={:.2}ms({:.0}/fr) [bar={:.2} pso={:.2} args={:.2} d3d={:.2}] | disp={:.2}ms({:.0}/fr) [bar={:.2} pso={:.2} args={:.2} d3d={:.2}] | struct={:.2}/{:.2}ms | copy={:.2}ms view={:.2}ms buf={:.2}ms ecl={:.2}ms",
        ms(DRAW), c(C_DRAWS), ms(DRAW_BARRIERS), ms(DRAW_PSO), ms(DRAW_ARGS), ms(DRAW_D3D),
        ms(DISP), c(C_DISPS), ms(DISP_BARRIERS), ms(DISP_PSO), ms(DISP_ARGS), ms(DISP_D3D),
        ms(STRUCT_PREP), ms(STRUCT_FIN),
        ms(COPY_DESC), ms(CREATE_VIEW), ms(BUFFERS), ms(SUBMIT),
    );
    tracing::info!(
        "render args (300fr): tbl={:.2}ms(miss={:.0}) state={:.2}ms(pso={:.0} rs={:.0}) raw={:.2}ms runs={:.2}ms(hit={:.0} miss={:.0}) words={:.2}ms(n={:.0}) set={:.2}ms(n={:.0} c32={:.0}) | lookup={:.2}ms(n={:.0}) slotfor={:.2}ms(n={:.0}) phit={:.0} pmiss={:.0}",
        ms(ARG_TABLE), c(C_TABLE_MISS),
        ms(ARG_STATE), c(C_PSO), c(C_RS),
        ms(ARG_RAW),
        ms(ARG_RUNS), c(C_RUN_HIT), c(C_RUN_MISS),
        ms(ARG_WORDS), c(C_WORDS),
        ms(ARG_SET), c(C_SET), c(C_CONST),
        ms(ARG_LOOKUP), c(C_LOOKUP),
        ms(ARG_SLOTFOR), c(C_SLOTFOR),
        c(C_PHIT), c(C_PMISS),
    );
    tracing::info!(
        "render split (300fr): words[gather={:.2} hint={:.2} room={:.2} c32={:.2}] | runs[lookup={:.2} gather={:.2} copy={:.2}]",
        ms(W_GATHER), ms(W_HINT), ms(W_ROOM), ms(W_C32),
        ms(R_LOOKUP), ms(R_GATHER), ms(R_COPY),
    );
    let mut parts = Vec::with_capacity(PHASE_SLOTS);
    for (i, name) in PHASE_NAMES.iter().enumerate() {
        let w = PHASE_WALL[i].swap(0, Relaxed);
        let r = PHASE_RENDER[i].swap(0, Relaxed);
        let calls = PHASE_CALLS[i].swap(0, Relaxed).max(1) as f64;
        if w > 0 {
            let pct = (r as f64 * 100.0 / w as f64).min(100.0);
            let w_ms = w as f64 / (TSC_PER_MS.load(Relaxed).max(1) as f64 * calls);
            let r_ms = r as f64 / (TSC_PER_MS.load(Relaxed).max(1) as f64 * calls);
            parts.push(format!("{name}={r_ms:.2}/{w_ms:.2}ms({pct:.0}%)"));
        }
    }
    if !parts.is_empty() {
        tracing::info!("render share (300fr): {}", parts.join(" "));
    }
}
