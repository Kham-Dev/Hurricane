//! The performance panels, painted off the frame thread: the frame thread only
//! records frame times ([`frame`]); a dedicated background thread (`larp-perf-panel`)
//! gathers memory/GPU stats and paints either the compact 1-line small panel or the
//! compact top-right telemetry card twice a second (GDI, Windows' own fonts) into an
//! RGBA picture the overlay blends over the output with zero frame-thread overhead.

mod canvas;
mod medium;
mod paint;
pub(crate) mod pause_dock;
pub(crate) mod progress;
mod small;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paint::{MediumSnapshot, Snapshot};

/// How often the panel is painted anew (2 Hz: plenty smooth, negligible CPU).
const EVERY: Duration = Duration::from_millis(500);
/// What the 1 % / 0.1 % lows are computed over.
const MINUTE_MS: f64 = 60_000.0;
/// After the panel opens, frames are not counted for this long (the first frames after a load or
/// a switch are not the game's usual ones).
const WARM_MS: f64 = 2000.0;
/// The shortest while a rate is figured over.
const MIN_RATE_MS: f64 = 100.0;
/// Number of recent frame times kept for the 2nd F9 sparkline graph.
const SPARKLINE_FRAMES: usize = 96;

/// The output's size the panel was last asked for, as `width << 32 | height` (0: not yet).
static OUTPUT: AtomicU64 = AtomicU64::new(0);

/// Work item handed from the frame thread to the background painting thread.
enum Job {
    Small(Snapshot),
    /// Frame-thread metrics only; DXGI VRAM / RAM / hostmem / PSO counts are
    /// queried on the background thread so the frame thread never blocks on OS calls.
    Medium {
        fps: f64,
        frame_ms: f64,
        generation: (u32, bool),
        screen_fps: f64,
        lows_ms: Option<[f32; 3]>,
        history: Vec<f32>,
        gpu_busy: Option<f32>,
        copied_mb: Option<f32>,
        height: u32,
    },
}

/// The frames recorded while either painted F9 panel shows.
struct Recorder {
    start: Instant,
    /// The last minute's counted frames: when each ended (ms since `start`) and its time.
    minute: VecDeque<(f64, f32)>,
    /// Recent raw frame times (ms) for the compact sparkline graph.
    recent: VecDeque<f32>,
    /// The presents' count and the time at the last paint, and the title's frames since.
    counts: (u64, f64, u32),
    last_paint: f64,
    /// When the last frame was noted.
    last_frame: Option<Instant>,
    to_paint: Sender<Job>,
}

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);

/// One of the title's frames reached the host's present while Small or Medium F9 shows.
pub(super) fn frame(presents: u64) {
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    let size = super::perf::size();
    if size == super::perf::Size::Off {
        return;
    }
    let r = held.get_or_insert_with(|| Recorder {
        start: Instant::now(),
        minute: VecDeque::new(),
        recent: VecDeque::with_capacity(SPARKLINE_FRAMES + 1),
        counts: (presents, 0.0, 0),
        last_paint: -1e9,
        last_frame: None,
        to_paint: painter(),
    });
    let at = Instant::now();
    let now = at.duration_since(r.start).as_secs_f64() * 1000.0;
    let ms = r
        .last_frame
        .replace(at)
        .map_or(0.0, |last| at.duration_since(last).as_secs_f32() * 1000.0);
    r.counts.2 += 1;
    if ms > 0.0 {
        r.recent.push_back(ms);
        while r.recent.len() > SPARKLINE_FRAMES {
            r.recent.pop_front();
        }
        if now >= WARM_MS {
            r.minute.push_back((now, ms));
            while r.minute.front().is_some_and(|f| now - f.0 > MINUTE_MS) {
                r.minute.pop_front();
            }
        }
    }
    if now - r.last_paint < EVERY.as_secs_f64() * 1000.0 || now - r.counts.1 < MIN_RATE_MS {
        return;
    }
    r.last_paint = now;
    let job = match size {
        super::perf::Size::Small => Job::Small(r.snapshot(now, presents)),
        super::perf::Size::Medium => r.medium_job(now, presents),
        super::perf::Size::Off => return,
    };
    let _ = r.to_paint.send(job);
}

