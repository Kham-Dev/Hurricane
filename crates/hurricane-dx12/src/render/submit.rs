//! Our lists on the card's queues, in the engine's order (`docs/PC_RENDER.md`, "Submission").
//!
//! The engine takes lists, closes them, publishes them in batches, and a thread of its own gives those to its queues. It still does, but the
//! lists and queues it has are ours ([`super::objects`]). A list of the engine's is no more than an order: which lists of ours run, which
//! word it waits for, which it writes behind that ([`Order`]). Its five queues are five of the card's, and each gets that order as it is.
//! (With one of the card's for the four that only have dispatches a frame took as long; and what waits there for a word that is written later
//! has to be held back here, for a queue that waits does nothing else.)
//!
//! **Words.** The engine's queues wait for each other with words in memory whose values only rise. On the card each is a fence
//! ([`Signals`]): the write is a signal, the wait a wait, and either may come first. The memory follows when the card has come that far,
//! which a thread sees to ([`Submission::work`]): the engine's processor looks at some, and at the words of the batches.
//!
//! A list and its memory are used again when the card is through with their batch. What was used last is used next, so that few are in use. To begin
//! them anew takes the driver up to half a millisecond after a long list, so a thread of its own does it ahead ([`Submission::make_ready`]).
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, INFINITE, SetEvent, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, WaitForSingleObject, WaitOnAddress,
    WakeByAddressAll,
};
use windows::core::Interface;

use super::clock;
use super::files::word;
use super::labels;
use super::mapper::Mapper;
use super::objects;
use super::readback_queue::{Pending, ReadbackBatch, ReadbackQueue, Uses, defer_wait};
use super::recorder::{Lists, Open};
use super::slow::{self, On};
use crate::d3d::err;

/// The engine's queues: the one for graphics, four for dispatches alone.
pub(crate) const QUEUES: usize = 5;
/// How often words are looked at that no signal of a batch tells of (milliseconds).
const LOOK: u32 = 1;

/// How long [`Submission::still`] waits for the card, and for lists that are not sent yet: another thread may be about to.
const THROUGH: Duration = Duration::from_millis(500);
const UNSENT: Duration = Duration::from_millis(20);

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One thing the engine's list has its queue do.
pub(crate) enum Order {
    /// Run a list of ours.
    Run(Open),
    /// Go on when the word there is at least so much.
    Wait { address: u64, value: u64 },
    /// Write it when all before is done. Others may wait for it.
    Write { address: u64, value: u64 },
    /// The same for a word nobody waits for: it may be late.
    Note { address: u64, value: u32 },
}

/// The most a thread sleeps on a word before it looks again by itself (milliseconds): should nobody wake it, that costs a moment and not the game.
const ASLEEP: u32 = 25;

/// How the engine's threads waited for words of ours: over at once, soon, by our call, by the time ([`ASLEEP`]); how long they slept in all.
static WAITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SLEPT: AtomicU64 = AtomicU64::new(0);

/// A word of ours that the engine's processor looks at: how far a queue is.
#[repr(C, align(64))]
#[derive(Default)]
pub(crate) struct Word {
    value: AtomicU64,
    /// Events that somebody wants to be set, and from what value on.
    events: Mutex<Vec<(u64, usize)>>,
}

impl Word {
    pub(crate) fn address(&self) -> u64 {
        self.value.as_ptr() as u64
    }

    pub(crate) fn now(&self) -> u64 {
        self.value.load(Acquire)
    }

    pub(crate) fn reached(&self, value: u64) {
        self.value.store(value, Release);
        // Threads sleep on the word until it changes ([`Word::wait`]): Windows tells them, not the store.
        // SAFETY: an address is all this is: nothing is read there.
        unsafe { WakeByAddressAll(self.value.as_ptr().cast()) };
        lock(&self.events).retain(|&(from, event)| from > value || !set(event));
    }

