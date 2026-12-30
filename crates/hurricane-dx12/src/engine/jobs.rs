//! The engine's workers look a moment longer for the next job before they go to sleep.
//!
//! The engine cuts the work of a frame into thousands of small jobs (5,500 in the city, of 20 microseconds each), which the thirteen workers of its
//! two pools take out of queues. A worker that finds none goes to sleep at once, at an event of the system's, and whoever has a job for a pool wakes
//! as many as its jobs can keep busy, less those that are awake. On the console sleeping and waking are cheap. On a PC both together cost as much as
//! such a job or more, and half of it is paid by the thread that has the job, which is often the one a frame waits for.
//!
//! So a worker looks on for a moment ([`Look`]) before it sleeps. It counts as awake meanwhile, so nobody wakes another one for what it will find.
//! What follows is the engine's own again: it says that it sleeps, looks once more, and sleeps.
//!
//! `LARP_PC_JOB_LOOK=<microseconds>[x<workers>]` says for how long, and how many of them at the same time; `0` leaves it as the engine has it. Several
//! of these with commas between them take turns of [`TURN`] each, so that one run tells them apart. The log says what each of them did.
use std::arch::x86_64::{_mm_pause, _rdtsc};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A call in the engine's code, and the function it is to.
struct Call {
    at: usize,
    is: [u8; 5],
    to: usize,
}

/// A worker asks its pool for a job.
const ASKS: Call = Call { at: 0x0221_C25C, is: [0xE8, 0x8F, 0x17, 0xB8, 0x02], to: 0x04D9_D9F0 };
/// It sleeps at its event.
const SLEEPS: Call = Call { at: 0x0221_C3BD, is: [0xE8, 0x0E, 0xC1, 0xF5, 0xFD], to: 0x0017_84D0 };
/// A pool wakes one of its workers.
const WAKES: Call = Call { at: 0x04DA_42B1, is: [0xE8, 0x7A, 0x16, 0x26, 0xFB], to: 0x0000_5930 };

/// The two pools that have more than one worker. They stand one behind the other, and each takes from the other when it has nothing itself.
const POOLS: usize = 0x071B_FD00;

/// The engine's functions behind those calls.
static TAKE: AtomicUsize = AtomicUsize::new(0);
static SLEEP: AtomicUsize = AtomicUsize::new(0);
static WAKE: AtomicUsize = AtomicUsize::new(0);

type Take = unsafe extern "system" fn(*const Pool) -> usize;

/// A pool of the engine's workers.
#[repr(C)]
struct Pool {
    _workers: usize,
    queues: *const Queue,
    _number: u32,
    count: u32,
    /// The last queue's number, which is also the one it takes from first.
    last: i32,
    /// What is not done yet, in sixteenths of what keeps a worker busy.
    _left: AtomicU32,
    /// Nought when the engine ends.
    runs: AtomicU32,
    _4: u32,
    /// Whose workers it wakes, too, when there is more than its own can do.
    _helped_by: *const Pool,
    /// Where its workers look when it has nothing.
    second: *const Pool,
    _8: usize,
}
const _: () = assert!(size_of::<Pool>() == 0x40);

/// One of its queues, a ring of 2,048 places.
#[repr(C)]
struct Queue {
    put: AtomicU32,
    taken: AtomicU32,
    _places: [AtomicU32; 0x1800],
}
const _: () = assert!(size_of::<Queue>() == 0x6008);

impl Pool {
    fn queues(&self) -> &[Queue] {
        if self.queues.is_null() || self.last < 0 {
            return &[];
        }
        // SAFETY: the engine makes them with the pool, and they stay.
        unsafe { std::slice::from_raw_parts(self.queues, self.last as usize + 1) }
    }

    /// (Only a look: the lines are everybody's until somebody puts something in.)
    fn has_some(&self) -> bool {
        self.queues().iter().any(|q| q.put.load(Relaxed) != q.taken.load(Relaxed))
    }
}

/// How long a worker looks on, and how many may at the same time.
///
/// Uses a phase-aware two-tier look-ahead:
/// - While `title-main` is actively running, up to `hot_at_once` workers spin `hot_micros` and
///   surplus workers fall back to `micros` so `title-main` keeps uncontended P-core boost.
/// - While `title-main` is blocked in a `TaskGraph` join or `desc_wait` (`joinwake::main_waiting`),
///   the hot pool widens to `join_hot_at_once` (up to 1 worker per physical P-core) at
///   `join_hot_micros` (`join_spill_micros` for spill) to catch sub-wave gaps in `< 1 us` instead
///   of taking 50+ us kernel sleep/wake round-trips, yielding immediately once the join completes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    micros: u32,
    at_once: u32,
    hot_micros: u32,
    hot_at_once: u32,
    join_hot_micros: u32,
    join_hot_at_once: u32,
    join_spill_micros: u32,
}

impl Look {
    const fn flat(micros: u32, at_once: u32) -> Self {
        Self {
            micros,
            at_once,
            hot_micros: 0,
            hot_at_once: 0,
            join_hot_micros: 0,
            join_hot_at_once: 0,
            join_spill_micros: 0,
        }
    }
}

#[cfg(test)]
const USUAL: Look = Look {
    micros: 0,
    at_once: ALL,
    hot_micros: 12,
    hot_at_once: 2,
    join_hot_micros: 20,
    join_hot_at_once: 3,
    join_spill_micros: 4,
};
const ALL: u32 = 64;

/// Caps active P-core spin-waiters while `title-main` and `RECORDS` are running so idle
/// simulation workers yield SMT execution slots instead of preempting subrender recording.
fn default_hot_workers(p_phys_cores: usize) -> u32 {
    (p_phys_cores / 4).clamp(2, 3) as u32
}

