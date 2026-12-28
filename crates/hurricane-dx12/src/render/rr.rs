//! DLSS Ray Reconstruction: what it wants to know besides the picture, found in what the engine draws, and brought into the shape it takes.
//!
//! The model that makes the picture large takes the noise out of traced light as well if it knows the surfaces: their colours, the way they face,
//! how rough they are, how far away what they mirror is, and the camera. The engine has all that, and nothing but its programs says where:
//!
//! * the **surfaces** are the last six targets bound at once with the depth texture the picture has, by their formats ([`SURFACES`]);
//! * the **camera** is in the constants of the draw that writes how everything moved, or of the dispatches that trace what is mirrored ([`View`]);
//! * **what is mirrored** is copied where the engine lays its reflections over those before ([`super::rr_hit`]).
//!
//! Recorders tell of those ([`targets`], [`Recorder::tell_of_rays`]); [`find`] takes what fits the picture that is to be made. Without surfaces, which
//! is said once, DLSS makes the picture alone. From upstream's `dlss/rr.rs` and Hurricane's `rr.rs`, `rr/convert.rs`, `rrdecode.rs` (GPL-3.0-or-later).
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::engine::Pipe;
use super::layouts::Bound;
use super::passes::{Is, Pass, plain, texture, turn_many};
use super::recorder::{Recorder, Renderer};
use super::records::Says;
use super::textures::Tex;
use crate::title::get;

/// How long retired D3D12 resources stay alive so in-flight command lists finish using them.
pub(super) const GONE: Duration = Duration::from_secs(2);

pub(super) fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// An option that is on unless its variable says otherwise.
pub(super) fn unless_off(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|v| ["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off)))
}

pub(super) fn says(name: &str) -> bool {
    unless_off(std::env::var(name).ok().as_deref())
}

/// `LARP_DLSS_BIAS_MASK`: whose mask DLSS Ray Reconstruction goes by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Masks {
    /// The engine's; for Ray Reconstruction one by how bright the picture is where the engine has none.
    Auto,
    None,
    /// Only the engine's first one, as it is.
    Engine,
    /// Only the one by how bright the picture is, for Ray Reconstruction.
    Bright,
}

impl Masks {
    fn of(value: &str) -> Masks {
        match value.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" => Masks::None,
            "title" => Masks::Engine,
            "fallback" => Masks::Bright,
            _ => Masks::Auto,
        }
    }

    pub(crate) fn now() -> Masks {
        static MASKS: OnceLock<Masks> = OnceLock::new();
        *MASKS.get_or_init(|| Masks::of(&std::env::var("LARP_DLSS_BIAS_MASK").unwrap_or_default()))
    }

    /// Whether the engine's two masks are wanted: where light of its own is, and what is seen through.
    pub(crate) fn wants(self) -> [bool; 2] {
        static BOTH: OnceLock<bool> = OnceLock::new();
        let both = *BOTH.get_or_init(|| says("LARP_DLSS_MASK_COMBINE"));
        [matches!(self, Masks::Auto | Masks::Engine), self == Masks::Auto && both]
    }

    /// Whether Ray Reconstruction's mask is made though the engine has none.
    pub(crate) fn by_brightness(self) -> bool {
        matches!(self, Masks::Auto | Masks::Bright)
    }
}

/// The format a mask of the engine's is read in, if it is one.
pub(crate) fn mask_format(tex: &Tex, render: [u32; 2]) -> Option<DXGI_FORMAT> {
    let large = tex.title.width >= u64::from(render[0]) && tex.title.height >= render[1] && !tex.title.volume();
    let format = plain(DXGI_FORMAT(tex.format as i32));
    (large && matches!(format, DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_R16_UNORM | DXGI_FORMAT_R16_FLOAT | DXGI_FORMAT_R32_FLOAT)).then_some(format)
}

static ASKED: AtomicBool = AtomicBool::new(false);
static THERE: AtomicBool = AtomicBool::new(false);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// The player wants it, or not any more.
pub(crate) fn ask(on: bool) {
    ASKED.store(on, Relaxed);
}

static MODEL: AtomicU32 = AtomicU32::new(0);

/// The model the player wants, by the library's number (0: its own choice).
#[allow(dead_code)]
pub(crate) fn ask_model(model: u32) {
    MODEL.store(model, Relaxed);
}

pub(crate) fn model() -> u32 {
    MODEL.load(Relaxed)
}

/// Whether the library has it for this card (`why`: what it says otherwise).
pub(crate) fn offered(there: bool, why: &str) {
    THERE.store(there, Relaxed);
    if there {
        tracing::info!("Ray Reconstruction: to be had");
    } else {
        tracing::info!("Ray Reconstruction: not to be had ({why})");
    }
}

/// The player wants it, whether or not it is to be had.
#[allow(dead_code)]
pub(crate) fn asked() -> bool {
    ASKED.load(Relaxed)
}

/// Whether it is to make the pictures.
#[inline]
pub(crate) fn on() -> bool {
    ASKED.load(Relaxed) && THERE.load(Relaxed) && !GIVEN_UP.load(Relaxed) && !NO_ROOM.load(Relaxed)
}

/// The card has too little memory for it just now.
static NO_ROOM: AtomicBool = AtomicBool::new(false);
/// On a card with less than this what it needs does not fit beside generated pictures, nor while memory is short. (One of 10 GB has some 9.3 GiB for us.)
const NEEDS_CARD: u64 = 19 << 29;
/// So long after that was so last it stays away: it is not to come and go.
const STAYS_AWAY_MS: u64 = 15_000;

