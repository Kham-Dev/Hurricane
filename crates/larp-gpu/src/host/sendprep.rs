//! Split a large immediate title submission at dependency-closed list
//! boundaries so the GPU can run one group while the CPU prepares the next.
//! Each group uses the normal late flight path. The title queue and host
//! submission locks keep the groups ordered across concurrent calls.
//!
//! A cut must keep unknown title writes and setup syncs in the first group.
//! Later preparations must neither change what an earlier preparation
//! reads nor consume writes produced by an earlier group's flight. Duplicate
//! title lists use the original batch so they share their detached recording.
//!
//! `LARP_SEND_AS_PREPARED` defaults to live. Set it to `0` or `off` to disable
//! splitting, or `report` to time proposed cuts in a single submission.
//! `LARP_SEND_AS_PREPARED_PARTS` allows two or three groups. The default three
//! target a quarter, a quarter and a half of the batch's preparation weight.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::object::This;

const OFF: u8 = 0;
const REPORT: u8 = 1;
const LIVE: u8 = 2;

/// A call below this weight (steps and 64 KiB units of bytes) is not split.
const MIN_WEIGHT: u64 = 256;

/// Boundaries looked at and found not closed, at most, in one call.
const MAX_TRIES: usize = 4;

/// Default GPU hardware queue depth at or above which `sendprep` skips
/// splitting a batch into multiple WDDM submissions (`0` = always split).
/// When the GPU already has >= 2 unfinished submissions queued ahead, splitting
/// adds zero latency benefit while multiplying `ExecuteCommandLists`,
/// `copyback::behind`, and `inline_prepend` command-list boundaries.
const MAX_DEPTH_DEFAULT: usize = 2;

/// The switch's value, read once.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = match std::env::var("LARP_SEND_AS_PREPARED").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
            "1" | "on" | "true" | "live" => LIVE,
            "report" => REPORT,
            _ => OFF,
        };
        if m != OFF {
            FIRST_FRAME.store(crate::frame::current(), Relaxed);
            tracing::info!(
                mode = name(m),
                parts = parts(),
                max_depth = max_depth(),
                min_weight = MIN_WEIGHT,
                tls_scratch = true,
                release_fast_sent = !cfg!(feature = "diagnostics"),
                "send as prepared: {}",
                if m == REPORT {
                    "groups planned and timed, behaviour unchanged"
                } else {
                    "each group of a submission goes to the queue once prepared (v53 GPU-depth gated)"
                }
            );
        }
        m
    })
}

fn name(m: u8) -> &'static str {
    match m {
        REPORT => "report",
        LIVE => "1",
        _ => "off",
    }
}

/// `LARP_SEND_AS_PREPARED_PARTS`: the most groups a call is split into.
fn parts() -> usize {
    static PARTS: OnceLock<usize> = OnceLock::new();
    *PARTS.get_or_init(|| {
        std::env::var("LARP_SEND_AS_PREPARED_PARTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(3usize)
            .clamp(2, 3)
    })
}

/// `LARP_SEND_AS_PREPARED_MAX_DEPTH`: skip batch splitting in `LIVE` mode when
/// the target host queue already has this many unfinished GPU flights (`0` = no limit).
fn max_depth() -> usize {
    static DEPTH: OnceLock<usize> = OnceLock::new();
    *DEPTH.get_or_init(|| {
        std::env::var("LARP_SEND_AS_PREPARED_MAX_DEPTH")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(MAX_DEPTH_DEFAULT)
    })
}

#[inline]
fn depth_gate_allows(m: u8, limit: usize, pending: usize) -> bool {
    m != LIVE || limit == 0 || pending < limit
}

// The counters, since the start.
const CALLS: usize = 0;
const SMALL: usize = 1;
const SPLIT: usize = 2;
const GROUPS: usize = 3;
const EARLY: usize = 4;
const ADVANCE_US: usize = 5;
const SUBMITS: usize = 6;
const OUTSIDE_US: usize = 7;
const PLAN_US: usize = 8;
// Cut-offs: a boundary where a cut was due and could not be made, by the
// first reason found (in this order).
const CUT_TWICE: usize = 9;
const CUT_RUN: usize = 10;
const CUT_TITLE_WRITE: usize = 11;
const CUT_READ_REFRESH: usize = 12;
const CUT_READ_FILL: usize = 13;
const CUT_READ_HOST: usize = 14;
const CUT_READ_COPY: usize = 15;
const MISSED: usize = 16;
const LATER_BLOCKED: usize = 17;
const UNMATCHED: usize = 18;
const ORDER_BAD: usize = 19;
const DEP_UNSENT: usize = 20;
const SKIP_DEPTH: usize = 21;
const N: usize = 22;

static TOTAL: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static FIRST_FRAME: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    TOTAL[i].fetch_add(n, Relaxed);
}

