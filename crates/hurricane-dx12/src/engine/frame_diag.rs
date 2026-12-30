//! Zero-contention call-site timers splitting the outer frame budget into exact
//! wall-time buckets: render-thread `wait_main`, `wave` (`run_phases`), `wait_flip`,
//! `rest` (present/flip overhead), main-thread `cycle`/`tick`/`main_wait`, and `p78_rt`'s
//! inner collector (`0x3261fd0` + `0x3266060`) plus array counts.
//!
//! Only 6 timestamps per frame (~1 us/frame total); off by default unless
//! `LARP_FRAME_DIAG=1` is set.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::time::Instant;

const WAIT_MAIN_CALL: usize = 0x023C_F4D7;
const WAIT_MAIN_BYTES: [u8; 5] = [0xE8, 0x04, 0xE2, 0x3E, 0xFF];
const WAIT_FN: usize = 0x017B_D6E0;
const _: () = assert!(WAIT_MAIN_CALL.wrapping_add(5).wrapping_add_signed(0xFF3E_E204u32 as i32 as isize) == WAIT_FN);

const WAVE_CALL: usize = 0x023C_F4ED;
const WAVE_BYTES: [u8; 5] = [0xE8, 0xAE, 0x43, 0xFF, 0x01];
const WAVE_FN: usize = 0x043C_38A0;
const _: () = assert!(WAVE_CALL + 5 + 0x01FF_43AE == WAVE_FN);

const WAIT_FLIP_CALL: usize = 0x023C_F5B4;
const WAIT_FLIP_BYTES: [u8; 5] = [0xE8, 0x27, 0xE1, 0x3E, 0xFF];
const _: () = assert!(WAIT_FLIP_CALL.wrapping_add(5).wrapping_add_signed(0xFF3E_E127u32 as i32 as isize) == WAIT_FN);

const MAIN_WAIT_CALL: usize = 0x0081_26A2;
const MAIN_WAIT_BYTES: [u8; 5] = [0xE8, 0xF9, 0xCF, 0xBB, 0x01];
const MAIN_WAIT_FN: usize = 0x023C_F6A0;
const _: () = assert!(MAIN_WAIT_CALL + 5 + 0x01BB_CFF9 == MAIN_WAIT_FN);

const RT_COLLECT_CALL: usize = 0x016E_FAB6;
const RT_COLLECT_BYTES: [u8; 5] = [0xE8, 0x15, 0x25, 0xB7, 0x01];
const RT_COLLECT_FN: usize = 0x0326_1FD0;
const _: () = assert!(RT_COLLECT_CALL + 5 + 0x01B7_2515 == RT_COLLECT_FN);

const RT_POST_CALL: usize = 0x016F_014C;
const RT_POST_BYTES: [u8; 5] = [0xE8, 0x0F, 0x5F, 0xB7, 0x01];
const RT_POST_FN: usize = 0x0326_6060;
const _: () = assert!(RT_POST_CALL + 5 + 0x01B7_5F0F == RT_POST_FN);

const RT_ARR_CNT: usize = 0x0840_A4F4;
const RT_CLR0_CNT: usize = 0x0840_6468;

macro_rules! main_site {
    ($mod_name:ident, $hook:ident, $idx:expr, $call:expr, $bytes:expr, $rel:expr, $fn_rva:expr) => {
        const _: () = assert!(($call as usize).wrapping_add(5).wrapping_add_signed($rel as u32 as i32 as isize) == $fn_rva);
        extern "system" fn $hook(a0: usize, a1: usize, a2: usize, a3: usize) -> u64 {
            let t0 = now_ns();
            let base = BASE.load(Acquire);
            // SAFETY: forwards exact `E8` call target and integer args on the main thread.
            let res = unsafe {
                let f: extern "system" fn(usize, usize, usize, usize) -> u64 = std::mem::transmute(base + $fn_rva);
                f(a0, a1, a2, a3)
            };
            let dt = now_ns().saturating_sub(t0);
            if dt < 500_000_000 {
                MAIN_SITE_NS[$idx].fetch_add(dt, Relaxed);
            }
            res
        }
        mod $mod_name {
            pub(super) const CALL: usize = $call;
            pub(super) const BYTES: [u8; 5] = $bytes;
        }
    };
}

