//! Host CPU topology detection for hybrid Intel P/E-core and uniform CPUs.
//!
//! Shared between Native DX12 (`hurricane-dx12::engine::threads`) and Classic
//! (`larp::subrender`) so recording worker counts scale from physical P-cores
//! on hybrid Intel CPUs (including non-HT 8P Arrow Lake `265K`/`275HX`/`285K`
//! and HT-disabled `13700K`/`14700K`) without oversubscribing 6P hybrids onto
//! slower E-cores or LP-E cores.

use std::sync::OnceLock;

/// Minimum recording threads built into the title (`5`).
pub const BUILT_RECORDING_THREADS: usize = 5;

/// Summary of the host CPU's core layout from `GetLogicalProcessorInformationEx`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuTopology {
    /// True when the CPU exposes multiple efficiency classes (e.g. Intel P + E cores).
    pub is_hybrid: bool,
    /// Number of physical cores in the highest efficiency class (all physical cores if uniform).
    pub p_phys_cores: usize,
    /// Number of logical processors belonging to the highest efficiency class.
    pub p_lps: usize,
    /// Bitmask of P-core logical processors in processor group 0 (`None` on uniform CPUs).
    pub p_core_mask: Option<usize>,
    /// Total physical cores across group 0.
    pub total_phys_cores: usize,
    /// Total logical processors across group 0.
    pub total_lps: usize,
}

impl CpuTopology {
    /// Builds a [`CpuTopology`] from `(efficiency_class, group0_lp_mask)` per physical core.
    #[must_use]
    pub fn from_cores(cores: &[(u8, usize)]) -> Option<Self> {
        let valid: Vec<(u8, usize)> = cores.iter().copied().filter(|&(_, m)| m != 0).collect();
        if valid.is_empty() {
            return None;
        }
        let min_eff = valid.iter().map(|&(e, _)| e).min()?;
        let max_eff = valid.iter().map(|&(e, _)| e).max()?;
        let is_hybrid = max_eff > min_eff;
        let total_phys_cores = valid.len();
        let total_lps: usize = valid.iter().map(|&(_, m)| m.count_ones() as usize).sum();
        let (p_phys_cores, p_lps, p_core_mask) = if is_hybrid {
            let mut p_cores = 0usize;
            let mut p_mask = 0usize;
            for &(eff, mask) in &valid {
                if eff == max_eff {
                    p_cores += 1;
                    p_mask |= mask;
                }
            }
            let all_mask = valid.iter().fold(0usize, |a, &(_, m)| a | m);
            let mask = (p_mask != 0 && p_mask != all_mask).then_some(p_mask);
            (p_cores, p_mask.count_ones() as usize, mask)
        } else {
            (total_phys_cores, total_lps, None)
        };
        Some(Self {
            is_hybrid,
            p_phys_cores,
            p_lps,
            p_core_mask,
            total_phys_cores,
            total_lps,
        })
    }
}

/// Detects the current host's CPU topology once per process.
#[must_use]
pub fn host_topology() -> Option<&'static CpuTopology> {
    static TOPO: OnceLock<Option<CpuTopology>> = OnceLock::new();
    TOPO.get_or_init(query_host_topology).as_ref()
}

#[cfg(windows)]
fn query_host_topology() -> Option<CpuTopology> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore,
    };
    let mut len = 0u32;
    // SAFETY: size query with null output buffer.
    unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: `buf` has length `len`.
    if unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, buf.as_mut_ptr().cast(), &mut len)
    } == 0
    {
        return None;
    }
    let bytes = &buf[..len as usize];
    let mut cores = Vec::new();
    let mut at = 0usize;
    while at + 48 <= bytes.len() {
        let rel = u32::from_le_bytes(bytes[at..at + 4].try_into().ok()?);
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().ok()?) as usize;
        if size < 48 || at + size > bytes.len() {
            return None;
        }
        if rel == RelationProcessorCore as u32 {
            let eff = bytes[at + 9];
            let group_count = u16::from_le_bytes(bytes[at + 30..at + 32].try_into().ok()?);
            let group = u16::from_le_bytes(bytes[at + 40..at + 42].try_into().ok()?);
            let mask = usize::from_le_bytes(bytes[at + 32..at + 40].try_into().ok()?);
            if group_count == 1 && group == 0 && mask != 0 {
                cores.push((eff, mask));
            }
        }
        at += size;
    }
    CpuTopology::from_cores(&cores)
}

#[cfg(not(windows))]
fn query_host_topology() -> Option<CpuTopology> {
    None
}

