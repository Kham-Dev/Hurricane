//! Tracks VRAM evicted to system RAM by Windows (`\GPU Process Memory\Dedicated Usage` and `Shared Usage`).
//!
//! When transient memory pressure pushes GPU-local allocations out to system memory, Windows may leave
//! them resident in shared RAM even after headroom returns. DXGI local usage still reports them as local;
//! intersecting the local deficit (`used - dedicated`) with non-DXGI shared growth exposes real evictions
//! without false positives from upscaler/frame-gen shared allocations or UMA/BIOS-carveout APUs.

use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use windows::Win32::Foundation::LUID;
use windows_sys::Win32::System::Performance::*;

use super::card;

const EVERY: Duration = Duration::from_secs(3);

/// Below 64 MiB the two counters can differ merely from sampling skew.
pub(crate) const WORTH_A_WORD: u64 = 64 << 20;

static BYTES: AtomicU64 = AtomicU64::new(0);

/// Returns true under Wine/Proton where Windows GPU PDH counters are unavailable.
pub(super) fn on_wine() -> bool {
    super::wine::on_wine()
}

/// Latest estimate of GPU-local bytes evicted into system memory by Windows.
pub(crate) fn bytes() -> u64 {
    BYTES.load(Relaxed)
}

/// Starts background polling of Windows GPU process memory PDH counters (skipped on Wine and UMA adapters).
pub(super) fn begin(card: LUID) {
    static BEGUN: Once = Once::new();
    BEGUN.call_once(|| {
        if !on_wine() && !card::is_uma() {
            let _ = std::thread::Builder::new().name("pc-strayed".into()).spawn(move || watch(card));
        }
    });
}