pub(super) fn force_enabled() -> bool {
    static FORCED: OnceLock<bool> = OnceLock::new();
    *FORCED.get_or_init(|| std::env::var("LARP_RR_FORCE").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")))
}

/// Whether there is no room for it: `was` and `last` (when that was so last, in milliseconds) from the look before.
fn no_room(room: u64, generates: bool, short: bool, was: bool, now: u64, last: u64) -> (bool, u64) {
    if room != 0 && room < NEEDS_CARD && (generates || short) { (true, now) } else { (was && now.saturating_sub(last) < STAYS_AWAY_MS, last) }
}

/// A frame ended, and so much of the card's memory is ours to use. On a small card Super Resolution and the engine's own filters take its place while
/// pictures are generated or memory is short. (`LARP_RR_FORCE=1`: never.) From Hurricane's `rr.rs` (GPL-3.0-or-later).
pub(super) fn has_room(room: u64, short: bool) {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    if !ASKED.load(Relaxed) || !THERE.load(Relaxed) || room == 0 {
        return;
    }
    if force_enabled() {
        return;
    }
    let now = BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let was = NO_ROOM.load(Relaxed);
    if room >= NEEDS_CARD && !was {
        return;
    }
    let generates = super::card::framegen_active();
    let (is, last) = no_room(room, generates, short, was, now, LAST.load(Relaxed));
    LAST.store(last, Relaxed);
    NO_ROOM.store(is, Relaxed);
    match (was, is) {
        (false, true) => tracing::info!(
            "Ray Reconstruction: {} MiB of the card's memory are less than it needs while {}: Super Resolution takes its place (LARP_RR_FORCE=1: it does not)",
            room >> 20,
            if generates { "pictures are generated" } else { "memory is short" }
        ),
        (true, false) => tracing::info!("Ray Reconstruction: there has been room for it for {} s: it is back", STAYS_AWAY_MS / 1000),
        _ => {}
    }
}

/// Which of the engine's own filters `LARP_TITLE_DENOISERS` leaves out: none unless it is said. Without them the model has rawer light to see, but
/// windows of cars take on red reflections, and pictures full of reflections take the card up to a third longer (Hurricane's `run.rs`). What Ray
/// Reconstruction is told of the distance of mirrored light is their work too. So it can be switched at any time, and the engine stays as it is.
fn left_out(value: &str) -> [bool; 2] {
    let value = value.trim();
    [value == "0" || value.eq_ignore_ascii_case("reflections"), value == "0"]
}

/// Leaves them out: only at the start.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(crate) unsafe fn filters_off(base: usize) {
    let Some(build) = larp_game::identify(crate::title::BUILD) else { return };
    let which = left_out(&std::env::var("LARP_TITLE_DENOISERS").unwrap_or_default());
    for p in [build.denoiser_filters, build.denoiser_histories].into_iter().zip(which).filter(|(_, off)| *off).flat_map(|(all, _)| all) {
        // SAFETY: by contract; the bytes are compared.
        match unsafe { larp_loader::patch(base + p.rva, p.expect, p.write) } {
            Ok(()) => tracing::info!("LARP_TITLE_DENOISERS: the engine's {}", p.name),
            Err(e) => tracing::warn!("LARP_TITLE_DENOISERS: the engine's filter stays ({} at +{:#x}): {e}", p.name, p.rva),
        }
    }
}

// ---- The camera ---------------------------------------------------------------------------------------------------------------------------

type Matrix = [[f32; 4]; 4];

/// The engine's camera, as its constants of 480 bytes have it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    /// From the world's axes to the camera's, and back.
    turned: Matrix,
    back: Matrix,
    eye: [f32; 3],
    /// By how much the picture is moved.
    jitter: [f32; 2],
    /// From the camera to the picture, which is not moved here.
    pub(crate) projection: Matrix,
}

pub(super) const VIEW: usize = 480;

impl View {
    /// `None`: they are no camera's.
    pub(super) fn of(bytes: &[u8; VIEW]) -> Option<View> {
        let word = |i: usize| f32::from_le_bytes([bytes[4 * i], bytes[4 * i + 1], bytes[4 * i + 2], bytes[4 * i + 3]]);
        let block = |at: usize| -> Matrix { std::array::from_fn(|r| std::array::from_fn(|c| word(at + 4 * r + c))) };
        let (turned, mut projection, back) = (block(0), block(16), block(32));
        let along = |i: usize, j: usize| (0..3).map(|k| turned[i][k] * turned[j][k]).sum::<f32>();
        let axes = (0..3).all(|i| (0..3).all(|j| (along(i, j) - f32::from(u8::from(i == j))).abs() < 1e-3 && (turned[i][j] - back[j][i]).abs() < 1e-4));
        let last = [0.0, 0.0, 0.0, 1.0];
        let still = [&turned, &back].iter().all(|m| (0..3).all(|i| m[i][3] == 0.0) && m[3] == last);
        let offset = [word(48), word(49), word(50)];
        let numbers = offset.iter().chain(projection.iter().flatten()).all(|v| v.is_finite());
        if !(axes && still && numbers && projection[0][0] > 0.0 && projection[1][1] > 0.0 && projection[2][3] == -1.0 && projection[3][3] == 0.0) {
            return None;
        }
        let jitter = [projection[2][0], projection[2][1]];
        (projection[2][0], projection[2][1]) = (0.0, 0.0);
        Some(View { turned, back, eye: offset.map(|v| -v), jitter, projection })
    }

    /// From the world to the camera, with where it is.
    pub(crate) fn of_world(&self) -> Matrix {
        let mut m = self.turned;
        for (axis, to) in m[3][..3].iter_mut().enumerate() {
            *to = -(0..3).map(|i| self.eye[i] * self.turned[i][axis]).sum::<f32>();
        }
        m
    }