/// Says a must-be-zero event, the first few times.
fn said(counter: &str, what: std::fmt::Arguments) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 40 {
        tracing::warn!("send as prepared (LARP_SEND_AS_PREPARED={}): {counter}: {what}", name(mode()));
    }
}

#[cfg(feature = "diagnostics")]
fn reason_name(r: usize) -> &'static str {
    match r {
        CUT_TWICE => "a list named twice",
        CUT_RUN => "a later list may write unknown title memory or order the submission across queues",
        CUT_TITLE_WRITE => "a later preparation writes what an earlier list reads",
        CUT_READ_REFRESH => "a later refresh of another copy over what an earlier list's shaders write",
        CUT_READ_FILL => "a later fill reads what an earlier list writes",
        CUT_READ_HOST => "a later read on the CPU of what an earlier list writes",
        CUT_READ_COPY => "a later title buffer copy touches what an earlier list writes",
        _ => "?",
    }
}

// Read kinds of a list's steps.
const K_REFRESH: u8 = 0;
const K_FILL: u8 = 1;
const K_HOST: u8 = 2;
const K_COPY: u8 = 3;

/// What a title list's host lists do at submission, as the checks need it.
#[cfg_attr(feature = "diagnostics", derive(Clone))]
#[derive(Default)]
struct Summary {
    weight: u64,
    /// A step that may write title memory anywhere.
    run: bool,
    /// What its steps read: (copy for a refresh, else 0; from; to; kind).
    reads: Vec<(usize, usize, usize, u8)>,
    /// What it writes for later preparation to see: shaders' declared
    /// writes, read-backs, card copies (owner, from, to; owner 0 matches
    /// every copy).
    writes: Vec<(usize, usize, usize)>,
    /// Title memory its buffer copies write (from, to).
    title_writes: Vec<(usize, usize)>,
}

impl Summary {
    fn clear(&mut self) {
        self.weight = 0;
        self.run = false;
        self.reads.clear();
        self.writes.clear();
        self.title_writes.clear();
    }

    /// Accumulates one host list into this title list's summary. With `line`
    /// (the flights' writes in the air, joined, and by copy), what planning may
    /// take to the card is counted among the writes: copies that meet the
    /// flights' writes, and the bytes other copies' flights write under a
    /// refresh (a refresh followed by card copies closes them as that copy's
    /// writes).
    fn add_host(&mut self, h: &super::HostList, line: Option<(&[(usize, usize)], &[(usize, usize, usize)])>) {
        use super::Step;
        let d = h.deferred();
        self.weight += 1;
        for step in &d.copies {
            self.weight += 1;
            match step {
                &Step::Copy(dst, src, len, _) => {
                    self.weight += (len >> 16) as u64;
                    self.reads.push((0, src, src + len, K_COPY));
                    self.reads.push((0, dst, dst + len, K_COPY));
                    self.title_writes.push((dst, dst + len));
                    // A copy may move to the card when it meets a flight.
                    self.writes.push((0, dst, dst + len));
                }
                &Step::Fill(_, src, len, _) => {
                    self.weight += (len >> 16) as u64;
                    self.reads.push((0, src, src + len, K_FILL));
                }
                &Step::HostRead(src, len, _) => self.reads.push((0, src, src + len, K_HOST)),
                Step::Refresh(copy, address, len, _) | Step::Exact(copy, address, len, _) => {
                    let (from, to) = (*address, *address + *len);
                    let mine = std::sync::Arc::as_ptr(copy) as usize;
                    self.reads.push((mine, from, to, K_REFRESH));
                    if matches!(step, Step::Refresh(..))
                        && let Some((w, by)) = line
                        && super::touches_other(w, by, mine, from, to)
                    {
                        // This may update a GPU-visible copy during
                        // preparation, ahead of every list in the group.
                        self.title_writes.push((from, to));
                        for &(o, a, b) in by.iter().filter(|&&(o, a, b)| o != mine && a < to && from < b) {
                            self.writes.push((o, a.max(from), b.min(to)));
                        }
                    }
                }
                Step::GpuWrite(copy, address, len) => {
                    self.writes.push((std::sync::Arc::as_ptr(copy) as usize, *address, *address + *len));
                }
                Step::Run(_) => self.run = true,
                Step::Host(_) => {}
            }
        }
        if d.has_heap_views {
            // Bindless heap-buffer refreshes run once per frame on whichever
            // list won `HeapPass`; never split an earlier group ahead of them
            // or Group 0 reads stale bindless data.
            self.run = true;
            static HB_HEAP_VIEWS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !HB_HEAP_VIEWS.load(Relaxed) && !HB_HEAP_VIEWS.swap(true, Relaxed) {
                tracing::info!(
                    "sendprep: holding batch cuts ahead of Who::HeapViews and open_uses active (v52.3)"
                );
            }
        }
        for obj in &d.open_uses {
            if obj.len > 0 {
                self.reads.push((0, obj.start, obj.start.saturating_add(obj.len), K_HOST));
            }
        }
        self.writes.extend(d.writes.iter().map(|&(at, _, len)| (0, at, at.saturating_add(len))));
        for &(_, at, [row, rows, pitch]) in d.backs.iter() {
            if row > 0 && rows > 0 {
                let span = rows.saturating_sub(1).saturating_mul(pitch).saturating_add(row);
                self.writes.push((0, at, at.saturating_add(span)));
            }
        }
    }
}