main_site!(ms0, hook_ms0, 0, 0x0081_2676, [0xE8, 0x95, 0xF2, 0xB4, 0x01], 0x01B4_F295, 0x0236_1910);
main_site!(ms1, hook_ms1, 1, 0x0081_267B, [0xE8, 0xB0, 0x42, 0xA3, 0x01], 0x01A3_42B0, 0x0224_6930);
main_site!(ms2, hook_ms2, 2, 0x0081_2680, [0xE8, 0xBB, 0xEE, 0xBA, 0x01], 0x01BA_EEBB, 0x023C_1540);
main_site!(ms3, hook_ms3, 3, 0x0081_2696, [0xE8, 0x05, 0x46, 0x9A, 0x01], 0x019A_4605, 0x021B_6CA0);
main_site!(ms4, hook_ms4, 4, 0x0081_269B, [0xE8, 0x90, 0x8B, 0xBB, 0x01], 0x01BB_8B90, 0x023C_B230);
main_site!(ms5, hook_ms5, 5, 0x0081_26A7, [0xE8, 0xB4, 0xEF, 0xBA, 0x01], 0x01BA_EFB4, 0x023C_1660);
main_site!(ms6, hook_ms6, 6, 0x0081_26D9, [0xE8, 0x82, 0x07, 0x9B, 0x01], 0x019B_0782, 0x021C_2E60);
main_site!(ms7, hook_ms7, 7, 0x0081_2737, [0xE8, 0x94, 0xEE, 0xBA, 0x01], 0x01BA_EE94, 0x023C_15D0);
main_site!(ms8, hook_ms8, 8, 0x0081_273C, [0xE8, 0x2F, 0x42, 0xA3, 0x01], 0x01A3_422F, 0x0224_6970);
main_site!(b0, hook_b0, 9, 0x021B_6CD5, [0xE8, 0xC6, 0x57, 0x70, 0x00], 0x0070_57C6, 0x028B_C4A0);
main_site!(b1, hook_b1, 10, 0x021B_6D08, [0xE8, 0x73, 0xED, 0x5F, 0xFE], 0xFE5F_ED73, 0x007B_5A80);
main_site!(b2, hook_b2, 11, 0x021B_6D1B, [0xE8, 0x20, 0xE6, 0x50, 0xFE], 0xFE50_E620, 0x006C_5340);
main_site!(b3, hook_b3, 12, 0x021B_6D20, [0xE8, 0xFB, 0xB3, 0x46, 0x00], 0x0046_B3FB, 0x0262_2120);
main_site!(b4, hook_b4, 13, 0x021B_6D25, [0xE8, 0x36, 0x78, 0x98, 0xFE], 0xFE98_7836, 0x00B3_E560);
main_site!(b5, hook_b5, 14, 0x021B_6D4C, [0xE8, 0xDF, 0x67, 0xCC, 0x00], 0x00CC_67DF, 0x02E7_D530);
main_site!(s0, hook_s0, 15, 0x021B_6CBC, [0xE8, 0x9F, 0xCC, 0xBC, 0xFF], 0xFFBC_CC9F, 0x01D8_3960);
main_site!(s1, hook_s1, 16, 0x021B_728E, [0xE8, 0x1D, 0xF8, 0xFF, 0xFF], 0xFFFF_F81D, 0x021B_6AB0);
main_site!(s2, hook_s2, 17, 0x021B_72A2, [0xE8, 0xF9, 0xF8, 0xFF, 0xFF], 0xFFFF_F8F9, 0x021B_6BA0);
main_site!(s3, hook_s3, 18, 0x021B_72C7, [0xE8, 0xF4, 0x04, 0x00, 0x00], 0x0000_04F4, 0x021B_77C0);
main_site!(s4, hook_s4, 19, 0x021B_72DC, [0xE8, 0x1F, 0xDC, 0x49, 0x00], 0x0049_DC1F, 0x0265_4F00);
main_site!(s5, hook_s5, 20, 0x021B_78CC, [0xE8, 0x2F, 0x35, 0x96, 0xFE], 0xFE96_352F, 0x00B1_AE00);
main_site!(s6, hook_s6, 21, 0x021B_78D8, [0xE8, 0xB3, 0xEC, 0xF1, 0xFE], 0xFEF1_ECB3, 0x010D_6590);