    /// Its three axes in the world, right, up and back, with how it makes a picture and depth behind them.
    #[allow(dead_code)]
    pub(super) fn lens(&self) -> [f32; 13] {
        let ([right, up, back, _], p) = (&self.back, &self.projection);
        let axis = |a: &[f32; 4], last: f32| [a[0], a[1], a[2], last];
        let mut all = [p[2][2]; 13];
        [axis(right, p[0][0]), axis(up, p[1][1]), axis(back, p[3][2])].iter().enumerate().for_each(|(i, row)| all[4 * i..4 * i + 4].copy_from_slice(row));
        all
    }

    /// Whether a picture drawn with it is moved by so many pixels.
    pub(super) fn moved(&self, jitter: [f32; 2], render: [u32; 2]) -> bool {
        (0..2).all(|a| (self.jitter[a] * render[a] as f32 * [-0.5, 0.5][a] - jitter[a]).abs() < 0.015)
    }
}

// ---- What recorders tell -------------------------------------------------------------------------------------------------------------------

/// The formats the surfaces' targets are seen in. The first has the colours, the second how smooth they are (red) and the way they face (the other
/// three), the third what they mirror head on, in a way
/// of its own (`shaders/guides.hlsl`). The engine draws its world into two sets of targets that differ in the fifth: with how things moved, and without.
const SURFACES: [[u32; 6]; 2] = [[29, 28, 28, 28, 34, 28], [29, 28, 28, 28, 28, 28]];
const COLOUR: u32 = 29;
const NUMBERS: u32 = 28;

struct Surfaces {
    frame: u64,
    depth: u32,
    size: [u32; 2],
    textures: [Weak<Tex>; 3],
}

struct Camera {
    frame: u64,
    depth: u32,
    size: [u32; 2],
    /// It is the one the picture is drawn with for sure, and not one of before.
    drawn: bool,
    view: View,
}

#[derive(Default)]
struct Told {
    surfaces: VecDeque<Surfaces>,
    cameras: VecDeque<Camera>,
}

static TOLD: Mutex<Told> = Mutex::new(Told { surfaces: VecDeque::new(), cameras: VecDeque::new() });

fn keep<T>(all: &mut VecDeque<T>, one: T) {
    if all.len() >= 32 {
        all.pop_front();
    }
    all.push_back(one);
}

fn size(tex: &Tex) -> [u32; 2] {
    [tex.title.width as u32, tex.title.height]
}

/// These are bound, seen in these formats, the colours first and depth behind them.
pub(super) fn targets(formats: &[u32], bound: &[Bound], frame: u64) {
    let count = SURFACES[0].len();
    if !SURFACES.iter().any(|of| formats == of) || bound.len() <= count {
        return;
    }
    let (all, depth) = (&bound[..count], &bound[count].tex);
    if !depth.depth() || all.iter().any(|b| size(&b.tex) != size(depth)) {
        return;
    }
    let one = Surfaces { frame, depth: depth.id, size: size(depth), textures: [0, 1, 2].map(|i| Arc::downgrade(&all[i].tex)) };
    let mut told = held(&TOLD);
    told.surfaces.retain(|s| s.depth != one.depth);
    keep(&mut told.surfaces, one);
}

/// The draw that writes how everything moved: its programs.
const MOVED: [u64; 2] = [0x4adc_feaa_24ae_6450, 0x9ab9_6b7a_002d_6ac8];
/// Dispatches that trace what is mirrored.
const TRACED: [u64; 2] = [0x7168_dd78_1ca7_efb9, 0xfd83_93c7_f4e0_e3da];
/// The engine's filters of traced light: a draw's program before its pixels, those of its pixels, and a dispatch.
const FILTERED: u64 = 0x66d4_8483_2187_660b;
const FILTERED_PIXELS: [u64; 2] = [0xb0b1_3939_3368_8a5a, 0x791a_92af_b55b_daf6];
const FILTERED_GROUPS: u64 = 0x6338_1c32_50b2_87fa;
/// Where depth is among what every program can read.
const DEPTH: (u8, u32) = (0, 94);

impl Recorder {
    /// The last draw or dispatch may be one of those that say something of the camera or of traced light.
    ///
    /// # Safety
    /// As [`Recorder::draw`], right behind it.
    pub(super) unsafe fn tell_of_rays(&mut self, pipe: Pipe) {
        let draw = pipe == Pipe::Graphics;
        let [compute, vertex, pixel] = self.hashes();
        // Where the camera's constants are, and whether its picture is the one that is drawn for sure.
        let (camera, drawn) = match (compute, vertex, pixel) {
            // SAFETY: the caller's.
            (Some(c), ..) if super::rr_hit::RESOLVES.contains(&c) => return unsafe { self.keep_distance(pipe, c) },
            (Some(c), ..) if TRACED.contains(&c) => ((1, 18), false),
            (Some(FILTERED_GROUPS), ..) => ((1, 11), false),
            (None, Some(v), Some(p)) if [v, p] == MOVED || [p, v] == MOVED => ((1, 1), true),
            (None, Some(FILTERED), Some(p)) if FILTERED_PIXELS.contains(&p) => ((1, 12), false),
            _ => return,
        };
        // SAFETY: the caller's, all the way down.
        unsafe {
            let Some(Says::Constant { address, size: bytes }) = self.says(pipe, camera.0, camera.1) else { return };
            let r = self.shared();
            let mut constants = [0u8; VIEW];
            if (bytes as usize) < VIEW || !r.space.read(r.space.title_address(address), constants.as_mut_ptr(), VIEW as u64) {
                return;
            }
            let Some(view) = View::of(&constants) else { return };
            let depth = if drawn {
                self.bound_depth()
            } else {
                match self.says(pipe, DEPTH.0, DEPTH.1) {
                    Some(Says::Shader { resource, .. }) => r.textures.get(resource.object),
                    _ => None,
                }
            };
            let Some(depth) = depth else { return };
            let picture = if draw {
                let viewport: [u32; 6] = get(self.ctx() + super::engine::at::VIEWPORT);
                [viewport[2], viewport[3]].map(|v| f32::from_bits(v).round() as u32)
            } else {
                size(&depth)
            };
            keep(&mut held(&TOLD).cameras, Camera { frame: r.space.frames(), depth: depth.id, size: picture, drawn, view });
        }
    }
}