/// The prefix's writes and reads, joined, for the checks of what follows.
#[derive(Default)]
struct Prefix {
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
    read: Vec<(usize, usize)>,
}

impl Prefix {
    fn clear(&mut self) {
        self.written.clear();
        self.by_copy.clear();
        self.read.clear();
    }

    fn take(&mut self, summaries: &[Summary]) {
        let writes = || summaries.iter().flat_map(|s| s.writes.iter().copied());
        super::join_ranges(&mut self.written, writes().map(|(_, a, b)| (a, b)));
        super::join_copy_ranges(&mut self.by_copy, writes());
        super::join_ranges(
            &mut self.read,
            summaries.iter().flat_map(|s| s.reads.iter().map(|&(_, a, b, _)| (a, b))),
        );
    }
}

/// Whether `copy`'s refresh of `[from, to)` meets a write of another copy
/// (owner 0, a read-back or a card copy of unknown copy, is another to every
/// copy: a copy is never at address 0).
fn meets_other(p: &Prefix, copy: usize, from: usize, to: usize) -> bool {
    super::touches_other(&p.written, &p.by_copy, copy, from, to)
}

/// Why `rest` is not closed against the prefix `p`, if it is not.
fn rest_reason(p: &Prefix, rest: &[Summary]) -> Option<usize> {
    if rest.iter().any(|s| s.run) {
        return Some(CUT_RUN);
    }
    if rest.iter().flat_map(|s| s.title_writes.iter()).any(|&(a, b)| super::touches(&p.read, a, b)) {
        return Some(CUT_TITLE_WRITE);
    }
    if p.written.is_empty() {
        return None;
    }
    for s in rest {
        for &(copy, a, b, kind) in &s.reads {
            let hit = match kind {
                K_REFRESH => meets_other(p, copy, a, b),
                _ => super::touches(&p.written, a, b),
            };
            if hit {
                return Some(match kind {
                    K_REFRESH => CUT_READ_REFRESH,
                    K_FILL => CUT_READ_FILL,
                    K_HOST => CUT_READ_HOST,
                    _ => CUT_READ_COPY,
                });
            }
        }
    }
    None
}

/// The groups of a call: title-list boundaries `[0, .., n]` (at most 4 entries
/// since `parts()` is clamped to `2..=3`), plus per-title-list host counts in
/// `REPORT` mode and summaries in `diagnostics` builds.
struct Plan {
    bounds: [usize; 4],
    bounds_len: usize,
    hosts: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    summaries: Vec<Summary>,
}

impl Plan {
    fn single(n: usize) -> Self {
        Self {
            bounds: [0, n, 0, 0],
            bounds_len: 2,
            hosts: Vec::new(),
            #[cfg(feature = "diagnostics")]
            summaries: Vec::new(),
        }
    }

    #[cfg(test)]
    fn bounds(&self) -> &[usize] {
        &self.bounds[..self.bounds_len]
    }
}

