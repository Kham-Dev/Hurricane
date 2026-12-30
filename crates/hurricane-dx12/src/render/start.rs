//! Puts the renderer together and in the engine's place (`docs/PC_RENDER.md`, "Switches").
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY};

use super::ahead::{Drawn, Wanted};
use super::card;
use super::compiled::{self, Compiled};
use super::desc::Pipeline;
use super::device::{self, Device, Parts};
use super::driver;
use super::engine::Engine;
use super::files::Files;
use super::frames;
use super::handles;
use super::hooks;
use super::met::Met;
use super::objects::Objects;
use super::pace::Pace;
use super::pack::Pack;
use super::pipelines::{Pipelines, kept_here};
use super::prepare;
use super::programs::Programs;
use super::recorder::Renderer;
use super::sampler_places;
use super::screen::{Asked, Screen};
use super::space::Space;
use super::submit::Submission;
use super::textures::Textures;
use super::views::{Views, Writer};
use crate::system::window;

/// The buffer of the tables' words: one for every persistent view, twice, and what draws of [`super::space`]'s frames in flight need besides.
const TABLES: u64 = 64 << 20;
/// Default pipeline compiler thread count (scales up to 12 on 16+ logical-processor CPUs).
const PIPELINE_THREADS: usize = 8;

fn pipeline_threads() -> usize {
    let lps = std::thread::available_parallelism().map_or(PIPELINE_THREADS, usize::from);
    if lps >= 16 { 12 } else { PIPELINE_THREADS }
}
/// Threads that lay out textures which came whole with their resource.
const LOAD_THREADS: usize = 2;
/// How long a draw waits for its pipeline before it is left out.
const WAIT: Duration = Duration::from_secs(5);
/// A turn of the pipelines ([`Pipelines::turn`]).
const TURN: Duration = Duration::from_secs(1);
/// When the driver compiled so many again that it had finished, it has lost some.
const LOST: u64 = 12;

/// Compute pipelines are prepared as soon as the engine creates them, behind what draws wait for.
fn compute_ahead() -> bool {
    std::env::var("LARP_PC_RENDER_COMPUTE_AHEAD").map_or(true, |v| v.trim() != "0")
}

/// Where this renderer finds its things.
#[derive(Clone)]
pub struct Places {
    /// The pack with the PC programs ([`super::pack`]). Beside it, with the ending `pipelines`, lies the list of the engine's pipelines.
    pub programs: PathBuf,
    /// The folder for what is kept of pipelines from run to run.
    pub pipelines: PathBuf,
}

/// The folder for what is kept of pipelines (`LARP_PC_RENDER_KEEP=0`: nothing is).
pub(super) fn folder(places: &Places) -> Option<PathBuf> {
    let kept = !std::env::var("LARP_PC_RENDER_KEEP").is_ok_and(|v| v.trim() == "0");
    kept.then(|| places.pipelines.join("pc"))
}

/// The lists of the engine's pipelines: what it was seen to create anywhere, a file beside the pack; what else it created on this PC ([`met`]), also
/// with the renderer before this one. (A few are created only where the game needs them, so no single run knows them all.)
pub(super) fn known(places: &Places) -> Vec<PathBuf> {
    vec![places.programs.with_extension("pipelines"), prepare::own_list(places), places.pipelines.join("created-pipelines.bin")]
}

/// What the driver made of pipelines in earlier runs, and what those drew with. Without a folder, or if somebody else is at its files, the renderer
/// does without: all is compiled at its first use.
pub(super) fn kept(device: &ID3D12Device, queue: &ID3D12CommandQueue, folder: Option<&Path>) -> (Option<Compiled>, Option<Drawn>, Vec<Wanted>) {
    let Some(folder) = folder else { return (None, None, Vec::new()) };
    let say = |why: String| tracing::warn!(why, "PC renderer: pipelines are not kept");
    let compiled = compiled::card(device).and_then(|head| {
        let opened = Compiled::open(folder, head)?;
        super::finished::game_in(folder, &head);
        Ok(opened)
    });
    let compiled = compiled.and_then(|all| sampler_places::hold(device, queue, folder).map(|()| all)).map_err(say).ok();
    if compiled.is_some() {
        // Keep AMD's implicit driver cache enabled even under Windows Developer Mode:
        // AMD stores compiled shader binaries there, so disabling it forces full recompiles on every launch.
        let off = if super::rays::maker(device) == super::rays::AMD {
            "stays on (required for compiled shader storage)"
        } else {
            driver::without_its_own(device)
        };
        tracing::info!(off, "PC renderer: compiled pipelines are kept in {}; the driver's own cache", folder.display());
    }
    match Drawn::open(folder) {
        Ok((drawn, before)) => (compiled, Some(drawn), before),
        Err(why) => {
            say(why);
            (compiled, None, Vec::new())
        }
    }
}

/// Whether non-readback render targets and depth textures rest in `DIRECT_QUEUE_COMMON`
/// (`Textures::on_one_queue`): default ON on AMD when all title work runs on the single graphics
/// queue (`one_queue`), or overridden via `LARP_PC_RENDER_NEAR=0|1`; never enabled with async compute.
fn rest_near(one_queue: bool, amd: bool, asked: Option<&str>) -> bool {
    one_queue
        && match asked.map(str::trim) {
            Some("0") => false,
            Some("1") => true,
            _ => amd,
        }
}

