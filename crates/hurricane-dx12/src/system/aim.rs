//! Adaptive per-kind streaming budgets driven by live DXGI VRAM headroom.
//!
//! The engine dynamically scales down resources whose kind exceeds its budget
//! (for textures, up to half resolution along both axes). On GPUs with less than
//! 10 GiB of dedicated VRAM, budgets start at `VRAM / 3` and step up once per
//! second while headroom stays comfortable, or step back down immediately when
//! headroom tightens—preventing violent mip eviction and texture flickering on
//! 6–8 GB cards.
//!
//! On 10+ GiB GPUs (`Aim::falling`), budgets start at full console stock and
//! only step down (to at most 5/8) if the card stays out of headroom for 3
//! consecutive seconds, restoring cleanly once headroom returns for 10 seconds.

use super::memory::PAGE;

pub(super) const KINDS: usize = 10;
/// Textures kind index (the engine subtracts 200 MiB and stops growing below 50 MiB remaining).
pub(super) const TEXTURES: usize = 0;
const TEXTURES_LEFT: u64 = 250 << 20;
/// Kind 2 also sizes an auxiliary table at init and must stay fixed.
const FIXED: usize = 2;
/// Number of steps between least and most.
const STEPS: u64 = 16;
/// Minimum free VRAM headroom required before stepping budgets upward.
const ROOM: i64 = 128 << 20;
/// Deficit beyond `short_margin()` that unlocks the emergency floor on < 10 GiB cards.
/// Sized to `512 MiB` so an 8 GB card (margin 512–640 MiB) only drops below `least` when
/// effective VRAM genuinely reaches/exceeds the live DXGI budget, not while ~750 MiB is free.
const SEVERE_DEFICIT: i64 = 512 << 20;
/// Consecutive seconds of severe deficit required before stepping below `least` into `emergency`.
const SEVERE_HOLD: u32 = 3;
/// Minimum textures budget even under emergency step-down. The engine subtracts 200 MiB internally,
/// so 512 MiB keeps >= 312 MiB effective texture space and avoids violent character/road mip thrash.
const TEXTURES_EMERGENCY_MIN: u64 = 512 << 20;
/// Large-card fallback floor (in eighths) and debounce windows (seconds).
const LEAST: u64 = 5;
const FULL: u32 = 3;
const ROOMY: u32 = 10;

/// Scales a single kind's budget by `target / pool`, rounded down to a 64 KiB page.
pub(super) fn lowered(share: u64, target: u64, pool: u64) -> u64 {
    ((u128::from(share) * u128::from(target) / u128::from(pool)) as u64) & !(PAGE as u64 - 1)
}

/// Adaptive per-kind streaming budgets.
#[derive(Clone, Debug)]
pub(super) struct Aim {
    least: [u64; KINDS],
    emergency: [u64; KINDS],
    most: [u64; KINDS],
    pub(super) now: [u64; KINDS],
    /// Consecutive seconds a large card was over budget (`Some` only for `Aim::falling`).
    full: Option<u32>,
    /// Consecutive seconds a small card experienced severe over-budget deficit (`left < -SEVERE_DEFICIT`).
    severe_secs: u32,
    /// Consecutive seconds a large card had comfortable headroom.
    roomy: u32,
}

impl Aim {
    /// Small-card (< 10 GiB) adaptive budget starting at `target` and growing up to `most`.
    /// Under sustained severe DXGI over-budget pressure (`left < -SEVERE_DEFICIT` for `SEVERE_HOLD` s),
    /// steps below `least` down to `emergency` (~75% of `least`, textures >= 512 MiB) without triggering
    /// texture-eviction thrash.
    pub(super) fn new(most: [u64; KINDS], target: u64, pool: u64) -> Aim {
        let least = most.map(|share| lowered(share, target.min(pool), pool));
        let tight = ((target as u128 * 75 / 100) as u64).max(1600 << 20).min(target).min(pool);
        let mut emergency = most.map(|share| lowered(share, tight, pool));
        emergency[TEXTURES] = emergency[TEXTURES].max(TEXTURES_EMERGENCY_MIN.min(least[TEXTURES]));
        emergency[FIXED] = least[FIXED];
        Aim { least, emergency, most, now: least, full: None, severe_secs: 0, roomy: 0 }
    }