/// Reusable per-thread planning buffers so steady-state `plan()` performs zero
/// heap allocations.
#[derive(Default)]
struct PlanScratch {
    seen: super::FastSet<This>,
    written: Vec<(usize, usize)>,
    by_copy: Vec<(usize, usize, usize)>,
    sums: Vec<Summary>,
    counts: Vec<usize>,
    prefix: Prefix,
    targets: Vec<u64>,
    bounds: Vec<usize>,
}

thread_local! {
    static PLAN_SCRATCH: RefCell<PlanScratch> = RefCell::new(PlanScratch::default());
}

/// Plans the cuts of `lists` (the call's lists that run at once).
fn plan_with_mode(lists: &[This], m: u8) -> Plan {
    let n = lists.len();
    PLAN_SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let scratch = &mut *guard;
        scratch.seen.clear();
        if lists.iter().copied().filter(|list| !list.is_null()).any(|list| !scratch.seen.insert(list)) {
            add(CUT_TWICE, 1);
            return Plan::single(n);
        }
        {
            let line = super::line();
            scratch.written.clear();
            scratch.written.extend_from_slice(&line.written);
            scratch.by_copy.clear();
            scratch.by_copy.extend_from_slice(&line.by_copy);
        }
        if scratch.sums.len() < n {
            scratch.sums.resize_with(n, Summary::default);
        }
        if m == REPORT {
            scratch.counts.clear();
            scratch.counts.reserve(n);
        }
        let line_ref = Some((scratch.written.as_slice(), scratch.by_copy.as_slice()));
        for (i, &list) in lists.iter().enumerate() {
            let sum = &mut scratch.sums[i];
            sum.clear();
            let count = crate::list::for_each_host_list(list, |h| {
                sum.add_host(h, line_ref);
            });
            if m == REPORT {
                scratch.counts.push(count);
            }
            // Keep setup syncs in the first group because they order the whole
            // submission behind earlier work on the other queue.
            sum.run |= crate::list::has_setup_sync(list);
        }
        cut_bounds_into(
            &scratch.sums[..n],
            parts(),
            &mut scratch.prefix,
            &mut scratch.targets,
            &mut scratch.bounds,
        );
        let bounds_len = scratch.bounds.len();
        debug_assert!(bounds_len <= 4);
        let mut bounds = [0usize; 4];
        bounds[..bounds_len].copy_from_slice(&scratch.bounds[..bounds_len]);
        let split = bounds_len > 2;
        let hosts = if split && m == REPORT { scratch.counts.clone() } else { Vec::new() };
        #[cfg(feature = "diagnostics")]
        let summaries = if split && m == LIVE { scratch.sums[..n].to_vec() } else { Vec::new() };
        // Cap long-lived TLS vector count if a rare huge batch expanded it.
        if scratch.sums.len() > 256 {
            scratch.sums.truncate(256);
        }
        Plan {
            bounds,
            bounds_len,
            hosts,
            #[cfg(feature = "diagnostics")]
            summaries,
        }
    })
}

fn cut_bounds_into(
    sums: &[Summary],
    groups: usize,
    prefix: &mut Prefix,
    targets: &mut Vec<u64>,
    bounds: &mut Vec<usize>,
) {
    let n = sums.len();
    bounds.clear();
    let total: u64 = sums.iter().map(|s| s.weight).sum();
    if total < MIN_WEIGHT {
        add(SMALL, 1);
        bounds.push(0);
        bounds.push(n);
        return;
    }
    targets.clear();
    targets.extend((1..groups).map(|k| total >> (groups - k)));
    bounds.push(0);
    let mut t = 0;
    let mut weight = 0u64;
    prefix.clear();
    let mut covered = 0;
    let mut tries = 0;
    for j in 1..n {
        weight += sums[j - 1].weight;
        if t >= targets.len() {
            break;
        }
        if weight < targets[t] {
            continue;
        }
        prefix.take(&sums[covered..j]);
        covered = j;
        match rest_reason(prefix, &sums[j..]) {
            None => {
                bounds.push(j);
                while t < targets.len() && weight >= targets[t] {
                    t += 1;
                }
            }
            Some(why) => {
                add(why, 1);
                // Each look scans what follows: a few, then the rest goes
                // as one group.
                tries += 1;
                if tries >= MAX_TRIES {
                    break;
                }
            }
        }
    }
    add(MISSED, (targets.len() - t) as u64);
    bounds.push(n);
}

