//! Fast simulation: distant and hidden people, traffic, objects and sound are updated less often,
//! which takes work off the processor in crowded streets. What is near the player, aimed at or
//! fighting in view keeps the title's own rate.
//!
//! Hooks go in through `larp_loader` ([`patch`]), the title's list of seen entities is where the
//! title has it, and the materials pass outside this option is the title's own ([`marks`]). Every
//! part compares the title's functions with their digests first and leaves the title's own in place
//! where one differs. So it is the last change of all ([`install`]): what others changed before is
//! seen.

mod crowd;
mod distant;
mod drivers;
mod effects;
mod marks;
mod parked;
mod parts;
mod passes;
mod patch;
mod pool;
mod seen;
mod textures;

use crate::engine::fast_simulation::patch::{Call, ReplaceError, replace_all};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

const HERTZ: [f32; 2] = [30.0, 15.0];
const LEVEL_HERTZ: [f32; 3] = [20.0, 12.0, 7.5];
const REACH: [f32; 4] = [0.0, 16.0, 40.0, 100.0];
const UNSEEN: f32 = 40.0;
const NEAR: f32 = 14.0;

const FIGHT_SEEN: f32 = 100.0;
const FIGHT_UNSEEN: f32 = 50.0;
const SEEN: u8 = 0xfb;
const PED: u8 = 3;
const SECTOR: f32 = 32.0;
const FRAME: usize = 0xabb_ef44;
const TURN: usize = 0xa94_378c;
const VIEWED: usize = 0xab7_5fb0;
const BLACKED: usize = 0x745_3ed0;
const CAMERA: u32 = 1;
const WIDE: f32 = 50.0;

/// Retail 1.0.2.1 camera director globals (same verified addresses as input cinematic detection).
const CAM_GAMEPLAY_DIRECTOR: usize = 0x099f_ece8;
const CAM_CINEMATIC_DIRECTOR: usize = 0x098c_1470;
const CAM_CINEMATIC_ALT_DIRECTOR: usize = 0x098c_1478;
const CAM_DOMINANT_DIRECTOR: usize = 0x098c_14e8;
const CAM_DIR_RENDER_STATE_OFF: u64 = 0x258;
const CAM_DIR_PAUSED_OFF: u64 = 0x25e;

/// Single-frame camera translation (meters) or FOV jump (degrees) treated as a camera cut.
const CAM_JUMP_METERS: f32 = 5.0;
const FOV_JUMP_DEGREES: f32 = 6.0;
/// Frames to keep full-detail simulation active after a cutscene ends or a camera cut fires.
const FULL_DETAIL_GRACE_FRAMES: u32 = 30;

#[repr(C)]
struct Manager {
    _head: [u8; 0x2c],
    nominal_step: f32,
    _scales: [u8; 0x38],
    slowest: f32,
    _waits: [u8; 0x28],
    rates: [f32; 4],
    _budget: [u8; 0x48],
    growth: f32,
    _shrink: [u8; 0x10],
    distances: [f32; 4],
}

#[repr(C)]
struct List {
    capacity: u32,
    count: u32,
    items: *mut Item,
}

#[repr(C)]
struct Item {
    entity: *const u8,
    cost: f32,
    _reserved: u32,
    score: f32,
    due: u8,
    seen: u8,
    _tail: [u8; 2],
}

const _: () = {
    assert!(std::mem::offset_of!(Manager, nominal_step) == 0x2c);
    assert!(std::mem::offset_of!(Manager, slowest) == 0x68);
    assert!(std::mem::offset_of!(Manager, rates) == 0x94);
    assert!(std::mem::offset_of!(Manager, growth) == 0xec);
    assert!(std::mem::offset_of!(Manager, distances) == 0x100);
    assert!(std::mem::offset_of!(List, items) == 8);
    assert!(std::mem::offset_of!(Item, score) == 0x10);
    assert!(std::mem::offset_of!(Item, seen) == 0x15);
    assert!(size_of::<Item>() == 0x18);
};

type Levels = unsafe extern "win64" fn(*mut Manager, *const List);
type PedData = unsafe extern "win64" fn(u32) -> *const u8;

struct Title {
    base: usize,
    levels: Levels,
    ped_data: PedData,
}

impl Title {
    fn camera(&self) -> *const u8 {
        (self.base + 0xa02_cf00) as *const u8
    }