    /// The calling thread sleeps until the word is at least `value`, compared as the engine does it: 56 bits, which may begin anew.
    pub(crate) fn wait(&self, value: u64) {
        let there = |now: u64| now.wrapping_sub(value) & 1 << 55 == 0;
        let over = |how: usize| {
            WAITS[how].fetch_add(1, Relaxed);
        };
        if there(self.now()) {
            return over(0);
        }
        // (Going to sleep and being woken takes longer than what is left of many of these waits.)
        for _ in 0..64 {
            std::hint::spin_loop();
            if there(self.now()) {
                return over(1);
            }
        }
        let since = Instant::now();
        let mut late = false;
        loop {
            let now = self.now();
            if there(now) {
                break;
            }
            // SAFETY: the word, and what it was, for as long as the call takes. (It comes back at once if that is not what is there any more.)
            late = unsafe { WaitOnAddress(self.value.as_ptr().cast(), (&raw const now).cast(), 8, Some(ASLEEP)) }.is_err();
        }
        SLEPT.fetch_add(since.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Card, since.elapsed());
        over(if late { 3 } else { 2 });
    }

    /// `event` is set as soon as the word is at least `value`.
    pub(crate) fn tell(&self, value: u64, event: usize) {
        let mut events = lock(&self.events);
        // (Under the lock: what is reached meanwhile finds it there.)
        if self.now() >= value {
            set(event);
        } else {
            events.push((value, event));
        }
    }
}

/// Sets an event of the engine's. `true`: it is done with.
fn set(event: usize) -> bool {
    crate::system::events::signal_event(event);
    true
}

/// A list and the memory its commands are in.
struct Pair {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    kind: usize,
    /// It is begun, and the card is not through with it; and whether it was sent to a queue.
    begun: bool,
    sent: bool,
    since: Instant,
}

/// What goes out with the next call, and what is told of with the next signal.
#[derive(Default)]
struct Going {
    group: Vec<Option<ID3D12CommandList>>,
    ran: Vec<(usize, Vec<u64>)>,
    notes: Vec<(u64, u32)>,
    /// Staged async readbacks recorded in `group`, submitted to the `COPY` queue right after `ExecuteCommandLists`.
    readbacks: Vec<ReadbackBatch>,
    /// `in_place` textures referenced by lists in `group` (`unknown == true` if any list was opaque).
    uses: Uses,
    /// In-flight async readback fence values and the texture IDs they read.
    pending: Pending,
    /// Highest `done` fence value already waited on by this queue.
    waited: u64,
    /// Highest async readback `done` fence value required before signalling `Word::reached()`.
    readback_done: u64,
    signalled: u64,
    /// The mappings that this card's queue waits for already ([`Mapper::before_known`]).
    mapped: u64,
}

impl Going {
    fn readback_wait(&mut self, completed: u64, defer: bool) -> Option<u64> {
        self.pending.required(&self.uses, if defer { completed.max(self.waited) } else { completed })
    }
}

/// What happens when a queue has come to signal `n`.
struct Landing {
    n: u64,
    readback_done: u64,
    /// The pairs that are free again, and what was in them ([`Open::marks`]).
    ran: Vec<(usize, Vec<u64>)>,
    notes: Vec<(u64, u32)>,
    word: Arc<Word>,
    value: u64,
}

/// One of the card's queues.
struct Card {
    queue: ID3D12CommandQueue,
    kind: usize,
    done: ID3D12Fence,
    going: Mutex<Going>,
    landing: Mutex<VecDeque<Landing>>,
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    ran: [AtomicU64; QUEUES],
    calls: [AtomicU64; QUEUES],
    signals: AtomicU64,
    /// Lists that never ran: the engine's began anew or was none of ours, or they are of the wrong kind for the queue.
    stale: AtomicU64,
    nowhere: AtomicU64,
    wrong: AtomicU64,
    /// Time in the queues' `ExecuteCommandLists`.
    microseconds: AtomicU64,
    /// The longest time from a list's beginning until the card was through with it, in microseconds, since the last line. (What lists use is given
    /// back some frames after its last use: they have to be through by then.)
    longest: AtomicU64,
    /// Lists that were begun anew when somebody wanted one, not ahead of that, and the microseconds that took.
    unready: AtomicU64,
    waited: AtomicU64,
}