    /// Large-card (>= 10 GiB) budget starting at `most` and stepping down only under sustained pressure.
    pub(super) fn falling(most: [u64; KINDS]) -> Aim {
        let least = most.map(|share| lowered(share, LEAST, 8));
        Aim { least, emergency: least, most, now: most, full: Some(0), severe_secs: 0, roomy: 0 }
    }

    pub(super) fn falls(&self) -> bool {
        self.full.is_some()
    }

    /// Advances budgets once per second based on per-kind usage, live VRAM headroom `left`
    /// (negative when over margin), and whether host RAM/commit has `spare` headroom.
    pub(super) fn step(&mut self, used: [u64; KINDS], left: Option<i64>, spare: bool) -> bool {
        let before = self.now;
        if let Some(full) = &mut self.full {
            *full = if left.is_some_and(|l| l < 0) { *full + 1 } else { 0 };
            self.roomy = if left.is_some_and(|l| l >= ROOM) { self.roomy.saturating_add(1) } else { 0 };
            if (1..FULL).contains(full) || (1..ROOMY).contains(&self.roomy) {
                return false;
            }
        }
        let severe = if self.full.is_none() && left.is_some_and(|l| l < -SEVERE_DEFICIT) {
            self.severe_secs = self.severe_secs.saturating_add(1);
            self.severe_secs >= SEVERE_HOLD
        } else {
            self.severe_secs = 0;
            false
        };
        for (i, now) in self.now.iter_mut().enumerate().filter(|&(i, _)| i != FIXED) {
            let (least, emergency, most) = (self.least[i], self.emergency[i], self.most[i]);
            let floor = if severe { emergency } else { least };
            let step = ((most - least) / STEPS).next_multiple_of(PAGE as u64).max(PAGE as u64);
            let near = if i == TEXTURES { TEXTURES_LEFT } else { *now / 8 };
            match left {
                Some(l) if l < 0 => {
                    if *now > floor {
                        *now = now.saturating_sub(2 * step).max(floor);
                    }
                }
                Some(l) if l >= ROOM && spare && (*now < least || used[i] + near >= *now) => {
                    *now = (*now + step).min(most);
                }
                _ => {}
            }
        }
        self.now != before
    }

