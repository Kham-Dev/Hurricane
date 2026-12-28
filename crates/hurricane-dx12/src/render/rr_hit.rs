//! How far mirrored light went, kept for Ray Reconstruction where the engine has it for a moment only.
//!
//! When the program that lays its reflections over those of the frames before ([`RESOLVES`]) runs, one of the textures it reads has that distance in
//! red, already smoothed by the engine's own filter; later in the frame other textures lie in the same memory. So it is copied right behind that
//! dispatch. At half the size, only the corner at the top left is in use: the program's constants say how large the reflections are. From Hurricane's
//! `crates/larp-gpu/src/rrhit.rs`, after upstream v0.6.3 and upstream's larp (GPL-3.0-or-later).
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::engine::Pipe;
use super::passes::{Is, texture, turn};
use super::recorder::Recorder;
use super::records::Says;
use super::rr::{GONE, held, says};
use super::textures::Tex;

/// Half-resolution (`full_reflections = off`) and full-resolution (`full_reflections = on`)
/// `TemporalResolve2_Opaque_FrameStatistics` compute shaders.
/// Verified directly from `render.pack` VSH5 bindings + DXIL disassembly:
/// - Half-res (`0x7188_3e40_620a_567a`): signed hit distance at `(1, 2)` (`t9`), reflection size at `cb128[0].xy` (`(0, 129)` offset `0`).
/// - Full-res (`0x4031_c6c0_5fa7_ec48`): signed hit distance at `(1, 5)` (`t9`), render size at `cb128[3].xy` (`(0, 129)` offset `48`).
const RESOLVE_HALF: u64 = 0x7188_3e40_620a_567a;
const RESOLVE_FULL: u64 = 0x4031_c6c0_5fa7_ec48;
pub(super) const RESOLVES: [u64; 2] = [RESOLVE_HALF, RESOLVE_FULL];
/// Per-variant binding table coordinates: `(distance_slot_entry, cb128_size_byte_offset)`.
const DISTANCE_HALF: (u8, u32) = (1, 2);
const DISTANCE_FULL: (u8, u32) = (1, 5);
const SIZE: (u8, u32) = (0, 129);
const DEPTH: (u8, u32) = (0, 94);

fn variant_layout(hash: u64) -> ((u8, u32), usize) {
    if hash == RESOLVE_FULL { (DISTANCE_FULL, 48) } else { (DISTANCE_HALF, 0) }
}
/// For so many frames it still counts: lists of a frame are recorded beside each other, so what is told may be of the frame before, while the card
/// has this frame's in the same texture by then.
const FRESH: u64 = 4;

struct Kept {
    texture: ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    /// Of which depth and in which frame; none: the last such dispatch left nothing.
    of: Option<(u32, u64)>,
}

// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
/// Those that lists on their way may still use.
static LEFT: Mutex<Vec<(Instant, ID3D12Resource)>> = Mutex::new(Vec::new());

fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| says("LARP_RR_HIT_DISTANCE"))
}

/// The part of a texture so large that is in use. Without the engine's word only one that is smaller than the picture is known to be all in use.
fn in_use(texture: [u32; 2], said: Option<[f32; 2]>, picture: Option<[u32; 2]>) -> Option<[u32; 2]> {
    if texture.contains(&0) {
        return None;
    }
    if let Some(said) = said
        && (0..2).all(|i| said[i].is_finite() && said[i] >= 1.0 && said[i] <= texture[i] as f32 + 0.5)
    {
        return Some([0, 1].map(|i| (said[i].round() as u32).clamp(1, texture[i])));
    }
    let picture = picture?;
    (0..2).all(|i| texture[i] <= picture[i].div_ceil(2)).then_some(texture)
}

/// A texture of ours for that, at home.
fn place(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let mut kept = held(&KEPT);
    if let Some(there) = kept.as_ref().filter(|k| k.size == size && k.format == format) {
        return Ok(there.texture.clone());
    }
    let made = texture(device, size, format)?;
    tracing::info!("Ray Reconstruction: how far mirrored light went is kept, {}x{} (format {})", size[0], size[1], format.0);
    let mut left = held(&LEFT);
    left.retain(|(since, _)| since.elapsed() < GONE);
    left.extend(kept.replace(Kept { texture: made.clone(), size, format, of: None }).map(|old| (Instant::now(), old.texture)));
    Ok(made)
}

/// The last one kept for a picture with this depth: the texture, which is at home, its format, and how large it is.
pub(super) fn kept(depth: u32, now: u64) -> Option<(ID3D12Resource, DXGI_FORMAT, [u32; 2])> {
    let kept = held(&KEPT);
    let one = kept.as_ref()?;
    let (of, frame) = one.of?;
    (of == depth && now.abs_diff(frame) <= FRESH).then(|| (one.texture.clone(), one.format, one.size))
}