/// F9 or the menu changed the panel's size to `size`.
pub(super) fn sized(size: super::perf::Size) {
    let mut held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
    if size == super::perf::Size::Off {
        *held = None;
        super::hide_corner();
    } else if let Some(r) = held.as_mut() {
        // Trigger an immediate repaint on the next present when switching Small <-> Medium.
        r.last_paint = -1e9;
    }
}

impl Recorder {
    fn snapshot(&mut self, now: f64, presents: u64) -> Snapshot {
        let (presents0, at0, frames) = self.counts;
        let secs = ((now - at0) / 1000.0).max(0.001);
        let title = f64::from(frames) / secs;
        let screen = (presents - presents0) as f64 / secs;
        self.counts = (presents, now, 0);
        let lows = super::perf::frame_lows(self.minute.iter().map(|f| f.1));
        let (times, _, amd, streamline) = super::perf::generation();
        let (_, height) = output();
        Snapshot {
            fps: title,
            frame_ms: if title > 0.0 { 1000.0 / title } else { 0.0 },
            low1_fps: lows.map_or(0.0, |[ms, _, _]| 1000.0 / f64::from(ms)),
            generation: (times, amd),
            screen_fps: if times > 1 && streamline {
                title * f64::from(times)
            } else if times > 1 {
                screen
            } else {
                title
            },
            counted: lows.is_some(),
            gpu_busy: super::perf::busy_percent(),
            height,
        }
    }

    fn medium_job(&mut self, now: f64, presents: u64) -> Job {
        let (presents0, at0, frames) = self.counts;
        let secs = ((now - at0) / 1000.0).max(0.001);
        let title = f64::from(frames) / secs;
        let screen = (presents - presents0) as f64 / secs;
        self.counts = (presents, now, 0);
        let lows_ms = super::perf::frame_lows(self.minute.iter().map(|f| f.1));
        let (times, _, amd, streamline) = super::perf::generation();
        let (_, height) = output();
        Job::Medium {
            fps: title,
            frame_ms: if title > 0.0 { 1000.0 / title } else { 0.0 },
            generation: (times, amd),
            screen_fps: if times > 1 && streamline {
                title * f64::from(times)
            } else if times > 1 {
                screen
            } else {
                title
            },
            lows_ms,
            history: self.recent.iter().copied().collect(),
            gpu_busy: super::perf::busy_percent(),
            copied_mb: super::perf::copied_mb(),
            height,
        }
    }
}

fn output() -> (u32, u32) {
    match OUTPUT.load(Ordering::Relaxed) {
        0 => (1920, 1080),
        v => ((v >> 32) as u32, v as u32),
    }
}

type Strip = Arc<(u32, u32, Vec<[u8; 4]>)>;

fn painter() -> Sender<Job> {
    let (to, from) = std::sync::mpsc::channel::<Job>();
    let _ = std::thread::Builder::new()
        .name("larp-perf-panel".into())
        .spawn(move || paint_loop(from));
    to
}

fn pool_colour(pool: crate::hostmem::Pool) -> [u8; 3] {
    use crate::hostmem::Pool;
    match pool {
        Pool::Streamed => [86, 156, 255],
        Pool::Textures => [255, 146, 72],
        Pool::Copies => [96, 206, 124],
        Pool::FedHeap => [236, 206, 76],
        Pool::Geometry => [184, 124, 255],
        Pool::RayTracing => [255, 98, 124],
        Pool::Bind => [80, 214, 214],
        Pool::FrameGen => [253, 116, 175],
        Pool::Sharpen => [140, 232, 176],
        Pool::RayReconstruction => [255, 134, 62],
        Pool::Upload => [168, 196, 92],
        Pool::ReadBack => [204, 164, 126],
        Pool::Diagnostics => [164, 164, 196],
        Pool::AliasPool => [226, 232, 120],
    }
}