/// See the module.
pub(crate) struct Submission {
    device: ID3D12Device1,
    /// Who puts memory behind addresses our lists use: the queues wait for it.
    mapper: Arc<Mapper>,
    pairs: Mutex<Vec<Pair>>,
    /// Pairs nobody uses, by kind: as the card left them, and begun anew.
    free: [Mutex<Vec<usize>>; 2],
    ready: [Mutex<Vec<usize>>; 2],
    /// Whether there are more of the first kind since [`Self::make_ready`] looked.
    more: (Mutex<bool>, Condvar),
    cards: [Card; QUEUES],
    signals: Signals,
    readback: Option<ReadbackQueue>,
    pub(crate) counts: Counts,
}

impl Submission {
    /// `graphics`: the card's queue that runs the engine's graphics queue. Those for its compute queues are made here.
    pub(crate) fn new(device: &ID3D12Device, graphics: ID3D12CommandQueue, mapper: Arc<Mapper>) -> Result<Submission, String> {
        let card = |queue: ID3D12CommandQueue, kind| -> Result<Card, String> {
            // SAFETY: a plain creation.
            let done = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(err("a fence for our lists"))?;
            Ok(Card { queue, kind, done, going: Mutex::default(), landing: Mutex::default() })
        };
        let compute = || {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() };
            // SAFETY: a plain creation.
            card(unsafe { device.CreateCommandQueue(&desc) }.map_err(err("a queue for dispatches"))?, 1)
        };
        let readback = if super::readback_queue::enabled() {
            match ReadbackQueue::new(device) {
                Ok(rq) => {
                    tracing::info!("PC renderer: async COPY-queue readback offload active (LARP_ASYNC_READBACK=0 disables)");
                    Some(rq)
                }
                Err(why) => {
                    tracing::warn!("PC renderer: async readback disabled: {why}");
                    None
                }
            }
        } else {
            None
        };
        Ok(Submission {
            cards: [card(graphics, 0)?, compute()?, compute()?, compute()?, compute()?],
            device: device.cast().map_err(err("a device that waits for several fences"))?,
            mapper,
            pairs: Mutex::default(),
            free: Default::default(),
            ready: Default::default(),
            more: Default::default(),
            signals: Signals::new(device)?,
            readback,
            counts: Counts::default(),
        })
    }

    /// The card's queue for one of the engine's.
    pub(crate) fn queue(&self, which: usize) -> &ID3D12CommandQueue {
        &self.cards[which].queue
    }

    /// The engine's queue `which` is given a list with this in it. (It may stay here until [`Self::sent`].)
    pub(crate) fn go(&self, which: usize, orders: Vec<Order>) {
        let card = &self.cards[which];
        let mut g = lock(&card.going);
        for order in orders {
            match order {
                Order::Run(open) => {
                    let kind = {
                        let pair = &mut lock(&self.pairs)[open.number];
                        pair.sent = true;
                        pair.kind
                    };
                    match open.list.cast::<ID3D12CommandList>() {
                        Ok(list) if kind == card.kind => {
                            super::listing::ran(open.name, which);
                            labels::went("run", which, open.name, 0);
                            g.group.push(Some(list));
                            if which == 0 && self.readback.is_some() {
                                g.uses.merge(open.rb_uses.as_ref());
                            }
                            g.ran.push((open.number, open.marks));
                            if !open.readbacks.is_empty() {
                                g.readbacks.extend(open.readbacks);
                            }
                            self.counts.ran[which].fetch_add(1, Relaxed);
                        }
                        _ => self.lost(open, &self.counts.wrong),
                    }
                }
                Order::Wait { address, value } => {
                    self.flush(which, &mut g);
                    labels::went("waits", which, address, value);
                    self.signals.wait(&card.queue, address, value);
                }
                Order::Write { address, value } => {
                    self.flush(which, &mut g);
                    labels::went("writes", which, address, value);
                    self.signals.write(&card.queue, address, value);
                }
                Order::Note { address, value } => g.notes.push((address, value)),
            }
        }
    }

    /// That was all of a call of the engine's: it goes out.
    pub(crate) fn sent(&self, which: usize) {
        self.flush(which, &mut lock(&self.cards[which].going));
    }

    fn flush(&self, which: usize, g: &mut Going) {
        if g.group.is_empty() {
            return;
        }
        let queue = &self.cards[which].queue;
        let began = Instant::now();
        // (If that fails the device is gone, and the next call says it.)
        let _ = self.mapper.before_known(queue, &mut g.mapped);
        // Queue waits order all later groups too. A miss must leave unrelated pending
        // reads intact: the first conflicting list may arrive many flushes later.
        if which == 0 && let Some(rb) = &self.readback && g.pending.latest() != 0 {
            let had_pending = super::readback_queue::diag_enabled() && g.pending.latest() > rb.completed().max(g.waited);
            let required = g.readback_wait(rb.completed(), defer_wait());
            super::readback_queue::diag_record_submit(had_pending, required.is_some());
            if let Some(required) = required {
                // SAFETY: only successfully enqueued batches enter pending. Never run a
                // conflicting list unordered, even if inserting the queue wait fails.
                unsafe {
                    if queue.Wait(rb.done_fence(), required).is_err() {
                        rb.done_fence().SetEventOnCompletion(required, Default::default()).expect("waiting for readback DMA");
                    }
                }
                g.waited = required;
            }
        }
        g.uses.clear();
        super::copies::all_made();
        super::cached::flush_thread_wc();
        let prof_t = super::prof::enter_top();
        // SAFETY: closed lists of the queue's kind, which nobody records into before the card is through with them.
        unsafe { queue.ExecuteCommandLists(&g.group) };
        super::prof::exit_top(super::prof::SUBMIT, prof_t);
        if !g.readbacks.is_empty() {
            let batches = std::mem::take(&mut g.readbacks);
            if let Some(rb) = &self.readback {
                debug_assert_eq!(which, 0);
                let ids = if defer_wait() {
                    batches.iter().flat_map(|b| b.entries.iter().map(|e| e.tex.id)).collect()
                } else {
                    Vec::new()
                };
                match rb.enqueue(queue, batches) {
                    Ok(val) => {
                        g.readback_done = g.readback_done.max(val);
                        g.pending.push(val, ids);
                    }
                    Err(why) => tracing::warn!("PC renderer: async readback enqueue failed: {why}"),
                }
            }
        }
        labels::went("called", which, began.elapsed().as_micros() as u64, g.group.len() as u64);
        g.group.clear();
        self.counts.calls[which].fetch_add(1, Relaxed);
        self.counts.microseconds.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Lists, began.elapsed());
    }

    /// The engine wants `word` to say `value` when its queue has come so far: the end of a batch.
    pub(crate) fn signal(&self, which: usize, word: &Arc<Word>, value: u64) {
        let card = &self.cards[which];
        let mut g = lock(&card.going);
        self.flush(which, &mut g);
        g.signalled += 1;
        let n = g.signalled;
        labels::went("ends", which, word.address(), value);
        let (ran, notes) = (std::mem::take(&mut g.ran), std::mem::take(&mut g.notes));
        let readback_done = std::mem::take(&mut g.readback_done);
        lock(&card.landing).push_back(Landing { n, readback_done, ran, notes, word: word.clone(), value });
        self.counts.signals.fetch_add(1, Relaxed);
        // SAFETY: the queue's own fence. (If it fails the device is gone, and the next call says it.)
        let _ = unsafe { card.queue.Signal(&card.done, n) };
    }

    /// The engine's processor wrote a word that a queue may wait for.
    pub(crate) fn told(&self, address: u64, value: u64) {
        labels::went("told", 0, address, value);
        super::copies::all_made();
        self.signals.told(address, value);
    }

    /// Does what waited for the card, as far as it has come. How far that is.
    pub(crate) fn land(&self) -> [u64; QUEUES] {
        // SAFETY: plain queries. (A device that is gone says all ones: nothing of it matters any more.)
        let done = std::array::from_fn(|which| unsafe { self.cards[which].done.GetCompletedValue() });
        let rb_done = self.readback.as_ref().map_or(u64::MAX, |rb| rb.completed());
        // (Behind that: a batch that is through finds the words it wrote in memory before its own is.)
        self.signals.look();
        for (card, &done) in self.cards.iter().zip(&done) {
            loop {
                let l = {
                    let mut landing = lock(&card.landing);
                    if landing.front().is_none_or(|l| l.n > done || l.readback_done > rb_done) {
                        break;
                    }
                    landing.pop_front().expect("just seen")
                };
                for (pair, marks) in &l.ran {
                    if let Some(clock) = clock::running() {
                        clock.landed(card.kind, *pair, marks);
                    }
                    self.give_back(*pair);
                }
                for &(address, value) in &l.notes {
                    if word(address & !7).is_some() {
                        // SAFETY: memory of the title's, which its card's queue was told to write.
                        unsafe { AtomicU32::from_ptr(address as *mut u32) }.store(value, Release);
                    }
                }
                labels::went("through", card.kind, l.word.address(), l.value);
                l.word.reached(l.value);
            }
        }
        done
    }

    /// Follows the queues until the process ends.
    pub(crate) fn work(&self) {
        crate::engine::placement::in_front();
        // SAFETY: this thread's own. (The engine's threads wait for what it writes.)
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        let mut fences: Vec<Option<ID3D12Fence>> = self.cards.iter().map(|c| Some(c.done.clone())).collect();
        if let Some(rb) = &self.readback {
            fences.push(Some(rb.done_fence().clone()));
        }
        let mut gone = false;
        loop {
            let done = self.land();
            if done.contains(&u64::MAX) {
                if !std::mem::replace(&mut gone, true) {
                    tracing::error!(
                        "PC renderer: the card's device is gone: nothing that was sent to it comes back{}",
                        super::crash::told(&self.device)
                    );
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let mut next = [0u64; QUEUES + 1];
            for (slot, d) in next.iter_mut().zip(done) {
                *slot = d + 1;
            }
            if let Some(rb) = &self.readback {
                let rb_done = rb.completed();
                next[QUEUES] = if rb_done == u64::MAX { u64::MAX } else { rb_done + 1 };
            }
            // SAFETY: fences and an event that live as long as `self`; as many values as fences. (It is set at once if one is there by now.)
            let asked = unsafe {
                self.device.SetEventOnMultipleFenceCompletion(
                    fences.as_ptr(),
                    next.as_ptr(),
                    fences.len() as u32,
                    D3D12_MULTIPLE_FENCE_WAIT_FLAG_ANY,
                    self.signals.wake.0,
                )
            };
            let limit = if asked.is_err() || self.signals.any_late() { LOOK } else { INFINITE };
            // SAFETY: as above.
            unsafe { WaitForSingleObject(self.signals.wake.0, limit) };
        }
    }

    /// Whether the card is through with every list that was begun before `when`, and none of those is still being written.
    pub(crate) fn through(&self, when: Instant) -> bool {
        lock(&self.pairs).iter().all(|p| !p.begun || p.since > when)
    }

    fn give_back(&self, pair: usize) {
        let kind = {
            let pair = &mut lock(&self.pairs)[pair];
            (pair.begun, pair.sent) = (false, false);
            self.counts.longest.fetch_max(pair.since.elapsed().as_micros() as u64, Relaxed);
            pair.kind
        };
        lock(&self.free[kind]).push(pair);
        // Only wake the reset worker on false -> true transition to avoid redundant kernel wakes.
        if !std::mem::replace(&mut *lock(&self.more.0), true) {
            self.more.1.notify_one();
        }
    }

    /// Begins a pair anew that nobody uses.
    fn anew(&self, number: usize) -> Result<(), String> {
        let (allocator, list) = {
            let p = &lock(&self.pairs)[number];
            (p.allocator.clone(), p.list.clone())
        };
        // SAFETY: the card is through with them, and nobody else has them.
        unsafe {
            allocator.Reset().map_err(err("a list's memory again"))?;
            list.Reset(&allocator, None).map_err(err("a list again"))
        }
    }

    /// Begins those anew that are not, so far. `false`: the device is gone.
    pub(crate) fn all_ready(&self) -> bool {
        for (free, ready) in self.free.iter().zip(&self.ready) {
            loop {
                let Some(number) = lock(free).pop() else { break };
                if self.anew(number).is_err() {
                    // (Whoever wants one says what is wrong.)
                    lock(free).push(number);
                    return false;
                }
                lock(ready).push(number);
            }
        }
        true
    }

    /// Begins lists anew as soon as the card is through with them, until the process ends.
    pub(crate) fn make_ready(&self) {
        crate::engine::placement::in_front();
        // SAFETY: this thread's own.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        while self.all_ready() {
            let mut more = lock(&self.more.0);
            while !std::mem::take(&mut *more) {
                more = self.more.1.wait(more).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// A list of ours that will not run.
    fn lost(&self, open: Open, how: &AtomicU64) {
        if let Some(rb) = &self.readback {
            for batch in open.readbacks {
                rb.release(batch.slot);
            }
        }
        how.fetch_add(1, Relaxed);
        self.give_back(open.number);
    }

    /// What the engine's list had in it when it began anew.
    pub(crate) fn forgotten(&self, orders: Vec<Order>) {
        for order in orders {
            if let Order::Run(open) = order {
                self.lost(open, &self.counts.stale);
            }
        }
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let all = |v: &[AtomicU64]| v.iter().map(|v| n(v).to_string()).collect::<Vec<_>>().join("+");
        let (open, oldest) = lock(&self.pairs).iter().filter(|p| p.begun).fold((0, Duration::ZERO), |(n, o), p| (n + 1, o.max(p.since.elapsed())));
        let rb_str = self.readback.as_ref().map_or_else(String::new, |rb| format!("; {}", rb.line()));
        format!(
            "lists: {} run in {} calls, on the graphics queue and the four compute queues; {:.1} ms in those calls; {} signals; {} lists made, {} begun anew only \
             when wanted, {:.1} ms; the card was \
             through with one {} ms after its beginning at the latest since the last line, {open} are begun now, the oldest {} ms ago; {} \
             never ran because the engine's list began anew, {} had none to run in, {} of the wrong kind; {}; the engine's threads waited for a queue {} times \
             (over at once + soon + woken + not woken), {:.0} ms asleep in all{rb_str}",
            all(&c.ran),
            all(&c.calls),
            n(&c.microseconds) as f64 / 1000.0,
            n(&c.signals),
            lock(&self.pairs).len(),
            n(&c.unready),
            n(&c.waited) as f64 / 1000.0,
            c.longest.swap(0, Relaxed) / 1000,
            oldest.as_millis(),
            n(&c.stale),
            n(&c.nowhere),
            n(&c.wrong),
            self.signals.line(),
            all(&WAITS),
            n(&SLEPT) as f64 / 1000.0,
        )
    }
}

impl Lists for Submission {
    fn through(&self, when: Instant) -> bool {
        Submission::through(self, when)
    }

    fn readback_queue(&self) -> Option<&ReadbackQueue> {
        self.readback.as_ref()
    }

    fn open(&self, compute: bool) -> Result<Open, String> {
        let kind = usize::from(compute);
        let ready = lock(&self.ready[kind]).pop();
        let number = match ready {
            Some(number) => Some(number),
            None => {
                let number = lock(&self.free[kind]).pop();
                if let Some(number) = number {
                    let began = Instant::now();
                    self.anew(number)?;
                    self.counts.unready.fetch_add(1, Relaxed);
                    self.counts.waited.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                }
                number
            }
        };
        if let Some(number) = number {
            let p = &mut lock(&self.pairs)[number];
            (p.begun, p.since) = (true, Instant::now());
            return Ok(Open { list: p.list.clone(), number, name: 0, marks: Vec::new(), crumbs: Vec::new(), readbacks: Vec::new(), rb_uses: None });
        }
        let kind_of = [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COMPUTE][kind];
        // SAFETY: plain creations.
        let (allocator, list) = unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind_of).map_err(err("memory for a list"))?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind_of, &allocator, None).map_err(err("a list"))?;
            (allocator, list.cast::<ID3D12GraphicsCommandList7>().map_err(err("a list that knows barriers"))?)
        };
        let mut pairs = lock(&self.pairs);
        pairs.push(Pair { allocator, list: list.clone(), kind, begun: true, sent: false, since: Instant::now() });
        Ok(Open { list, number: pairs.len() - 1, name: 0, marks: Vec::new(), crumbs: Vec::new(), readbacks: Vec::new(), rb_uses: None })
    }

    fn send(&self, open: Open, token: usize) {
        // SAFETY: the list a context of the engine's has open.
        match unsafe { objects::List::at(token) } {
            Some(list) => list.put(Order::Run(open)),
            None => self.lost(open, &self.counts.nowhere),
        }
    }

    fn waste(&self, open: Open) {
        if let Some(rb) = &self.readback {
            for batch in open.readbacks {
                rb.release(batch.slot);
            }
        }
        self.give_back(open.number);
    }

    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]> {
        let began = Instant::now();
        loop {
            {
                // (Whoever begins a list needs these.)
                let pairs = lock(&self.pairs);
                let sent = pairs.iter().filter(|p| p.begun && p.sent).count();
                let unsent = pairs.iter().filter(|p| p.begun).count() - sent;
                if unsent + sent == 0 {
                    f();
                    return Ok(());
                }
                if began.elapsed() >= if unsent != 0 { UNSENT } else { THROUGH } {
                    return Err([unsent, sent]);
                }
            }
            // (The thread that follows the queues gives them back.)
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

/// An event, given back in the end.
struct Event(HANDLE);

// SAFETY: a handle of the process, for any of its threads.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: ours.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A word of the engine's, as the card has it.
struct Signal {
    fence: ID3D12Fence,
    /// Whether somebody signals the fence as the word is written: a queue, or [`Signals::told`].
    followed: bool,
    last: u64,
}

/// A word and its fence that do not say the same yet.
struct Late {
    address: u64,
    value: u64,
    fence: ID3D12Fence,
    /// The card writes it: the memory follows the fence. Else a queue waits for one that nobody was seen to write: the fence follows the memory.
    by_card: bool,
}

/// The words the engine's queues wait for each other with, by address.
struct Signals {
    device: ID3D12Device,
    all: Mutex<HashMap<u64, Signal>>,
    late: Mutex<Vec<Late>>,
    any: AtomicBool,
    wake: Event,
    waits: AtomicU64,
    writes: AtomicU64,
    told: AtomicU64,
    /// Waits for words nobody was seen to write; writes of less than was there; words whose memory was gone.
    strange: AtomicU64,
    fell: AtomicU64,
    gone: AtomicU64,
}

impl Signals {
    fn new(device: &ID3D12Device) -> Result<Signals, String> {
        // SAFETY: a plain creation.
        let wake = Event(unsafe { CreateEventW(None, false, false, None) }.map_err(err("an event for our lists"))?);
        Ok(Signals {
            device: device.clone(),
            all: Mutex::default(),
            late: Mutex::default(),
            any: AtomicBool::new(false),
            wake,
            waits: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            told: AtomicU64::new(0),
            strange: AtomicU64::new(0),
            fell: AtomicU64::new(0),
            gone: AtomicU64::new(0),
        })
    }

    /// The word's fence, for one who writes `value` or waits (`None`); and whether anybody was seen to write it (now, or before).
    fn fence(&self, address: u64, value: Option<u64>) -> Option<(ID3D12Fence, bool)> {
        let mut all = lock(&self.all);
        let s = match all.entry(address) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                // SAFETY: a plain creation. (If it fails the device is gone, and the next call says it.)
                let fence = unsafe { self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
                e.insert(Signal { fence, followed: false, last: 0 })
            }
        };
        if let Some(value) = value {
            if value < s.last {
                self.fell.fetch_add(1, Relaxed);
            }
            s.last = value;
            if !std::mem::replace(&mut s.followed, true) {
                // From now on it is signalled as it is written: nothing may set it to what the memory said some time ago.
                lock(&self.late).retain(|l| l.by_card || l.address != address);
            }
        }
        Some((s.fence.clone(), s.followed))
    }

    fn write(&self, queue: &ID3D12CommandQueue, address: u64, value: u64) {
        self.writes.fetch_add(1, Relaxed);
        let Some((fence, _)) = self.fence(address, Some(value)) else { return };
        // SAFETY: a fence that lives as long as `self`.
        let _ = unsafe { queue.Signal(&fence, value) };
        self.is_late(Late { address, value, fence, by_card: true });
    }

    fn wait(&self, queue: &ID3D12CommandQueue, address: u64, value: u64) {
        self.waits.fetch_add(1, Relaxed);
        let Some((fence, followed)) = self.fence(address, None) else { return };
        // SAFETY: as above, and a plain query.
        let there = unsafe {
            let _ = queue.Wait(&fence, value);
            fence.GetCompletedValue() >= value
        };
        // (One that was set once and for all is waited for again and again.)
        if !followed && !there {
            self.strange.fetch_add(1, Relaxed);
            self.is_late(Late { address, value, fence, by_card: false });
        }
    }

    fn told(&self, address: u64, value: u64) {
        self.told.fetch_add(1, Relaxed);
        let Some((fence, _)) = self.fence(address, Some(value)) else { return };
        // SAFETY: as above.
        let _ = unsafe { fence.Signal(value) };
    }

    fn is_late(&self, l: Late) {
        lock(&self.late).push(l);
        if !self.any.swap(true, Release) {
            // SAFETY: ours.
            let _ = unsafe { SetEvent(self.wake.0) };
        }
    }

    fn any_late(&self) -> bool {
        self.any.load(Acquire)
    }

    /// Lets memory and fences say the same.
    fn look(&self) {
        if !self.any_late() {
            return;
        }
        let mut late = lock(&self.late);
        late.retain(|l| {
            // SAFETY: a plain query.
            if l.by_card && unsafe { l.fence.GetCompletedValue() } < l.value {
                return true;
            }
            let Some(now) = word(l.address) else {
                self.gone.fetch_add(1, Relaxed);
                return false;
            };
            if l.by_card {
                // SAFETY: memory of the title's with a word its queues use, which is there.
                unsafe { AtomicU64::from_ptr(l.address as *mut u64) }.store(l.value, Release);
                labels::went("in memory", 0, l.address, l.value);
                return false;
            }
            if now >= l.value {
                // SAFETY: nobody else signals it (see [`Self::fence`], which takes this lock).
                let _ = unsafe { l.fence.Signal(now) };
            }
            now < l.value
        });
        self.any.store(!late.is_empty(), Release);
    }

    fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "{} words between the queues: {} waits, {} writes of the card's, {} of the processor's; {} waits for one nobody was seen to write, {} \
             writes of less than was there, {} words whose memory was gone",
            lock(&self.all).len(),
            n(&self.waits),
            n(&self.writes),
            n(&self.told),
            n(&self.strange),
            n(&self.fell),
            n(&self.gone),
        )
    }
}

#[cfg(test)]
#[path = "submit_tests.rs"]
mod tests;
