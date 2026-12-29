//! Configurable mesh-draw barrier drain (`LARP_PC_RENDER_DRAIN=<hashes|all>[:n]`, off by default).
//!
//! Serializes batches of `n` mesh draws for named shader hashes (or `all`) with a vertex/mesh +
//! pixel UAV global barrier so AMD RX 7000 GPUs can work around high-frequency small mesh-draw
//! hangs (e.g. dense overhead power lines or stadium geometry).

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

pub(super) const UNKNOWN: u32 = u32::MAX;

#[derive(Debug, PartialEq, Eq)]
struct Asked {
    programs: Vec<u64>,
    most: u32,
}

fn asked(value: &str) -> Option<Asked> {
    let (list, most) = value.trim().split_once(':').map_or((value.trim(), Some(1)), |(list, n)| (list, n.trim().parse().ok().filter(|&n| n > 0)));
    let most = most?;
    if list.trim().eq_ignore_ascii_case("all") {
        return Some(Asked { programs: Vec::new(), most });
    }
    let programs: Option<Vec<_>> = list
        .split(',')
        .map(str::trim)
        .map(|w| if w.len() == 16 { u64::from_str_radix(w, 16).ok() } else { None })
        .collect();
    Some(Asked { programs: programs?, most })
}

static ASKED: LazyLock<Option<Asked>> = LazyLock::new(|| {
    let value = std::env::var("LARP_PC_RENDER_DRAIN").ok().filter(|v| !matches!(v.trim(), "" | "0"))?;
    let asked = asked(&value);
    match &asked {
        Some(a) if a.programs.is_empty() => tracing::info!("PC renderer: mesh-draw drain active for all programs (max {} in flight)", a.most),
        Some(a) => tracing::info!("PC renderer: mesh-draw drain active for {:016x?} (max {} in flight)", a.programs, a.most),
        None => tracing::warn!("PC renderer: ignoring invalid LARP_PC_RENDER_DRAIN={value}"),
    }
    asked
});

static WAITS: AtomicU64 = AtomicU64::new(0);

fn step(under_way: u32, most: u32) -> (bool, u32) {
    if under_way >= most { (true, 1) } else { (false, under_way + 1) }
}

fn is_named(asked: &Asked, hashes: [Option<u64>; 3]) -> bool {
    asked.programs.is_empty() || hashes.iter().flatten().any(|h| asked.programs.contains(h))
}

pub(super) fn before(list: &ID3D12GraphicsCommandList7, under_way: &mut u32, hashes: [Option<u64>; 3]) {
    let Some(asked) = &*ASKED else { return };
    if !is_named(asked, hashes) {
        return;
    }
    let wait;
    (wait, *under_way) = step(*under_way, asked.most);
    if wait {
        one_after_the_other(list);
        let n = WAITS.fetch_add(1, Relaxed) + 1;
        if n.is_power_of_two() && n.ilog2() % 4 == 0 {
            tracing::info!("PC renderer: {n} mesh-draw drain barriers emitted (LARP_PC_RENDER_DRAIN)");
        }
    }
}

fn one_after_the_other(list: &ID3D12GraphicsCommandList7) {
    let both = D3D12_BARRIER_SYNC_VERTEX_SHADING | D3D12_BARRIER_SYNC_PIXEL_SHADING;
    let writes = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS;
    let all = D3D12_GLOBAL_BARRIER { SyncBefore: both, SyncAfter: both, AccessBefore: writes, AccessAfter: writes };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all } };
    // SAFETY: open command list outside any D3D12 render pass; barrier lives for call.
    unsafe { list.Barrier(&[group]) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hashes_and_batch_counts() {
        assert_eq!(asked("38ad582f523fd7cf:8"), Some(Asked { programs: vec![0x38ad_582f_523f_d7cf], most: 8 }));
        assert_eq!(asked("All:4"), Some(Asked { programs: Vec::new(), most: 4 }));
        assert_eq!(asked("invalid"), None);
        let mut under_way = UNKNOWN;
        let waits: Vec<u8> = (0..7).map(|_| { let w; (w, under_way) = step(under_way, 3); u8::from(w) }).collect();
        assert_eq!(waits, [1, 0, 0, 1, 0, 0, 1]);
    }
}