// ---- What there is for a picture ------------------------------------------------------------------------------------------------------------

/// What was told so many frames ago still counts: lists of a frame are recorded beside each other, and a picture may come before what is told of it.
const FRESH: u64 = 12;

/// The picture that is to be made.
#[derive(Clone, Copy)]
pub(crate) struct Wanted<'a> {
    pub(crate) render: [u32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) depth: &'a Arc<Tex>,
    pub(crate) vectors: &'a Arc<Tex>,
    /// It is of light, not of colours from 0 to 1; how things moved is as large as it is shown.
    pub(crate) hdr: bool,
    pub(crate) vectors_at_output: bool,
}

/// What there is for it.
pub(crate) struct Found {
    pub(crate) view: Option<View>,
    surfaces: [Arc<Tex>; 3],
    /// How far mirrored light went: ours, at home.
    mirrored: Option<(ID3D12Resource, DXGI_FORMAT, [u32; 2])>,
    pub(crate) depth: Arc<Tex>,
}

impl Found {
    /// All that is read of the engine's.
    pub(crate) fn textures(&self) -> impl Iterator<Item = &Arc<Tex>> {
        self.surfaces.iter()
    }

    #[cfg(test)]
    pub(crate) fn for_test(depth: Arc<Tex>) -> Found {
        Self::for_bench([depth.clone(), depth.clone(), depth.clone()], depth, None)
    }

    #[cfg(test)]
    pub(crate) fn for_bench(surfaces: [Arc<Tex>; 3], depth: Arc<Tex>, mirrored: Option<(ID3D12Resource, DXGI_FORMAT, [u32; 2])>) -> Found {
        let mut bytes = [0u8; VIEW];
        let mut words = [0f32; VIEW / 4];
        for i in 0..4 {
            words[4 * i + i] = 1.0;
            words[32 + 4 * i + i] = 1.0;
        }
        (words[16], words[21], words[27], words[30]) = (1.5, 2.5, -1.0, 0.1);
        bytes.chunks_exact_mut(4).zip(words).for_each(|(b, w)| b.copy_from_slice(&w.to_le_bytes()));
        Found { view: View::of(&bytes), surfaces, mirrored, depth }
    }
}

/// Why there is not enough for a picture, and how many frames ago there was, if the surfaces of then are still known.
#[derive(Debug)]
pub(crate) struct Missing {
    why: String,
    #[allow(dead_code)]
    pub(crate) since: Option<u64>,
}

impl Missing {
    #[allow(dead_code)]
    pub(crate) fn why(&self) -> &str {
        &self.why
    }
}

impl<T: Into<String>> From<T> for Missing {
    fn from(why: T) -> Missing {
        Missing { why: why.into(), since: None }
    }
}

fn camera(told: &Told, w: &Wanted, now: u64) -> Option<View> {
    let fits = |c: &&Camera| c.depth == w.depth.id && c.size == w.render && now.abs_diff(c.frame) <= FRESH;
    let of = |ok: &dyn Fn(&&Camera) -> bool| told.cameras.iter().rev().filter(fits).find(ok).map(|c| c.view);
    let moved = |c: &&Camera| c.view.moved(w.jitter, w.render);
    // (One of the frame before is a frame off, and is better than a picture made another way in between.)
    of(&|c| c.drawn && moved(c)).or_else(|| of(&moved)).or_else(|| of(&|c| c.drawn)).or_else(|| of(&|_| true))
}

/// What there is for the picture at frame `now`; an error says what is missing.
fn look(told: &Told, w: &Wanted, now: u64) -> Result<Found, Missing> {
    if !w.hdr {
        return Err("the engine's picture is not one of light".into());
    }
    if w.vectors_at_output || size(w.vectors).iter().zip(w.render).any(|(s, r)| *s < r) {
        return Err("what the engine says of movement is of another size".into());
    }
    let surfaces = told.surfaces.iter().find(|s| s.depth == w.depth.id).ok_or("the engine's surfaces are not found")?;
    if surfaces.size != w.render {
        return Err(format!("the engine's surfaces are {:?}, the picture is {:?}", surfaces.size, w.render).into());
    }
    let since = now.abs_diff(surfaces.frame);
    if since > FRESH {
        return Err(Missing { why: "the engine draws no surfaces".into(), since: Some(since) });
    }
    let [a, b, c] = surfaces.textures.each_ref().map(Weak::upgrade);
    let textures = a.zip(b).zip(c).map(|((a, b), c)| [a, b, c]).ok_or("the engine's surfaces are gone")?;
    let view = camera(told, w, now);
    if view.is_none() {
        without("the engine's camera is not found: it goes on with the surfaces");
    }
    Ok(Found { view, surfaces: textures, mirrored: super::rr_hit::kept(w.depth.id, now), depth: w.depth.clone() })
}

/// The last frame in which the engine drew surfaces.
#[allow(dead_code)]
pub(crate) fn surfaces_drawn() -> Option<u64> {
    held(&TOLD).surfaces.iter().map(|s| s.frame).max()
}

static USED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU32 = AtomicU32::new(0);

/// What there is for a picture. Not enough: the log says why.
pub(crate) fn find(r: &Renderer, wanted: &Wanted) -> Result<Found, Missing> {
    look(&held(&TOLD), wanted, r.space.frames()).inspect_err(|missing| without(&missing.why))
}