/// Replaces the engine's graphics functions. On an error the title must not be started: it would draw with half of each.
///
/// # Safety
/// `base` is where the build all of this is for is mapped, for good, and none of its code has run. Behind [`super::card`].
pub unsafe fn install(base: usize, places: &Places) -> Result<(), String> {
    let card::Card { device, graphics, .. } = card::get().ok_or("PC renderer: there is no device")?;
    let device = device.clone();
    let folder = folder(places);
    prepare::before_play(&device, places);
    let (compiled, drawn, before) = kept(&device, graphics, folder.as_deref());
    let mut pack = Pack::open(&places.programs)?.with_others(std::env::var_os("LARP_PC_RENDER_SWAP").map(Into::into));
    if super::amd_shaders::enabled() {
        let amd_root = places.pipelines.parent().unwrap_or(&places.pipelines).join("shaders-amd");
        let amd = super::amd_shaders::AmdShaders::new(
            &amd_root,
            card::is_rdna2(),
            larp_shader::emit::host_rx_9000(),
            card::supports_wave64(),
        );
        pack = pack.with_amd(amd);
    }
    let pack = Arc::new(pack);
    let most = std::env::var("LARP_PC_RENDER_PIPELINES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or_else(kept_here);
    let pipelines = Arc::new(Pipelines::with(&device, pack.clone(), pipeline_threads(), compiled)?.at_most(most).leaving(prepare::fallen(&device, places)));
    let space = Arc::new(Space::new(&device)?);
    let near = rest_near(
        crate::engine::threads::one_queue(),
        card::is_amd(),
        std::env::var("LARP_PC_RENDER_NEAR").ok().as_deref(),
    );
    tracing::info!(
        "PC renderer: targets and depth rest in {}",
        if near { "DIRECT_QUEUE_COMMON" } else { "COMMON" }
    );
    let textures = Arc::new(Textures::new(&device)?.on_one_queue(near));
    let tables = Arc::new(space.near(TABLES)?);
    let files = Files::new(&device)?;
    let views = Views::new(&device, space.clone(), textures.clone(), tables, files.clone())?;
    // A draw waits for its pipeline. What is left out may never come again: the engine fills tables its lighting divides by once, while it
    // starts, and draws into atlases when something appears.
    let wait = std::env::var("LARP_PC_RENDER_WAIT").ok().and_then(|ms| ms.trim().parse().ok()).map_or(WAIT, Duration::from_millis);
    let programs = Programs::new(pipelines.clone(), Box::new(device::described), wait).with_described_cache().noted_in(drawn);
    super::clock::start(&device);
    {
        let space = space.clone();
        super::crash::ask(Box::new(move |va| space.what_is(va)));
    }
    let lists = Arc::new(Submission::new(&device, graphics.clone(), space.mapper().clone())?);
    let screen = Arc::new(Screen::new(&device, lists.queue(0).clone(), textures.clone(), Box::new(Asked), |_| window::handle(), crate::panels::over)?);
    // SAFETY: the caller's.
    let engine = unsafe { Engine::at(base) };
    let met = Arc::new(Met::new(pack));
    let made: &'static Device = Box::leak(Device::new(Parts {
        objects: Objects::new(lists.clone(), screen.clone(), base),
        writer: Writer::new(views.clone(), engine.views),
        files: files.clone(),
        hears: views.clone(),
        met: met.clone(),
        // SAFETY: as above.
        memory: unsafe { crate::system::allocator(base) },
        pace: Pace::new(frames::cap, frames::active_fg_multiplier, frames::menu_cap_floor, frames::begins),
        ahead: compute_ahead().then(|| -> Box<dyn Fn(&Pipeline) + Send + Sync> {
            Box::new(move |of| {
                drop(pipelines.prepare(of, false));
            })
        }),
    }));
    super::libraries::device_is(made.address());
    let r = Arc::new(Renderer::new(&device, engine, space, textures, views.clone(), programs, lists.clone())?);
    let thread = |name: String, f: Box<dyn FnOnce() + Send>| {
        let rank = rank(&name, std::env::var("LARP_PC_RANKS").ok().as_deref());
        let f = move || {
            if rank != 0 {
                // SAFETY: the thread's own priority.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(rank)) };
            }
            f();
        };
        std::thread::Builder::new().name(name).spawn(f).map(drop).map_err(|e| format!("PC renderer: a thread: {e}"))
    };
    {
        let f = files.clone();
        thread("pc-files".into(), Box::new(move || f.work()))?;
    }
    for i in 0..LOAD_THREADS {
        let f = files.clone();
        thread(format!("pc-loads-{i}"), Box::new(move || f.work_loads()))?;
    }
    // (The functions in place of its streaming name textures by handles, and write views of them without the device.)
    if !handles::answer(files, Writer::new(views, r.engine.views)) {
        return Err("PC renderer: it is there already".into());
    }
    if let Some(folder) = folder {
        let known = known(places);
        thread("pc-met".into(), Box::new(move || met.work(&folder, &known)))?;
    }
    {
        let l = lists.clone();
        thread("pc-landed".into(), Box::new(move || l.work()))?;
        let l = lists.clone();
        thread("pc-lists".into(), Box::new(move || l.make_ready()))?;
    }
    {
        let (r, mapper) = (r.clone(), r.space.mapper().clone());
        thread("pc-memory".into(), Box::new(move || r.space.work()))?;
        thread("pc-mapping".into(), Box::new(move || mapper.work()))?;
    }
    {
        let (r, lists) = (r.clone(), lists.clone());
        let mut tell = std::env::var("LARP_PC_RENDER_LEARN").is_ok_and(|v| v.trim() == "0").then(|| device.clone());
        // AMD's driver keeps finished pipelines in separate cache files and may drop entries.
        let mut watched = (super::rays::maker(&device) == 0x1002).then(|| places.clone());
        let turns = move || {
            loop {
                std::thread::sleep(TURN);
                if r.programs.pipelines.stats().compiled_again >= LOST
                    && let Some(places) = watched.take()
                {
                    prepare::look_again(&places);
                }
                if let Some(Err(why)) = tell.as_ref().map(driver::learnt_nothing) {
                    tracing::warn!(why, "PC renderer: the driver goes on learning");
                    tell = None;
                }
                // SAFETY: a draw has a pipeline in its list, or is through with it, within microseconds; or the title stands still for good.
                unsafe { r.programs.turn(&|when| lists.through(when)) };
            }
        };
        thread("pc-pipelines".into(), Box::new(turns))?;
    }
    {
        let (r, own) = (r.clone(), prepare::own_list(places));
        let ahead = move || {
            let mut pending = r.programs.ahead(&before);
            match driver::wake(&device) {
                Ok(took) => tracing::info!("PC renderer: the driver's compiler is awake after {:.0} ms", took.as_secs_f64() * 1000.0),
                Err(why) => tracing::warn!(why, "PC renderer: the driver's compiler was not woken"),
            }
            tracing::info!("PC renderer: the driver and Windows have open here: {}", driver::said(&driver::files()));
            if !pending.is_empty() {
                let total = pending.len();
                for _ in 0..45 {
                    if pending.is_empty() || frames::world_drawn() {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    pending = r.programs.ahead(&pending);
                }
                let queued = total - pending.len();
                if queued > 0 {
                    tracing::info!(
                        queued,
                        remaining = pending.len(),
                        "PC renderer: pre-warmed AMD-native world pipelines during menu"
                    );
                }
            }
            let new = r.programs.keep(&own);
            if new > 0 {
                tracing::info!("PC renderer: {new} pipelines the last runs met are compiled and kept");
            }
        };
        thread("pc-ahead".into(), Box::new(ahead))?;
    }
    super::looks::start().map_err(|e| format!("PC renderer: a thread: {e}"))?;
    // SAFETY: as above, and no code of the title runs yet.
    unsafe { super::asked::install(base) };
    // SAFETY: as above, and no code of the title runs yet.
    unsafe { hooks::install(base, r, lists, screen, made) }.map_err(|e| format!("PC renderer: {e}"))?;
    tracing::info!("PC renderer: it is in the engine's place");
    Ok(())
}