#[cfg(test)]
fn cut_bounds(sums: &[Summary], groups: usize) -> Vec<usize> {
    let mut prefix = Prefix::default();
    let mut targets = Vec::new();
    let mut bounds = Vec::new();
    cut_bounds_into(sums, groups, &mut prefix, &mut targets, &mut bounds);
    bounds
}

/// The call this thread is sending, for the hooks in `Host::submit`.
#[derive(Default)]
struct Call {
    mode: u8,
    bounds: [usize; 4],
    bounds_len: usize,
    #[cfg(feature = "diagnostics")]
    summaries: Vec<Summary>,
    /// Report: where each group's runs end in the one submission.
    run_ends: Vec<usize>,
    /// Live: the group being submitted.
    group: usize,
    /// The last group sent, and the fence value behind it.
    last_sent: Option<(usize, u64)>,
    /// Live: when each group was sent.
    sends: Vec<Instant>,
    /// The submission under way: its start, and each run's preparation's end.
    begun: Option<Instant>,
    prepared: Vec<Instant>,
}

#[derive(Default)]
struct CallSlot {
    active: bool,
    call: Call,
}

impl CallSlot {
    fn as_mut(&mut self) -> Option<&mut Call> {
        self.active.then_some(&mut self.call)
    }

    fn as_ref(&self) -> Option<&Call> {
        self.active.then_some(&self.call)
    }

    fn reset(&mut self) {
        self.active = false;
        self.call.bounds_len = 0;
        #[cfg(feature = "diagnostics")]
        self.call.summaries.clear();
        self.call.run_ends.clear();
        self.call.group = 0;
        self.call.last_sent = None;
        self.call.sends.clear();
        self.call.begun = None;
        self.call.prepared.clear();
    }
}

thread_local! {
    static CALL: RefCell<CallSlot> = RefCell::new(CallSlot::default());
}

/// Clears this thread's call when the send is over, however it ends.
struct Clear;
impl Drop for Clear {
    fn drop(&mut self) {
        CALL.with(|c| c.borrow_mut().reset());
    }
}

/// From `crate::queue`'s `submit_cut`, for the lists of a call that run at
/// once, sent ahead ([`super::late`]): `false` with the switch off (the
/// caller sends them as before), else they are sent here.
pub(crate) fn execute(host: &super::Host, lists: &[This], queue: usize) -> bool {
    let m = mode();
    if m == OFF {
        return false;
    }
    line_due();
    add(CALLS, 1);
    if lists.len() < 2 {
        add(SMALL, 1);
        return false;
    }
    let limit = max_depth();
    if !depth_gate_allows(m, limit, host.gpu_pending_flights(queue)) {
        add(SKIP_DEPTH, 1);
        static DEPTH_HB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !DEPTH_HB.load(Relaxed) && !DEPTH_HB.swap(true, Relaxed) {
            tracing::info!(
                max_depth = limit,
                "send as prepared (v53): GPU-depth gate fired (skipping mid-frame batch split while GPU queue already fed)"
            );
        }
        return false;
    }
    // Keep periodic sweep outside `host.submitted` (matches `Host::submit`).
    host.sweep(true);
    let planning = Instant::now();
    let mut submitted = Some(host.submitted.lock().unwrap_or_else(|e| e.into_inner()));
    let plan = plan_with_mode(lists, m);
    add(PLAN_US, planning.elapsed().as_micros() as u64);
    let bounds_arr = plan.bounds;
    let bounds_len = plan.bounds_len;
    let bounds = &bounds_arr[..bounds_len];
    let groups = bounds.len() - 1;
    if groups == 1 {
        return false;
    }
    let _clear = Clear;
    if m == REPORT {
        let (taken, order) = crate::list::detach(lists);
        let mut run_ends = Vec::with_capacity(groups);
        let mut at = 0;
        for g in 0..groups {
            at += plan.hosts[bounds[g]..bounds[g + 1]].iter().sum::<usize>();
            run_ends.push(at);
        }
        if at == order.len() && order.iter().enumerate().all(|(i, &o)| i == o) {
            CALL.with(|c| {
                let mut slot = c.borrow_mut();
                slot.reset();
                slot.active = true;
                let call = &mut slot.call;
                call.mode = m;
                call.bounds = plan.bounds;
                call.bounds_len = plan.bounds_len;
                call.run_ends = run_ends;
            });
        } else {
            add(UNMATCHED, 1);
        }
        drop(host.execute_late_group(taken, order, queue, [0; 2], submitted));
        return true;
    }
    CALL.with(|c| {
        let mut slot = c.borrow_mut();
        slot.reset();
        slot.active = true;
        let call = &mut slot.call;
        call.mode = m;
        call.bounds = plan.bounds;
        call.bounds_len = plan.bounds_len;
        #[cfg(feature = "diagnostics")]
        {
            call.summaries = plan.summaries;
        }
    });
    for g in 0..groups {
        CALL.with(|c| {
            if let Some(call) = c.borrow_mut().as_mut() {
                call.group = g;
            }
        });
        let (taken, order) = crate::list::detach(&lists[bounds[g]..bounds[g + 1]]);
        submitted = host.execute_late_group(taken, order, queue, [0; 2], submitted);
    }
    drop(submitted);
    CALL.with(|c| {
        if let Some(call) = c.borrow().as_ref() {
            let n = call.sends.len();
            add(GROUPS, n as u64);
            if n > 1 {
                add(SPLIT, 1);
                add(EARLY, (n - 1) as u64);
                let last = call.sends[n - 1];
                let advance: u64 =
                    call.sends[..n - 1].iter().map(|&t| last.duration_since(t).as_micros() as u64).sum();
                add(ADVANCE_US, advance);
            }
        }
    });
    true
}