/// Caps long spin-slots during `TaskGraph` joins so spinning workers do not steal P-core
/// bandwidth from in-flight simulation jobs or the boosted critical-path `RECORDS` producers.
fn default_join_hot_workers(p_phys_cores: usize) -> u32 {
    (p_phys_cores / 2).clamp(2, 3) as u32
}

fn default_look() -> Look {
    let p_cores = larp_core::topology::host_topology()
        .map(|t| if t.p_phys_cores > 0 { t.p_phys_cores } else { t.total_phys_cores })
        .unwrap_or(8);
    Look {
        micros: 0,
        at_once: ALL,
        hot_micros: 12,
        hot_at_once: default_hot_workers(p_cores),
        join_hot_micros: 20,
        join_hot_at_once: default_join_hot_workers(p_cores),
        join_spill_micros: 4,
    }
}

/// So many of them can take turns, and each has so long.
const MOST: usize = 4;
const TURN: Duration = Duration::from_secs(10);
/// Until the world is drawn, what is counted goes here.
const LOADING: usize = MOST;

/// As written in the variable.
fn looks(text: &str) -> Option<Vec<Look>> {
    let one = |text: &str| {
        let (micros, at_once) = text.trim().split_once('x').map_or((text.trim(), None), |(m, n)| (m, Some(n)));
        Some(Look::flat(micros.parse().ok().filter(|&m| m <= 1000)?, at_once.map_or(Some(ALL), |n| n.parse().ok())?))
    };
    text.split(',').map(one).collect::<Option<Vec<_>>>().filter(|all| all.len() <= MOST)
}

/// What a thread counts of its own.
#[derive(Clone, Copy)]
enum What {
    /// Jobs found while looking on, looks that found none, and how long both took (in ticks of the processor's clock, as all times here).
    Found,
    Nothing,
    Looked,
    /// Times asleep, and how long it took from the call that ended it until the worker was there.
    Slept,
    Late,
    /// Workers woken, and how long that held the caller up.
    Woke,
    Waking,
}
const WHATS: usize = What::Waking as usize + 1;

/// Every thread has one of these, by turn: a count they shared would cost them more than what it counts.
#[repr(align(128))]
#[derive(Default)]
struct Counts([[AtomicU64; WHATS]; MOST + 1]);

static COUNTS: Mutex<Vec<&'static Counts>> = Mutex::new(Vec::new());
thread_local! {
    static MINE: &'static Counts = {
        let mine: &'static Counts = Box::leak(Box::default());
        COUNTS.lock().unwrap_or_else(PoisonError::into_inner).push(mine);
        mine
    };
}

impl Counts {
    /// (Nobody else writes here.)
    fn add(&self, turn: usize, what: What, n: u64) {
        let count = &self.0[turn][what as usize];
        count.store(count.load(Relaxed) + n, Relaxed);
    }
}

/// How long the frames of a turn took: how many there were for each tenth of a millisecond.
struct Frames {
    took: [AtomicU32; 2048],
    micros: AtomicU64,
    jobs: AtomicU64,
}

impl Frames {
    const fn new() -> Frames {
        Frames { took: [const { AtomicU32::new(0) }; 2048], micros: AtomicU64::new(0), jobs: AtomicU64::new(0) }
    }

    fn one(&self, took: Duration) {
        let micros = took.as_micros() as u64;
        self.took[(micros / 100).min(2047) as usize].fetch_add(1, Relaxed);
        self.micros.fetch_add(micros, Relaxed);
    }

    fn count(&self) -> u64 {
        self.took.iter().map(|n| u64::from(n.load(Relaxed))).sum()
    }

    /// So many of a thousand frames took no longer (milliseconds).
    fn no_longer(&self, of_thousand: u64) -> f32 {
        let wanted = (self.count() * of_thousand).div_ceil(1000);
        let mut seen = 0;
        let at = self.took.iter().position(|n| {
            seen += u64::from(n.load(Relaxed));
            seen >= wanted
        });
        at.map_or(0.0, |at| at as f32 / 10.0)
    }
}

static FRAMES: [Frames; MOST + 1] = [const { Frames::new() }; MOST + 1];

struct State {
    looks: Vec<Look>,
    /// Of the processor's clock, in a microsecond.
    ticks: u64,
    base: usize,
    /// Whose turn it is.
    now: AtomicUsize,
    /// Since when, and what had been taken out of each queue then.
    since: Mutex<(Instant, Vec<u32>)>,
    /// How many look on just now.
    looking: Alone,
    /// How many E-core overflow workers look on just now (isolated from Pool 0).
    ecore_looking: Alone,
    /// How many hold a longer hot-tier look-ahead slot just now.
    hot_looking: Alone,
}

/// (On a line of its own: all of the workers write it.)
#[repr(align(128))]
struct Alone(AtomicU32);

static STATE: OnceLock<State> = OnceLock::new();

static EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_SHOWN: AtomicU64 = AtomicU64::new(0);

fn now_millis() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Whether the world is being drawn, as opposed to loaded: the last frame was a moment ago.
pub(super) fn plays() -> bool {
    let last = LAST_SHOWN.load(Relaxed);
    last != 0 && now_millis().saturating_sub(last) < 2_000
}

fn ticks() -> u64 {
    // SAFETY: every processor of this kind has it.
    unsafe { _rdtsc() }
}

impl State {
    fn new(base: usize, looks: Vec<Look>) -> State {
        let (at, from) = (Instant::now(), ticks());
        while at.elapsed() < Duration::from_millis(2) {
            std::hint::spin_loop();
        }
        let ticks = (ticks() - from) as f64 / (at.elapsed().as_secs_f64() * 1e6);
        State {
            looks,
            ticks: ticks.max(1.0) as u64,
            base,
            now: AtomicUsize::new(LOADING),
            since: Mutex::new((at, Vec::new())),
            looking: Alone(AtomicU32::new(0)),
            ecore_looking: Alone(AtomicU32::new(0)),
            hot_looking: Alone(AtomicU32::new(0)),
        }
    }

