//! Offline shader pre-loader backend for `Hurricane.exe`.
//!
//! Runs `bin\larp-hurricane.exe prepare-shaders <game_dir> --prepare-mode <mode> --jobs <n>`
//! with the exact same `LARP_CACHE_DIR`, `LARP_DATA_DIR`, and hardware-safe thread cap as
//! `spawn_game`, parsing live stdout progress lines into UI state and supporting clean
//! pause/cancel via `Journal::offline` + `WarmedPipelines`.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::config::LauncherConfig;
use crate::hw::HardwareInfo;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrepareModeChoice {
    Fast,
    Balanced,
    Full,
}

impl PrepareModeChoice {
    pub const ALL: [Self; 3] = [Self::Fast, Self::Balanced, Self::Full];

    pub fn as_cli_arg(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Full => "full",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast",
            Self::Balanced => "Balanced",
            Self::Full => "Full",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Fast => "LOWEST RAM",
            Self::Balanced => "RECOMMENDED",
            Self::Full => "ZERO STUTTER",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Fast => "Translates Xbox shaders to DXIL on disk without building D3D12 pipelines yet. Fastest run, lowest RAM.",
            Self::Balanced => "Translates all shaders and pre-warms compute + known gameplay pipelines. Best balance of smoothness and time.",
            Self::Full => "Translates and compiles every possible GPU pipeline offline. Longest run, maximum traversal smoothness.",
        }
    }

    pub fn eta_hint(self) -> &'static str {
        match self {
            Self::Fast => "~1-2 min",
            Self::Balanced => "~4-7 min",
            Self::Full => "~10-18 min",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrepRunState {
    Idle,
    Running,
    Paused,
    Completed,
    Failed,
}

#[derive(Clone, Debug)]
pub struct ShaderPrepState {
    pub mode: PrepareModeChoice,
    pub run_state: PrepRunState,
    pub phase_text: String,
    pub done: u64,
    pub total: u64,
    pub scanned_files: u64,
    pub unique_shaders: u64,
    pub hits: u64,
    pub misses: u64,
    pub pipelines: u64,
    pub skipped: u64,
    pub errors: u64,
    pub rate_per_sec: f64,
    pub elapsed_secs: u64,
    pub cached_estimate: u64,
    pub has_pipelines_cache: bool,
    pub needs_rewarm: bool,
    pub rewarm_reason: Option<String>,
    pub effects_summary: String,
    pub last_mode: Option<String>,
    pub last_error: Option<String>,
}

impl Default for ShaderPrepState {
    fn default() -> Self {
        Self {
            mode: PrepareModeChoice::Balanced,
            run_state: PrepRunState::Idle,
            phase_text: "Ready to pre-compile shaders offline before launch".to_owned(),
            done: 0,
            total: 0,
            scanned_files: 0,
            unique_shaders: 0,
            hits: 0,
            misses: 0,
            pipelines: 0,
            skipped: 0,
            errors: 0,
            rate_per_sec: 0.0,
            elapsed_secs: 0,
            cached_estimate: 0,
            has_pipelines_cache: false,
            needs_rewarm: false,
            rewarm_reason: None,
            effects_summary: "DoF: On".to_owned(),
            last_mode: None,
            last_error: None,
        }
    }
}

impl ShaderPrepState {
    pub fn is_running(&self) -> bool {
        self.run_state == PrepRunState::Running
    }

    pub fn progress_ratio(&self) -> f32 {
        if self.total > 0 {
            (self.done as f32 / self.total as f32).clamp(0.0, 1.0)
        } else if self.run_state == PrepRunState::Completed {
            1.0
        } else if self.run_state == PrepRunState::Running {
            // Gentle indeterminate progress while scanning archives
            if self.scanned_files > 0 {
                ((self.scanned_files as f32 / 1200.0).min(0.18)).max(0.03)
            } else {
                0.02
            }
        } else if self.cached_estimate > 0 && !self.needs_rewarm {
            // Known warm cache on disk
            (self.cached_estimate as f32 / 108_000.0).clamp(0.08, 1.0)
        } else {
            0.0
        }
    }

    pub fn pct_int(&self) -> u32 {
        (self.progress_ratio() * 100.0).round().clamp(0.0, 100.0) as u32
    }

    pub fn footer_pill_text(&self) -> String {
        match self.run_state {
            PrepRunState::Running => {
                if self.total > 0 {
                    format!("Pre-Loading {}%", self.pct_int())
                } else {
                    "Scanning Shaders...".to_owned()
                }
            }
            PrepRunState::Paused => format!("Paused ({}%)", self.pct_int()),
            PrepRunState::Failed => "Pre-Load Error".to_owned(),
            PrepRunState::Completed => {
                let n = self.done.max(self.cached_estimate);
                if n > 0 {
                    format!("Warmed ({})", fmt_commas(n))
                } else {
                    "100% Warmed".to_owned()
                }
            }
            PrepRunState::Idle => {
                if self.needs_rewarm {
                    "Needs Pre-Warm".to_owned()
                } else if self.cached_estimate > 0 {
                    format!("Ready (~{})", fmt_commas(self.cached_estimate))
                } else if self.has_pipelines_cache {
                    "Cache Ready".to_owned()
                } else {
                    "Not Pre-Warmed".to_owned()
                }
            }
        }
    }

    pub fn is_warn_state(&self) -> bool {
        matches!(self.run_state, PrepRunState::Failed | PrepRunState::Paused)
            || (self.run_state == PrepRunState::Idle && (self.needs_rewarm || (self.cached_estimate == 0 && !self.has_pipelines_cache)))
    }
}

/// Live update packet delivered from the `prepare-shaders` background worker to the UI thread.
#[derive(Clone, Debug)]
pub enum ShaderPrepEvent {
    Scanning {
        files: u64,
        unique: u64,
        processed: u64,
        elapsed_secs: u64,
    },
    Progress {
        done: u64,
        total: u64,
        rate_per_sec: f64,
        elapsed_secs: u64,
    },
    Summary {
        done: u64,
        total: u64,
        hits: u64,
        misses: u64,
        pipelines: u64,
        skipped: u64,
        elapsed_secs: u64,
    },
    Phase {
        text: String,
        elapsed_secs: u64,
    },
    ErrorCount(u64),
    Finished {
        ok: bool,
        cancelled: bool,
        message: String,
        elapsed_secs: u64,
    },
}

/// Handle allowing the UI thread to cleanly cancel a running `prepare-shaders` worker.
pub struct ShaderPrepHandle {
    cancel: Arc<AtomicBool>,
    child_pid: Arc<Mutex<Option<u32>>>,
}

impl ShaderPrepHandle {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(guard) = self.child_pid.lock()
            && let Some(pid) = *guard
        {
            terminate_pid(pid);
        }
    }
}