const MAIN_SITE_COUNT: usize = 22;
static MAIN_SITE_NS: [AtomicU64; MAIN_SITE_COUNT] = [const { AtomicU64::new(0) }; MAIN_SITE_COUNT];

const EVERY: u64 = 300;

static BASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static EPOCH: OnceLock<Instant> = OnceLock::new();

static RENDER_PREV_NS: AtomicU64 = AtomicU64::new(0);
static RENDER_FRAMES: AtomicU64 = AtomicU64::new(0);
static RENDER_CYCLE_NS: AtomicU64 = AtomicU64::new(0);
static WAIT_MAIN_NS: AtomicU64 = AtomicU64::new(0);
static WAIT_MAIN_MAX_NS: AtomicU64 = AtomicU64::new(0);
static WAVE_NS: AtomicU64 = AtomicU64::new(0);
static WAIT_FLIP_NS: AtomicU64 = AtomicU64::new(0);
static WAIT_FLIP_MAX_NS: AtomicU64 = AtomicU64::new(0);

static MAIN_PREV_NS: AtomicU64 = AtomicU64::new(0);
static MAIN_TICKS: AtomicU64 = AtomicU64::new(0);
static MAIN_CYCLE_NS: AtomicU64 = AtomicU64::new(0);
static MAIN_TICK_NS: AtomicU64 = AtomicU64::new(0);
static MAIN_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static MAIN_WAIT_MAX_NS: AtomicU64 = AtomicU64::new(0);

static RT_COLLECT_NS: AtomicU64 = AtomicU64::new(0);
static RT_COLLECT_CALLS: AtomicU64 = AtomicU64::new(0);
static RT_POST_NS: AtomicU64 = AtomicU64::new(0);
static RT_POST_CALLS: AtomicU64 = AtomicU64::new(0);
static RT_ARR_SUM: AtomicU64 = AtomicU64::new(0);
static RT_CLR0_SUM: AtomicU64 = AtomicU64::new(0);
static RT_SAMPLES: AtomicU64 = AtomicU64::new(0);

#[inline]
fn now_ns() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

pub(crate) fn enabled() -> bool {
    ACTIVE.load(Relaxed)
}

pub(super) fn wanted() -> bool {
    crate::env_flag_with_xray("LARP_FRAME_DIAG")
}

#[inline]
pub(super) fn main_tick_begin() -> u64 {
    if !ACTIVE.load(Relaxed) {
        return 0;
    }
    let t = now_ns();
    let prev = MAIN_PREV_NS.swap(t, Relaxed);
    if prev != 0 {
        let dt = t.saturating_sub(prev);
        if dt < 500_000_000 {
            MAIN_CYCLE_NS.fetch_add(dt, Relaxed);
            MAIN_TICKS.fetch_add(1, Relaxed);
        }
    }
    t
}

#[inline]
pub(super) fn main_tick_end(t0: u64) {
    if t0 == 0 {
        return;
    }
    let dt = now_ns().saturating_sub(t0);
    if dt < 500_000_000 {
        MAIN_TICK_NS.fetch_add(dt, Relaxed);
    }
}

extern "system" fn hook_wait_main(handle: usize, arg1: u64) -> u64 {
    let t0 = now_ns();
    let prev = RENDER_PREV_NS.swap(t0, Relaxed);
    if prev != 0 {
        let cyc = t0.saturating_sub(prev);
        if cyc < 500_000_000 {
            RENDER_CYCLE_NS.fetch_add(cyc, Relaxed);
        }
    }
    let base = BASE.load(Acquire);
    // SAFETY: forwards exact call target and args on the engine's render thread.
    let res = unsafe {
        let f: extern "system" fn(usize, u64) -> u64 = std::mem::transmute(base + WAIT_FN);
        f(handle, arg1)
    };
    let dt = now_ns().saturating_sub(t0);
    if dt < 500_000_000 {
        WAIT_MAIN_NS.fetch_add(dt, Relaxed);
        WAIT_MAIN_MAX_NS.fetch_max(dt, Relaxed);
    }
    let n = RENDER_FRAMES.fetch_add(1, Relaxed) + 1;
    if n % EVERY == 0 {
        emit();
    }
    res
}