impl Recorder {
    /// One of [`RESOLVES`] was just dispatched.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], right behind it.
    pub(super) unsafe fn keep_distance(&mut self, pipe: Pipe, hash: u64) {
        if !wanted() {
            return;
        }
        let r = self.shared();
        let now = r.space.frames();
        let (distance_at, size_offset) = variant_layout(hash);
        // SAFETY: the caller's, all the way down.
        unsafe {
            let mut seen = |(slot, entry): (u8, u32)| match self.says(pipe, slot, entry) {
                Some(Says::Shader { resource, .. }) => r.textures.get(resource.object),
                _ => None,
            };
            let (from, depth) = (seen(distance_at), seen(DEPTH));
            let need = size_offset + 8;
            let said = match self.says(pipe, SIZE.0, SIZE.1) {
                Some(Says::Constant { address, size }) if size as usize >= need => {
                    let mut bytes = [0u8; 8];
                    let read = r.space.read(r.space.title_address(address) + size_offset as u64, bytes.as_mut_ptr(), 8);
                    read.then(|| [0, 4].map(|i| f32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]])))
                }
                _ => None,
            };
            let size = |t: &Arc<Tex>| [t.title.width as u32, t.title.height];
            // Accept R16G16B16A16_FLOAT (10), R16_FLOAT (54), R32_FLOAT (41), R16G16_FLOAT (34), R32G32_FLOAT (16).
            let format = |t: &Arc<Tex>| [10, 54, 41, 34, 16].into_iter().find(|&f| t.view_format(0, false, 0) == Some(f)).map(|f| DXGI_FORMAT(f as i32));
            let found = from.as_ref().zip(depth.as_ref()).and_then(|(from, depth)| Some((from, depth, format(from)?, in_use(size(from), said, Some(size(depth)))?)));
            let ours = found.and_then(|(from, depth, format, size)| Some((from, depth, size, place(&r.device, size, format).ok()?)));
            let Some((from, depth, size, ours)) = ours else {
                if let Some(kept) = &mut *held(&KEPT) {
                    kept.of = None;
                }
                let diag = format!(
                    "hash={hash:016x} from={} fmt={:?} size={:?} depth={} said={said:?}",
                    from.is_some(),
                    from.as_ref().map(|t| (t.format, t.view_format(0, false, 0))),
                    from.as_ref().map(size),
                    depth.is_some()
                );
                return r.why_of("Ray Reconstruction: how far mirrored light went is not where it was looked for", || diag);
            };
            let done = self.aside_at(std::slice::from_ref(from), &[], |list| copy(list, &from.resource, &ours, size));
            if let Some(kept) = held(&KEPT).as_mut().filter(|k| k.texture == ours) {
                kept.of = done.then_some((depth.id, now));
            }
        }
    }
}

/// Copies the corner of `from` that is in use. Both are at home, before and after.
///
/// # Safety
/// An open list; both textures stay until it has run, and are of one format.
pub(super) unsafe fn copy(list: &ID3D12GraphicsCommandList7, from: &ID3D12Resource, to: &ID3D12Resource, size: [u32; 2]) {
    let place = |t: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer nobody counts.
        pResource: unsafe { std::mem::transmute_copy(t) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        ..Default::default()
    };
    let part = D3D12_BOX { left: 0, top: 0, front: 0, right: size[0], bottom: size[1], back: 1 };
    // (Copies read and write a texture at home.)
    turn(list, to, Is::Home, Is::Home);
    // SAFETY: the caller's.
    unsafe { list.CopyTextureRegion(&place(to), 0, 0, 0, &place(from), Some(&part)) };
    turn(list, to, Is::Home, Is::Home);
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// As if [`Recorder::keep_distance`] had kept this.
    pub(in super::super) fn keep(texture: Option<(&ID3D12Resource, DXGI_FORMAT, [u32; 2])>, depth: u32, frame: u64) {
        *held(&KEPT) = texture.map(|(t, format, size)| Kept { texture: t.clone(), size, format, of: Some((depth, frame)) });
    }

    #[test]
    fn the_part_in_use_is_what_the_engine_says_and_never_guessed_wrong() {
        let all = [1920, 1080];
        assert_eq!(in_use(all, Some([960.0, 540.0]), Some(all)), Some([960, 540]));
        assert_eq!(in_use(all, Some([1920.0, 1080.0]), Some(all)), Some(all));
        assert_eq!(in_use([960, 540], None, Some(all)), Some([960, 540]));
        for said in [None, Some([f32::NAN, 1080.0]), Some([4096.0, 2160.0]), Some([0.0, 0.0])] {
            assert_eq!(in_use(all, said, Some(all)), None);
        }
        assert_eq!(in_use([0, 1080], Some([960.0, 540.0]), None), None);
    }

    #[test]
    fn half_and_full_resolve_variants_use_their_verified_bindings() {
        assert_eq!(variant_layout(RESOLVE_HALF), ((1, 2), 0));
        assert_eq!(variant_layout(RESOLVE_FULL), ((1, 5), 48));
    }
}