    unsafe fn view(&self) -> f32 {
        unsafe { read(self.camera(), 0x90) }
    }
}

static TITLE: OnceLock<Title> = OnceLock::new();
static DIFFERENT: AtomicUsize = AtomicUsize::new(0);
static STEP: AtomicU32 = AtomicU32::new(0);
static PERIODS: [AtomicU8; 2] = [const { AtomicU8::new(1) }; 2];
static LEVEL_PERIODS: [AtomicU8; 3] = [const { AtomicU8::new(1) }; 3];
static FULL_DETAIL_ACTIVE: AtomicBool = AtomicBool::new(false);
static FULL_DETAIL_UNTIL: AtomicU32 = AtomicU32::new(0);
static CUT_EPOCH: AtomicU32 = AtomicU32::new(1);
static LAST_CAM_VALID: AtomicBool = AtomicBool::new(false);
static LAST_CAM: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

#[inline]
fn ptr_ok(p: u64) -> bool {
    (0x10000..0x0000_7fff_ffff_0000).contains(&p) && p & 7 == 0
}

#[inline]
unsafe fn director_rendering(dir: u64, dominant: u64) -> bool {
    if !ptr_ok(dir) {
        return false;
    }
    if dir == dominant {
        return true;
    }
    // SAFETY: pointer-validated `camBaseDirector*`.
    unsafe {
        let render_state = ((dir + CAM_DIR_RENDER_STATE_OFF) as *const u32).read_unaligned();
        let paused = ((dir + CAM_DIR_PAUSED_OFF) as *const u8).read();
        paused == 0 && render_state < 3
    }
}

/// True when a non-gameplay camera director (cutscene, scripted, or cinematic camera) owns the view.
unsafe fn non_gameplay_camera_in(base: usize) -> (bool, &'static str) {
    // SAFETY: `.data` globals of retail build 1.0.2.1 (or test arena).
    unsafe {
        let dominant = ((base + CAM_DOMINANT_DIRECTOR) as *const u64).read_unaligned();
        let gameplay = ((base + CAM_GAMEPLAY_DIRECTOR) as *const u64).read_unaligned();
        let cin_a = ((base + CAM_CINEMATIC_DIRECTOR) as *const u64).read_unaligned();
        let cin_b = ((base + CAM_CINEMATIC_ALT_DIRECTOR) as *const u64).read_unaligned();
        if director_rendering(cin_a, dominant) || director_rendering(cin_b, dominant) {
            return (true, "cinematic_director");
        }
        if ptr_ok(dominant) && ptr_ok(gameplay) && dominant != gameplay {
            return (true, "cutscene_or_script_director");
        }
        (false, "gameplay")
    }
}