    fn look(&self, turn: usize) -> Look {
        self.looks[if turn == LOADING { 0 } else { turn }]
    }

    /// What has been taken out of each queue of the two pools so far.
    fn taken(&self) -> Vec<u32> {
        if self.base == 0 {
            return Vec::new();
        }
        // SAFETY: the engine's own two pools (all noughts until it makes them).
        let pools = unsafe { std::slice::from_raw_parts((self.base + POOLS) as *const Pool, 2) };
        pools.iter().flat_map(|p| p.queues()).map(|q| q.taken.load(Relaxed)).collect()
    }

    /// Puts the jobs since the last time down to the turn that is on.
    fn settle(&self, since: &mut (Instant, Vec<u32>)) {
        let now = self.taken();
        if now.len() == since.1.len() {
            let jobs: u64 = now.iter().zip(&since.1).map(|(now, then)| u64::from(now.wrapping_sub(*then))).sum();
            FRAMES[self.now.load(Relaxed)].jobs.fetch_add(jobs, Relaxed);
        }
        since.1 = now;
    }

    /// A frame of the world's was shown.
    fn frame(&self, took: Duration) {
        let turn = self.now.load(Relaxed);
        if turn != LOADING {
            FRAMES[turn].one(took);
            if self.looks.len() == 1 {
                return;
            }
        }
        let mut since = self.since.lock().unwrap_or_else(PoisonError::into_inner);
        if turn == LOADING || since.0.elapsed() >= TURN {
            self.settle(&mut since);
            since.0 = Instant::now();
            self.now.store(if turn == LOADING { 0 } else { (turn + 1) % self.looks.len() }, Relaxed);
        }
    }

    fn line(&self, turn: usize, counts: &[&'static Counts]) -> Option<String> {
        let (look, f) = (self.look(turn), &FRAMES[turn]);
        let frames = f.count().max(u64::from(turn == LOADING));
        let of = |what: What| counts.iter().map(|c| c.0[turn][what as usize].load(Relaxed)).sum::<u64>();
        let each = |n: u64| n as f64 / frames as f64;
        let micros = |all: u64, n: u64| all as f64 / self.ticks as f64 / n.max(1) as f64;
        (frames > 0 && of(What::Slept) + of(What::Found) > 0).then(|| {
            let desc = if look.join_hot_at_once > 0 && look.join_hot_micros > look.join_spill_micros {
                format!(
                    "{}x{}/{}x{}us+spill {}/{}us",
                    look.hot_at_once, look.hot_micros, look.join_hot_at_once, look.join_hot_micros, look.micros, look.join_spill_micros
                )
            } else if look.hot_at_once > 0 && look.hot_micros > look.micros {
                format!("{}x{}us+spill {}us", look.hot_at_once, look.hot_micros, look.micros)
            } else if look.at_once >= ALL {
                format!("all look on for {} us", look.micros)
            } else {
                format!("{} look on for {} us", look.at_once, look.micros)
            };
            format!(
                "jobs: {desc}: {}each with {:.0} jobs; {:.0} found so, {:.0} looks for nothing, {:.2} ms of looking; {:.0} times asleep, up {:.1} us after \
                 the call; {:.0} calls of {:.1} us, {:.2} ms",
                if turn == LOADING {
                    "until the world was there, all of it as one frame, ".to_string()
                } else {
                    let (half, most, nearly) = (f.no_longer(500), f.no_longer(990), f.no_longer(999));
                    format!("{frames} frames of {:.2} ms, half within {half:.1}, 99 of 100 within {most:.1}, 999 of 1000 within {nearly:.1}, ", f.micros.load(Relaxed) as f64 / 1000.0 / frames as f64)
                },
                each(f.jobs.load(Relaxed)),
                each(of(What::Found)),
                each(of(What::Nothing)),
                micros(of(What::Looked), 1000 * frames),
                each(of(What::Slept)),
                micros(of(What::Late), of(What::Slept)),
                each(of(What::Woke)),
                micros(of(What::Waking), of(What::Woke)),
                micros(of(What::Waking), 1000 * frames),
            )
        })
    }
}

/// A frame of the world's was shown, so long after the one before it.
pub(crate) fn frame(took: Duration) {
    LAST_SHOWN.store(now_millis(), Relaxed);
    if let Some(state) = STATE.get() {
        state.frame(took);
        maybe_report_profiles(state);
    }
}

/// Retail SysDependency worker callback site (`mov rcx, rbx; call qword ptr [rbx]`).
const JOB_DISPATCH_SITE: usize = 0x0221_C297;
const JOB_DISPATCH_BYTES: [u8; 5] = [0x48, 0x89, 0xD9, 0xFF, 0x13];
const JOB_PROF_SLOTS: usize = 2048;
const PROF_WINDOW_FRAMES: u64 = 300;

struct JobProfSlot {
    key: AtomicU64,
    ticks: AtomicU64,
    max_ticks: AtomicU64,
    calls: AtomicU64,
}

impl JobProfSlot {
    const fn new() -> Self {
        Self {
            key: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            max_ticks: AtomicU64::new(0),
            calls: AtomicU64::new(0),
        }
    }
}

/// Per-worker table written solely by its owning worker thread (plain loads/stores, zero LOCK ops)
/// and sampled every 300 frames by the present thread.
#[repr(align(128))]
struct JobProf {
    slots: [JobProfSlot; JOB_PROF_SLOTS],
}

impl JobProf {
    fn new() -> Self {
        Self { slots: std::array::from_fn(|_| JobProfSlot::new()) }
    }