fn without(why: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = held(&SAID);
    if said.len() < 20 && !said.iter().any(|s| s == why) {
        tracing::warn!("Ray Reconstruction: a picture without it or without a part of what it wants: {why}");
        said.push(why.to_owned());
    }
}

/// It made a picture.
pub(crate) fn made() {
    FAILED.store(0, Relaxed);
    if USED.fetch_add(1, Relaxed) == 0 {
        tracing::info!("Ray Reconstruction: makes the pictures now");
    }
}

/// It refused one. After thirty in a row it is not asked any more.
pub(crate) fn refused(why: &str) {
    without(why);
    if FAILED.fetch_add(1, Relaxed) + 1 >= 30 && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("Ray Reconstruction: given up until the game ends");
    }
}

// ---- The shape it takes ---------------------------------------------------------------------------------------------------------------------

const PROGRAM: &[u8] = include_bytes!("../../shaders/guides.dxil");
const WORDS: usize = 20;
const READS: u32 = 9;

/// Colours; what is mirrored head on; the way surfaces face and how rough they are; how far what they mirror is; where the picture of now counts; sanitized HDR color.
const FORMATS: [DXGI_FORMAT; 6] = [
    DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R16_FLOAT,
    DXGI_FORMAT_R8_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
];
type Made6 = [ID3D12Resource; 6];

/// What Ray Reconstruction is given beside the picture. All of them are at home.
pub(crate) struct Guides {
    /// The first four of [`FORMATS`].
    pub(crate) surfaces: [ID3D12Resource; 4],
    pub(crate) mask: Option<ID3D12Resource>,
    /// Depth-aware 3x3 firefly-clamped HDR color (`None` when disabled via `LARP_RR_FIREFLY=0`).
    pub(crate) color: Option<ID3D12Resource>,
}

impl Guides {
    /// The first four as programs see them.
    #[allow(dead_code)]
    pub(super) fn seen(&self) -> [super::passes::Seen<'_>; 4] {
        [0, 1, 2, 3].map(|i| (&self.surfaces[i], FORMATS[i]))
    }
}

/// What else the guides are made of.
pub(crate) struct Beside<'a> {
    pub(crate) color: &'a Arc<Tex>,
    /// The engine's masks: where light of its own is, and what is seen through.
    pub(crate) masks: [Option<&'a Arc<Tex>>; 2],
    pub(crate) planes: [f32; 2],
    pub(crate) inverted: bool,
}

#[derive(Default)]
struct Made {
    pass: Option<Pass>,
    guides: Option<([u32; 2], Made6)>,
    /// Those that lists on their way may still use.
    left: Vec<(Instant, Made6)>,
}

// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Made {}

static MADE: Mutex<Option<Made>> = Mutex::new(None);

/// Nobody makes guides any more: their memory goes back.
pub(crate) fn forget_guides() {
    if let Some(all) = held(&MADE).as_mut() {
        all.left.retain(|(since, _)| since.elapsed() < GONE);
        all.left.extend(all.guides.take().map(|g| (Instant::now(), g.1)));
    }
}

/// Makes the program before a picture needs it.
pub(crate) fn ahead(device: &ID3D12Device) -> Result<(), String> {
    let mut all = held(&MADE);
    let all = all.get_or_insert_default();
    if all.pass.is_none() {
        all.pass = Some(Pass::new(device, PROGRAM, WORDS as u32, READS, FORMATS.len() as u32)?);
    }
    Ok(())
}

// What the program is told is there ([`words`]'s last but one word).
const HAS_DISTANCE: u32 = 1;
const HAS_MASK: u32 = 1 << 1;
const HAS_DEPTH: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HAS_LIGHT: u32 = 1 << 4;
const HAS_THROUGH: u32 = 1 << 5;
const FIREFLY: u32 = 1 << 6;
const FIREFLY_STRONG: u32 = 1 << 7;
/// Two pixels each way lie over one of how far mirrored light went.
const HALF: u32 = 1 << 10;
/// Full-resolution hit-distance snapshot (`hit_size == render`, e.g. `full_reflections = on`).
const FULL_HIT: u32 = 1 << 11;

/// Depth-aware 3x3 HDR firefly clamp before DLSS-RR (`LARP_RR_FIREFLY=0|1|2|off|normal|strong`, default `1`).
fn parse_firefly_mode(value: Option<&str>) -> u32 {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => 0,
        Some("2" | "strong" | "high") => 2,
        _ => 1,
    }
}

fn firefly_mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| parse_firefly_mode(std::env::var("LARP_RR_FIREFLY").ok().as_deref()))
}

/// The two distances the engine gives in either order, the nearer one first, if depth can be made a distance by them.
fn near_and_far(planes: [f32; 2]) -> Option<[f32; 2]> {
    let (near, far) = (planes[0].min(planes[1]), planes[0].max(planes[1]));
    (near.is_finite() && far.is_finite() && near > 0.0 && far > near).then_some([near, far])
}

/// What the program is told: the size, which way it looks at a surface without a camera, the camera, what is there, and how far depth reaches.
fn words(render: [u32; 2], view: Option<&View>, flags: u32, distance: [u32; 2], planes: [f32; 2]) -> [u32; WORDS] {
    let mut w = [0; WORDS];
    w[..4].copy_from_slice(&[render[0], render[1], 0.5f32.to_bits(), view.is_some().into()]);
    if let Some(view) = view {
        for (row, axis) in view.back.iter().take(3).enumerate() {
            w[4 + 4 * row..7 + 4 * row].copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
        }
        (w[7], w[11]) = (view.projection[0][0].to_bits(), view.projection[1][1].to_bits());
    }
    w[15] = flags;
    w[16..].copy_from_slice(&[distance[0], distance[1], planes[0].to_bits(), planes[1].to_bits()]);
    w
}