fn pool_label(pool: crate::hostmem::Pool) -> &'static str {
    use crate::hostmem::Pool;
    match pool {
        Pool::Streamed => "Streamed",
        Pool::Textures => "Textures",
        Pool::Copies => "Copies",
        Pool::FedHeap => "Fed Heap",
        Pool::Geometry => "Geometry",
        Pool::RayTracing => "Ray Tracing",
        Pool::Bind => "Bind Tables",
        Pool::FrameGen => "Frame Gen",
        Pool::Sharpen => "Upscaler",
        Pool::RayReconstruction => "Ray Recon",
        Pool::Upload => "Upload",
        Pool::ReadBack => "Readback",
        Pool::Diagnostics => "Diag",
        Pool::AliasPool => "Alias Pool",
    }
}

fn shorten_gpu_name(raw: &str) -> String {
    let s = raw
        .trim()
        .replace("NVIDIA GeForce ", "")
        .replace("AMD Radeon(TM) ", "Radeon ")
        .replace("AMD Radeon ", "Radeon ")
        .replace("Intel(R) Arc(TM) ", "Arc ")
        .replace(" Graphics", "");
    let s = s.trim();
    if s.is_empty() {
        "GPU".to_owned()
    } else if s.chars().count() > 22 {
        s.chars().take(21).collect::<String>() + "…"
    } else {
        s.to_owned()
    }
}

fn shorten_cpu_name(raw: &str) -> String {
    let mut s = raw
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("Processor", "")
        .replace("CPU", "");
    if let Some(idx) = s.find(" @ ") {
        s.truncate(idx);
    }
    if let Some(idx) = s.find(" 8-Core")
        .or_else(|| s.find(" 6-Core"))
        .or_else(|| s.find(" 12-Core"))
        .or_else(|| s.find(" 16-Core"))
        .or_else(|| s.find(" 24-Core"))
    {
        s.truncate(idx);
    }
    // Strip leading "12th Gen Intel " / "13th Gen Intel " / "AMD " noise cleanly
    let words: Vec<&str> = s.split_whitespace().collect();
    let trimmed = if words.len() >= 3 && words[1].eq_ignore_ascii_case("Gen") && words[2].eq_ignore_ascii_case("Intel") {
        words[3..].join(" ")
    } else if words.first().is_some_and(|w| w.eq_ignore_ascii_case("Intel") || w.eq_ignore_ascii_case("AMD")) && words.len() >= 2 {
        words[1..].join(" ")
    } else {
        words.join(" ")
    };
    let clean = trimmed.trim();
    if clean.is_empty() {
        "CPU".to_owned()
    } else if clean.chars().count() > 22 {
        clean.chars().take(21).collect::<String>() + "…"
    } else {
        clean.to_owned()
    }
}

fn read_cpu_name() -> String {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    static CPU: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CPU.get_or_init(|| {
        let subkey: Vec<u16> = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0\0".encode_utf16().collect();
        let value: Vec<u16> = "ProcessorNameString\0".encode_utf16().collect();
        let mut buf = [0u16; 128];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: plain read-only registry query into a stack UTF-16 buffer.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 0 && bytes >= 2 {
            let len = (bytes as usize / 2).min(buf.len());
            let nul = buf[..len].iter().position(|&c| c == 0).unwrap_or(len);
            return shorten_cpu_name(&String::from_utf16_lossy(&buf[..nul]));
        }
        "CPU".to_owned()
    })
    .clone()
}

fn read_gpu_name() -> String {
    crate::host::host_if_initialized()
        .and_then(|h| h.adapter_description())
        .map(|s| shorten_gpu_name(&s))
        .unwrap_or_else(|| "GPU".to_owned())
}

#[derive(Default)]
struct CpuSampler {
    prev: Option<(u64, u64, u64, u64)>, // (proc_busy, sys_idle, sys_kernel, sys_user)
}

