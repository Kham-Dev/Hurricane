//! `LARP_MESH_PACK_HALVES` (on by default on NVIDIA cards; automatic no-op on AMD/Intel):
//! the mesh and pixel stages of a pipeline whose vertices are over what one step of the
//! card's mesh output memory holds are linked with 16-bit attributes two to a
//! dword, as the console has them (`larp_shader::emit::link_packed_halves`
//! says what it gains and what stays the same).
//!
//! Unset / `1` / `on`: the limit measured on Ampere; a number from 8..=128: that many scalars
//! a vertex; `0` / `off` / `false` / `no`: off.
//!
//! A linked pair is two translations, so it is kept in `mesh-pack-1` beside
//! the pipeline blobs, by its plain stages' bytes.

use std::path::Path;
use std::sync::Arc;
use std::sync::OnceLock;

use larp_pipeline::{Cache, CacheKey};
use larp_shader::emit::{self, HostShader};

/// A change of what [`emit::link_packed_halves`] makes of a pair changes it.
const VERSION: u32 = 1;

/// One stage: the title's container, its translation, whether that is the
/// quad mask variant, whether it promotes nothing, its bindings.
pub(crate) struct Stage<'a> {
    pub container: &'a [u8],
    pub dxil: &'a [u8],
    pub quad: bool,
    pub lean: bool,
    pub host: &'a HostShader,
}

/// The two stages' linked bytecode.
pub(crate) type Pair = (Arc<[u8]>, Arc<[u8]>);

/// The limit a switch value asks for (0: the shader crate's own).
/// Defaults ON (`Some(0)`) when unset or empty; `0`/`off`/`false`/`no` disables.
fn parse(value: Option<&str>) -> Option<u32> {
    let Some(v) = value else {
        return Some(0);
    };
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "1" | "on" | "true" | "yes" => Some(0),
        "0" | "off" | "false" | "no" => None,
        v => v.parse().ok().filter(|n| (8..=128).contains(n)),
    }
}

/// The limit, if pairs are packed at all (default ON on NVIDIA; no-op on AMD/Intel).
pub(crate) fn limit() -> Option<u32> {
    static LIMIT: OnceLock<Option<u32>> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if !crate::vendor::mesh_output_in_steps() {
            return None;
        }
        let raw = std::env::var("LARP_MESH_PACK_HALVES").ok();
        let limit = parse(raw.as_deref())?;
        tracing::info!(limit, "mesh stages keep 16-bit attributes packed (LARP_MESH_PACK_HALVES)");
        Some(limit)
    })
}

fn key(limit: u32, ms: &Stage, ps: &Stage) -> CacheKey {
    let mut h = blake3::Hasher::new();
    h.update(&limit.to_le_bytes());
    for s in [ms, ps] {
        h.update(&[u8::from(s.quad), u8::from(s.lean)]);
        for part in [s.container, s.dxil] {
            h.update(blake3::hash(part).as_bytes());
        }
    }
    CacheKey::for_version("mesh-pack", VERSION, h.finalize().as_bytes())
}

/// An entry: the mesh stage's length, both stages, the keyed sum of these.
fn encode(key: &CacheKey, ms: &[u8], ps: &[u8]) -> Vec<u8> {
    let mut body = (ms.len() as u32).to_le_bytes().to_vec();
    body.extend(ms);
    body.extend(ps);
    let sum = blake3::keyed_hash(key.as_bytes(), &body);
    body.extend(sum.as_bytes());
    body
}

fn decode(key: &CacheKey, body: &[u8]) -> Option<Pair> {
    let (data, sum) = body.split_at_checked(body.len().checked_sub(32)?)?;
    if blake3::keyed_hash(key.as_bytes(), data).as_bytes() != sum {
        return None;
    }
    let (len, code) = data.split_at_checked(4)?;
    let (ms, ps) = code.split_at_checked(u32::from_le_bytes(len.try_into().ok()?) as usize)?;
    Some((ms.into(), ps.into()))
}

/// The pair packed: `None` if the switch is off, the pair is under the limit
/// or cannot get there, or its link fails (it then stays as it is). `dir` is
/// where the blobs are.
pub(crate) fn pair(dir: Option<&Path>, ms: &Stage, ps: &Stage) -> Option<Pair> {
    let limit = limit()?;
    if ms.container.is_empty() || ps.container.is_empty() {
        return None;
    }
    // Most pairs end here, for the price of reading two signatures.
    match emit::packs_halves(ms.dxil, ps.dxil, limit) {
        Ok(true) => {}
        _ => return None,
    }
    static CACHE: OnceLock<Option<Cache>> = OnceLock::new();
    let cache = dir.and_then(|dir| CACHE.get_or_init(|| Cache::open(dir.join("mesh-pack-1")).ok()).as_ref());
    let key = key(limit, ms, ps);
    if let Some(pair) = cache.and_then(|c| std::fs::read(c.path_for(&key)).ok()).and_then(|b| decode(&key, &b)) {
        return Some(pair);
    }
    let linked = emit::link_packed_halves(
        (ms.container, ms.dxil, ms.lean),
        (ps.container, ps.dxil, ps.quad, ps.lean),
        limit,
    );
    let (mut m, mut p) = match linked {
        Ok(linked) => linked?,
        Err(e) => {
            tracing::debug!(%e, "mesh halves not packed");
            return None;
        }
    };
    let (mc, pc) = (std::mem::take(&mut m.dxil), std::mem::take(&mut p.dxil));
    if m != *ms.host || p != *ps.host {
        tracing::debug!("mesh halves not packed: other bindings");
        return None;
    }
    if let Some(cache) = cache
        && let Err(e) = cache.store(&key, &encode(&key, &mc, &pc))
    {
        tracing::debug!(%e, "mesh pack cache write failed");
    }
    Some((mc.into(), pc.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_values() {
        assert_eq!(parse(None), Some(0));
        assert_eq!(parse(Some("")), Some(0));
        assert_eq!(parse(Some("1")), Some(0));
        assert_eq!(parse(Some(" ON ")), Some(0));
        assert_eq!(parse(Some("31")), Some(31));
        for off in ["0", "off", "false", "no", "7", "129", "x"] {
            assert_eq!(parse(Some(off)), None, "{off}");
        }
    }

    #[test]
    fn entries_round_trip_and_damage_is_seen() {
        let key = CacheKey::for_version("t", 7, b"");
        let body = encode(&key, b"mesh", b"pixels");
        let (m, p) = decode(&key, &body).expect("whole");
        assert_eq!((&m[..], &p[..]), (&b"mesh"[..], &b"pixels"[..]));
        for at in 0..body.len() {
            let mut bad = body.clone();
            bad[at] ^= 1;
            assert!(decode(&key, &bad).is_none(), "byte {at}");
        }
        assert!(decode(&CacheKey::for_version("t", 8, b""), &body).is_none());
        assert!(decode(&key, &body[..10]).is_none());
    }
}
