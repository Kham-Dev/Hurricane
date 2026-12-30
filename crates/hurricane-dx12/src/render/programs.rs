//! The pipelines of the engine's pipeline objects ([`super::pipelines`] has them by description).
//!
//! The engine draws with an object of its device's; what it described when it created the object was written down then
//! ([`super::device::described`]). An object's address is used again when it is gone, so the description decides: another one at the same address
//! is another pipeline.
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::ahead::{Drawn, Wanted};
use super::created;
use super::desc::Pipeline;
use super::fast::Map;
use super::parts;
use super::pipelines::{Made, Pipelines};
use super::slow::{self, On};

/// After so many turns what was drawn with in them is written down ([`Drawn::lately`]).
const LATELY: u32 = 120;
/// Maximum total time spent waiting on cold graphics PSO compiles during a single live-gameplay
/// frame on AMD across all recording threads combined (prevents 50-450 ms traversal hitches).
const AMD_GFX_FRAME_BUDGET_US: u64 = 6_000;
/// Maximum wait for any single cold graphics PSO on AMD during live gameplay before letting
/// background workers finish it on the `NOW` queue in parallel.
const AMD_GFX_ONE_WAIT: Duration = Duration::from_millis(3);
/// Maximum total time spent waiting on cold compute PSO compiles during a single live-gameplay
/// frame on AMD across all recording threads combined (prevents 500-4300 ms 2 FPS stalls when
/// cold compute shaders compile after world entry; `!world_drawn()` stays synchronous behind UI).
const AMD_COMPUTE_FRAME_BUDGET_US: u64 = 12_000;
/// Maximum wait for any single cold compute PSO on AMD during live gameplay before letting
/// background workers finish it on the `NOW` queue in parallel.
const AMD_COMPUTE_ONE_WAIT: Duration = Duration::from_millis(4);
/// During initial cold AMD world entry (`!world_drawn()`), wait cleanly for one-shot compute lighting/GI
/// passes and frame-1 atlas draws instead of skipping them at 5 s / 50 ms (while displaying the live
/// "Preparing graphics programs" progress window with a "Play now" bypass).
const AMD_COLD_LOAD_COMPUTE_WAIT: Duration = Duration::from_secs(120);
const AMD_COLD_LOAD_GFX_WAIT: Duration = Duration::from_secs(30);
const AMD_COLD_LOAD_SLICE: Duration = Duration::from_millis(200);
const AMD_COLD_LOAD_SHOW_AFTER: Duration = Duration::from_secs(2);

#[derive(Default)]
struct ColdLoadProgress {
    began: Option<Instant>,
    waited: Duration,
    baseline_made: u64,
    opened: bool,
    skipped: bool,
}

/// What the engine's object stands for.
pub(crate) struct Program {
    of: Pipeline,
    /// The engine's words for it.
    words: Arc<[u8]>,
    /// As drawn as a rule, and the form that leaves out pixels of each four ([`super::engine::quad_pixels`]).
    whole: Arc<Made>,
    quad: OnceLock<Arc<Made>>,
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// In how many parts its dispatches run whose numbers of groups the card reads ([`super::parts`]).
    pub(super) parts: u32,
    /// Where it stands in the list of those.
    pub(super) whose: u32,
}

/// The words the engine described an object with.
pub(crate) type Describe = Box<dyn Fn(usize) -> Option<Arc<[u8]>> + Send + Sync>;

type Known = (Arc<[u8]>, Option<Arc<Program>>);

/// Shard fallback `by_object` index 8 ways so concurrent recorders never contend on one `RwLock`.
const OBJECT_SHARDS: usize = 8;

#[inline]
fn object_shard(object: usize) -> usize {
    (object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (usize::BITS - 3)) & (OBJECT_SHARDS - 1)
}