    #[inline]
    fn record(&self, rva: u64, dt: u64) {
        let key = rva.max(1);
        let start = ((key >> 4) ^ (key >> 11)) as usize & (JOB_PROF_SLOTS - 1);
        for probe in 0..JOB_PROF_SLOTS {
            let slot = &self.slots[(start + probe) & (JOB_PROF_SLOTS - 1)];
            let cur = slot.key.load(Relaxed);
            if cur == key {
                slot.ticks.store(slot.ticks.load(Relaxed).wrapping_add(dt), Relaxed);
                slot.calls.store(slot.calls.load(Relaxed).wrapping_add(1), Relaxed);
                if dt > slot.max_ticks.load(Relaxed) {
                    slot.max_ticks.store(dt, Relaxed);
                }
                return;
            }
            if cur == 0 {
                slot.key.store(key, Release);
                slot.ticks.store(dt, Relaxed);
                slot.calls.store(1, Relaxed);
                slot.max_ticks.store(dt, Relaxed);
                return;
            }
        }
    }
}

static JOB_BASE: AtomicUsize = AtomicUsize::new(0);
static JOB_PROFS: Mutex<Vec<&'static JobProf>> = Mutex::new(Vec::new());
static PROF_PREV: OnceLock<Mutex<std::collections::HashMap<u64, (u64, u64)>>> = OnceLock::new();
static PROF_FRAMES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static MY_JOB_PROF: &'static JobProf = {
        let mine: &'static JobProf = Box::leak(Box::new(JobProf::new()));
        JOB_PROFS.lock().unwrap_or_else(PoisonError::into_inner).push(mine);
        mine
    };
}

fn job_dispatch_stub(target: usize) -> [u8; 15] {
    let mut stub = [0u8; 15];
    // mov rcx, rbx
    stub[0..3].copy_from_slice(&[0x48, 0x89, 0xD9]);
    // mov rax, imm64
    stub[3..5].copy_from_slice(&[0x48, 0xB8]);
    stub[5..13].copy_from_slice(&(target as u64).to_le_bytes());
    // jmp rax
    stub[13..15].copy_from_slice(&[0xFF, 0xE0]);
    stub
}

fn resolve_profile_rva(base: usize, job: *const usize, fptr: usize) -> u64 {
    let rva = if base != 0 && fptr >= base { (fptr - base) as u64 } else { fptr as u64 };
    let ok = |p: usize| (0x10000..0x0000_7FFF_FFFF_0000).contains(&p) && (p & 7) == 0;
    let in_title = |p: usize| base != 0 && p >= base && p.wrapping_sub(base) < 0x0600_0000;
    // Unwrap generic SysDependency task trampolines before executing the callback so `jobs top`
    // identifies the actual inner game subsystem functions instead of wrappers:
    // - `0x4eaa040` -> calls `0x63cd0(rcx = job - 0x68)` which calls `[rbx + 0x50] = [job - 0x18]`.
    // - `0x2570310` -> calls `[rsi + 0x30]` with `rcx = (rsi + 0xf) & !0xf`; if that target is
    //   `0x5129810` (`mov rax, [rcx + 8]; jmp rax`), unwrap one level further to `[rcx + 8]`.
    // - `0x256fa70` -> calls `[rsi + 0xb0]`.
    if rva == 0x04EA_A040 {
        let slot = job.addr().wrapping_sub(0x18);
        if ok(slot) {
            // SAFETY: `0x4eaa040` unconditionally indexes `[job - 0x68 + 0x50]` (`[job - 0x18]`).
            let inner = unsafe { *(slot as *const usize) };
            if in_title(inner) {
                return (inner - base) as u64;
            }
        }
        return rva;
    }
    if rva == 0x0512_9810 {
        let slot = job.addr().wrapping_add(8);
        if ok(slot) {
            let inner = unsafe { *(slot as *const usize) };
            if in_title(inner) {
                return (inner - base) as u64;
            }
        }
        return rva;
    }
    let inner_off: usize = match rva {
        0x0257_0310 => 0x30,
        0x0256_FA70 => 0xB0,
        _ => return rva,
    };
    // SAFETY: `job` is live before callback execution; user-space alignment checked before deref.
    let rsi = unsafe { *job.byte_add(0x18) };
    if ok(rsi) {
        let inner = unsafe { *((rsi + inner_off) as *const usize) };
        if in_title(inner) {
            let inner_rva = (inner - base) as u64;
            if rva == 0x0257_0310 && inner_rva == 0x0512_9810 {
                let aligned = (rsi + 0x0F) & !0x0F;
                if ok(aligned) {
                    let leaf = unsafe { *((aligned + 8) as *const usize) };
                    if in_title(leaf) {
                        return (leaf - base) as u64;
                    }
                }
            }
            return inner_rva;
        }
    }
    rva
}

extern "system" fn run_job_profiled(job: *const usize) -> u8 {
    // SAFETY: `job` is a live SysDependency job node whose first qword is the callback function pointer.
    let fptr = unsafe { *job };
    let base = JOB_BASE.load(Relaxed);
    let rva = resolve_profile_rva(base, job, fptr);
    let cb: unsafe extern "system" fn(*const usize) -> u8 = unsafe { std::mem::transmute(fptr) };
    let t0 = ticks();
    // SAFETY: invokes the exact engine job callback with its original `rcx = job` argument.
    let ret = unsafe { cb(job) };
    let dt = ticks().saturating_sub(t0);
    let _ = MY_JOB_PROF.try_with(|p| p.record(rva, dt));
    ret
}