extern "system" fn hook_wave(renderer: usize) -> u64 {
    let t0 = now_ns();
    let base = BASE.load(Acquire);
    // SAFETY: calls `run_phases` entry (which still routes through `threads.rs` detour).
    let res = unsafe {
        let f: extern "system" fn(usize) -> u64 = std::mem::transmute(base + WAVE_FN);
        f(renderer)
    };
    let dt = now_ns().saturating_sub(t0);
    if dt < 500_000_000 {
        WAVE_NS.fetch_add(dt, Relaxed);
    }
    res
}

extern "system" fn hook_wait_flip(handle: usize, arg1: u64) -> u64 {
    let t0 = now_ns();
    let base = BASE.load(Acquire);
    // SAFETY: forwards exact wait call at `0x23cf5b4`.
    let res = unsafe {
        let f: extern "system" fn(usize, u64) -> u64 = std::mem::transmute(base + WAIT_FN);
        f(handle, arg1)
    };
    let dt = now_ns().saturating_sub(t0);
    if dt < 500_000_000 {
        super::split::record_wait_flip_us(dt / 1_000);
        if ACTIVE.load(Relaxed) {
            WAIT_FLIP_NS.fetch_add(dt, Relaxed);
            WAIT_FLIP_MAX_NS.fetch_max(dt, Relaxed);
        }
    }
    res
}

extern "system" fn hook_main_wait(flag: u8) -> u64 {
    let t0 = now_ns();
    let base = BASE.load(Acquire);
    // SAFETY: forwards `0x23cf6a0(cl)` from `ingame_tick`.
    let res = unsafe {
        let f: extern "system" fn(u8) -> u64 = std::mem::transmute(base + MAIN_WAIT_FN);
        f(flag)
    };
    let dt = now_ns().saturating_sub(t0);
    if dt < 500_000_000 {
        MAIN_WAIT_NS.fetch_add(dt, Relaxed);
        MAIN_WAIT_MAX_NS.fetch_max(dt, Relaxed);
    }
    res
}

extern "system" fn hook_rt_collect(item: usize) -> u64 {
    let t0 = now_ns();
    let base = BASE.load(Acquire);
    // SAFETY: forwards `0x3261fd0(rdi)` inside `p78_rt`.
    let res = unsafe {
        let f: extern "system" fn(usize) -> u64 = std::mem::transmute(base + RT_COLLECT_FN);
        f(item)
    };
    let dt = now_ns().saturating_sub(t0);
    if dt < 500_000_000 {
        RT_COLLECT_NS.fetch_add(dt, Relaxed);
        RT_COLLECT_CALLS.fetch_add(1, Relaxed);
    }
    // Sample array counts once per frame without extra loops.
    if RT_SAMPLES.load(Relaxed) < EVERY * 4 {
        // SAFETY: retail globals read by `p78_rt` itself.
        unsafe {
            RT_ARR_SUM.fetch_add(u64::from(((base + RT_ARR_CNT) as *const u32).read_unaligned()), Relaxed);
            RT_CLR0_SUM.fetch_add(u64::from(((base + RT_CLR0_CNT) as *const u32).read_unaligned()), Relaxed);
            RT_SAMPLES.fetch_add(1, Relaxed);
        }
    }
    res
}

extern "system" fn hook_rt_post(item: usize) -> u64 {
    let t0 = now_ns();
    let base = BASE.load(Acquire);
    // SAFETY: forwards `0x3266060(rcx)` inside `p78_rt`.
    let res = unsafe {
        let f: extern "system" fn(usize) -> u64 = std::mem::transmute(base + RT_POST_FN);
        f(item)
    };
    let dt = now_ns().saturating_sub(t0);
    if dt < 500_000_000 {
        RT_POST_NS.fetch_add(dt, Relaxed);
        RT_POST_CALLS.fetch_add(1, Relaxed);
    }
    res
}