/// Pure camera-cut check: returns true on position teleport (`>= 5 m`), FOV snap (`>= 6 deg`), or invalid camera state.
fn camera_cut(prev: [f32; 4], now: [f32; 4]) -> bool {
    if now.iter().any(|v| !v.is_finite())
        || prev.iter().any(|v| !v.is_finite())
        || !(1.0..179.0).contains(&now[3])
    {
        return true;
    }
    let dx = now[0] - prev[0];
    let dy = now[1] - prev[1];
    let dz = now[2] - prev[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    let dfov = (now[3] - prev[3]).abs();
    dist_sq >= CAM_JUMP_METERS * CAM_JUMP_METERS || dfov >= FOV_JUMP_DEGREES
}

/// True while cutscenes, black-screen transitions, or recent camera cuts suspend fast-simulation throttling.
#[inline]
pub(super) fn full_detail_active() -> bool {
    FULL_DETAIL_ACTIVE.load(Ordering::Acquire)
}

/// Monotonic generation bumped on every cutscene start or camera cut to invalidate cached texture/model throttling in O(1).
#[inline]
pub(super) fn cut_epoch() -> u32 {
    CUT_EPOCH.load(Ordering::Acquire)
}

unsafe fn update_full_detail(title: &Title) -> bool {
    // SAFETY: reads verified retail camera, frame, screen-fade, and director globals.
    unsafe {
        let frame = ((title.base + FRAME) as *const u32).read_volatile();
        let blacked = ((title.base + BLACKED) as *const u32).read_volatile() != 0;
        let (non_gameplay, dir_reason) = non_gameplay_camera_in(title.base);

        let cam = title.camera();
        let [x, y, z]: [f32; 3] = read(cam, 0x70);
        let sector: [i16; 2] = read(cam, 0x7c);
        let view = title.view();
        let now = [
            x + f32::from(sector[0]) * SECTOR,
            y + f32::from(sector[1]) * SECTOR,
            z,
            view,
        ];
        let had_prev = LAST_CAM_VALID.swap(true, Ordering::Relaxed);
        let mut prev = [0.0f32; 4];
        for (i, slot) in LAST_CAM.iter().enumerate() {
            prev[i] = f32::from_bits(slot.swap(now[i].to_bits(), Ordering::Relaxed));
        }
        let jumped = !had_prev || camera_cut(prev, now);

        let trigger_reason = if blacked {
            Some("screen_fade")
        } else if non_gameplay {
            Some(dir_reason)
        } else if jumped {
            Some("camera_cut")
        } else {
            None
        };

        if trigger_reason.is_some() {
            FULL_DETAIL_UNTIL.store(frame.wrapping_add(FULL_DETAIL_GRACE_FRAMES), Ordering::Release);
        }

        let until = FULL_DETAIL_UNTIL.load(Ordering::Acquire);
        let active = trigger_reason.is_some() || until.wrapping_sub(frame) as i32 > 0;
        let was_active = FULL_DETAIL_ACTIVE.swap(active, Ordering::AcqRel);

        if jumped || (active && !was_active) {
            CUT_EPOCH.fetch_add(1, Ordering::AcqRel);
        }
        if active != was_active {
            if active {
                tracing::info!(
                    reason = trigger_reason.unwrap_or("grace"),
                    "fast simulation: pausing throttling for cutscene/camera cut (full detail active)"
                );
            } else {
                tracing::info!("fast simulation: resuming normal gameplay throttling");
            }
        }
        active
    }
}

unsafe fn read<T: Copy>(at: *const u8, offset: usize) -> T {
    unsafe { at.add(offset).cast::<T>().read_unaligned() }
}

fn advance(step: f32) -> f32 {
    let step = step.clamp(0.002, 0.1);
    let held = f32::from_bits(STEP.load(Ordering::Relaxed));
    let smooth = if held > 0.0 {
        held + (step - held) * 0.05
    } else {
        step
    };
    STEP.store(smooth.to_bits(), Ordering::Relaxed);
    smooth
}

fn step() -> f32 {
    f32::from_bits(STEP.load(Ordering::Relaxed))
}

fn zoom(view: f32) -> f32 {
    (WIDE / view).max(1.0)
}

unsafe fn scaled(title: &Title, step: f32) -> f32 {
    let at = |rva: usize| unsafe { ((title.base + rva) as *const f32).read() };
    let (game, real) = (at(0xabb_ef4c), at(0xa94_3774));
    if real > 0.0 {
        step * (game / real).clamp(0.02, 1.0)
    } else {
        step
    }
}

fn periods(step: f32) -> [u8; 2] {
    steady(&PERIODS, HERTZ, step)
}

fn steady<const N: usize>(held: &[AtomicU8; N], hertz: [f32; N], step: f32) -> [u8; N] {
    std::array::from_fn(|i| {
        let wanted = 1.0 / (step * hertz[i]);
        let kept = held[i].load(Ordering::Relaxed);
        if (wanted - f32::from(kept)).abs() <= 0.65 {
            return kept;
        }
        let period = wanted.round().clamp(1.0, 63.0) as u8;
        held[i].store(period, Ordering::Relaxed);
        period
    })
}

unsafe fn distance_squared(a: *const u8, b: *const u8) -> f32 {
    unsafe {
        let within = [read::<[f32; 3]>(a, 0x70), read::<[f32; 3]>(b, 0x70)];
        let sector = [read::<[i16; 2]>(a, 0x7c), read::<[i16; 2]>(b, 0x7c)];
        let mut apart = 0.0;
        for i in 0..3 {
            let mut along = within[0][i] - within[1][i];
            if i < 2 {
                along += (f32::from(sector[0][i]) - f32::from(sector[1][i])) * SECTOR;
            }
            apart += along * along;
        }
        apart
    }
}

unsafe fn viewed(title: &Title, entity: *const u8, views: u32) -> bool {
    unsafe {
        let kind = usize::from(read::<u8>(entity, 0x30) & 31);
        let marks = ((title.base + VIEWED + kind * 16) as *const *const u32).read_volatile();
        if marks.is_null() {
            return true;
        }
        let index = read::<u32>(entity, 0x9c) as usize & 0x1_ffff;
        marks.add(index / 8).read_volatile() >> (index % 8 * 4) & views != 0
    }
}

unsafe fn fighting(title: &Title, entity: *const u8) -> Option<bool> {
    unsafe {
        if read::<u8>(entity, 0x30) != PED {
            return None;
        }
        let ped = (title.ped_data)(read(entity, 0x9c));
        if ped.is_null() {
            return None;
        }
        let mind: *const u8 = read(ped, 0x1078);
        if mind.is_null() {
            return Some(false);
        }
        let now = ((title.base + 0xa95_5174) as *const u32).read();
        let until: u32 = read(mind, 0x180);
        Some(
            until.wrapping_sub(now) as i32 > 0
                || read::<u32>(mind, 0x1a0).wrapping_add(read(mind, 0x1ac)) != 0,
        )
    }
}

unsafe fn player(title: &Title) -> *const u8 {
    unsafe { ((title.base + 0xab5_6e38) as *const *const u8).read() }
}

unsafe fn aimed_at(title: &Title, player: *const u8) -> [*const u8; 2] {
    unsafe {
        let ped = (title.ped_data)(read(player, 0x9c));
        let aim: *const u8 = if ped.is_null() {
            std::ptr::null()
        } else {
            read(ped, 0x10b0)
        };
        if aim.is_null() {
            [std::ptr::null(); 2]
        } else {
            [read(aim, 0x4e0), read(aim, 0xf70)]
        }
    }
}

unsafe fn keep_close(title: &Title, items: &mut [Item]) {
    unsafe {
        let player = player(title);
        if player.is_null() {
            return;
        }
        let targets = aimed_at(title, player);
        let unseen = (REACH[1] / UNSEEN) * (REACH[1] / UNSEEN);
        let every = REACH[1] * REACH[1];
        let often = REACH[2] * REACH[2] * 0.99;
        for item in items {
            if item.entity.is_null() {
                continue;
            }
            let seen = item.seen & SEEN != 0;
            if !seen {
                item.score *= unseen;
            }
            if item.score < every {
                continue;
            }
            if item.entity == player || targets.contains(&item.entity) {
                item.score = 0.0;
                continue;
            }
            let apart = distance_squared(item.entity, player);
            if seen && apart < NEAR * NEAR {
                item.score = 0.0;
            } else if seen && apart < FIGHT_SEEN * FIGHT_SEEN {
                if fighting(title, item.entity) == Some(true) {
                    item.score = 0.0;
                }
            } else if !seen
                && item.score > often
                && apart < FIGHT_UNSEEN * FIGHT_UNSEEN
                && fighting(title, item.entity) == Some(true)
            {
                item.score = often;
            }
        }
    }
}

unsafe fn items<'a>(list: *const List) -> &'a mut [Item] {
    unsafe {
        match (*list).count as usize {
            0 => &mut [],
            count => std::slice::from_raw_parts_mut((*list).items, count),
        }
    }
}

unsafe extern "win64" fn levels(manager: *mut Manager, list: *const List) {
    let title = TITLE.get().unwrap();
    unsafe {
        let step = advance(((title.base + 0xa94_3774) as *const f32).read());
        if update_full_detail(title) {
            (title.levels)(manager, list);
            return;
        }
        keep_close(title, items(list));
        let periods = steady(&LEVEL_PERIODS, LEVEL_HERTZ, step);
        let rates = (*manager).rates;
        let distances = (*manager).distances;
        let growth = (*manager).growth;
        let nominal = (*manager).nominal_step;
        for (i, period) in periods.into_iter().enumerate() {
            (*manager).rates[i + 1] = 1.0 / ((f32::from(period) + 0.5) * nominal);
        }
        (*manager).distances = REACH;
        (*manager).growth = 1.0;
        (title.levels)(manager, list);
        (*manager).rates = rates;
        (*manager).distances = distances;
        (*manager).growth = growth;
    }
}

unsafe fn same(base: usize, start: usize, end: usize, expected: &str) -> bool {
    let live = unsafe { std::slice::from_raw_parts((base + start) as *const u8, end - start) };
    // (The title is the process's own program here, so nobody changed where it reads its thread's data.)
    let same = blake3::hash(live).to_hex().as_str() == expected;
    if !same {
        DIFFERENT.fetch_add(1, Ordering::Relaxed);
        tracing::warn!("fast simulation: the title's code at +{start:#x} is not the code this was written for");
    }
    same
}

fn call(base: usize, name: &'static str, at: usize, target: usize, with: usize) -> Call<'static> {
    let [a, b, c, d] = (target as i32 - at as i32 - 5).to_le_bytes();
    Call {
        name,
        at: base + at,
        expected: [0xe8, a, b, c, d],
        with,
    }
}

fn place(what: &str, calls: &[Call<'_>]) -> Result<bool, ReplaceError> {
    match unsafe { replace_all(&[], calls) } {
        Ok(_) => Ok(true),
        Err(error @ ReplaceError::NotPutBack { .. }) => Err(error),
        Err(error) => {
            tracing::warn!(%error, "{what}: keeping the title's own");
            Ok(false)
        }
    }
}

unsafe fn rate_of(title: &Title, director: *const u8) -> *mut u8 {
    unsafe {
        let kind = ((title.base + 0xabb_e8d0) as *const u8).read();
        let first = director.add(0x18 + usize::from(kind) * 6);
        for i in 0..6 {
            let slot = first.add(i).read();
            if slot != 0x1e {
                return read(director, 0xa0 + usize::from(slot) * 8);
            }
        }
        std::ptr::null_mut()
    }
}

/// Puts it in if the setting `fast_simulation` (or `LARP_FAST_SIMULATION`, default on) asks for it.
/// Behind every other change of the title's code. An error: something is half changed, and the title must not start.
///
/// # Safety
/// The program of this build ([`crate::title::BUILD`]) is mapped at `base` and nothing of it runs yet; the settings are loaded.
pub unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: by contract.
    unsafe { install_if(crate::settings::fast_simulation(), base) }
}

unsafe fn install_if(enabled: bool, base: usize) -> Result<(), String> {
    const RETAIL: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
    if !enabled {
        tracing::info!("fast simulation: off");
        return Ok(());
    }
    if crate::title::BUILD != RETAIL {
        tracing::warn!("fast simulation: none for this build");
        return Ok(());
    }
    // SAFETY: by contract.
    unsafe { place_all(base) }.map_err(|e| format!("fast simulation: {e}"))?;
    let (placed, different) = (patch::placed(), DIFFERENT.load(Ordering::Relaxed));
    tracing::info!("fast simulation: on ({placed} places of the title's code changed, {different} functions differ)");
    Ok(())
}

unsafe fn place_all(base: usize) -> Result<(), ReplaceError> {
    let same = |start, end, expected| unsafe { same(base, start, end, expected) };
    let known = same(
        0x500_7760,
        0x500_7875,
        "426c465d876f13ef0887d91b1f7c25ff33ccb1b4cbf487217aae6f3025e46059",
    ) && same(
        0x500_7880,
        0x500_7aa7,
        "91e9bc05a7a0227079a806c9378a5479f66f7ed594044ecb27ac77c3edc79947",
    ) && same(
        0x14_12a0,
        0x14_16b7,
        "4508f7f6c587e329ae8a1595bd988568cd7efb83abb06690c1e9672ae68469da",
    ) && same(
        0x54a_67a0,
        0x54a_6db9,
        "618892912bbcbf85aa1b49469af80ee91d92c6493592b4841e67550a0e9de1cb",
    ) && same(
        0x4da_6540,
        0x4da_658b,
        "bc7112e28a700645c1f575a9e0a076650def43900f16fad7897e014ae489f2f2",
    );
    if !known {
        tracing::warn!("entity rates: keeping the title's own");
        return Ok(());
    }
    let title = unsafe {
        Title {
            base,
            levels: std::mem::transmute::<usize, Levels>(base + 0x14_12a0),
            ped_data: std::mem::transmute::<usize, PedData>(base + 0x4da_6540),
        }
    };
    if TITLE.set(title).is_err() {
        return Ok(());
    }
    let call = Call {
        name: "entity_rates",
        at: base + 0x500_77b1,
        expected: [0xe8, 0xea, 0x9a, 0x13, 0xfb],
        with: levels as *const () as usize,
    };
    match unsafe { replace_all(&[], &[call]) } {
        Ok(_) => unsafe {
            crowd::install(base)?;
            drivers::install(base)?;
            parts::install(base)?;
            passes::install(base)?;
            distant::install(base)?;
            textures::install(base)?;
            effects::install(base)?;
            seen::install(base)?;
            parked::install(base)
        },
        Err(error @ ReplaceError::NotPutBack { .. }) => Err(error),
        Err(error) => {
            tracing::warn!(%error, "entity rates: keeping the title's own");
            Ok(())
        }
    }
}

/// Captures pre-relocation function digests for hooks whose targets have data displacements
/// rewritten by `scene_queue::room()`.
pub(crate) unsafe fn verify_before_reloc(base: usize) {
    unsafe { seen::verify_before_reloc(base) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected number of patched sites on the retail build.
    const PLACES: usize = 104;

    #[test]
    fn a_period_holds_still_while_the_frame_time_wavers() {
        let held = [const { AtomicU8::new(1) }; 2];
        // 60 frames a second: 30 Hz is every second frame, 15 Hz every fourth.
        assert_eq!(steady(&held, HERTZ, 1.0 / 60.0), [2, 4]);
        // 65 and 55: wanted 2.17 and 1.83, 4.33 and 3.67, all within the slack.
        assert_eq!(steady(&held, HERTZ, 1.0 / 65.0), [2, 4]);
        assert_eq!(steady(&held, HERTZ, 1.0 / 55.0), [2, 4]);
        // 25 frames a second: nothing is slower than 30 Hz, the rest is every second frame.
        assert_eq!(steady(&held, HERTZ, 1.0 / 25.0), [1, 2]);
    }

    #[test]
    fn a_disabled_option_changes_nothing() {
        // Address 0 is not mapped: reading any code of the title's there would end the test.
        assert_eq!(unsafe { install_if(false, 0) }, Ok(()));
    }

    #[test]
    fn camera_cut_detects_teleports_and_fov_snaps_without_tripping_on_driving() {
        let base = [100.0, 200.0, 10.0, 50.0];
        // Normal high-speed movement (~2.5 m/frame, 1 deg FOV drift) stays throttled.
        assert!(!camera_cut(base, [102.5, 200.0, 10.0, 51.0]));
        // Cutscene shot cut or teleport (>= 5 m) triggers full detail.
        assert!(camera_cut(base, [105.1, 200.0, 10.0, 50.0]));
        // Instant lens / portrait zoom FOV snap (>= 6 deg) triggers full detail.
        assert!(camera_cut(base, [100.0, 200.0, 10.0, 43.5]));
        // Invalid/zero FOV triggers full detail.
        assert!(camera_cut(base, [100.0, 200.0, 10.0, 0.0]));
        assert!(camera_cut(base, [f32::NAN, 200.0, 10.0, 50.0]));
    }

    /// `HURRICANE_TEST_PROGRAM=<the game's exe>`: every function is the one this was written for, and every place takes its change. The
    /// program is laid out as Windows would, and none of it runs.
    #[test]
    #[ignore = "needs the game's program"]
    fn everything_fits_the_program() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        let file = std::fs::read(std::env::var_os("HURRICANE_TEST_PROGRAM").expect("HURRICANE_TEST_PROGRAM")).unwrap();
        let info = larp_pe::ImageInfo::parse(&file).unwrap();
        // SAFETY: memory of the test's own, as large as the program says it is, for good.
        let base = unsafe { VirtualAlloc(None, info.size_of_image as usize, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(base, 0);
        for s in &info.sections {
            let from = s.file_offset as usize;
            let bytes = &file[from..(from + s.file_size.min(s.virtual_size) as usize).min(file.len())];
            // SAFETY: a section lies in the image.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + s.rva as usize) as *mut u8, bytes.len()) };
        }
        unsafe { place_all(base) }.unwrap();
        println!("{} places changed, {} functions differ", patch::placed(), DIFFERENT.load(Ordering::Relaxed));
        assert_eq!((DIFFERENT.load(Ordering::Relaxed), patch::placed()), (0, PLACES));
    }
}