fn format_job_profile(
    profs: &[&JobProf],
    prev: &mut std::collections::HashMap<u64, (u64, u64)>,
    frames: u64,
    ticks_per_ms: f64,
) -> Option<String> {
    let mut cur: std::collections::HashMap<u64, (u64, u64, u64)> = std::collections::HashMap::new();
    for p in profs {
        for slot in &p.slots {
            let key = slot.key.load(Acquire);
            if key == 0 {
                continue;
            }
            let t = slot.ticks.load(Relaxed);
            let c = slot.calls.load(Relaxed);
            let m = slot.max_ticks.swap(0, Relaxed);
            let e = cur.entry(key).or_insert((0, 0, 0));
            e.0 = e.0.wrapping_add(t);
            e.1 = e.1.wrapping_add(c);
            e.2 = e.2.max(m);
        }
    }
    let mut deltas: Vec<(u64, u64, u64, u64)> = Vec::new();
    let mut sum_ticks = 0u64;
    for (key, (t, c, m)) in cur {
        let (pt, pc) = prev.insert(key, (t, c)).unwrap_or((0, 0));
        let dt = t.wrapping_sub(pt);
        let dc = c.wrapping_sub(pc);
        if dc != 0 {
            sum_ticks = sum_ticks.saturating_add(dt);
            deltas.push((dt, m, dc, key));
        }
    }
    if deltas.is_empty() {
        return None;
    }
    let nf = frames.max(1) as f64;
    let tpms = ticks_per_ms.max(1.0);
    let total_cpu_ms = (sum_ticks as f64 / tpms) / nf;
    deltas.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let by_total: Vec<String> = deltas
        .iter()
        .take(6)
        .map(|&(dt, mx, dc, k)| {
            format!(
                "0x{k:x}:{:.2}ms/fr(max={:.2}ms,{:.1}/fr)",
                (dt as f64 / tpms) / nf,
                mx as f64 / tpms,
                dc as f64 / nf
            )
        })
        .collect();
    deltas.sort_unstable_by(|a, b| b.1.cmp(&a.1));
    let stragglers: Vec<String> = deltas
        .iter()
        .take(4)
        .map(|&(dt, mx, dc, k)| {
            format!(
                "0x{k:x}:max={:.2}ms(avg={:.2}ms,{:.1}/fr)",
                mx as f64 / tpms,
                (dt as f64 / tpms) / dc.max(1) as f64,
                dc as f64 / nf
            )
        })
        .collect();
    Some(format!(
        "jobs top ({frames}fr): cpu={total_cpu_ms:.2}ms/fr | total=[{}] | stragglers=[{}]",
        by_total.join(", "),
        stragglers.join(", ")
    ))
}

fn maybe_report_profiles(state: &State) {
    let n = PROF_FRAMES.fetch_add(1, Relaxed) + 1;
    if n % PROF_WINDOW_FRAMES != 0 {
        return;
    }
    let tpms = (state.ticks.max(1) as f64) * 1000.0;
    let profs = JOB_PROFS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut prev = PROF_PREV.get_or_init(|| Mutex::new(std::collections::HashMap::new())).lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(line) = format_job_profile(&profs, &mut prev, PROF_WINDOW_FRAMES, tpms) {
        tracing::info!("{line}");
    }
    drop(prev);
    drop(profs);
    for line in super::spins::drain_hot_locks(PROF_WINDOW_FRAMES, tpms) {
        tracing::info!("{line}");
    }
}

/// What the workers did, for the log.
pub(crate) fn lines() -> Vec<String> {
    let Some(state) = STATE.get() else { return Vec::new() };
    state.settle(&mut state.since.lock().unwrap_or_else(PoisonError::into_inner));
    let counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    (0..state.looks.len()).chain([LOADING]).filter_map(|turn| state.line(turn, &counts)).collect()
}