/// Records what makes the guides of what was found, whose textures are at home. The guides are too, before and after.
pub(crate) fn guides(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, found: &Found, render: [u32; 2], beside: &Beside) -> Result<Guides, String> {
    ahead(device)?;
    let mut all = held(&MADE);
    let all = all.get_or_insert_default();
    all.left.retain(|(since, _)| since.elapsed() < GONE);
    if all.guides.as_ref().is_some_and(|g| g.0 != render) {
        all.left.extend(all.guides.take().map(|g| (Instant::now(), g.1)));
    }
    if all.guides.is_none() {
        let [a, b, c, d, e, f] = FORMATS.map(|fmt| texture(device, render, fmt));
        all.guides = Some((render, [a?, b?, c?, d?, e?, f?]));
    }
    let (Some(pass), Some((_, guides))) = (&mut all.pass, &all.guides) else { return Err("no guides".into()) };
    let seen = |t: &'_ Arc<Tex>, format: u32| t.view_format(format, false, 0).map(|f| DXGI_FORMAT(f as i32)).unwrap_or_else(|| plain(DXGI_FORMAT(t.format as i32)));
    let [colour, facing, head_on] = &found.surfaces;
    let planes = near_and_far(beside.planes);
    let depth = planes.and_then(|_| found.depth.view_format(0, false, 0)).map(|f| (&found.depth.resource, DXGI_FORMAT(f as i32)));
    let policy = Masks::now();
    let [light, through] = beside.masks.map(|m| m.and_then(|t| Some((&t.resource, mask_format(t, render)?))));
    // (One of the engine's that our program cannot read goes to the model as it is.)
    let unread = beside.masks[0].filter(|_| light.is_none());
    let masked = unread.is_none() && (light.is_some() || through.is_some() || policy.by_brightness());
    let distance = found.mirrored.as_ref();
    let size = distance.map_or([0; 2], |d| d.2);
    let ff = firefly_mode();
    let do_firefly = ff != 0 && beside.color.title.width >= u64::from(render[0]) && beside.color.title.height >= render[1];
    let flags = [
        (distance.is_some(), HAS_DISTANCE),
        (masked, HAS_MASK),
        (depth.is_some(), HAS_DEPTH),
        (beside.inverted, DEPTH_INVERTED),
        (light.is_some(), HAS_LIGHT),
        (through.is_some(), HAS_THROUGH),
        (do_firefly, FIREFLY),
        (do_firefly && ff == 2, FIREFLY_STRONG),
        (distance.is_some() && size.map(|s| 2 * s) == render, HALF),
        (distance.is_some() && size == render, FULL_HIT),
    ];
    let flags = flags.into_iter().filter(|(on, _)| *on).map(|(_, bit)| bit).sum();
    let reads = [
        Some((&colour.resource, seen(colour, COLOUR))),
        Some((&facing.resource, seen(facing, NUMBERS))),
        Some((&facing.resource, seen(facing, NUMBERS))),
        Some((&head_on.resource, seen(head_on, NUMBERS))),
        distance.map(|d| (&d.0, d.1)),
        Some((&beside.color.resource, plain(DXGI_FORMAT(beside.color.format as i32)))),
        depth,
        light,
        through,
    ];
    let writes = [0, 1, 2, 3, 4, 5].map(|i| (&guides[i], FORMATS[i]));
    let active_guides = if do_firefly { &guides[..] } else { &guides[..5] };
    turn_many(list, active_guides, Is::Home, Is::Written);
    let words = words(render, found.view.as_ref(), flags, size, planes.unwrap_or_default());
    pass.run(device, list, &words, &reads, &writes, render.map(|s| s.div_ceil(8)));
    turn_many(list, active_guides, Is::Written, Is::Home);
    let [a, b, c, d, mask, clamped] = guides.clone();
    let mask = if masked { Some(mask) } else { unread.map(|t| t.resource.clone()) };
    Ok(Guides { surfaces: [a, b, c, d], mask, color: do_firefly.then_some(clamped) })
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::{Gpu, committed};
    use super::super::textures::Textures;
    use super::*;

    #[test]
    fn a_small_card_has_no_room_for_it_beside_generated_pictures() {
        const GIB: u64 = 1 << 30;
        let first = |room, generates, short| no_room(room, generates, short, false, 5, 0);
        assert_eq!([first(8 * GIB, true, false), first(8 * GIB, false, true), first(8 * GIB, false, false)], [(true, 5), (true, 5), (false, 0)]);
        assert_eq!([first(NEEDS_CARD, true, true), first(0, true, true)], [(false, 0); 2]);
        assert_eq!(no_room(8 * GIB, false, false, true, 15_004, 5), (true, 5));
        assert_eq!(no_room(8 * GIB, false, false, true, 15_005, 5), (false, 5));
    }

    const PITCH: u32 = 256;
    const SIZE: [u32; 2] = [32, 16];

    fn constants(angle: f32, jitter: [f32; 2], near: f32) -> [u8; VIEW] {
        let (s, c) = angle.sin_cos();
        let mut words = [0f32; VIEW / 4];
        let turned = [[c, 0.0, s, 0.0], [0.0, 1.0, 0.0, 0.0], [-s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]];
        for (r, row) in turned.iter().enumerate() {
            for (k, v) in row.iter().enumerate() {
                words[4 * r + k] = *v;
                words[32 + 4 * k + r] = *v;
            }
        }
        (words[16], words[21]) = (1.5, 2.5);
        (words[24], words[25], words[27], words[30]) = (jitter[0], jitter[1], -1.0, near);
        words[48..51].copy_from_slice(&[-10.0, -20.0, -30.0]);
        let mut bytes = [0; VIEW];
        bytes.chunks_exact_mut(4).zip(words).for_each(|(b, w)| b.copy_from_slice(&w.to_le_bytes()));
        bytes
    }

    #[test]
    fn a_camera_is_known_by_its_constants() {
        let view = View::of(&constants(0.5, [0.01, -0.02], 0.1)).unwrap();
        assert_eq!((view.eye, view.jitter), ([10.0, 20.0, 30.0], [0.01, -0.02]));
        assert_eq!((view.projection[2], view.projection[3]), ([0.0, 0.0, 0.0, -1.0], [0.0, 0.0, 0.1, 0.0]));
        let m = view.of_world();
        let at: Vec<f32> = (0..3).map(|c| (0..3).map(|r| view.eye[r] * m[r][c]).sum::<f32>() + m[3][c]).collect();
        assert!(at.iter().all(|v| v.abs() < 1e-4), "{at:?}");
        assert!(view.moved([-0.01 * 0.5 * 200.0, -0.02 * 0.5 * 100.0], [200, 100]) && !view.moved([1.0, 1.0], [200, 100]));
        for broken in [0, 16, 27, 32] {
            let mut bytes = constants(0.5, [0.0; 2], 0.1);
            bytes[4 * broken..4 * broken + 4].copy_from_slice(&7f32.to_le_bytes());
            assert_eq!(View::of(&bytes).is_none(), broken != 16, "word {broken}");
        }
        assert_eq!(View::of(&[0; VIEW]), None);
    }

    fn made(all: &Textures, object: usize, [width, height]: [u32; 2], format: u32, flags: u32) -> Arc<Tex> {
        all.of(object, &[3, 0, 0, 0, width, 0, height, 1 | 1 << 16, format, 1, 0, 0, flags, 0]).unwrap()
    }

    fn fill(gpu: &Gpu, tex: &Tex, format: DXGI_FORMAT, bytes: usize, texel: impl Fn(u32, u32) -> u32) {
        let mut rows = vec![0u8; (PITCH * SIZE[1]) as usize];
        for y in 0..SIZE[1] {
            for x in 0..SIZE[0] {
                let at = (y * PITCH) as usize + x as usize * bytes;
                rows[at..at + bytes].copy_from_slice(&texel(x, y).to_le_bytes()[..bytes]);
            }
        }
        let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, rows.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&buffer, 0, &rows);
        gpu.copy_rows(&tex.resource, &buffer, format, SIZE, PITCH, true);
    }

    fn half(h: u16) -> f32 {
        let (e, m) = (i32::from(h >> 10 & 31), f32::from(h & 0x3ff));
        let v = if e == 0 { m * 2f32.powi(-24) } else { (1024.0 + m) * 2f32.powi(e - 25) };
        if h >> 15 != 0 { -v } else { v }
    }

    fn number(v: f32) -> u16 {
        if v.is_nan() {
            return 0x7e00;
        }
        let bits = v.to_bits();
        (bits >> 16 & 0x8000) as u16 | (((bits >> 23 & 0xff) as i32 - 112) as u16) << 10 | (bits >> 13 & 0x3ff) as u16
    }

    #[test]
    fn what_was_told_becomes_the_guides_of_the_picture_it_fits() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).unwrap();
        let [colour, facing, head_on] = [0x100usize, 0x200, 0x300].map(|o| made(&all, o, SIZE, 28, 5));
        let (depth, vectors) = (made(&all, 0x400, SIZE, 20, 2), made(&all, 0x500, SIZE, 34, 5));
        let half_size = SIZE.map(|s| s / 2);
        let far = made(&all, 0x600, half_size, 10, 5);
        let (light, through) = (made(&all, 0x700, SIZE, 61, 5), made(&all, 0x800, SIZE, 61, 5));
        let view = View::of(&constants(0.0, [0.0; 2], 0.1)).unwrap();
        let wanted = Wanted { render: SIZE, jitter: [0.0; 2], depth: &depth, vectors: &vectors, hdr: true, vectors_at_output: false };

        let mut told = Told::default();
        let why = |told: &Told, w: &Wanted, now| look(told, w, now).err().map(|m| m.why).unwrap_or_default();
        assert!(why(&told, &wanted, 100).contains("surfaces are not found"));
        let weak = |t: &Arc<Tex>| Arc::downgrade(t);
        told.surfaces.push_back(Surfaces { frame: 100, depth: depth.id, size: SIZE, textures: [weak(&colour), weak(&facing), weak(&head_on)] });
        assert!(look(&told, &wanted, 100).is_ok_and(|f| f.view.is_none() && f.mirrored.is_none()));
        let other = View { jitter: [0.5, 0.5], ..view };
        for (frame, view) in [(99, view), (100, other)] {
            told.cameras.push_back(Camera { frame, depth: depth.id, size: SIZE, drawn: true, view });
        }
        crate::render::rr_hit::tests::keep(Some((&far.resource, DXGI_FORMAT_R16G16B16A16_FLOAT, half_size)), depth.id, 100);
        let late = look(&told, &wanted, 100 + FRESH + 1).err().unwrap();
        assert!(late.why.contains("no surfaces") && late.since == Some(FRESH + 1));
        assert!(why(&told, &Wanted { hdr: false, ..wanted }, 100).contains("light"));
        assert!(look(&told, &wanted, 105).is_ok_and(|f| f.mirrored.is_none()));
        let found = look(&told, &wanted, 100).unwrap();
        assert!(found.view == Some(view) && found.textures().count() == 3 && found.mirrored.is_some());

        fill(&gpu, &colour, DXGI_FORMAT_R8G8B8A8_UNORM, 4, |_, y| match y {
            0 => 0,
            15 => 0x1300_00ff,
            _ => 0xff00_00ff,
        });
        fill(&gpu, &facing, DXGI_FORMAT_R8G8B8A8_UNORM, 4, |x, y| match (x, y) {
            (_, 0) => 0,
            (16.., _) => (0x800 << 12 | 0xfff) << 8 | 0x40,
            _ => (0x800 << 12 | 0xfff) << 8 | 0xc0,
        });
        fill(&gpu, &head_on, DXGI_FORMAT_R8G8B8A8_UNORM, 4, |_, y| if y == 0 { 0 } else { 0xff40_4080 });
        let distance = |x: u32, y: u32| if x >= 6 { 30.0 } else if (x, y) == (1, 4) { f32::NAN } else { -10.0 };
        let rows: Vec<u8> = (0..half_size[1])
            .flat_map(|y| {
                let mut row: Vec<u8> = (0..half_size[0]).flat_map(|x| [number(distance(x, y)), 0, 0, 0]).flat_map(u16::to_le_bytes).collect();
                row.resize(PITCH as usize, 0);
                row
            })
            .collect();
        let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, rows.len() as u64, D3D12_RESOURCE_FLAG_NONE);
        gpu.write_buffer(&buffer, 0, &rows);
        gpu.copy_rows(&far.resource, &buffer, DXGI_FORMAT_R16G16B16A16_FLOAT, half_size, PITCH, true);
        fill(&gpu, &depth, DXGI_FORMAT_R32_TYPELESS, 4, |x, _| if x < 12 { 0.01f32 } else { 0.001 }.to_bits());
        fill(&gpu, &light, DXGI_FORMAT_R8_UNORM, 1, |x, _| if x < 4 { 51 } else { 0 });
        fill(&gpu, &through, DXGI_FORMAT_R8_UNORM, 1, |_, y| if y < 4 { 102 } else { 0 });
        let color = made(&all, 0x900, SIZE, 26, 5);
        let beside = Beside { color: &color, masks: [Some(&light), Some(&through)], planes: [1000.0, 0.1], inverted: true };
        let mut out_guides = None;
        gpu.run(|l| out_guides = Some(super::guides(&gpu.device, l, &found, SIZE, &beside).unwrap()));
        let read = |t: &ID3D12Resource, format: DXGI_FORMAT, bytes: u32| {
            let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, (PITCH * SIZE[1]).into(), D3D12_RESOURCE_FLAG_NONE);
            gpu.copy_rows(t, &buffer, format, SIZE, PITCH, false);
            let rows = gpu.read_buffer(&buffer, 0, (PITCH * SIZE[1]).into());
            move |x: u32, y: u32| -> Vec<f32> {
                let at = (y * PITCH + x * bytes) as usize;
                rows[at..at + bytes as usize].chunks_exact(2).map(|b| half(u16::from_le_bytes([b[0], b[1]]))).collect()
            }
        };
        let near = |a: &[f32], b: &[f32]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 2e-3);
        let Guides { surfaces: [colours, mirrors, faces, hits], mask, color } = out_guides.unwrap();
        assert!(color.is_some());
        let (colours, mirrors, faces) = (read(&colours, FORMATS[0], 8), read(&mirrors, FORMATS[1], 8), read(&faces, FORMATS[2], 8));
        let hits = read(&hits, FORMATS[3], 2);
        assert!(near(&colours(5, 0), &[0.5, 0.5, 0.5, 1.0]) && near(&mirrors(5, 0), &[0.0, 0.0, 0.0, 1.0]) && near(&faces(5, 0), &[0.0; 4]) && hits(5, 0)[0] == 64.0);
        assert!(near(&colours(5, 5), &[1.0, 0.0, 0.0, 1.0]), "{:?}", colours(5, 5));
        assert!(near(&faces(5, 5), &[1.0, 0.0, 0.0, 1.0 - 192.0 / 255.0]), "{:?}", faces(5, 5));
        let (m, grey) = (mirrors(5, 5), mirrors(5, 15));
        assert!(m[0] > m[1] && m[1] == m[2] && m[1] > 0.0 && m[0] < 1.0, "{m:?}");
        assert!(grey[0] == grey[1] && grey[1] == grey[2] && (grey[0] - m[0]).abs() < 0.1, "{grey:?} {m:?}");
        let all = [hits(5, 5)[0], hits(3, 9)[0], hits(11, 9)[0], hits(13, 9)[0], hits(20, 9)[0]];
        assert!(all.iter().zip([10.0, 10.0, 10.0, 30.0, 64.0]).all(|(a, b)| (a - b).abs() < 0.05), "{all:?}");
        let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, (PITCH * SIZE[1]).into(), D3D12_RESOURCE_FLAG_NONE);
        gpu.copy_rows(&mask.unwrap(), &buffer, DXGI_FORMAT_R8_UNORM, SIZE, PITCH, false);
        let mask = gpu.read_buffer(&buffer, 0, (PITCH * SIZE[1]).into());
        assert_eq!([(0, 0), (0, 8), (8, 0), (8, 8)].map(|(x, y)| mask[(y * PITCH + x) as usize]), [102, 51, 102, 0]);
        crate::render::rr_hit::tests::keep(None, 0, 0);
        assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
    }

    #[test]
    fn the_engine_s_filters_stay_unless_the_variable_leaves_them_out() {
        assert_eq!(["", "1", "0", " Reflections "].map(left_out), [[false; 2], [false; 2], [true; 2], [true, false]]);
        assert_eq!([near_and_far([1000.0, 0.1]), near_and_far([0.0, 1.0]), near_and_far([0.1, f32::INFINITY])], [Some([0.1, 1000.0]), None, None]);
    }
}