/// `Host::submit`, on entry.
pub(super) fn begin() {
    if mode() == OFF {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow_mut().as_mut() {
            call.begun = Some(Instant::now());
            call.prepared.clear();
        }
    });
}

/// `Host::submit`: a run's steps have run.
pub(super) fn prepared() {
    if mode() == OFF {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow_mut().as_mut() {
            call.prepared.push(Instant::now());
        }
    });
}

/// `Host::submit`: the submission's preparing waits for flights or settles
/// them (a read of what they write, a step that may write title memory, a
/// stale refresh under their writes, a fill's wait, the card's compare
/// results low). Counted for the later groups of a split call: the cost the
/// checks did not foresee.
pub(super) fn blocked() {
    if mode() != LIVE {
        return;
    }
    CALL.with(|c| {
        if let Some(call) = c.borrow().as_ref()
            && call.group > 0
        {
            add(LATER_BLOCKED, 1);
        }
    });
}

/// `Host::submit`: the group was sent with its fence signalled behind it.
pub(super) fn sent(sent: &super::Sent, runs: usize) {
    if mode() == OFF {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let super::Sent { queue, fence, back, backs, closed, .. } = sent;
    #[cfg(not(feature = "diagnostics"))]
    let super::Sent { queue, fence, .. } = sent;
    CALL.with(|c| {
        let mut c = c.borrow_mut();
        let Some(call) = c.as_mut() else { return };
        let now = Instant::now();
        if let Some(begun) = call.begun.take() {
            let outside = match (call.prepared.first(), call.prepared.last()) {
                (Some(&first), Some(&last)) => first.duration_since(begun) + now.duration_since(last),
                _ => now.duration_since(begun),
            };
            add(SUBMITS, 1);
            add(OUTSIDE_US, outside.as_micros() as u64);
        }
        if call.mode == REPORT {
            let groups = call.run_ends.len();
            add(GROUPS, groups as u64);
            if groups > 1 {
                add(SPLIT, 1);
                add(EARLY, (groups - 1) as u64);
            }
            if call.prepared.len() != runs || call.run_ends.last() != Some(&runs) {
                add(UNMATCHED, 1);
                return;
            }
            let advance: u64 = call.run_ends[..groups - 1]
                .iter()
                .filter(|&&end| end > 0)
                .map(|&end| now.duration_since(call.prepared[end - 1]).as_micros() as u64)
                .sum();
            add(ADVANCE_US, advance);
            return;
        }
        // Live: in order, above the group before.
        let g = call.group;
        if let Some((before, value)) = call.last_sent
            && (g <= before || *fence <= value)
        {
            add(ORDER_BAD, 1);
            said(
                "order_violations",
                format_args!("group {g} sent after group {before} (fence {fence} after {value}) on host queue {queue}"),
            );
        }
        call.last_sent = Some((g, *fence));
        call.sends.push(now);
        // Post-hoc verification against actual write ranges is diagnostics-only:
        // release builds already enforced exact dependency closure in `plan_with_mode`
        // and avoid rebuilding `Prefix`/`more` on every early group send.
        #[cfg(feature = "diagnostics")]
        {
            let end = call.bounds[g + 1];
            let rest = &call.summaries[end..];
            if rest.is_empty() {
                return;
            }
            // Check against this group's actual write ranges, including
            // the card copies that preparation added.
            let mut p = Prefix::default();
            p.take(&call.summaries[call.bounds[g]..end]);
            let more: Vec<(usize, usize, usize)> = back
                .iter()
                .flat_map(|(s, r)| {
                    let o = std::sync::Arc::as_ptr(s) as usize;
                    r.iter().map(move |&(a, b)| (o, a, b))
                })
                .chain(backs.iter().map(|&(a, b)| (0, a, b)))
                .chain(super::closed_in_line(closed))
                .collect();
            super::join_ranges(&mut p.written, more.iter().map(|&(_, a, b)| (a, b)));
            super::join_copy_ranges(&mut p.by_copy, more);
            if let Some(why) = rest_reason(&p, rest) {
                add(DEP_UNSENT, 1);
                said(
                    "sent_with_unsent_dependency",
                    format_args!("group {g} of {}: {}", call.bounds_len - 1, reason_name(why)),
                );
            }
            add(PLAN_US, now.elapsed().as_micros() as u64);
        }
    });
}

/// The interval's line every 5 s; called at each call with the switch on.
fn line_due() {
    static LINE_MS: AtomicU64 = AtomicU64::new(0);
    static SHOWN: Mutex<([u64; N], u64, u64)> = Mutex::new(([0; N], 0, 0));
    let now = super::now_ms();
    let last = LINE_MS.load(Relaxed);
    if now < last + 5_000 || LINE_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let total: [u64; N] = std::array::from_fn(|i| TOTAL[i].load(Relaxed));
    let frame = crate::frame::current();
    let (d, frames, secs) = {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let d: [u64; N] = std::array::from_fn(|i| total[i].saturating_sub(shown.0[i]));
        let since = if shown.2 == 0 { FIRST_FRAME.load(Relaxed) } else { shown.1 };
        let secs = (if shown.2 == 0 { 0 } else { now.saturating_sub(shown.2) }) as f64 / 1e3;
        *shown = (total, frame, now.max(1));
        (d, frame.saturating_sub(since).max(1) as f64, secs)
    };
    say(&d, frames, &format!("last {secs:.0} s"));
}

fn say(d: &[u64; N], frames: f64, when: &str) {
    let per = |n: u64| n as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let outside = if d[SUBMITS] == 0 { 0.0 } else { d[OUTSIDE_US] as f64 / 1e3 / d[SUBMITS] as f64 };
    tracing::info!(
        "send as prepared (LARP_SEND_AS_PREPARED={}) {when}: frames={frames:.0} calls={} split_calls={} small_calls={} skip_depth={} \
         groups_per_frame={:.2} sent_early_per_frame={:.2} ms_gained_per_frame={:.2} ({}) \
         outside_steps_ms_per_submission={outside:.3} submissions={} plan_check_ms_per_frame={:.3} \
         later_groups_waited_for_flights={} unmatched={}; cut-offs: named_twice={} run={} title_write={} read_refresh={} \
         read_fill={} read_host={} read_copy={} targets_missed={}; must be zero: order_violations={} \
         sent_with_unsent_dependency={}",
        name(mode()),
        d[CALLS],
        d[SPLIT],
        d[SMALL],
        d[SKIP_DEPTH],
        per(d[GROUPS]),
        per(d[EARLY]),
        ms(d[ADVANCE_US]),
        if mode() == REPORT {
            "upper bound: planned groups' last list prepared to the send"
        } else {
            "early groups on the queue ahead of their call's last"
        },
        d[SUBMITS],
        ms(d[PLAN_US]),
        d[LATER_BLOCKED],
        d[UNMATCHED],
        d[CUT_TWICE],
        d[CUT_RUN],
        d[CUT_TITLE_WRITE],
        d[CUT_READ_REFRESH],
        d[CUT_READ_FILL],
        d[CUT_READ_HOST],
        d[CUT_READ_COPY],
        d[MISSED],
        d[ORDER_BAD],
        d[DEP_UNSENT],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_heavy_batches_are_split_at_title_list_boundaries() {
        let mut lists = [63, 64, 128].map(|weight| Summary { weight, ..Summary::default() });
        assert_eq!(cut_bounds(&lists, 3), [0, 3]);
        lists[0].weight += 1;
        assert_eq!(cut_bounds(&lists, 3), [0, 1, 2, 3]);
        assert_eq!(cut_bounds(&lists, 2), [0, 2, 3]);
    }

    #[test]
    fn duplicate_title_lists_keep_their_single_submission() {
        // The duplicate guard returns before the title lists are inspected.
        let list: This = std::ptr::dangling();
        assert_eq!(plan_with_mode(&[list, list], LIVE).bounds(), [0, 2]);
    }

    #[test]
    fn reused_scratch_produces_identical_cuts_without_stale_state() {
        let mut prefix = Prefix::default();
        let mut targets = Vec::new();
        let mut bounds = Vec::new();

        // First call: dependency blocks every split -> [0, 3].
        let blocked = [
            Summary { weight: 128, writes: vec![(1, 0x1000, 0x2000)], ..Summary::default() },
            Summary { weight: 128, reads: vec![(2, 0x1000, 0x1800, K_REFRESH)], ..Summary::default() },
            Summary { weight: 128, reads: vec![(0, 0x1000, 0x1800, K_HOST)], ..Summary::default() },
        ];
        cut_bounds_into(&blocked, 3, &mut prefix, &mut targets, &mut bounds);
        assert_eq!(bounds, [0, 3]);

        // Second call reusing the exact same Prefix/targets/bounds: independent
        // summaries must NOT inherit stale reads/writes from the blocked call.
        let clean = [
            Summary { weight: 128, ..Summary::default() },
            Summary { weight: 128, reads: vec![(2, 0x1000, 0x1800, K_REFRESH)], ..Summary::default() },
            Summary { weight: 256, ..Summary::default() },
        ];
        cut_bounds_into(&clean, 3, &mut prefix, &mut targets, &mut bounds);
        assert_eq!(bounds, cut_bounds(&clean, 3));
        assert_eq!(bounds, [0, 1, 2, 3]);

        // Third call below MIN_WEIGHT: must clear prior bounds cleanly -> [0, 2].
        let small = [
            Summary { weight: 32, ..Summary::default() },
            Summary { weight: 32, ..Summary::default() },
        ];
        cut_bounds_into(&small, 3, &mut prefix, &mut targets, &mut bounds);
        assert_eq!(bounds, [0, 2]);
    }

    #[test]
    fn rejects_a_cut_with_a_dependency_in_either_direction() {
        let mut prefix = Prefix::default();
        prefix.take(&[Summary {
            reads: vec![(1, 10, 20, K_REFRESH)],
            writes: vec![(1, 30, 40)],
            ..Summary::default()
        }]);
        assert_eq!(rest_reason(&prefix, &[Summary { run: true, ..Summary::default() }]), Some(CUT_RUN));
        let write = Summary { title_writes: vec![(19, 22)], ..Summary::default() };
        assert_eq!(rest_reason(&prefix, &[write]), Some(CUT_TITLE_WRITE));
        for (kind, reason) in [(K_REFRESH, CUT_READ_REFRESH), (K_FILL, CUT_READ_FILL), (K_HOST, CUT_READ_HOST), (K_COPY, CUT_READ_COPY)] {
            let read = Summary { reads: vec![(2, 35, 45, kind)], ..Summary::default() };
            assert_eq!(rest_reason(&prefix, &[read]), Some(reason));
        }
        let read = Summary { reads: vec![(1, 35, 45, K_REFRESH), (0, 40, 50, K_HOST)], ..Summary::default() };
        assert_eq!(rest_reason(&prefix, &[read]), None);
    }

    #[test]
    fn depth_gate_skips_splits_only_when_live_and_gpu_queue_already_fed() {
        assert!(depth_gate_allows(LIVE, 2, 0));
        assert!(depth_gate_allows(LIVE, 2, 1));
        assert!(!depth_gate_allows(LIVE, 2, 2));
        assert!(!depth_gate_allows(LIVE, 2, 5));
        // Limit 0 disables depth gating; REPORT mode always plans cuts.
        assert!(depth_gate_allows(LIVE, 0, 8));
        assert!(depth_gate_allows(REPORT, 2, 8));
    }
}