fn watch(luid: LUID) {
    let (mut counter, mut state) = (None, State::default());
    loop {
        std::thread::sleep(EVERY);
        if counter.is_none() {
            counter = Counter::of(luid);
        }
        // Sample DXGI first so monotonic growth during loading leaves `dedicated >= used` instead of inflating `used - dedicated`.
        let Some([[room, used], [non_local_room, beside]]) = card::groups() else { continue };
        let Some((shared, dedicated)) = counter.as_ref().and_then(Counter::read) else { continue };
        let short = card::was_short() || room == 0 || card::is_short_now(false, used, room);
        let seen = sample(Sample { used, dedicated, shared, beside, non_local_room, uma: false, short }, &mut state);
        BYTES.store(seen, Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    was_short: bool,
    usual_shared: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    used: u64,
    dedicated: Option<u64>,
    shared: u64,
    beside: u64,
    non_local_room: u64,
    uma: bool,
    short: bool,
}

/// A real local-to-system demotion appears simultaneously as a deficit of `Dedicated Usage` below DXGI's `LOCAL` usage and as an excess of
/// `Shared Usage` above DXGI's `NON_LOCAL` usage plus the process's non-DXGI shared baseline. While no local deficit of [`WORTH_A_WORD`] exists,
/// any change in `shared - beside` updates that baseline.
fn sample(s: Sample, state: &mut State) -> u64 {
    if card::shares_memory(s.uma, Some([[0, s.used], [s.non_local_room, s.beside]])) {
        return 0;
    }
    let Some(dedicated) = s.dedicated else {
        let mut fallback = (state.was_short, state.usual_shared);
        let bytes = outside(s.shared, s.beside, s.short, &mut fallback);
        (state.was_short, state.usual_shared) = fallback;
        return bytes;
    };
    let more = s.shared.saturating_sub(s.beside);
    state.was_short |= s.short;
    let local_deficit = s.used.saturating_sub(dedicated);
    if local_deficit < WORTH_A_WORD {
        state.usual_shared = Some(more);
        return 0;
    }
    let least = match state.usual_shared {
        Some(u) => u.min(more),
        None => more.saturating_sub(local_deficit),
    };
    state.usual_shared = Some(least);
    local_deficit.min(more - least)
}

/// Fallback when only `Shared Usage` is available: ignore startup shared growth before memory has ever been short.
fn outside(shared: u64, beside: u64, short: bool, state: &mut (bool, Option<u64>)) -> u64 {
    let more = shared.saturating_sub(beside);
    state.0 |= short;
    if !state.0 {
        state.1 = Some(more);
        return 0;
    }
    let least = state.1.map_or(more, |u| u.min(more));
    state.1 = Some(least);
    more - least
}

struct Counter {
    query: PDH_HQUERY,
    shared: PDH_HCOUNTER,
    dedicated: Option<PDH_HCOUNTER>,
}

impl Counter {
    fn of(card: LUID) -> Option<Counter> {
        let prefix = format!(
            "\\GPU Process Memory(pid_{}_luid_0x{:08X}_0x{:08X}_phys_0)\\",
            std::process::id(),
            card.HighPart,
            card.LowPart
        );
        let wide = |name: &str| format!("{prefix}{name}\0").encode_utf16().collect::<Vec<u16>>();
        let shared_path = wide("Shared Usage");
        let dedicated_path = wide("Dedicated Usage");
        let mut it = Counter { query: std::ptr::null_mut(), shared: std::ptr::null_mut(), dedicated: None };
        // SAFETY: valid out-pointers and null-terminated UTF-16 counter paths.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut it.query) != 0 {
                return None;
            }
            (PdhAddEnglishCounterW(it.query, shared_path.as_ptr(), 0, &mut it.shared) == 0).then_some(())?;
            let mut dedicated = std::ptr::null_mut();
            if PdhAddEnglishCounterW(it.query, dedicated_path.as_ptr(), 0, &mut dedicated) == 0 {
                it.dedicated = Some(dedicated);
            }
        }
        it.read().map(|_| it)
    }

    fn read(&self) -> Option<(u64, Option<u64>)> {
        let value_of = |counter: PDH_HCOUNTER| -> Option<u64> {
            let mut value = PDH_FMT_COUNTERVALUE::default();
            // SAFETY: valid counter of `self.query` after `PdhCollectQueryData`.
            unsafe {
                let good = PdhGetFormattedCounterValue(counter, PDH_FMT_LARGE, std::ptr::null_mut(), &mut value) == 0 && value.CStatus <= 1;
                good.then(|| value.Anonymous.largeValue.max(0) as u64)
            }
        };
        // SAFETY: valid PDH query owned exclusively by `self`.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        let shared = value_of(self.shared)?;
        let dedicated = self.dedicated.and_then(value_of);
        Some((shared, dedicated))
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        if !self.query.is_null() {
            // SAFETY: opened in `of` and owned exclusively by `self`.
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn baseline_shared_delta_does_not_count_as_evicted() {
        let mut state = (false, None);
        let seen = [(1748, 1720), (1717, 1689), (2607, 1745), (1773, 1745)].map(|(shared, beside)| outside(shared, beside, true, &mut state));
        assert_eq!(seen, [0, 0, 834, 0]);
    }

    #[test]
    fn what_grows_before_memory_was_ever_short_is_part_of_what_is_usually_there() {
        let mut state = (false, None);
        assert_eq!(outside(1538, 1510, false, &mut state), 0);
        assert_eq!(outside(2414, 1583, false, &mut state), 0);
        assert_eq!(outside(2617, 1786, true, &mut state), 0);
        assert_eq!(outside(2917, 1786, true, &mut state), 300);
        assert_eq!(outside(2617, 1786, false, &mut state), 0);
        assert_eq!(outside(1814, 1786, false, &mut state), 0);
        assert_eq!(outside(2014, 1786, true, &mut state), 200);
    }

    #[test]
    fn dedicated_usage_catches_never_short_eviction_and_ignores_post_short_shared_growth() {
        let mut state = State::default();
        let discrete = |used_mb, ded_mb: Option<u64>, shared_mb, beside_mb, short| Sample {
            used: used_mb * MIB,
            dedicated: ded_mb.map(|d| d * MIB),
            shared: shared_mb * MIB,
            beside: beside_mb * MIB,
            non_local_room: 16_384 * MIB,
            uma: false,
            short,
        };
        assert_eq!(sample(discrete(1981, Some(2010), 1538, 1510, false), &mut state), 0);
        assert_eq!(sample(discrete(2450, Some(2450), 2414, 1583, false), &mut state), 0);
        assert_eq!(sample(discrete(8000, Some(7616), 2798, 1583, false), &mut state), 384 * MIB);
        assert_eq!(sample(discrete(8000, Some(8000), 2414, 1583, false), &mut state), 0);
        assert_eq!(sample(discrete(6500, Some(6500), 2414, 1583, true), &mut state), 0);
        assert_eq!(sample(discrete(6650, Some(6660), 2664, 1583, false), &mut state), 0);
        assert_eq!(sample(discrete(6850, Some(6650), 2864, 1583, true), &mut state), 200 * MIB);
        assert_eq!(sample(discrete(6850, Some(6850), 2664, 1583, false), &mut state), 0);
        assert_eq!(sample(discrete(6978, Some(6850), 2664, 1583, false), &mut state), 0);

        let mut fallback = State::default();
        assert_eq!(sample(discrete(2000, None, 2414, 1583, false), &mut fallback), 0);
        assert_eq!(sample(discrete(6800, None, 2714, 1583, true), &mut fallback), 300 * MIB);
    }

    #[test]
    fn bios_carveout_uma_adapters_never_report_shared_overflow_as_evicted() {
        let mut state = State::default();
        let carveout_no_nonlocal = Sample {
            used: 5120 * MIB,
            dedicated: Some(2048 * MIB),
            shared: 3072 * MIB,
            beside: 0,
            non_local_room: 0,
            uma: false,
            short: true,
        };
        assert_eq!(sample(carveout_no_nonlocal, &mut state), 0);
        let explicit_uma = Sample { non_local_room: 8192 * MIB, uma: true, ..carveout_no_nonlocal };
        assert_eq!(sample(explicit_uma, &mut state), 0);
    }
}