pub(crate) struct Programs {
    pub(crate) pipelines: Arc<Pipelines>,
    describe: Describe,
    /// True when `describe` is [`super::device::described`] so `object` is a live `Described*` carrying an inline `OnceLock<Program>`.
    use_described_cache: bool,
    by_object: [RwLock<Map<usize, Known>>; OBJECT_SHARDS],
    /// Draws wait this long for a pipeline that is not made yet; then they are left out.
    wait: Duration,
    /// Per-frame graphics compile wait tracker (active on AMD so cold world loads never freeze the window).
    gfx_wait_frame: AtomicU64,
    gfx_wait_us: AtomicU64,
    gfx_budget_us: u64,
    force_gfx_budget: bool,
    /// Per-frame compute compile wait tracker (active on AMD during live gameplay so cold compute PSOs
    /// cannot freeze gameplay to 2 FPS / 4000 ms spikes while `amdxc64.dll` compiles in the background).
    compute_wait_frame: AtomicU64,
    compute_wait_us: AtomicU64,
    compute_budget_us: u64,
    force_compute_budget: bool,
    cold_load: Mutex<ColdLoadProgress>,
    /// The list of what is drawn with, for the next start.
    drawn: Option<Drawn>,
    pub(crate) counts: Counts,
    failed: Mutex<Vec<String>>,
}

#[derive(Default)]
pub(crate) struct Counts {
    objects: AtomicU64,
    /// Objects nobody described, or whose description says something new.
    unknown: AtomicU64,
    /// Draws and dispatches left out because their pipeline was not there yet, and because there never will be one.
    pub(crate) late: AtomicU64,
    pub(crate) without: AtomicU64,
    waited_us: AtomicU64,
}

impl Program {
    /// Its compute program's hash, if it has one.
    #[inline]
    pub(crate) fn compute(&self) -> Option<u64> {
        self.of.compute
    }

    /// Its pixel program's hash, if it has one.
    #[inline]
    pub(crate) fn pixel(&self) -> Option<u64> {
        self.of.pixel
    }

    /// True for `PS_BlitColourAndDepth`, which draws cutscene black bars over an upscaled output
    /// while targeting the lower-resolution scene depth buffer.
    #[inline]
    pub(crate) fn paints_the_bars(&self) -> bool {
        self.of.pixel == Some(0x813a_7ead_7f09_ebd7)
    }

    /// Its mesh program's hash, if it has one.
    #[inline]
    pub(crate) fn mesh(&self) -> Option<u64> {
        self.of.mesh
    }

    /// Its compute, vertex, and pixel program hashes.
    #[inline]
    pub(crate) fn hashes(&self) -> [Option<u64>; 3] {
        [self.of.compute, self.of.vertex, self.of.pixel]
    }

    /// Its programs' hashes, for people.
    pub(crate) fn names(&self) -> String {
        let of = &self.of;
        let mut names: Vec<String> = Vec::new();
        for (stage, hash) in [("cs", of.compute), ("ms", of.mesh), ("vs", of.vertex), ("ps", of.pixel)] {
            names.extend(hash.map(|h| format!("{stage}={h:016x}")));
        }
        names.join(" ")
    }
}