fn emit() {
    let frames = EVERY as f64;
    let ms = |v: &AtomicU64, denom: f64| v.swap(0, Relaxed) as f64 / (denom * 1_000_000.0);
    let max_ms = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / 1_000_000.0;

    let cyc = ms(&RENDER_CYCLE_NS, frames);
    let wait_main = ms(&WAIT_MAIN_NS, frames);
    let wait_main_max = max_ms(&WAIT_MAIN_MAX_NS);
    let wave = ms(&WAVE_NS, frames);
    let wait_flip = ms(&WAIT_FLIP_NS, frames);
    let wait_flip_max = max_ms(&WAIT_FLIP_MAX_NS);
    let rest = (cyc - wait_main - wave - wait_flip).max(0.0);

    let mt = MAIN_TICKS.swap(0, Relaxed).max(1) as f64;
    let main_cyc = ms(&MAIN_CYCLE_NS, mt);
    let main_tick = ms(&MAIN_TICK_NS, mt);
    let main_wait = ms(&MAIN_WAIT_NS, mt);
    let main_wait_max = max_ms(&MAIN_WAIT_MAX_NS);
    let main_work = (main_tick - main_wait).max(0.0);

    let rt_col_calls = RT_COLLECT_CALLS.swap(0, Relaxed);
    let rt_col_ms = ms(&RT_COLLECT_NS, frames);
    let rt_post_calls = RT_POST_CALLS.swap(0, Relaxed);
    let rt_post_ms = ms(&RT_POST_NS, frames);
    let rt_s = RT_SAMPLES.swap(0, Relaxed).max(1) as f64;
    let rt_arr = RT_ARR_SUM.swap(0, Relaxed) as f64 / rt_s;
    let rt_clr0 = RT_CLR0_SUM.swap(0, Relaxed) as f64 / rt_s;

    let m: [f64; MAIN_SITE_COUNT] = std::array::from_fn(|i| ms(&MAIN_SITE_NS[i], mt));
    let m_top_sum: f64 = m[0..9].iter().sum();
    let m_rest = (main_work - m_top_sum).max(0.0);
    let b_rest = (m[3] - m[9..15].iter().sum::<f64>()).max(0.0);

    tracing::info!(
        "frame gap (300fr): cycle={cyc:.2}ms | wait_main={wait_main:.2}ms(max={wait_main_max:.1}) wave={wave:.2}ms wait_flip={wait_flip:.2}ms(max={wait_flip_max:.1}) rest={rest:.2}ms | main: cyc={main_cyc:.2}ms tick={main_tick:.2}ms wait={main_wait:.2}ms(max={main_wait_max:.1}) work={main_work:.2}ms | rt_inner: col={rt_col_ms:.2}ms({:.1}/fr) post={rt_post_ms:.2}ms({:.1}/fr) arr={rt_arr:.1} clr0={rt_clr0:.0}",
        rt_col_calls as f64 / frames,
        rt_post_calls as f64 / frames,
    );
    tracing::info!(
        "main split (ms/tick): 2361910={:.2} 2246930={:.2} 23c1540={:.2} 21b6ca0={:.2} 23cb230={:.2} 23c1660={:.2} 21c2e60={:.2} 23c15d0={:.2} 2246970={:.2} rest={m_rest:.2} | 21b6ca0: 28bc4a0={:.2} 07b5a80={:.2} 06c5340={:.2} 2622120={:.2} 0b3e560={:.2} 2e7d530={:.2} rest={b_rest:.2} | state: 1d83960={:.2} [ab0={:.2} ba0={:.2} 7c0={:.2} 654f00={:.2} | b1ae00={:.2} 10d6590={:.2}]",
        m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8], m[9], m[10], m[11], m[12], m[13], m[14],
        m[15], m[16], m[17], m[18], m[19], m[20], m[21],
    );
}