#[cfg(windows)]
fn terminate_pid(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
}

#[cfg(not(windows))]
fn terminate_pid(_pid: u32) {}

pub fn fmt_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub fn screen_effects_signature(cfg: &LauncherConfig) -> (String, String) {
    let set_path = cfg.data_title_dir().join("settings.ini");
    let text = fs::read_to_string(&set_path).unwrap_or_default();
    let pick = |key: &str, default_val: &str| -> String {
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with(';') || t.starts_with('#') || t.starts_with('[') {
                continue;
            }
            if let Some((k, v)) = t.split_once('=')
                && k.trim().eq_ignore_ascii_case(key)
            {
                let v = v.trim();
                if !v.is_empty() {
                    return v.to_ascii_lowercase();
                }
            }
        }
        default_val.to_owned()
    };
    let dof = if cfg.depth_of_field { "on" } else { "off" };
    let vig = pick("vignette", "default");
    let dark = pick("dark_edges", "default");
    let haze = pick("heat_haze", "default");
    let sig = format!("dof={dof};vignette={vig};dark_edges={dark};heat_haze={haze}");
    let summary = format!(
        "DoF: {}  ·  Vignette: {}  ·  Heat Haze: {}",
        if cfg.depth_of_field { "On" } else { "Off" },
        pretty_effect(&vig),
        pretty_effect(&haze),
    );
    (sig, summary)
}