impl CpuSampler {
    fn sample(&mut self) -> (Option<f32>, Option<f32>) {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
        let ft = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        let mut cr = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let mut ex = cr;
        let mut pk = cr;
        let mut pu = cr;
        let mut si = cr;
        let mut sk = cr;
        let mut su = cr;
        // SAFETY: plain Win32 process/system CPU time queries on background thread.
        let ok = unsafe {
            GetProcessTimes(GetCurrentProcess(), &mut cr, &mut ex, &mut pk, &mut pu) != 0
                && GetSystemTimes(&mut si, &mut sk, &mut su) != 0
        };
        if !ok {
            return (None, None);
        }
        let cur = (ft(pk) + ft(pu), ft(si), ft(sk), ft(su));
        let out = if let Some((p0, i0, k0, u0)) = self.prev {
            let dp = cur.0.saturating_sub(p0);
            let di = cur.1.saturating_sub(i0);
            let dk = cur.2.saturating_sub(k0);
            let du = cur.3.saturating_sub(u0);
            let sys_total = dk.saturating_add(du);
            if sys_total > 0 {
                let proc_pct = ((dp as f64 / sys_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                let sys_busy = sys_total.saturating_sub(di);
                let sys_pct = ((sys_busy as f64 / sys_total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                (Some(proc_pct), Some(sys_pct))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        self.prev = Some(cur);
        out
    }
}

struct MediumTelemetry {
    gpu_name: String,
    cpu_name: String,
    cpu_proc_pct: Option<f32>,
    cpu_sys_pct: Option<f32>,
    vram_used_gb: f64,
    vram_budget_gb: f64,
    shared_used_gb: f64,
    shared_budget_gb: f64,
    vram_pools: Vec<(f32, [u8; 3])>,
    vram_top: Vec<(&'static str, f64, [u8; 3])>,
    vram_budget_mark: f32,
    ram_gb: f64,
    pipelines_total: u64,
    pipelines_waiting: u64,
}

fn gather_medium_telemetry(cpu_sampler: &mut CpuSampler) -> MediumTelemetry {
    use crate::hostmem::Place;
    let gb = |bytes: u64| bytes as f64 / f64::from(1u32 << 30);
    let ram_gb = gb(crate::host::private_bytes());
    let [made, loaded, _making, waiting] = crate::pipeline::host_counts();
    let pipelines_total = made + loaded;
    let (cpu_proc_pct, cpu_sys_pct) = cpu_sampler.sample();

    let mut vram_used_gb = 0.0;
    let mut vram_budget_gb = 0.0;
    let mut shared_used_gb = 0.0;
    let mut shared_budget_gb = 0.0;
    let mut vram_pools = Vec::new();
    let mut vram_top: Vec<(&'static str, f64, [u8; 3])> = Vec::new();
    let mut vram_budget_mark = 0.0f32;
    if let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups()) {
        let budget = g[0][0];
        let used = g[0][1];
        vram_used_gb = gb(used);
        vram_budget_gb = gb(budget);
        shared_budget_gb = gb(g[1][0]);
        shared_used_gb = gb(g[1][1]);
        let a = crate::hostmem::now();
        let named = a.total(Place::Card);
        let unnamed = used.saturating_sub(named);
        let scale = budget.max(used).max(named).max(1) as f64;
        let mut parts: Vec<(u64, &'static str, [u8; 3])> = a
            .largest(Place::Card)
            .into_iter()
            .map(|(p, bytes)| (bytes, pool_label(p), pool_colour(p)))
            .collect();
        parts.sort_by_key(|&(bytes, _, _)| std::cmp::Reverse(bytes));
        for &(bytes, _, col) in &parts {
            let f = (bytes as f64 / scale) as f32;
            if f > 0.003 {
                vram_pools.push((f, col));
            }
        }
        if unnamed > 0 {
            vram_pools.push(((unnamed as f64 / scale) as f32, [104, 88, 122]));
        }
        let mut other_bytes = unnamed;
        for (idx, &(bytes, lbl, col)) in parts.iter().enumerate() {
            if idx < 3 && bytes > 0 {
                vram_top.push((lbl, gb(bytes), col));
            } else {
                other_bytes = other_bytes.saturating_add(bytes);
            }
        }
        if other_bytes > 0 {
            vram_top.push(("Other / Driver", gb(other_bytes), [132, 114, 150]));
        }
        vram_budget_mark = (budget as f64 / scale) as f32;
    }
    MediumTelemetry {
        gpu_name: read_gpu_name(),
        cpu_name: read_cpu_name(),
        cpu_proc_pct,
        cpu_sys_pct,
        vram_used_gb,
        vram_budget_gb,
        shared_used_gb,
        shared_budget_gb,
        vram_pools,
        vram_top,
        vram_budget_mark,
        ram_gb,
        pipelines_total,
        pipelines_waiting: waiting,
    }
}

fn paint_loop(from: Receiver<Job>) {
    let mut cpu_sampler = CpuSampler::default();
    while let Ok(mut job) = from.recv() {
        while let Ok(newer) = from.try_recv() {
            job = newer;
        }
        if RECORDER.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
            continue;
        }
        match job {
            Job::Small(s) => {
                let mut canvas = small::paint(&s, s.height);
                shade(&mut canvas.px, canvas.w, |_| 0.9 * super::panels::opacity());
                let strip = Arc::new((canvas.w, canvas.h, straight(&canvas.px)));
                let held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
                if held.is_some() && super::perf::size() == super::perf::Size::Small {
                    super::show_painted_in_corner(shows(strip));
                }
            }
            Job::Medium {
                fps,
                frame_ms,
                generation,
                screen_fps,
                lows_ms,
                history,
                gpu_busy,
                copied_mb,
                height,
            } => {
                // All OS/DXGI/CPU/memory queries happen here on the background thread — never on Present!
                let t = gather_medium_telemetry(&mut cpu_sampler);
                let ms = MediumSnapshot {
                    fps,
                    frame_ms,
                    generation,
                    screen_fps,
                    lows_ms,
                    history,
                    gpu_name: t.gpu_name,
                    gpu_busy,
                    copied_mb,
                    cpu_name: t.cpu_name,
                    cpu_proc_pct: t.cpu_proc_pct,
                    cpu_sys_pct: t.cpu_sys_pct,
                    vram_used_gb: t.vram_used_gb,
                    vram_budget_gb: t.vram_budget_gb,
                    shared_used_gb: t.shared_used_gb,
                    shared_budget_gb: t.shared_budget_gb,
                    vram_pools: t.vram_pools,
                    vram_top: t.vram_top,
                    vram_budget_mark: t.vram_budget_mark,
                    ram_gb: t.ram_gb,
                    pipelines_total: t.pipelines_total,
                    pipelines_waiting: t.pipelines_waiting,
                    height,
                };
                let canvas = medium::paint(&ms, ms.height);
                let strip = Arc::new((canvas.w, canvas.h, straight(&canvas.px)));
                let held = RECORDER.lock().unwrap_or_else(|e| e.into_inner());
                if held.is_some() && super::perf::size() == super::perf::Size::Medium {
                    super::show_painted_top_right(shows(strip));
                }
            }
        }
    }
}

/// The background's colour gradient under a premultiplied picture `w` wide, `strength(row)` (0 to
/// 1) at each row.
fn shade(px: &mut [u8], w: u32, strength: impl Fn(usize) -> f32) {
    let colour = super::panels::background();
    let rows = px.len() / (w as usize * 4).max(1);
    for (y, row) in px.chunks_exact_mut((w * 4) as usize).enumerate() {
        let s = strength(y).clamp(0.0, 1.0);
        if s <= 0.0 {
            continue;
        }
        let fy = y as f32 / rows.max(2).saturating_sub(1) as f32;
        for (x, p) in row.chunks_exact_mut(4).enumerate() {
            let fx = x as f32 / w.max(2).saturating_sub(1) as f32;
            let a = f32::from(p[3]) / 255.0;
            let under = s * (1.0 - a);
            for i in 0..3 {
                let top = colour[0][i] + (colour[1][i] - colour[0][i]) * fx;
                let bottom = colour[2][i] + (colour[3][i] - colour[2][i]) * fx;
                let at = top + (bottom - top) * fy;
                p[i] = (f32::from(p[i]) + under * at).round().min(255.0) as u8;
            }
            p[3] = ((a + under) * 255.0).round() as u8;
        }
    }
}

/// Premultiplied RGBA bytes as straight-alpha pixels.
fn straight(px: &[u8]) -> Vec<[u8; 4]> {
    px.chunks_exact(4)
        .map(|p| {
            let a = p[3];
            if a == 0 {
                [0, 0, 0, 0]
            } else {
                let un =
                    |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                [un(p[0]), un(p[1]), un(p[2]), a]
            }
        })
        .collect()
}

/// A painter for the overlay giving `strip`, if it was painted for that output.
fn shows(strip: Strip) -> super::Painter {
    let painted_for = output();
    Arc::new(move |w, h| {
        OUTPUT.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
        ((w, h) == painted_for && strip.1 > 0).then(|| (strip.0, strip.1, strip.2.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder_with(frames: usize) -> Recorder {
        let (to_paint, _) = std::sync::mpsc::channel();
        Recorder {
            start: Instant::now(),
            minute: (0..frames).map(|i| (i as f64, 10.0)).collect(),
            recent: VecDeque::new(),
            counts: (0, 0.0, 0),
            last_paint: -1e9,
            last_frame: None,
            to_paint,
        }
    }

    #[test]
    fn low_needs_enough_frames() {
        assert!(!recorder_with(0).snapshot(1000.0, 0).counted);
        assert!(!recorder_with(1).snapshot(1000.0, 0).counted);
        assert!(!recorder_with(99).snapshot(1000.0, 0).counted);
        assert!(recorder_with(100).snapshot(1000.0, 0).counted);
        let mut r = recorder_with(200);
        r.minute[0].1 = 90.0;
        assert_eq!(r.snapshot(2000.0, 0).low1_fps, 20.0);
    }

    #[test]
    fn pictures() {
        let Some(dir) = std::env::var_os("LARP_PANEL_PICTURES") else {
            return;
        };
        for (w, h) in [
            (1280u32, 720u32),
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (2560, 1600),
        ] {
            let s = Snapshot {
                fps: 60.0,
                frame_ms: 16.7,
                low1_fps: 56.0,
                generation: (2, false),
                screen_fps: 120.0,
                counted: true,
                gpu_busy: Some(85.0),
                height: h,
            };
            let mut canvas = small::paint(&s, h);
            shade(&mut canvas.px, canvas.w, |_| {
                0.9 * super::super::panels::opacity()
            });
            let shown = straight(&canvas.px);
            let mut px = vec![[70u8, 80, 90]; (w * h) as usize];
            let (x0, y0) =
                super::super::panels::place((canvas.w, canvas.h), (w, h), (14 * h).div_ceil(941));
            for y in 0..canvas.h.min(h.saturating_sub(y0)) {
                for x in 0..canvas.w.min(w.saturating_sub(x0)) {
                    let [r, g, b, a] = shown[(y * canvas.w + x) as usize];
                    let d = &mut px[((y0 + y) * w + x0 + x) as usize];
                    let mix = |o: u8, c: u8| {
                        ((u32::from(c) * u32::from(a) + u32::from(o) * (255 - u32::from(a))) / 255)
                            as u8
                    };
                    *d = [mix(d[0], r), mix(d[1], g), mix(d[2], b)];
                }
            }
            let mut out = format!("P6 {w} {h} 255\n").into_bytes();
            out.extend(px.iter().flatten());
            std::fs::write(
                std::path::Path::new(&dir).join(format!("small-{w}x{h}.ppm")),
                out,
            )
            .expect("written");
        }
    }
}