/// Installs the always-on `wait_flip` sensor (1 call/frame, feeds adaptive main-vs-wave
/// priority balance) and all remaining call-site timers when profiling is enabled.
///
/// # Safety
/// The retail image is mapped at `base` and no title code is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let diag = wanted();
    let need_wait_flip = diag || super::split::main_balance_enabled();
    if !need_wait_flip {
        return Ok(());
    }
    let _ = EPOCH.set(Instant::now());
    BASE.store(base, Release);
    // Always verify and install the single `wait_flip` call-site hook first.
    {
        // SAFETY: mapped retail image prior to thread startup.
        let got = unsafe { std::slice::from_raw_parts((base + WAIT_FLIP_CALL) as *const u8, 5) };
        if got != WAIT_FLIP_BYTES {
            return Err(format!("frame_diag wait_flip: unexpected bytes at +{WAIT_FLIP_CALL:#x}: {got:02x?}"));
        }
        // SAFETY: verified exact 5-byte `E8` call site before title threads begin.
        unsafe { larp_loader::call_site(base + WAIT_FLIP_CALL, &WAIT_FLIP_BYTES, hook_wait_flip as *const () as usize) }
            .map_err(|e| format!("frame_diag wait_flip at +{WAIT_FLIP_CALL:#x}: {e}"))?;
    }
    if !diag {
        return Ok(());
    }
    let sites: &[(&str, usize, &[u8; 5], usize)] = &[
        ("wait_main", WAIT_MAIN_CALL, &WAIT_MAIN_BYTES, hook_wait_main as *const () as usize),
        ("wave", WAVE_CALL, &WAVE_BYTES, hook_wave as *const () as usize),
        ("main_wait", MAIN_WAIT_CALL, &MAIN_WAIT_BYTES, hook_main_wait as *const () as usize),
        ("rt_collect", RT_COLLECT_CALL, &RT_COLLECT_BYTES, hook_rt_collect as *const () as usize),
        ("rt_post", RT_POST_CALL, &RT_POST_BYTES, hook_rt_post as *const () as usize),
        ("m_2361910", ms0::CALL, &ms0::BYTES, hook_ms0 as *const () as usize),
        ("m_2246930", ms1::CALL, &ms1::BYTES, hook_ms1 as *const () as usize),
        ("m_23c1540", ms2::CALL, &ms2::BYTES, hook_ms2 as *const () as usize),
        ("m_21b6ca0", ms3::CALL, &ms3::BYTES, hook_ms3 as *const () as usize),
        ("m_23cb230", ms4::CALL, &ms4::BYTES, hook_ms4 as *const () as usize),
        ("m_23c1660", ms5::CALL, &ms5::BYTES, hook_ms5 as *const () as usize),
        ("m_21c2e60", ms6::CALL, &ms6::BYTES, hook_ms6 as *const () as usize),
        ("m_23c15d0", ms7::CALL, &ms7::BYTES, hook_ms7 as *const () as usize),
        ("m_2246970", ms8::CALL, &ms8::BYTES, hook_ms8 as *const () as usize),
        ("b_28bc4a0", b0::CALL, &b0::BYTES, hook_b0 as *const () as usize),
        ("b_07b5a80", b1::CALL, &b1::BYTES, hook_b1 as *const () as usize),
        ("b_06c5340", b2::CALL, &b2::BYTES, hook_b2 as *const () as usize),
        ("b_2622120", b3::CALL, &b3::BYTES, hook_b3 as *const () as usize),
        ("b_0b3e560", b4::CALL, &b4::BYTES, hook_b4 as *const () as usize),
        ("b_2e7d530", b5::CALL, &b5::BYTES, hook_b5 as *const () as usize),
        ("s_1d83960", s0::CALL, &s0::BYTES, hook_s0 as *const () as usize),
        ("s_21b6ab0", s1::CALL, &s1::BYTES, hook_s1 as *const () as usize),
        ("s_21b6ba0", s2::CALL, &s2::BYTES, hook_s2 as *const () as usize),
        ("s_21b77c0", s3::CALL, &s3::BYTES, hook_s3 as *const () as usize),
        ("s_2654f00", s4::CALL, &s4::BYTES, hook_s4 as *const () as usize),
        ("s_0b1ae00", s5::CALL, &s5::BYTES, hook_s5 as *const () as usize),
        ("s_10d6590", s6::CALL, &s6::BYTES, hook_s6 as *const () as usize),
    ];
    let mut installed = 1usize;
    let skip_rt_collect = super::ray_ahead::active();
    for &(name, rva, expected, target) in sites {
        if skip_rt_collect && rva == RT_COLLECT_CALL {
            tracing::info!("frame diag: skipping rt_collect at +{rva:#x} (owned by ray_ahead)");
            continue;
        }
        // SAFETY: mapped retail image prior to thread startup.
        let got = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, 5) };
        if got != expected {
            return Err(format!("frame_diag {name}: unexpected bytes at +{rva:#x}: {got:02x?}"));
        }
        // SAFETY: verified exact 5-byte `E8` call site before title threads begin.
        unsafe { larp_loader::call_site(base + rva, expected, target) }
            .map_err(|e| format!("frame_diag {name} at +{rva:#x}: {e}"))?;
        installed += 1;
    }
    ACTIVE.store(true, Release);
    tracing::info!("frame diag: installed {installed} call-site timers (wait_main, wave, wait_flip, main_wait, rt_inner)");
    Ok(())
}