    /// Returns `Some(false)` when at floor, `Some(true)` when at ceiling, `None` in between.
    pub(super) fn end(&self) -> Option<bool> {
        let at = |of: &[u64; KINDS]| (0..KINDS).filter(|&i| i != FIXED).all(|i| self.now[i] == of[i]);
        if at(&self.least) || at(&self.emergency) { Some(false) } else { at(&self.most).then_some(true) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const OWN: [u64; KINDS] = [1029 * MIB, 96 * MIB, 100 * MIB, 80 * MIB, 100 * MIB, 16 * MIB, 8 * MIB, 16 * MIB, MIB, 0];
    const POOL: u64 = 3977 * MIB;

    fn small() -> Aim {
        Aim::new(OWN, 2672 * MIB, POOL)
    }

    #[test]
    fn budgets_begin_lower_by_the_same_ratio() {
        assert_eq!(lowered(1000 * MIB, 2500 * MIB, 5000 * MIB), 500 * MIB);
        assert_eq!(lowered(MIB, MIB, 3 * MIB), 0x5_0000);
        assert_eq!(small().now[TEXTURES] / MIB, 691);
        assert_eq!(small().end(), Some(false));
        assert_eq!(Aim::new(OWN, 5000 * MIB, POOL).now, OWN, "never exceeds engine stock");
    }

    #[test]
    fn wanted_kind_grows_while_card_has_room() {
        let mut aim = small();
        let begin = aim.now;
        let mut used = [0; KINDS];
        used[TEXTURES] = 500 * MIB;
        assert!(aim.step(used, Some(ROOM), true));
        assert!(aim.now[TEXTURES] > begin[TEXTURES] && aim.now[TEXTURES] < begin[TEXTURES] + 25 * MIB);
        assert_eq!(aim.now[1..9], begin[1..9]);
        for _ in 0..STEPS {
            used = aim.now;
            used[TEXTURES] -= 200 * MIB;
            aim.step(used, Some(ROOM), true);
        }
        let mut most = OWN;
        most[FIXED] = begin[FIXED];
        assert_eq!(aim.now, most);
        assert_eq!(aim.end(), Some(true));
        assert!(!aim.step(used, Some(10 * ROOM), true));
    }

    #[test]
    fn nothing_grows_without_room_or_want() {
        let mut aim = small();
        let full = OWN;
        assert!(!aim.step(full, Some(ROOM - 1), true));
        assert!(!aim.step(full, Some(ROOM), false));
        assert!(!aim.step(full, None, true));
        assert!(!aim.step([0; KINDS], Some(10 * ROOM), true));
    }

    #[test]
    fn large_card_steps_down_only_when_sustained_full() {
        let mut aim = Aim::falling(OWN);
        assert!(aim.falls() && !small().falls());
        assert_eq!((aim.now, aim.end()), (OWN, Some(true)));
        assert!(!aim.step(OWN, Some(ROOM), true) && !aim.step(OWN, None, true) && !aim.step(OWN, Some(0), true));
        assert!(!aim.step(OWN, Some(-1), true) && !aim.step(OWN, Some(-1), true) && !aim.step(OWN, Some(0), true));
        for _ in 0..u64::from(FULL) + STEPS {
            aim.step(OWN, Some(-1), true);
        }
        assert_eq!(aim.now[TEXTURES] / MIB, 643);
        assert_eq!((aim.now[FIXED], aim.end()), (OWN[FIXED], Some(false)));
        for _ in 1..ROOMY {
            assert!(!aim.step(OWN, Some(ROOM), true));
        }
        assert!(!aim.step(OWN, Some(0), true));
        for _ in 0..u64::from(ROOMY) + STEPS {
            aim.step(OWN, Some(ROOM), true);
        }
        assert_eq!(aim.now, OWN);
    }

    #[test]
    fn full_card_reclaims_back_to_floor() {
        let mut aim = small();
        let begin = aim.now;
        while aim.step(OWN, Some(ROOM), true) {}
        assert!(aim.step(OWN, Some(-1), true));
        assert_eq!(aim.end(), None);
        assert!(!aim.step(OWN, Some(0), true));
        for _ in 0..STEPS {
            aim.step(OWN, Some(-1), true);
        }
        assert_eq!(aim.now, begin);
        assert!(!aim.step(OWN, Some(-1), true));
        // Brief severe deficit (< SEVERE_HOLD seconds) must not slam budgets below `least`.
        assert!(!aim.step(OWN, Some(-SEVERE_DEFICIT - 1), true));
        assert!(!aim.step(OWN, Some(-SEVERE_DEFICIT - 1), true));
        assert_eq!(aim.now, begin);
        // Sustained severe over-budget deficit steps below `least` down to `emergency`
        // while keeping textures >= 512 MiB (312 MiB effective after engine's 200 MiB reserve).
        for _ in 0..STEPS {
            aim.step(OWN, Some(-SEVERE_DEFICIT - 1), true);
        }
        assert!(aim.now[TEXTURES] < begin[TEXTURES] && aim.now[TEXTURES] >= TEXTURES_EMERGENCY_MIN);
        assert_eq!(aim.now[FIXED], begin[FIXED]);
        assert!(!aim.step(OWN, Some(i64::MIN), true));
        while aim.step([0; KINDS], Some(ROOM), true) && aim.now[TEXTURES] < begin[TEXTURES] {}
        assert!(aim.now[TEXTURES] >= begin[TEXTURES]);
    }
}