fn pretty_effect(v: &str) -> &'static str {
    match v {
        "on" | "1" | "true" => "On",
        "off" | "0" | "false" => "Off",
        _ => "Default",
    }
}

fn prep_stamp_path(root_dir: &Path) -> PathBuf {
    root_dir.join("cache").join("shaders").join("hurricane-prep.ini")
}

/// Fast O(16) probe of `cache\shaders\00..0f` + `hurricane-prep.ini` + `cache\pipelines`.
/// Runs in < 3 ms even when 100k+ shader files are cached.
pub fn probe_shader_cache(cfg: &LauncherConfig, state: &mut ShaderPrepState) {
    let shaders_dir = cfg.root_dir.join("cache").join("shaders");
    let pipelines_dir = cfg.root_dir.join("cache").join("pipelines");
    let (cur_sig, effects_summary) = screen_effects_signature(cfg);
    state.effects_summary = effects_summary;

    // Sample 16 of the 256 hex buckets (`00`..`0f`) for a fast, accurate estimate.
    let mut sample_count = 0u64;
    let mut buckets_found = 0u64;
    for b in 0u8..16 {
        let bucket = shaders_dir.join(format!("{b:02x}"));
        if let Ok(rd) = fs::read_dir(&bucket) {
            buckets_found += 1;
            sample_count += rd.filter_map(Result::ok).count() as u64;
        }
    }
    let estimated = if buckets_found > 0 {
        sample_count * 16
    } else {
        0
    };

    let has_pipelines = pipelines_dir.join("created-pipelines.bin").is_file()
        || pipelines_dir.join("created-shaders.bin").is_file()
        || fs::read_dir(&shaders_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("warmed-pipelines-v1-"))
            });
    state.has_pipelines_cache = has_pipelines;

    // Check saved stamp from our last offline pre-load (if any).
    let stamp = fs::read_to_string(prep_stamp_path(&cfg.root_dir)).ok();
    let mut stamp_sig = None;
    let mut stamp_done = 0u64;
    let mut stamp_total = 0u64;
    let mut stamp_mode = None;
    if let Some(txt) = stamp {
        for line in txt.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim();
                match k.trim() {
                    "effects_sig" => stamp_sig = Some(v.to_owned()),
                    "done" => stamp_done = v.parse().unwrap_or(0),
                    "total" => stamp_total = v.parse().unwrap_or(0),
                    "mode" => stamp_mode = Some(v.to_owned()),
                    _ => {}
                }
            }
        }
    }

    state.cached_estimate = if stamp_done > 0 && estimated > 0 {
        stamp_done.max(estimated)
    } else {
        estimated
    };
    state.last_mode = stamp_mode;

    if !state.is_running() {
        if stamp_total > 0 && state.done == 0 && estimated > 0 {
            state.done = stamp_done.min(stamp_total);
            state.total = stamp_total;
        }
        if estimated == 0 && !has_pipelines {
            state.needs_rewarm = true;
            state.rewarm_reason = Some("No shader cache on disk yet — pre-loading avoids in-game compilation stutter.".to_owned());
            if state.run_state == PrepRunState::Idle {
                state.phase_text = "Shader cache is empty — pick a mode and click Start Pre-Loading".to_owned();
            }
        } else if let Some(prev_sig) = stamp_sig
            && prev_sig != cur_sig
        {
            state.needs_rewarm = true;
            state.rewarm_reason = Some("A shader-baked screen effect (Depth of Field / Vignette / Heat Haze) changed since your last pre-load.".to_owned());
            if state.run_state == PrepRunState::Idle {
                state.phase_text = "Screen effect changed — click Start Pre-Loading to update your cache".to_owned();
            }
        } else if !state.needs_rewarm && state.run_state == PrepRunState::Idle {
            state.rewarm_reason = None;
            state.phase_text = format!(
                "Cache synced with current settings & 96 shader replacements (~{} cached)",
                fmt_commas(state.cached_estimate)
            );
        }
    }
}