/// Thread priorities for renderer worker threads so title workers cannot starve them for 10-20 ms.
fn rank(name: &str, asked: Option<&str>) -> i32 {
    const OWN: &[(&str, i32)] = &[("pc-mapping", 15), ("pc-files", 2), ("pc-memory", 1), ("pc-loads", 1)];
    let asked = asked
        .into_iter()
        .flat_map(|a| a.split(','))
        .filter_map(|a| a.split_once('='))
        .filter_map(|(n, r)| Some((n.trim(), r.trim().parse::<i32>().ok()?)));
    let known = |r: &i32| (-2..=2).contains(r) || *r == 15;
    asked
        .filter(|(n, r)| name.starts_with(n) && known(r))
        .map(|(_, r)| r)
        .last()
        .or_else(|| OWN.iter().find(|(n, _)| name.starts_with(n)).map(|&(_, r)| r))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_stands_as_high_as_somebody_asks() {
        let asked = Some("pc-mapping=15, pc-loads=1,pc-files=3,pc-x,pc-loads-1=-1");
        assert_eq!(["pc-mapping", "pc-loads-0", "pc-loads-1", "pc-files", "pc-x"].map(|n| rank(n, asked)), [15, 1, -1, rank("pc-files", None), 0]);
    }

    #[test]
    fn targets_rest_near_on_amd_single_queue_and_never_with_async_compute() {
        assert_eq!([true, false].map(|amd| rest_near(true, amd, None)), [true, false]);
        assert_eq!(
            [("0", true), ("1", false), (" 1 ", false), ("other", true)].map(|(asked, amd)| rest_near(true, amd, Some(asked))),
            [false, true, true, true]
        );
        assert!(![None, Some("1")].iter().any(|&asked| rest_near(false, true, asked)));
    }
}
