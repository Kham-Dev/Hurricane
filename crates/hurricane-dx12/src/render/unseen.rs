//! Releases unused cached textures (`Store`) as soon as Windows starts evicting VRAM
//! (`strayed::bytes()`), so cached textures never force active clothing/world textures
//! out over PCIe when background apps (Discord, OBS, browsers) share the card.
//! `LARP_KEPT_GIVE_WAY=0` disables.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use super::strayed::{self, WORTH_A_WORD};

const MIB: u64 = 1 << 20;
const EASE: u64 = 512 * MIB;
const STEP: u64 = 256 * MIB;
const AGAIN: u64 = 10_000;
const MOST: u64 = 3072 * MIB;
/// Require 4 seconds of sustained eviction (two counter polls) to ignore single-sample wobble.
const HELD: u64 = 4_000;

pub(super) fn gives_way() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_KEPT_GIVE_WAY").ok().is_none_or(|v| v.trim() != "0"))
}

#[derive(Clone, Copy)]
pub(super) struct Card {
    pub(super) room: u64,
    pub(super) free: u64,
    pub(super) usual: u64,
    pub(super) kept: u64,
}

impl Card {
    fn most(&self) -> u64 {
        MOST.min(self.room / 4)
    }
}

#[derive(Debug, Default)]
struct Eased {
    more: u64,
    raised: u64,
    stood: u64,
    over: Option<u64>,
    under: Option<u64>,
}

impl Eased {
    fn look(&mut self, now: u64, outside: u64, world: bool, card: Card) -> bool {
        if self.more == 0 && (card.free >= card.usual + EASE || !world) {
            self.stood = self.stood.max(outside);
        }
        self.under = (outside < self.stood).then(|| self.under.unwrap_or(now));
        if self.under.is_some_and(|since| now.saturating_sub(since) >= HELD) {
            (self.stood, self.under) = (outside, None);
        }
        self.over = (outside >= self.stood + WORTH_A_WORD).then(|| self.over.unwrap_or(now));
        let Some(since) = self.over else { return false };
        let some = card.kept >= WORTH_A_WORD;
        if now.saturating_sub(since) < HELD || self.more == 0 && !some {
            return false;
        }
        if some {
            let wait = if card.free >= card.usual + self.more { 3 * AGAIN } else { AGAIN };
            if self.more == 0 {
                self.raised = now;
            } else if now.saturating_sub(self.raised) >= wait {
                (self.more, self.raised) = (self.more + STEP, now);
            }
            self.more = self.more.max(outside - self.stood + EASE).min(card.most());
        }
        true
    }

    fn stays(&mut self, outside: u64) {
        (self.stood, self.over) = (self.stood.max(outside), None);
    }
}

static EASED: Mutex<(Eased, bool)> = Mutex::new((Eased { more: 0, raised: 0, stood: 0, over: None, under: None }, false));
static IN_THE_WAY: AtomicBool = AtomicBool::new(false);

pub(super) fn now() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub(super) fn stayed(outside: u64) {
    EASED.lock().unwrap_or_else(PoisonError::into_inner).0.stays(outside);
}

pub(super) fn is_in_the_way() -> bool {
    IN_THE_WAY.load(Relaxed)
}

/// Extra headroom bytes that unused cached textures should leave free beyond `card.usual`.
pub(super) fn left_free(card: Card, heaps: u64, spare: u64) -> u64 {
    if !gives_way() {
        return 0;
    }
    let outside = strayed::bytes();
    let mut eased = EASED.lock().unwrap_or_else(PoisonError::into_inner);
    let (of, was) = &mut *eased;
    let had = of.more;
    let is = of.look(now(), outside, super::frames::world_drawn(), card);
    let [out, free, more, stood] = [outside, card.free, of.more, of.stood].map(|bytes| bytes >> 20);
    if of.more != had {
        tracing::info!("PC renderer: Windows evicted {out} MiB of VRAM with {free} MiB free: unused cached textures leave {more} MiB extra headroom");
    }
    if std::mem::replace(was, is) && !is {
        tracing::info!("PC renderer: Windows VRAM eviction cleared ({out} MiB outside, {stood} baseline, {free} MiB free)");
    }
    let holes = heaps / 8;
    IN_THE_WAY.store(is && hurries(card, of.more, spare, holes), Relaxed);
    if of.more == 0 { 0 } else { of.more + holes }
}

fn hurries(card: Card, more: u64, spare: u64, holes: u64) -> bool {
    spare > holes || card.kept >= WORTH_A_WORD && card.free < card.usual + more
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(step: u64, log: &[(u64, u64)]) -> Vec<u64> {
        let mut of = Eased::default();
        log.iter()
            .enumerate()
            .map(|(n, &(outside, free))| {
                of.look(n as u64 * step, outside * MIB, true, Card { room: 14_913 * MIB, free: free * MIB, usual: 1024 * MIB, kept: 3500 * MIB });
                of.more / MIB
            })
            .collect()
    }

    #[test]
    fn kept_textures_yield_when_windows_evicts_vram() {
        let log = [(0, 951), (64, 966), (96, 948), (96, 940), (160, 924), (160, 995), (160, 950), (256, 908), (256, 900), (384, 853), (384, 850), (384, 846), (320, 885)];
        assert_eq!(play(5_000, &log), [0, 0, 608, 608, 864, 864, 1120, 1120, 1376, 1376, 1632, 1632, 1888]);
    }

    #[test]
    fn card_with_room_keeps_cache_untouched() {
        assert_eq!(play(5_000, &[(0, 1_914), (0, 974), (0, 819), (63, 819), (0, 796)]), [0; 5]);
        assert_eq!(play(5_000, &[(288, 13_055), (624, 9_569), (1_072, 13_238), (0, 9_686)]), [0; 4]);
    }
}