pub fn save_prep_stamp(cfg: &LauncherConfig, mode: PrepareModeChoice, done: u64, total: u64) {
    let (sig, _) = screen_effects_signature(cfg);
    let path = prep_stamp_path(&cfg.root_dir);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let body = format!(
        "mode = {}\r\ndone = {done}\r\ntotal = {total}\r\neffects_sig = {sig}\r\n",
        mode.as_cli_arg()
    );
    let _ = fs::write(path, body);
}

pub fn mark_needs_rewarm(state: &mut ShaderPrepState, reason: &str) {
    if !state.is_running() {
        state.needs_rewarm = true;
        state.rewarm_reason = Some(reason.to_owned());
        state.run_state = PrepRunState::Idle;
        state.phase_text = reason.to_owned();
    }
}

/// Parses one line of `larp prepare-shaders` stdout into an event.
pub fn parse_prepare_line(line: &str, elapsed_secs: u64, start_done: u64, start_elapsed_s: f64) -> Option<ShaderPrepEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("PROGRESS ") {
        let (d_str, t_str) = rest.trim().split_once('/')?;
        let done: u64 = d_str.trim().parse().ok()?;
        let total: u64 = t_str.trim().parse().ok()?;
        let delta_items = done.saturating_sub(start_done) as f64;
        let rate = if start_elapsed_s > 0.25 {
            delta_items / start_elapsed_s
        } else {
            0.0
        };
        return Some(ShaderPrepEvent::Progress {
            done,
            total,
            rate_per_sec: rate,
            elapsed_secs,
        });
    }
    if trimmed.starts_with("containers") {
        if let Some(inner) = trimmed.split_once('(').and_then(|(_, r)| r.strip_suffix(')')) {
            let mut files = 0u64;
            let mut unique = 0u64;
            let mut processed = 0u64;
            for part in inner.split(',') {
                if let Some((k, v)) = part.split_once(':') {
                    let val: u64 = v.trim().parse().unwrap_or(0);
                    let k = k.trim();
                    if k.contains("files") {
                        files = val;
                    } else if k.contains("unique") {
                        unique = val;
                    } else if k.contains("processed") {
                        processed = val;
                    }
                }
            }
            return Some(ShaderPrepEvent::Scanning { files, unique, processed, elapsed_secs });
        }
        return Some(ShaderPrepEvent::Phase {
            text: "Scanning game archives for Xbox shader containers...".to_owned(),
            elapsed_secs,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("prepared") {
        let rest = rest.trim();
        let (ratio, detail) = rest.split_once(" shaders").unwrap_or((rest, ""));
        if let Some((d_str, t_str)) = ratio.trim().split_once('/')
            && let (Ok(done), Ok(total)) = (d_str.trim().parse::<u64>(), t_str.trim().parse::<u64>())
        {
            let mut hits = 0u64;
            let mut misses = 0u64;
            let mut pipelines = 0u64;
            let mut skipped = 0u64;
            if let Some(paren) = detail.split_once('(').and_then(|(_, r)| r.strip_suffix(')')) {
                for part in paren.split(',') {
                    let p = part.trim();
                    let num = p.split_whitespace().next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
                    if p.contains("cached") {
                        hits = num;
                    } else if p.contains("translated") {
                        misses = num;
                    } else if p.contains("pipeline") {
                        pipelines = num;
                    } else if p.contains("skipped") {
                        skipped = num;
                    }
                }
            }
            return Some(ShaderPrepEvent::Summary {
                done,
                total,
                hits,
                misses,
                pipelines,
                skipped,
                elapsed_secs,
            });
        }
    }
    if trimmed.starts_with("canaries") {
        return Some(ShaderPrepEvent::Phase {
            text: "Verifying shader translation canaries & finalizing cache...".to_owned(),
            elapsed_secs,
        });
    }
    if trimmed.contains("shader cache errors") {
        let count = trimmed
            .split_whitespace()
            .find_map(|tok| tok.parse::<u64>().ok())
            .unwrap_or(1);
        return Some(ShaderPrepEvent::ErrorCount(count));
    }
    None
}

/// Spawns `bin\larp-hurricane.exe prepare-shaders` in the background and streams
/// parsed progress events through `on_event` (which posts `WM_APP_REFRESH`).
pub fn spawn_prepare_shaders<F>(
    cfg: &LauncherConfig,
    hw: &HardwareInfo,
    mode: PrepareModeChoice,
    on_event: F,
) -> Result<ShaderPrepHandle, String>
where
    F: Fn(ShaderPrepEvent) + Send + Sync + 'static,
{
    cfg.save_all()?;
    if !cfg.game_dir_valid() {
        return Err("Select your game folder (game_scarlett_master.exe) before pre-loading shaders".to_owned());
    }
    let exe = cfg.bin_larp_exe();
    if !exe.is_file() {
        return Err("Missing engine binary bin\\larp-hurricane.exe".to_owned());
    }

    let root_dir = cfg.root_dir.clone();
    let cache_dir = root_dir.join("cache");
    let data_dir = root_dir.join("data");
    let game_dir = PathBuf::from(cfg.game_dir.trim());
    let jobs = cfg.effective_preload_threads(hw).max(1);
    let cfg_snap = cfg.clone();

    let _ = fs::create_dir_all(&cache_dir);
    let _ = fs::create_dir_all(&data_dir);

    let mut cmd = Command::new(&exe);
    cmd.current_dir(&root_dir);
    for (k, _) in std::env::vars() {
        if k.starts_with("LARP_") {
            cmd.env_remove(k);
        }
    }
    cmd.env("LARP_CACHE_DIR", &cache_dir)
        .env("LARP_DATA_DIR", &data_dir)
        .arg("prepare-shaders")
        .arg(&game_dir)
        .arg("--prepare-mode")
        .arg(mode.as_cli_arg())
        .arg("--jobs")
        .arg(jobs.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed starting offline shader pre-loader: {e}"))?;
    let pid = child.id();
    let cancel = Arc::new(AtomicBool::new(false));
    let child_pid = Arc::new(Mutex::new(Some(pid)));

    let cancel_bg = Arc::clone(&cancel);
    let child_pid_bg = Arc::clone(&child_pid);
    let cb = Arc::new(on_event);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    std::thread::spawn(move || {
        let started = Instant::now();
        let last_err = Arc::new(Mutex::new(None::<String>));
        let last_err_se = Arc::clone(&last_err);
        let cb_se = Arc::clone(&cb);
        let stderr_thread = stderr.map(|se| {
            std::thread::spawn(move || {
                let reader = BufReader::new(se);
                for line in reader.lines().map_while(Result::ok) {
                    let t = line.trim();
                    if t.is_empty() {
                        continue;
                    }
                    if let Some(ev) = parse_prepare_line(t, 0, 0, 0.0) {
                        cb_se(ev);
                    }
                    if let Ok(mut guard) = last_err_se.lock() {
                        *guard = Some(t.to_owned());
                    }
                }
            })
        });

        let mut last_done = 0u64;
        let mut last_total = 0u64;
        let mut first_progress_at: Option<(Instant, u64)> = None;
        let mut last_emit = Instant::now() - Duration::from_secs(1);

        if let Some(so) = stdout {
            let reader = BufReader::new(so);
            for line in reader.lines().map_while(Result::ok) {
                let elapsed = started.elapsed().as_secs();
                let (base_done, base_s) = match first_progress_at {
                    Some((t0, d0)) => (d0, t0.elapsed().as_secs_f64()),
                    None => (0, started.elapsed().as_secs_f64()),
                };
                if let Some(ev) = parse_prepare_line(&line, elapsed, base_done, base_s) {
                    match &ev {
                        ShaderPrepEvent::Progress { done, total, .. } => {
                            if first_progress_at.is_none() {
                                first_progress_at = Some((Instant::now(), *done));
                            }
                            last_done = *done;
                            last_total = *total;
                            // Throttle dense progress repaints to ~80 ms unless complete
                            if *done < *total && last_emit.elapsed() < Duration::from_millis(80) {
                                continue;
                            }
                            last_emit = Instant::now();
                        }
                        ShaderPrepEvent::Summary { done, total, .. } => {
                            last_done = *done;
                            last_total = *total;
                            last_emit = Instant::now();
                        }
                        _ => {
                            last_emit = Instant::now();
                        }
                    }
                    cb(ev);
                }
            }
        }

        let status = child.wait();
        if let Ok(mut guard) = child_pid_bg.lock() {
            *guard = None;
        }
        if let Some(t) = stderr_thread {
            let _ = t.join();
        }
        let elapsed = started.elapsed().as_secs();
        let cancelled = cancel_bg.load(Ordering::SeqCst);
        let ok = !cancelled && status.as_ref().is_ok_and(|s| s.success());
        if ok {
            save_prep_stamp(&cfg_snap, mode, last_done, last_total.max(last_done));
        }
        let msg = if cancelled {
            "Paused cleanly — progress saved to resume journal".to_owned()
        } else if ok {
            if last_total > 0 {
                format!(
                    "Pre-loaded {} / {} shaders ({} mode) in {}s — ready to launch!",
                    fmt_commas(last_done),
                    fmt_commas(last_total),
                    mode.label(),
                    elapsed
                )
            } else {
                format!("Shader cache verified ({} mode) in {}s — ready to launch!", mode.label(), elapsed)
            }
        } else {
            let detail = last_err
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| format!("exit code {}", status.ok().and_then(|s| s.code()).unwrap_or(-1)));
            format!("Shader pre-loader stopped: {detail}")
        };
        cb(ShaderPrepEvent::Finished {
            ok,
            cancelled,
            message: msg,
            elapsed_secs: elapsed,
        });
    });

    Ok(ShaderPrepHandle { cancel, child_pid })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prepare_shaders_stdout_protocol() {
        let ev1 = parse_prepare_line(
            "containers   scanning for shaders (files scanned: 412, unique shaders: 18420, processed: 9100)",
            4,
            0,
            4.0,
        );
        assert!(matches!(
            ev1,
            Some(ShaderPrepEvent::Scanning { files: 412, unique: 18420, processed: 9100, elapsed_secs: 4 })
        ));

        let ev2 = parse_prepare_line("PROGRESS 6400/107948", 10, 400, 4.0);
        match ev2 {
            Some(ShaderPrepEvent::Progress { done, total, rate_per_sec, elapsed_secs }) => {
                assert_eq!(done, 6400);
                assert_eq!(total, 107948);
                assert_eq!(elapsed_secs, 10);
                assert!((rate_per_sec - 1500.0).abs() < 1.0);
            }
            other => panic!("unexpected: {other:?}"),
        }

        let ev3 = parse_prepare_line(
            "prepared     107948/107948 shaders (96000 cached, 11948 newly translated, 54000 pipelines, 12 skipped)",
            62,
            0,
            62.0,
        );
        assert!(matches!(
            ev3,
            Some(ShaderPrepEvent::Summary {
                done: 107948,
                total: 107948,
                hits: 96000,
                misses: 11948,
                pipelines: 54000,
                skipped: 12,
                elapsed_secs: 62
            })
        ));

        assert_eq!(fmt_commas(107948), "107,948");
        assert_eq!(fmt_commas(960), "960");
    }
}
