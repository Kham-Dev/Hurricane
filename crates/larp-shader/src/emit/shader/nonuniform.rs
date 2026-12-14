//! Program-specific `NonUniformResourceIndex` override (`LARP_HEAP_NONUNIFORM`).
//! Adapted from ka1qux/clancy-larp d2050385 / fixafail/Legend d2447eae / VGLALALA/vodka-rdna 20b03d55.
//!
//! Default: marks dynamic heap descriptor indices in compute shader
//! `0x3e28ebd6128bd351` as non-uniform on native Windows AMD RDNA 2 (RX 6000)
//! to prevent first-cutscene `0x887A0006` GPU page faults in `amdxc64.dll`.
//! Leaving other programs and GPU generations untouched avoids unnecessary
//! waterfall loops or driver regressions on RDNA 3/4 and NVIDIA.

use super::super::{bitcode::V, by_hash, lower};
use std::sync::OnceLock;

pub(crate) const RDNA2_PROGRAM: u64 = 0x3e28_ebd6_128b_d351;

struct Policy {
    include_default: bool,
    hashes: Vec<u64>,
}

impl Policy {
    fn parse(value: &str) -> Self {
        let value = value.trim().to_ascii_lowercase();
        let mut hashes = Vec::new();
        let mut include_default = false;
        match value.as_str() {
            "off" | "0" | "none" | "false" | "no" => {}
            "on" | "1" | "true" | "yes" => hashes.push(RDNA2_PROGRAM),
            list => {
                for item in list.split(',').map(str::trim) {
                    if item == "default" {
                        include_default = true;
                    } else {
                        let digits = item.strip_prefix("0x").unwrap_or(item);
                        if digits.len() == 16
                            && digits.bytes().all(|b| b.is_ascii_hexdigit())
                            && let Ok(hash) = u64::from_str_radix(digits, 16)
                        {
                            hashes.push(hash);
                        }
                    }
                }
                // An empty or misspelled override keeps the host's conservative default.
                include_default |= hashes.is_empty();
            }
        }
        Self {
            include_default,
            hashes,
        }
    }

    fn applies(&self, hash: u64, amd: bool, rdna2: bool) -> bool {
        hash != 0
            && ((self.include_default && hash == RDNA2_PROGRAM && amd && rdna2)
                || self.hashes.contains(&hash))
    }

    fn cache_key(&self, amd: bool, rdna2: bool) -> Option<String> {
        let mut active = self.hashes.clone();
        if self.include_default && amd && rdna2 && !active.contains(&RDNA2_PROGRAM) {
            active.push(RDNA2_PROGRAM);
        }
        if active.is_empty() {
            return None;
        }
        active.sort_unstable();
        active.dedup();
        Some(
            active
                .into_iter()
                .map(|h| format!("{h:016x}"))
                .collect::<Vec<_>>()
                .join(","),
        )
    }
}

fn policy() -> &'static Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    POLICY.get_or_init(|| Policy::parse(&std::env::var("LARP_HEAP_NONUNIFORM").unwrap_or_default()))
}

pub(crate) fn cache_key() -> Option<String> {
    policy().cache_key(lower::host_is_amd(), super::super::host_is_rdna2())
}

pub(super) fn for_index(index: V, per_lane: bool) -> bool {
    if per_lane || matches!(index, V::Const(_)) {
        return per_lane;
    }
    policy().applies(
        by_hash::current_hash(),
        lower::host_is_amd(),
        super::super::host_is_rdna2(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTHER: u64 = 0x3e7c_51f5_a390_d0f0;

    #[test]
    fn constant_indices_and_explicit_lane_flags_are_preserved() {
        let _guard = by_hash::enter_hash(RDNA2_PROGRAM);
        assert!(!for_index(V::Const(0), false));
        assert!(for_index(V::Const(0), true));
        assert!(for_index(V::Inst(0), true));
    }

    #[test]
    fn defaults_are_specific_to_one_program_and_generation() {
        for value in ["", " Default ", "all", "3e28ebd6", "invalid"] {
            let policy = Policy::parse(value);
            assert!(policy.applies(RDNA2_PROGRAM, true, true));
            assert!(!policy.applies(OTHER, true, true));
            assert!(!policy.applies(RDNA2_PROGRAM, true, false));
            assert!(!policy.applies(RDNA2_PROGRAM, false, true));
            assert_eq!(policy.cache_key(true, true).as_deref(), Some("3e28ebd6128bd351"));
            assert_eq!(policy.cache_key(true, false), None);
            assert_eq!(policy.cache_key(false, false), None);
        }
    }

    #[test]
    fn explicit_programs_replace_or_extend_the_default() {
        assert!(!Policy::parse("OFF").applies(RDNA2_PROGRAM, true, true));
        let forced = Policy::parse("1");
        assert!(forced.applies(RDNA2_PROGRAM, false, false));
        assert!(!forced.applies(OTHER, true, true));
        let one = Policy::parse("0X3E7C51F5A390D0F0, garbage");
        assert!(one.applies(OTHER, false, false));
        assert!(!one.applies(RDNA2_PROGRAM, true, true));
        let both = Policy::parse("default, 3e7c51f5a390d0f0, 0000000000000000");
        assert!(both.applies(RDNA2_PROGRAM, true, true));
        assert!(both.applies(OTHER, false, false));
        assert!(!both.applies(0, true, true));
    }
}