impl Programs {
    pub(crate) fn new(pipelines: Arc<Pipelines>, describe: Describe, wait: Duration) -> Programs {
        let gfx_budget_us = std::env::var("LARP_GFX_WAIT_MS")
            .or_else(|_| std::env::var("LARP_AMD_GFX_WAIT_MS"))
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(AMD_GFX_FRAME_BUDGET_US, |ms| ms.saturating_mul(1000));
        let compute_budget_us = std::env::var("LARP_AMD_COMPUTE_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(AMD_COMPUTE_FRAME_BUDGET_US, |ms| ms.saturating_mul(1000));
        Programs {
            pipelines,
            describe,
            use_described_cache: false,
            by_object: std::array::from_fn(|_| RwLock::default()),
            wait,
            gfx_wait_frame: AtomicU64::new(u64::MAX),
            gfx_wait_us: AtomicU64::new(0),
            gfx_budget_us,
            force_gfx_budget: false,
            compute_wait_frame: AtomicU64::new(u64::MAX),
            compute_wait_us: AtomicU64::new(0),
            compute_budget_us,
            force_compute_budget: false,
            cold_load: Mutex::default(),
            drawn: None,
            counts: Counts::default(),
            failed: Mutex::default(),
        }
    }

    /// Enables the lock-free inline cache on [`super::device::Described`] objects (only when `describe` is `device::described`).
    pub(crate) fn with_described_cache(mut self) -> Programs {
        self.use_described_cache = true;
        self
    }

    /// Writes down from now on what is drawn with.
    pub(crate) fn noted_in(self, drawn: Option<Drawn>) -> Programs {
        Programs { drawn, ..self }
    }

    /// Makes what was drawn with in earlier runs, the first of `before` first, and leaves room for what is new. (Behind what a draw waits for.)
    /// Returns any entries skipped because AMD-native bytecode had not arrived yet so startup can retry them once shaders load.
    pub(crate) fn ahead(&self, before: &[Wanted]) -> Vec<Wanted> {
        let limit = self.pipelines.most() * 3 / 4;
        let mut deferred = Vec::new();
        for (of, quad) in before.iter().take(limit) {
            if self.pipelines.pack_ready(of, *quad) {
                drop(self.pipelines.prepare(of, *quad));
            } else {
                deferred.push((of.clone(), *quad));
            }
        }
        deferred
    }

    /// Has the driver compile what is in this PC's own list ([`super::met`]) and not kept yet: some pipelines more after each run. How many that were.
    pub(crate) fn keep(&self, list: &Path) -> usize {
        let all = created::pipelines(list).unwrap_or_default();
        all.iter().filter(|of| self.pipelines.pack_ready(of, false) && self.pipelines.keep(of, false) == Ok(true)).count()
    }

    /// A turn of the pipelines is over ([`Pipelines::turn`]). Now and then it is written down what was drawn with lately.
    ///
    /// # Safety
    /// As there.
    pub(crate) unsafe fn turn(&self, through: &dyn Fn(Instant) -> bool) {
        // SAFETY: the caller's.
        let now = unsafe { self.pipelines.turn(through) };
        if now.is_multiple_of(LATELY)
            && let Some(d) = &self.drawn
        {
            d.lately(&self.pipelines.wanted_since(now - LATELY));
        }
    }

    fn note(&self, of: &Pipeline, quad: bool, words: &[u8]) {
        if let Some(d) = &self.drawn {
            d.note(of, quad, words);
        }
    }

    fn build(&self, words: &Arc<[u8]>) -> Option<Arc<Program>> {
        match created::pipeline(words) {
            Ok(of) => {
                let whole = self.pipelines.get(&of, false);
                self.note(&of, false, words);
                let (samples, sample_mask) = of.graphics.as_ref().map_or((1, 1), |g| (g.samples.Count.max(1), g.sample_mask));
                self.counts.objects.fetch_add(1, Relaxed);
                let (parts, whose) = (
                    parts::of(of.compute, crate::settings::output().map(|(w, h)| [w, h])),
                    parts::whose(of.compute),
                );
                Some(Arc::new(Program { of, words: words.clone(), whole, quad: OnceLock::new(), samples, sample_mask, parts, whose }))
            }
            Err(why) => {
                self.counts.unknown.fetch_add(1, Relaxed);
                self.say(&format!("a pipeline's description: {why}"));
                None
            }
        }
    }

    /// What an API object of the engine's draws with. `None`: nobody knows it.
    pub(crate) fn of(&self, object: usize) -> Option<Arc<Program>> {
        if self.use_described_cache
            && let Some(cached) = super::device::described_program(object, |w| self.build(w))
        {
            return cached;
        }
        let words = (self.describe)(object)?;
        let shard = &self.by_object[object_shard(object)];
        if let Some((w, p)) = shard.read().unwrap_or_else(|e| e.into_inner()).get(&object)
            && Arc::ptr_eq(w, &words)
        {
            return p.clone();
        }
        let program = self.build(&words);
        shard.write().unwrap_or_else(|e| e.into_inner()).insert(object, (words, program.clone()));
        program
    }

    /// The pipeline to draw with now. `None`: not yet, or never (counted).
    pub(crate) fn ready<'a>(&self, p: &'a Program, quad: bool) -> Option<&'a Arc<Made>> {
        let with_mask = || {
            self.note(&p.of, true, &p.words);
            self.pipelines.get(&p.of, true)
        };
        let made = if quad { p.quad.get_or_init(with_mask) } else { &p.whole };
        if self.pipelines.want(made) {
            return Some(made);
        }
        if let Some(why) = made.failed() {
            self.counts.without.fetch_add(1, Relaxed);
            self.say(why);
            return None;
        }
        // (It may only have been asked for ahead of its time, or its state went because nobody wanted it for long: now it is wanted.)
        let _ = self.pipelines.get(&p.of, quad);
        // If an earlier frame already hit the full compile timeout for this pipeline, poll non-blocking
        // until the background thread finishes so a single stalled PSO never freezes the game at 0.2 FPS.
        if made.is_timed_out() {
            self.counts.late.fetch_add(1, Relaxed);
            return None;
        }
        // During cold first-load world entry on AMD (`!world_drawn()`), wait cleanly for one-shot
        // lighting/GI compute shaders and frame-1 atlas draws while showing a live progress window
        // (with "Play now" bypass), instead of silently skipping them or showing a silent black screen.
        let amd_cold_load = !self.force_gfx_budget
            && super::card::is_amd()
            && !super::frames::world_drawn()
            && !self.wait.is_zero()
            && !self.cold_load.lock().unwrap_or_else(|e| e.into_inner()).skipped;
        if amd_cold_load {
            let cold_limit = if p.of.compute.is_some() {
                self.wait.max(AMD_COLD_LOAD_COMPUTE_WAIT)
            } else {
                self.wait.max(AMD_COLD_LOAD_GFX_WAIT)
            };
            let began = Instant::now();
            let mut there = false;
            let mut user_bypassed = false;
            loop {
                let elapsed = began.elapsed();
                if elapsed >= cold_limit {
                    break;
                }
                let slice = (cold_limit - elapsed).min(AMD_COLD_LOAD_SLICE);
                if made.wait(slice).is_some() {
                    there = true;
                    break;
                }
                let action = self.tick_cold_load_ui(slice);
                match action {
                    crate::panels::waiting::Wish::Wait => {}
                    crate::panels::waiting::Wish::GoOn => {
                        user_bypassed = true;
                        break;
                    }
                    crate::panels::waiting::Wish::End => {
                        crate::panels::waiting::over();
                        tracing::info!("the player closed the shader preparation window during initial load");
                        crate::system::gone(0);
                    }
                }
            }
            let elapsed = began.elapsed();
            self.counts.waited_us.fetch_add(elapsed.as_micros() as u64, Relaxed);
            slow::spent(On::Programs, elapsed);
            if !there {
                if !user_bypassed && made.mark_timed_out() {
                    tracing::warn!(
                        pipeline = %made.programs_label(),
                        waited_ms = elapsed.as_millis() as u64,
                        "PC renderer: cold-load pipeline still compiling past safety limit; skipping draw non-blocking until ready"
                    );
                }
                self.counts.late.fetch_add(1, Relaxed);
            }
            return there.then_some(made);
        }
        // During live gameplay (`world_drawn()`) on all GPUs (and always on AMD), strictly cap
        // total graphics PSO compile wait across all concurrent recording threads by reserving
        // budget upfront before sleeping (and refunding unused time when a PSO finishes early).
        // On AMD during live gameplay (`world_drawn()`), also cap cold compute PSO waits so a burst
        // of uncompiled compute shaders cannot stall gameplay to 2 FPS / multi-second spikes while
        // `amdxc64.dll` compiles on background workers (`!world_drawn()` stays synchronous behind UI).
        let is_compute = p.of.compute.is_some();
        let budgeted_gfx = !is_compute && (self.force_gfx_budget || super::card::is_amd() || super::frames::world_drawn());
        let budgeted_compute = is_compute
            && (self.force_compute_budget || (super::card::is_amd() && super::frames::world_drawn()))
            && self.compute_budget_us > 0;
        let (wait_limit, reserved_us) = if budgeted_gfx {
            let frame = super::frames::now();
            if self.gfx_wait_frame.swap(frame, Relaxed) != frame {
                self.gfx_wait_us.store(0, Relaxed);
            }
            let one_us = self.wait.min(AMD_GFX_ONE_WAIT).as_micros().min(u64::MAX as u128) as u64;
            let reserved = Self::reserve_wait(&self.gfx_wait_us, self.gfx_budget_us, one_us);
            if reserved == 0 {
                self.counts.late.fetch_add(1, Relaxed);
                return None;
            }
            (Duration::from_micros(reserved), reserved)
        } else if budgeted_compute {
            let frame = super::frames::now();
            if self.compute_wait_frame.swap(frame, Relaxed) != frame {
                self.compute_wait_us.store(0, Relaxed);
            }
            let one_us = self.wait.min(AMD_COMPUTE_ONE_WAIT).as_micros().min(u64::MAX as u128) as u64;
            let reserved = Self::reserve_wait(&self.compute_wait_us, self.compute_budget_us, one_us);
            if reserved == 0 {
                self.counts.late.fetch_add(1, Relaxed);
                return None;
            }
            (Duration::from_micros(reserved), reserved)
        } else {
            (self.wait, 0)
        };
        let began = Instant::now();
        let there = !wait_limit.is_zero() && made.wait(wait_limit).is_some();
        let elapsed = began.elapsed();
        let elapsed_us = elapsed.as_micros() as u64;
        self.counts.waited_us.fetch_add(elapsed_us, Relaxed);
        if budgeted_gfx && reserved_us > elapsed_us {
            Self::refund_wait(&self.gfx_wait_us, reserved_us - elapsed_us);
        } else if budgeted_compute && reserved_us > elapsed_us {
            Self::refund_wait(&self.compute_wait_us, reserved_us - elapsed_us);
        }
        slow::spent(On::Programs, elapsed);
        if !there {
            if budgeted_gfx {
                static HEARTBEAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !HEARTBEAT.swap(true, Relaxed) {
                    tracing::info!(
                        pipeline = %made.programs_label(),
                        budget_ms = self.gfx_budget_us / 1000,
                        "PC renderer: live-gameplay graphics PSO compile cap active; deferring cold draw to background worker (LARP_GFX_WAIT_MS)"
                    );
                }
            } else if budgeted_compute {
                static COMPUTE_HEARTBEAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !COMPUTE_HEARTBEAT.swap(true, Relaxed) {
                    tracing::info!(
                        pipeline = %made.programs_label(),
                        budget_ms = self.compute_budget_us / 1000,
                        "PC renderer: live-gameplay AMD compute PSO compile cap active; deferring cold dispatch to background worker (LARP_AMD_COMPUTE_WAIT_MS)"
                    );
                }
            } else if !wait_limit.is_zero() && made.mark_timed_out() {
                tracing::warn!(
                    pipeline = %made.programs_label(),
                    waited_ms = wait_limit.as_millis() as u64,
                    "PC renderer: pipeline still compiling past timeout; skipping draw non-blocking until ready"
                );
            }
            self.counts.late.fetch_add(1, Relaxed);
        }
        there.then_some(made)
    }

    /// Atomically reserves up to `want_us` from a frame's compile wait budget.
    fn reserve_wait(spent: &AtomicU64, budget_us: u64, want_us: u64) -> u64 {
        let mut cur = spent.load(Relaxed);
        loop {
            if cur >= budget_us {
                return 0;
            }
            let take = want_us.min(budget_us - cur);
            if take == 0 {
                return 0;
            }
            match spent.compare_exchange_weak(cur, cur + take, Relaxed, Relaxed) {
                Ok(_) => return take,
                Err(next) => cur = next,
            }
        }
    }

    /// Returns unused reserved microseconds back to a frame's wait budget.
    fn refund_wait(spent: &AtomicU64, unused_us: u64) {
        let mut cur = spent.load(Relaxed);
        loop {
            let next = cur.saturating_sub(unused_us);
            match spent.compare_exchange_weak(cur, next, Relaxed, Relaxed) {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Atomically reserves up to `want_us` from the current frame's graphics compile wait budget.
    #[cfg(test)]
    fn reserve_gfx_wait(&self, want_us: u64) -> u64 {
        Self::reserve_wait(&self.gfx_wait_us, self.gfx_budget_us, want_us)
    }

    /// Returns unused reserved microseconds back to the current frame's wait budget.
    #[cfg(test)]
    fn refund_gfx_wait(&self, unused_us: u64) {
        Self::refund_wait(&self.gfx_wait_us, unused_us)
    }

    fn tick_cold_load_ui(&self, waited_slice: Duration) -> crate::panels::waiting::Wish {
        let mut st = self.cold_load.lock().unwrap_or_else(|e| e.into_inner());
        if st.skipped {
            return crate::panels::waiting::Wish::GoOn;
        }
        st.waited += waited_slice;
        let stats = self.pipelines.stats();
        if !st.opened && st.waited >= AMD_COLD_LOAD_SHOW_AFTER {
            st.opened = crate::panels::waiting::open_topmost();
            st.began = Some(Instant::now());
            st.baseline_made = stats.made;
            if st.opened {
                tracing::info!(
                    made = stats.made,
                    waiting = stats.waiting,
                    "PC renderer: opened shader preparation progress window during initial AMD world load"
                );
            }
        }
        if !st.opened {
            return crate::panels::waiting::Wish::Wait;
        }
        let done_since = stats.made.saturating_sub(st.baseline_made);
        let total = done_since.saturating_add(stats.waiting).max(1);
        let part = (done_since as f32 / total as f32).clamp(0.0, 0.99);
        let left = st.began.and_then(|began| {
            let secs = began.elapsed().as_secs_f64();
            (done_since >= 4 && secs >= 1.5 && stats.waiting > 0).then(|| {
                let rate = done_since as f64 / secs;
                Duration::from_secs_f64((stats.waiting as f64 / rate).min(3600.0))
            })
        });
        crate::panels::waiting::at(part, left);
        let wish = crate::panels::waiting::wish();
        if wish == crate::panels::waiting::Wish::GoOn {
            st.skipped = true;
            crate::panels::waiting::over();
            tracing::info!("PC renderer: player selected 'Play now' during initial AMD shader preparation");
        }
        wish
    }

    fn say(&self, why: &str) {
        let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() < 40 && !f.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a pipeline that will not draw");
            f.push(why.to_owned());
        }
    }

    pub(crate) fn waiting(&self) -> u64 {
        self.pipelines.stats().waiting
    }

    pub(crate) fn counts(&self) -> (u64, u64) {
        let s = self.pipelines.stats();
        (s.made, s.waiting)
    }

    pub(crate) fn line(&self) -> String {
        let (c, s) = (&self.counts, self.pipelines.stats());
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "pipelines: {} objects of the engine's ({} not understood), {} made in {:.0} ms of threads (longest {:.0} ms), {} of them from disk in {:.0} ms, {} gone again ({} \
             may stay), {} waiting, {} failed; \
             {} draws left out until theirs is there, {} for good; waited {} ms; {} root signatures; {}; {} drawn with so far, in all runs; {}",
            n(&c.objects),
            n(&c.unknown),
            s.made,
            s.milliseconds,
            s.longest_milliseconds,
            s.from_disk,
            s.from_disk_milliseconds,
            s.gone,
            self.pipelines.most(),
            s.waiting,
            s.failed,
            n(&c.late),
            n(&c.without),
            n(&c.waited_us) / 1000,
            s.signatures,
            self.pipelines.kept(),
            self.drawn.as_ref().map_or(0, Drawn::len),
            super::meshtrim::line()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::bindings::tests::{COMPUTE, Data};
    use crate::render::pack::tests::pack;

    #[test]
    fn stalled_pipeline_blocks_only_once_then_skips_non_blocking() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        const HASH: u64 = 0x1111_2222_3333_4444;
        let pk = Arc::new(pack("stall_once", &[(HASH, 3, 0, Data::of(COMPUTE).written(), b"not-a-dxil".to_vec())]));
        // Zero worker threads -> the pipeline stays queued forever, simulating a stalled driver compile.
        let pipelines = Arc::new(Pipelines::new(&gpu.device, pk, 0).expect("pipelines"));
        let mut words = vec![1u8, 5];
        words.extend(HASH.to_le_bytes());
        words.push(0);
        let words: Arc<[u8]> = words.into();
        let w = words.clone();
        let programs = Programs::new(pipelines, Box::new(move |_| Some(w.clone())), Duration::from_millis(80));
        let prog = programs.of(0x1000).expect("program");

        // Frame 1: blocks once for ~80 ms, then marks timed out.
        let t0 = Instant::now();
        assert!(programs.ready(&prog, false).is_none());
        let first = t0.elapsed();
        assert!(first >= Duration::from_millis(60), "expected initial wait, got {first:?}");

        // Frames 2..10: must skip immediately (< 20 ms total), never re-blocking 80 ms per frame!
        let t1 = Instant::now();
        for _ in 0..10 {
            assert!(programs.ready(&prog, false).is_none());
        }
        let repeat = t1.elapsed();
        assert!(repeat < Duration::from_millis(20), "subsequent frames re-blocked for {repeat:?}");
        assert_eq!(programs.counts.late.load(Relaxed), 11);
    }

    #[test]
    fn amd_graphics_compile_budget_prevents_multi_second_frame_freeze() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        use crate::render::bindings::tests::{PIXEL, VERTEX};
        let mut entries = Vec::new();
        for i in 0..20u64 {
            entries.push((0x100 + i, 1, 0, Data::of(VERTEX).written(), b"vs".to_vec()));
            entries.push((0x200 + i, 2, 0, Data::of(PIXEL).written(), b"ps".to_vec()));
        }
        let pk = Arc::new(pack("gfx_budget", &entries));
        let pipelines = Arc::new(Pipelines::new(&gpu.device, pk, 0).expect("pipelines"));
        let mut words_list: Vec<Arc<[u8]>> = Vec::new();
        for i in 0..20u64 {
            let mut w = vec![2u8, 0];
            w.extend((0x100 + i).to_le_bytes());
            w.push(1);
            w.extend((0x200 + i).to_le_bytes());
            w.push(0);
            words_list.push(w.into());
        }
        let wl = words_list.clone();
        let mut programs = Programs::new(pipelines, Box::new(move |obj| wl.get(obj - 1).cloned()), Duration::from_secs(5));
        programs.force_gfx_budget = true;
        programs.gfx_budget_us = 6_000; // 6 ms total frame budget across all threads

        let progs: Vec<_> = (1..=20).map(|i| programs.of(i).expect("gfx program")).collect();
        let t0 = Instant::now();
        for p in &progs {
            assert!(programs.ready(p, false).is_none());
        }
        let elapsed = t0.elapsed();
        // 20 cold graphics PSOs with 5 s timeout would block 100 s unbudgeted; upfront-reserved 6 ms cap stays < 60 ms.
        assert!(elapsed < Duration::from_millis(60), "20 cold gfx draws froze frame for {elapsed:?}");
        assert_eq!(programs.counts.late.load(Relaxed), 20);
        // Upfront reservation never oversubscribes the budget across concurrent calls.
        assert!(programs.reserve_gfx_wait(3_000) == 0);
        programs.refund_gfx_wait(2_000);
        assert_eq!(programs.reserve_gfx_wait(3_000), 2_000);
        assert_eq!(programs.reserve_gfx_wait(1_000), 0);
    }

    #[test]
    fn amd_compute_compile_budget_prevents_2fps_stall_in_live_gameplay() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let mut entries = Vec::new();
        for i in 0..12u64 {
            entries.push((0x400 + i, 3, 0, Data::of(COMPUTE).written(), b"cs".to_vec()));
        }
        let pk = Arc::new(pack("cs_budget", &entries));
        let pipelines = Arc::new(Pipelines::new(&gpu.device, pk, 0).expect("pipelines"));
        let mut words_list: Vec<Arc<[u8]>> = Vec::new();
        for i in 0..12u64 {
            let mut w = vec![1u8, 5];
            w.extend((0x400 + i).to_le_bytes());
            w.push(0);
            words_list.push(w.into());
        }
        let wl = words_list.clone();
        let mut programs = Programs::new(pipelines, Box::new(move |obj| wl.get(obj - 1).cloned()), Duration::from_secs(5));
        programs.force_compute_budget = true;
        programs.compute_budget_us = 8_000;

        let progs: Vec<_> = (1..=12).map(|i| programs.of(i).expect("cs program")).collect();
        let t0 = Instant::now();
        for p in &progs {
            assert!(programs.ready(p, false).is_none());
        }
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(80), "12 cold compute PSOs froze frame for {elapsed:?}");
        assert_eq!(programs.counts.late.load(Relaxed), 12);
    }
}