/// Recommended recording worker count (`> BUILT_RECORDING_THREADS`, up to `most`),
/// or `None` if `most <= BUILT_RECORDING_THREADS`.
///
/// Sizing rules:
/// - **Hybrid CPUs (Intel P + E cores):**
///   - `>= 8` physical P-cores (with or without HT: `12700K`–`14900K`, `265K`/`275HX`/`285K`,
///     or HT-disabled `13700K`/`14700K`): **`8` workers**.
///   - `<= 6` physical P-cores (`12600K`/`13600K`/`14600KF`/`185H`/`285H`): **`6` workers**
///     (avoids 8-worker E-core / LP-E barrier stragglers while keeping `> 5` so the title's
///     async-compute path stays unchanged).
///   - `7` physical P-cores: `7` workers.
/// - **Uniform CPUs (AMD Ryzen, older Intel):**
///   - `>= 8` physical cores (even without SMT/HT, e.g. 8C/8T) or `>= 16` logical frame threads:
///     **`8` workers**.
///   - Otherwise `(logical_frame_threads / 2).clamp(6, most)`.
#[must_use]
pub fn recommended_recording_workers(
    most: usize,
    logical_frame_threads: usize,
    topology: Option<&CpuTopology>,
) -> Option<usize> {
    if most <= BUILT_RECORDING_THREADS {
        return None;
    }
    let count = if let Some(topo) = topology {
        if topo.is_hybrid && topo.p_phys_cores > 0 {
            if topo.p_phys_cores >= 8 {
                8
            } else if topo.p_phys_cores <= 6 {
                6
            } else {
                topo.p_phys_cores
            }
        } else if topo.total_phys_cores >= 8 || logical_frame_threads >= 16 {
            8
        } else {
            logical_frame_threads / 2
        }
    } else {
        logical_frame_threads / 2
    };
    Some(count.clamp(BUILT_RECORDING_THREADS + 1, most))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_topo(p_cores: usize, p_smt: usize, e_cores: usize, lpe_cores: usize) -> CpuTopology {
        let mut cores = Vec::new();
        let mut bit = 0usize;
        let has_e = e_cores > 0 || lpe_cores > 0;
        let p_eff = if has_e { 1 } else { 0 };
        for _ in 0..p_cores {
            let mut mask = 0usize;
            for _ in 0..p_smt {
                mask |= 1usize << bit;
                bit += 1;
            }
            cores.push((p_eff, mask));
        }
        for _ in 0..e_cores {
            cores.push((0, 1usize << bit));
            bit += 1;
        }
        for _ in 0..lpe_cores {
            cores.push((0, 1usize << bit));
            bit += 1;
        }
        CpuTopology::from_cores(&cores).expect("valid topology")
    }

    #[test]
    fn hybrid_8p_without_ht_uses_8_recording_workers() {
        // Core Ultra 9 285K / 275HX / 265K: 8P/8T + 16E = 24 LPs (P-pool = 8 LPs).
        let u285k = make_topo(8, 1, 16, 0);
        assert!(u285k.is_hybrid);
        assert_eq!((u285k.p_phys_cores, u285k.p_lps), (8, 8));
        assert_eq!(recommended_recording_workers(8, 8, Some(&u285k)), Some(8));
        assert_eq!(recommended_recording_workers(8, 24, Some(&u285k)), Some(8));

        // i7-13700K with HT off: 8P/8T + 8E = 16 LPs (P-pool = 8 LPs).
        let i13700k_no_ht = make_topo(8, 1, 8, 0);
        assert_eq!(recommended_recording_workers(8, 8, Some(&i13700k_no_ht)), Some(8));

        // i9-14900K: 8P/16T + 16E = 32 LPs.
        let i14900k = make_topo(8, 2, 16, 0);
        assert_eq!(recommended_recording_workers(8, 16, Some(&i14900k)), Some(8));
    }

    #[test]
    fn hybrid_6p_stays_at_6_workers_without_e_core_spill() {
        // i5-12600K / 13600K / 14600KF: 6P/12T + 8E = 20 LPs.
        let i14600k = make_topo(6, 2, 8, 0);
        assert_eq!(recommended_recording_workers(8, 20, Some(&i14600k)), Some(6));
        assert_eq!(recommended_recording_workers(8, 12, Some(&i14600k)), Some(6));

        // Core Ultra 9 185H / 285H: 6P + 8E + 2LP-E.
        let u285h = make_topo(6, 1, 8, 2);
        assert_eq!(recommended_recording_workers(8, 16, Some(&u285h)), Some(6));
    }

    #[test]
    fn uniform_cpus_scale_by_cores_and_threads() {
        // Ryzen 7 9800X3D (8C/16T uniform) -> 8.
        let r9800 = make_topo(8, 2, 0, 0);
        assert!(!r9800.is_hybrid);
        assert_eq!(recommended_recording_workers(8, 16, Some(&r9800)), Some(8));

        // 8C/8T uniform non-HT (e.g. i7-9700K) -> 8.
        let i9700k = make_topo(8, 1, 0, 0);
        assert_eq!(recommended_recording_workers(8, 8, Some(&i9700k)), Some(8));

        // Ryzen 5 5600X / i5-12400F (6C/12T uniform) -> 6.
        let r5600x = make_topo(6, 2, 0, 0);
        assert_eq!(recommended_recording_workers(8, 12, Some(&r5600x)), Some(6));

        // Fallback when topology is unavailable matches legacy formula.
        assert_eq!(recommended_recording_workers(8, 8, None), Some(6));
        assert_eq!(recommended_recording_workers(8, 12, None), Some(6));
        assert_eq!(recommended_recording_workers(8, 14, None), Some(7));
        assert_eq!(recommended_recording_workers(8, 16, None), Some(8));
        assert_eq!(recommended_recording_workers(5, 16, Some(&r9800)), None);
    }
}