thread_local! {
    /// `0` = uninitialized, `1` = Pool 0 worker (fast cores), `2` = Pool 1 worker (widened/uniform),
    /// `3` = Pool 1 worker (strictly E-core caged via `LARP_JOB_CORES=ecore`).
    static WORKER_TIER: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    /// Whether this worker thread is currently elevated to `THREAD_PRIORITY_ABOVE_NORMAL` by
    /// `split::works_should_boost` (avoids redundant `SetThreadPriority` syscalls in steady state).
    static WORKER_BOOSTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
fn worker_pool_tier(state: &State, pool: *const Pool) -> u8 {
    let tier = WORKER_TIER.with(std::cell::Cell::get);
    if tier != 0 {
        return tier;
    }
    let is_pool1 = state.base != 0 && (pool as usize) == state.base + POOLS + size_of::<Pool>();
    let tier = if is_pool1 {
        if super::placement::pin_overflow_pool() { 3 } else { 2 }
    } else {
        1
    };
    WORKER_TIER.with(|t| t.set(tier));
    tier
}

#[inline]
fn sync_worker_balance_priority(tier: u8) {
    if tier == 3 {
        return;
    }
    let want = super::split::works_should_boost(tier == 2);
    if want == WORKER_BOOSTED.with(std::cell::Cell::get) {
        return;
    }
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let target = if want {
        super::placement::at_most(THREAD_PRIORITY_ABOVE_NORMAL)
    } else {
        THREAD_PRIORITY_NORMAL
    };
    // SAFETY: Win32 pseudo-handle for the calling worker thread.
    if unsafe { SetThreadPriority(GetCurrentThread(), target) } != 0 {
        WORKER_BOOSTED.with(|b| b.set(want));
    }
}

/// In place of the engine's function where a worker asks its own pool.
unsafe extern "system" fn next(pool: *const Pool) -> usize {
    // SAFETY: the function this stands in for, and the pool it was called with.
    let (take, pool_ref) = unsafe { (std::mem::transmute::<usize, Take>(TAKE.load(Relaxed)), &*pool) };
    let tier = if let Some(state) = STATE.get() && pool_ref.count > 1 {
        let t = worker_pool_tier(state, pool);
        sync_worker_balance_priority(t);
        t
    } else {
        0
    };
    // SAFETY: as above.
    let job = unsafe { take(pool_ref) };
    match STATE.get() {
        // (A pool with one worker has work now and then: that one sleeps.)
        Some(state) if job == 0 && pool_ref.count > 1 => {
            let turn = state.now.load(Relaxed);
            let ecore = tier == 3;
            let look = if ecore {
                Look::flat(8, 2)
            } else {
                state.look(turn)
            };
            // SAFETY: as above.
            MINE.with(|mine| unsafe { look_on(state, look, pool_ref, ecore, take, |what, n| mine.add(turn, what, n)) })
        }
        _ => job,
    }
}

#[inline]
fn try_claim_hot(counter: &AtomicU32, limit: u32) -> bool {
    let mut cur = counter.load(Relaxed);
    while cur < limit {
        match counter.compare_exchange_weak(cur, cur + 1, Relaxed, Relaxed) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
    false
}

/// There was nothing in `pool`: looks there and in its second one until there is something or the time is over (nought).
///
/// # Safety
/// `take` takes a job out of a pool.
unsafe fn look_on(state: &State, look: Look, pool: &Pool, ecore: bool, take: Take, count: impl Fn(What, u64)) -> usize {
    /// Between two looks: about a tenth of a microsecond, in which the processor is the neighbour's.
    const PAUSES: u32 = 8;
    let waiting = look.join_hot_at_once > 0 && super::joinwake::main_waiting();
    let (hot_limit, hot_us, spill_us) = if waiting {
        (look.join_hot_at_once, look.join_hot_micros, look.join_spill_micros)
    } else {
        (look.hot_at_once, look.hot_micros, look.micros)
    };
    if spill_us == 0 && (hot_us == 0 || hot_limit == 0) {
        return 0;
    }
    let hot = hot_limit > 0 && hot_us > spill_us && try_claim_hot(&state.hot_looking.0, hot_limit);
    let micros = if hot { hot_us } else { spill_us };
    if micros == 0 {
        if hot {
            state.hot_looking.0.fetch_sub(1, Relaxed);
        }
        return 0;
    }
    let fallback_most = u64::from(if hot { look.hot_micros } else { look.micros }) * state.ticks;
    let capped = look.at_once < ALL;
    let cap_counter = if ecore { &state.ecore_looking.0 } else { &state.looking.0 };
    let mut found = 0;
    if !capped || cap_counter.fetch_add(1, Relaxed) < look.at_once {
        // SAFETY: the engine's own, or none.
        let second = unsafe { pool.second.as_ref() };
        let (begun, most) = (ticks(), u64::from(micros) * state.ticks);
        let gone = loop {
            for from in [Some(pool), second].into_iter().flatten() {
                if from.has_some() {
                    // SAFETY: by contract. (Somebody else may have been quicker.)
                    found = unsafe { take(from) };
                    if found != 0 {
                        break;
                    }
                }
            }
            let gone = ticks().saturating_sub(begun);
            if found != 0
                || gone >= most
                || (waiting && gone >= fallback_most && !super::joinwake::main_waiting())
                || pool.runs.load(Relaxed) == 0
            {
                break gone;
            }
            for _ in 0..PAUSES {
                _mm_pause();
            }
        };
        count(if found != 0 { What::Found } else { What::Nothing }, 1);
        count(What::Looked, gone);
    }
    if capped {
        cap_counter.fetch_sub(1, Relaxed);
    }
    if hot {
        state.hot_looking.0.fetch_sub(1, Relaxed);
    }
    found
}

/// When the worker at an event was last woken. (Two events in the same place: a wrong time now and then in a log.)
static WOKEN: [AtomicU64; 1024] = [const { AtomicU64::new(0) }; 1024];

fn woken(event: usize) -> &'static AtomicU64 {
    &WOKEN[(event >> 2) % WOKEN.len()]
}

fn count(all: impl IntoIterator<Item = (What, u64)>) {
    if let Some(state) = STATE.get() {
        let turn = state.now.load(Relaxed);
        MINE.with(|mine| all.into_iter().for_each(|(what, n)| mine.add(turn, what, n)));
    }
}

/// A worker sleeps at `event`, and what it took.
pub(super) fn slept<R>(event: usize, sleep: impl FnOnce() -> R) -> R {
    let answer = sleep();
    let (now, called) = (ticks(), woken(event).swap(0, Relaxed));
    count([(What::Slept, 1), (What::Late, if called == 0 { 0 } else { now.saturating_sub(called) })]);
    answer
}

/// The worker at `event` is woken, and what it took.
pub(super) fn woke<R>(event: usize, wake: impl FnOnce() -> R) -> R {
    let begun = ticks();
    woken(event).store(begun, Relaxed);
    let answer = wake();
    count([(What::Woke, 1), (What::Waking, ticks().saturating_sub(begun))]);
    answer
}

/// The engine's own, and what it took.
unsafe extern "system" fn sleep(event: usize) -> u32 {
    // SAFETY: the function this stands in for, with its argument.
    slept(event, || unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> u32>(SLEEP.load(Relaxed))(event) })
}

