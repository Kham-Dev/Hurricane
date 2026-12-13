//! The rule by hash of `CS_Visibility` (`0x369cbe906ea72764`), read from the
//! data file as `emit::by_hash` reads it (`include!`).
//!
//! Kept here rather than inside `src/` because `src/emit/by_hash.rs` is part of
//! `larp_shader::sources()` and editing it would invalidate every cached shader
//! translation on disk, whereas `src/emit/by_hash/whole.rs` is keyed per program
//! via `larp_shader::emit::rules_for`.

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    WaveWide,
    LanePairs,
    ConsoleBranches,
    WaveWideMade,
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("../src/emit/by_hash/whole.rs");
const IDLE_LDS_READS: &[u64] = include!("../src/emit/by_hash/idle_lds_reads.rs");

/// `CS_Visibility` issues two coupled `ds_add_rtn_u32` calls on LDS (0x390
/// emitter sort key `v7`, 0x3a8 particle slice base `v3`) with no barrier
/// between them. Running as two independent 32-lane waves interleaves the two
/// atomics in different orders across warps whenever many emitters are active,
/// shifting `s1+48[slot].start` off its sorted `v7` range in `s1+40` and making
/// heavy-action smoke/fire plumes pop in and out. `Rule::LanePairs` keeps the
/// 64-lane group in a single 32-lane host wave (lanes 0..31 then 32..63), and
/// `IDLE_LDS_READS` clamps its widened thread-0/overflow LDS reads (0x4a0,
/// 0x554) to dword 0 for idle lanes.
#[test]
fn cs_visibility_runs_as_lane_pairs() {
    const CS_VISIBILITY: u64 = 0x369c_be90_6ea7_2764;
    let rule = WHOLE.iter().find(|e| e.0 == CS_VISIBILITY).map(|e| e.1);
    assert_eq!(rule, Some(Rule::LanePairs), "CS_Visibility ({CS_VISIBILITY:016x})");
    assert!(
        IDLE_LDS_READS.contains(&CS_VISIBILITY),
        "CS_Visibility ({CS_VISIBILITY:016x}) must clamp widened idle LDS reads"
    );
}