/// The engine's own, and what it took.
unsafe extern "system" fn wake(event: usize) -> i32 {
    // SAFETY: the function this stands in for, with its argument.
    woke(event, || unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> i32>(WAKE.load(Relaxed))(event) })
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let asked = std::env::var("LARP_PC_JOB_LOOK").ok();
    let looks = asked.as_deref().and_then(looks).unwrap_or_else(|| {
        if let Some(asked) = &asked {
            tracing::warn!("the engine: LARP_PC_JOB_LOOK={asked} says nothing: microseconds[xworkers], up to {MOST} of them");
        }
        let d = default_look();
        tracing::info!(
            hot_workers = d.hot_at_once,
            hot_us = d.hot_micros,
            spill_us = d.micros,
            join_hot_workers = d.join_hot_at_once,
            join_hot_us = d.join_hot_micros,
            join_spill_us = d.join_spill_micros,
            "the engine: phase-aware two-tier worker look-ahead active (LARP_PC_JOB_LOOK overrides)"
        );
        vec![d]
    });
    tracing::info!("the engine: its workers look on before they sleep: {looks:?}");
    let _ = STATE.set(State::new(base, looks));
    // (Or they sleep at a word of ours, and are woken there: then these two calls are not theirs any more.)
    let at_a_word = super::futex::install(crate::title::BUILD, base);
    if asked.is_some_and(|v| v.trim() == "0") {
        return Ok(());
    }
    for (call, ours, engines) in [(&ASKS, next as *const () as usize, &TAKE), (&SLEEPS, sleep as *const () as usize, &SLEEP), (&WAKES, wake as *const () as usize, &WAKE)] {
        if at_a_word && call.at != ASKS.at {
            continue;
        }
        engines.store(base + call.to, Release);
        // SAFETY: by contract; the bytes are compared, and ours take and give what the engine's do.
        unsafe { larp_loader::call_site(base + call.at, &call.is, ours) }.map_err(|e| format!("the engine: its workers at +{:#x}: {e}", call.at))?;
    }
    let prof_on = match std::env::var("LARP_JOB_PROFILE").ok().as_deref().map(str::trim) {
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") => false,
        Some(v) if matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true") => true,
        _ => crate::engine::frame_diag::wanted(),
    };
    if prof_on {
        JOB_BASE.store(base, Release);
        let stub = job_dispatch_stub(run_job_profiled as *const () as usize);
        // SAFETY: verified 5-byte `mov rcx, rbx; call qword ptr [rbx]` at +0x221c297 before workers start.
        match unsafe { larp_loader::call_stub(base + JOB_DISPATCH_SITE, &JOB_DISPATCH_BYTES, &stub) } {
            Ok(()) => tracing::info!("the engine: SysDependency job callback X-ray active (LARP_JOB_PROFILE=1 / HURRICANE_PERF_XRAY=1)"),
            Err(e) => tracing::warn!("the engine: SysDependency job callback X-ray unavailable: {e}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_go_where_it_says() {
        for call in [ASKS, SLEEPS, WAKES] {
            let away = i32::from_le_bytes(call.is[1..].try_into().unwrap());
            assert_eq!((call.is[0], (call.at + 5).wrapping_add_signed(away as isize)), (0xE8, call.to));
        }
    }

    #[test]
    fn how_long_and_how_many() {
        let look = |micros, at_once| Look::flat(micros, at_once);
        assert_eq!(looks("30"), Some(vec![look(30, ALL)]));
        assert_eq!(looks("50x4, 0,20x13"), Some(vec![look(50, 4), look(0, ALL), look(20, 13)]));
        for not in ["", "x4", "30x", "a", "30,", "1001", "1,2,3,4,5"] {
            assert_eq!(looks(not), None, "{not}");
        }
        assert_eq!([4, 6, 8, 12, 16].map(default_hot_workers), [2, 2, 2, 3, 3]);
        assert_eq!([4, 6, 8, 12, 16].map(default_join_hot_workers), [2, 3, 3, 3, 3]);
    }

    #[test]
    fn job_dispatch_stub_and_profiler_aggregate_stragglers() {
        let stub = job_dispatch_stub(0x1122_3344_5566_7788);
        assert_eq!(&stub[0..5], &[0x48, 0x89, 0xD9, 0x48, 0xB8]);
        assert_eq!(u64::from_le_bytes(stub[5..13].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(&stub[13..15], &[0xFF, 0xE0]);

        let p = JobProf::new();
        p.record(0x0012_3400, 10_000);
        p.record(0x0012_3400, 40_000);
        p.record(0x0099_8800, 90_000);
        let mut prev = std::collections::HashMap::new();
        let line = format_job_profile(&[&p], &mut prev, 10, 1_000.0).unwrap();
        assert!(line.contains("0x998800:9.00ms/fr(max=90.00ms,0.1/fr)"), "{line}");
        assert!(line.contains("0x123400:5.00ms/fr(max=40.00ms,0.2/fr)"), "{line}");
        assert!(line.contains("stragglers=[0x998800:max=90.00ms"), "{line}");
    }

    /// Two pools as the engine has them, each the other's second.
    fn pools(counts: [u32; 2]) -> &'static [Pool; 2] {
        let queues = || -> &'static [Queue] { Vec::leak((0..7).map(|_| Queue { put: AtomicU32::new(0), taken: AtomicU32::new(0), _places: [const { AtomicU32::new(0) }; 0x1800] }).collect()) };
        let all: &'static mut [Pool; 2] = Box::leak(Box::new(counts.map(|count| Pool {
            _workers: 0,
            queues: queues().as_ptr(),
            _number: 0,
            count,
            last: 6,
            _left: AtomicU32::new(0),
            runs: AtomicU32::new(1),
            _4: 0,
            _helped_by: std::ptr::null(),
            second: std::ptr::null(),
            _8: 0,
        })));
        let first = &raw const all[0];
        all[0].second = &raw const all[1];
        all[1].second = first;
        all
    }

    /// As the engine's, but a job is the number of its queue and how many there were before it.
    unsafe extern "system" fn take(pool: *const Pool) -> usize {
        for (number, q) in unsafe { &*pool }.queues().iter().enumerate().rev() {
            let one = q.taken.fetch_update(AcqRel, Acquire, |taken| (taken != q.put.load(Acquire)).then(|| taken + 1));
            if let Ok(before) = one {
                return (number + 1) * 1000 + before as usize;
            }
        }
        0
    }

    fn look_for(state: &State, look: Look, pool: &Pool) -> (usize, [u64; 3]) {
        let counted = [const { std::cell::Cell::new(0) }; 3];
        let job = unsafe { look_on(state, look, pool, false, take, |what, n| counted[what as usize].set(counted[what as usize].get() + n)) };
        (job, counted.map(|n| n.get()))
    }

    #[test]
    fn what_comes_while_it_looks_is_found_in_either_pool() {
        let state = State::new(0, vec![USUAL]);
        let long = Look::flat(2_000_000, 1);
        for from in [0, 1] {
            let pools = pools([8, 5]);
            let (job, counted) = std::thread::scope(|s| {
                let (state, at) = (&state, &raw const pools[0] as usize);
                let looks = s.spawn(move || look_for(state, long, unsafe { &*(at as *const Pool) }));
                while state.looking.0.load(Relaxed) == 0 {
                    std::thread::yield_now();
                }
                // One in the third queue and one in the fifth, which goes first.
                pools[from].queues()[4].put.fetch_add(1, Release);
                looks.join().unwrap()
            });
            assert_eq!((job, counted[What::Found as usize], counted[What::Nothing as usize]), (5000, 1, 0));
            assert!(counted[What::Looked as usize] < u64::from(long.micros) * state.ticks);
            assert_eq!(state.looking.0.load(Relaxed), 0);
        }
    }

    #[test]
    fn it_ends_when_its_time_is_over_or_the_engine_ends() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        let begun = Instant::now();
        let (job, counted) = look_for(&state, Look::flat(3000, 1), &pools[1]);
        assert_eq!((job, counted[0], counted[1]), (0, 0, 1));
        assert!(begun.elapsed() >= Duration::from_micros(2900) && counted[2] >= 3000 * state.ticks);

        pools[1].runs.store(0, Relaxed);
        let begun = Instant::now();
        assert_eq!(look_for(&state, Look::flat(60_000_000, 1), &pools[1]).0, 0);
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn only_so_many_look_on_at_the_same_time() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        pools[0].queues()[2].put.store(1, Relaxed);
        state.looking.0.store(4, Relaxed);
        assert_eq!(look_for(&state, Look::flat(100, 4), &pools[0]), (0, [0; 3]));
        assert_eq!(look_for(&state, Look::flat(0, ALL), &pools[0]), (0, [0; 3]));
        assert_eq!(state.looking.0.load(Relaxed), 4);
        assert_eq!(look_for(&state, Look::flat(100, 5), &pools[0]).0, 3000);
    }

    #[test]
    fn two_tier_hot_slots_cap_long_spin_and_release_cleanly() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        let two_tier = Look {
            micros: 500,
            at_once: ALL,
            hot_micros: 3000,
            hot_at_once: 1,
            join_hot_micros: 6000,
            join_hot_at_once: 2,
            join_spill_micros: 1000,
        };
        super::super::joinwake::set_main_waiting_for_test(false);
        // With hot tier full, caller falls back to short spill window (`500 us`), not `3000 us`.
        state.hot_looking.0.store(1, Relaxed);
        let (_, counted_spill) = look_for(&state, two_tier, &pools[1]);
        assert!(counted_spill[2] < 2500 * state.ticks, "spill ran too long: {}", counted_spill[2]);
        assert_eq!(state.hot_looking.0.load(Relaxed), 1);
        // While main is waiting in a join, hot capacity widens to 2 (`6000 us`), so slot 1 -> 2 succeeds!
        super::super::joinwake::set_main_waiting_for_test(true);
        let (_, counted_join) = look_for(&state, two_tier, &pools[1]);
        assert!(counted_join[2] >= 5000 * state.ticks, "join hot tier ended early: {}", counted_join[2]);
        assert_eq!(state.hot_looking.0.load(Relaxed), 1);
        // Reset main_waiting and test normal hot slot (`3000 us`).
        super::super::joinwake::set_main_waiting_for_test(false);
        state.hot_looking.0.store(0, Relaxed);
        let (_, counted_hot) = look_for(&state, two_tier, &pools[1]);
        assert!(counted_hot[2] >= 2500 * state.ticks, "hot tier ended early: {}", counted_hot[2]);
        assert_eq!(state.hot_looking.0.load(Relaxed), 0);
    }

    #[test]
    fn frames_are_told_apart_by_how_long_they_took() {
        let f = Frames::new();
        (0..980).for_each(|_| f.one(Duration::from_micros(16_640)));
        (0..15).for_each(|_| f.one(Duration::from_micros(25_000)));
        (0..5).for_each(|_| f.one(Duration::from_secs(1)));
        assert_eq!((f.count(), f.no_longer(500), f.no_longer(990), f.no_longer(999)), (1000, 16.6, 25.0, 204.7));
    }

    #[test]
    fn several_take_turns_once_the_world_is_there() {
        let state = State::new(0, vec![USUAL, Look::flat(0, ALL)]);
        assert_eq!((state.now.load(Relaxed), state.look(LOADING)), (LOADING, USUAL));
        state.frame(Duration::from_millis(16));
        assert_eq!(state.now.load(Relaxed), 0);
        state.frame(Duration::from_millis(16));
        assert_eq!(state.now.load(Relaxed), 0);
        for turn in [1, 0, 1] {
            state.since.lock().unwrap().0 = Instant::now() - TURN;
            state.frame(Duration::from_millis(16));
            assert_eq!(state.now.load(Relaxed), turn);
        }
    }
}
