//! Everything compiled before play (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! What the driver makes of a pipeline is of use to that driver alone. So in a first start, with a new driver or with new programs, the game would
//! stand still at every first sight of something, for hours of play. As other games of the PC do, the start then has everything compiled that the
//! engine is known to create, and shows how far that is ([`waiting`]). Whoever does not want to wait goes on at once, and the next start goes on where
//! this one stopped.
//!
//! A process of its own does it ([`compile_everything`]), so that what the compiler takes and leaves behind is not the game's. It is this program once
//! more, from the same place: half of what is compiled Windows keeps for the program's path alone ([`driver`]), and says nowhere for what, so that is written
//! down here ([`Finished`]). The two processes share a [`Sheet`].
//!
//! On some cards the driver's compiler falls over a program, and the process with it. It is the other one, so the game is still there; but it would fall in
//! its turn when it draws with that program. So the sheet says what each thread is at ([`Sheet::begins`]). Another process then compiles those one by one,
//! and what it falls over once more is written down ([`Fallen`]) and left out, here and in the game, until there is another driver or another version.
//!
//! What AMD's driver has finished it writes into its files behind everybody's back, and what it had not written yet goes with a process that falls or ends. Then
//! it is written down as finished and is not there, and the game stands still for each. So after much was compiled another process has the driver make
//! all of it once more ([`have_all`]): that is over in no time for what is there. And when the game meets such ones, the next start does that
//! ([`look_again`]).
//!
//! And AMD's driver reads those files when a program first has to do with it. That is this side, before the other process fills them: it had the 111,419 pipelines
//! compiled in 7.5 minutes, another process found all of them there in 6 seconds, and the game compiled hundreds of them again while it was played (RX 7900 XT, 12-25). So
//! after much was compiled the game ends with a number that tells who started it to start it once more ([`starts_again`]).
//!
//! What is worse, where there were no such files yet, the process that compiled everything beside the game wrote nothing into those it made: 14 minutes, nothing said
//! no, and 0 MiB. The next process wrote from the first second on. That was so each of the three times it was tried; why is not known. So a process that does nothing else has them made first ([`opens`]).
//!
//! Whether something is missing takes two seconds to find out. So once nothing is, that is written down with all it depends on ([`Ready`]).
use std::cmp::Reverse;
use std::collections::{HashSet, VecDeque};
use std::ops::Deref;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

use super::ahead::{Wanted, in_order};
use super::compiled::{self, NAMELESS, Name};
use super::desc::Pipeline;
use super::driver::{Beside, Place};
use super::finished::Finished;
use super::pack::Pack;
use super::pipelines::{Missing, Pair, Pipelines, pair};
use super::start::{Places, folder, kept, known};
use super::{card, created, driver, trial};
use crate::panels::waiting::{self, Says, Wish};
use crate::system::{gone, roomy};

/// So many threads do it (1: all of the processor's but two), and then the process ends.
const COMPILES: &str = "LARP_PC_RENDER_COMPILE";
/// `0`: the start does not look whether something is missing.
const LOOKS: &str = "LARP_PC_RENDER_PREPARE";
/// For the process of [`opens`]: this is all it does.
const ONLY_OPENS: &str = "HURRICANE_ONLY_OPENS";
/// For the process that compiles: handles of the sheet and of the game's process.
const SHARED: &str = "HURRICANE_SHARED";

/// With less to do than this there is no window: it would be gone before anybody had read it. (See [`Far::work`]; here that is four seconds.)
const SEEN: u32 = 60_000;
/// Nor when it takes no longer than this. (On a slow drive it may take longer only to find out what is missing.)
const LONG: Duration = Duration::from_secs(6);
/// Until it says how much there is to do, the other process gives a sign of life within this time, or it is taken for one that hangs.
const SILENT: Duration = Duration::from_secs(120);
/// What a pipeline costs whose programs the driver has just had, as [`Pipelines::work`] counts.
const AGAIN: u32 = 3;
/// And one of which the first half is kept: so many times less than the whole.
const REST: u32 = 6;
/// How often each process looks at what the other says, and how often the log says how far it is.
const LOOK: Duration = Duration::from_millis(50);
const SAID: Duration = Duration::from_secs(10);
/// How long the other process has to end what it has begun when nobody wants to wait any more. (A few pipelines take the driver seconds.)
const PATIENCE: Duration = Duration::from_secs(12);
/// How long to wait for a killed or finished compiler process to exit before giving up (a driver stuck in kernel mode may never exit).
const LEAVES: Duration = Duration::from_secs(5);
/// Below this `pipelines.bin` size, Windows' D3DSCache file ratio is too noisy to judge.
const MIN_CODE_FOR_CACHE_RATIO: u64 = 512 << 20;
/// A healthy `D3DSCache` file is much smaller than `pipelines.bin` (often ~1/11); require at least 1/32.
const WHOLE_CACHE_PART: u64 = 32;

/// Whether Windows' `D3DSCache` file is large enough relative to `pipelines.bin` to trust it instead of keeping the driver's own cache active.
fn windows_cache_healthy(place_bytes: u64, code_bytes: u64) -> bool {
    code_bytes < MIN_CODE_FOR_CACHE_RATIO || place_bytes >= code_bytes / WHOLE_CACHE_PART
}

/// Separate log path beside `log` (`x-prepare.log`) so the compiler child never interleaves with the game's log.
fn own_log(log: &Path) -> Option<PathBuf> {
    Some(log.with_file_name(format!("{}-prepare.log", log.file_stem()?.to_str()?)))
}
/// How long the driver's own threads are waited for at the end.
const BETTERED: Duration = Duration::from_secs(30);
/// When so many could not be written, there is no room on the disk, and the rest would be compiled for nothing.
const LOST: u64 = 64;
/// `0`: nobody looks whether the driver has kept what it compiled.
const CHECKS: &str = "LARP_PC_RENDER_CHECK";
/// After so many were compiled that is looked at, and once more if there were as many as [`MANY`] to compile again; so often at the most.
const MUCH: u32 = if cfg!(test) { 12 } else { 1000 };
const MANY: u32 = 12;
/// If AMD's driver compiles this many fresh pipelines over this duration with < 1 MiB saved on disk, warn in the UI.
const KEEPS: (u32, Duration) = (300, Duration::from_secs(240));
const CHECKED: usize = 2;
/// One the driver should only have to be given back, and that took this long, was compiled once more.
pub(super) const COMPILED: Duration = Duration::from_millis(40);
/// Said by who starts the game: `1`: when it ends with [`STARTS`] it is started once more. `0`: this is that start, and nothing is compiled before play, whatever is missing.
const AGAIN_TOLD: &str = "HURRICANE_STARTS_AGAIN";
const STARTS: u32 = 75;
/// It is worth that for so many: a start takes ten seconds.
const WORTH: u32 = 100;
/// Of how many starts in a row each may have the next one look at everything.
const IN_A_ROW: u32 = 3;
/// How many the compiler may fall over before it is given up, and how often it may fall without anybody knowing over what.
const FALLEN: usize = 40;
const IN_VAIN: usize = 5;

// ---- Whether there is anything to do -----------------------------------------------------------------------------------------------------

/// What says that nothing is missing: for which card, driver and Direct3D, programs and lists that was so.
struct Ready {
    folder: PathBuf,
    /// One for each path the program is started from ([`Place`]).
    file: PathBuf,
    of: Name,
}

impl Ready {
    const TAG: &[u8; 8] = b"HPCDONE4";

    /// `head`: names the card and what belongs to it ([`compiled::card`]). `files`: a file that is another one has another length or time.
    fn new(folder: &Path, program: &Path, head: &[u8], files: &[PathBuf]) -> Ready {
        Self::new_with_salt(folder, program, head, files, &[])
    }

    fn new_with_salt(folder: &Path, program: &Path, head: &[u8], files: &[PathBuf], salt: &[u8]) -> Ready {
        let program = compiled::name(NAMELESS, program.to_string_lossy().to_lowercase().as_bytes());
        let of = files.iter().fold(compiled::name(NAMELESS, head), |of, file| {
            let is = std::fs::metadata(file).ok();
            let time = is.as_ref().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_nanos());
            compiled::name(compiled::name(of, &is.map_or(u64::MAX, |m| m.len()).to_le_bytes()), &time.to_le_bytes())
        });
        let of = if salt.is_empty() { of } else { compiled::name(of, salt) };
        Ready { folder: folder.to_owned(), file: folder.join(format!("ready-{:016x}.bin", program as u64)), of }
    }

    /// How long the list of what is kept is now.
    fn kept(&self) -> u64 {
        std::fs::metadata(self.folder.join(compiled::LIST)).map_or(0, |m| m.len())
    }

    fn code_bytes(&self) -> u64 {
        std::fs::metadata(self.folder.join(compiled::CODE)).map_or(0, |m| m.len())
    }

    /// (Somebody may have deleted what is kept: then the list is shorter than it was, or Windows' file is another one.)
    fn place(&self) -> Option<Place> {
        let have = std::fs::read(&self.file).unwrap_or_default();
        let have = have.strip_prefix(Self::TAG).and_then(|have| have.strip_prefix(&self.of.to_le_bytes()));
        let ([len, made, bytes], text) = have.and_then(|have| have.split_first_chunk::<24>()).map(|(numbers, text)| {
            let [len, made, bytes] = [0, 8, 16].map(|at| u64::from_le_bytes(numbers[at..at + 8].try_into().expect("eight bytes")));
            ([len, made, bytes], String::from_utf8_lossy(text).into_owned())
        })?;
        if len == 0 || self.kept() < len {
            return None;
        }
        // (The name of Windows' folder, and behind it the driver's files.)
        let (name, files) = text.split_once('\n').unwrap_or((&text, ""));
        if name.is_empty() {
            return Some(Place::default());
        }
        let place = Place { name: name.into(), made, bytes, beside: Beside::of_lines(files)? };
        let live_bytes = place.current_bytes()?;
        if !windows_cache_healthy(live_bytes, self.code_bytes()) {
            tracing::warn!(
                "PC renderer: Windows D3DSCache is only {} MiB for a {} MiB pipeline cache; keeping the driver's own shader cache active",
                live_bytes >> 20,
                self.code_bytes() >> 20
            );
            return Some(Place::default());
        }
        Some(place)
    }

    fn is(&self) -> bool {
        self.place().is_some()
    }

    /// `place`: where Windows keeps its half, if that is known.
    fn say(&self, place: Option<&Place>) -> std::io::Result<()> {
        let (name, made, bytes) = place.map_or(("", 0, 0), |p| (&*p.name, p.made, p.bytes));
        let numbers = [self.kept(), made, bytes].map(u64::to_le_bytes).concat();
        let files = place.map_or(String::new(), |p| format!("\n{}", p.beside.lines()));
        std::fs::write(&self.file, [&Self::TAG[..], &self.of.to_le_bytes(), &numbers, name.as_bytes(), files.as_bytes()].concat())
    }

    fn no_longer(&self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

// ---- What the driver's compiler falls over -----------------------------------------------------------------------------------------------

/// What it fell over on this PC, with this card, driver and version.
struct Fallen {
    file: PathBuf,
    of: Name,
    pairs: Vec<Pair>,
}

impl Fallen {
    /// `of`: as [`Ready`]'s. What was written down for another is of no account.
    fn read(folder: &Path, of: Name) -> Fallen {
        let file = folder.join("fallen.txt");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut lines = text.lines();
        let same = lines.next().is_some_and(|first| first == format!("{of:032x}"));
        let one = |line: &str| {
            let mut words = line.split(' ');
            let mut hash = || u64::from_str_radix(words.next()?, 16).ok();
            Some((hash()?, hash()?, hash()? != 0))
        };
        Fallen { file, of, pairs: lines.filter(|_| same).filter_map(one).collect() }
    }

    fn add(&mut self, one: Pair) -> std::io::Result<()> {
        self.pairs.push(one);
        let lines = self.pairs.iter().map(|(first, pixel, quad)| format!("{first:016x} {pixel:016x} {}\n", u8::from(*quad)));
        std::fs::write(&self.file, format!("{:032x}\n", self.of) + &lines.collect::<String>())
    }
}

/// The programs the driver's compiler falls over on this PC: no pipeline is to be made with them.
pub(super) fn fallen(device: &ID3D12Device, places: &Places) -> HashSet<Pair> {
    let (Some(folder), Ok(head)) = (folder(places), compiled::card(device)) else { return HashSet::new() };
    let these = Fallen::read(&folder, Ready::new(&folder, Path::new(""), &head, &depends(places)).of).pairs;
    if !these.is_empty() {
        tracing::warn!("PC renderer: nothing is drawn with {} pairs of programs: the driver's compiler falls over them", these.len());
    }
    these.into_iter().collect()
}

/// Finds out which pipeline a process fell over that compiles many at a time.
#[derive(Default)]
struct Culprits {
    /// To be compiled one by one before all others.
    suspects: Vec<Pair>,
    in_vain: usize,
}

impl Culprits {
    /// After it fell while it was at `making`. The one it fell over, if that is known now. Nothing at all: it is of no use to go on.
    fn after(&mut self, making: Vec<Pair>) -> Option<Option<Pair>> {
        if let [one] = making[..]
            && self.suspects.contains(&one)
        {
            self.suspects.retain(|s| *s != one);
            self.in_vain = 0;
            return Some(Some(one));
        }
        if making.is_empty() || self.in_vain == IN_VAIN {
            return None;
        }
        self.in_vain += 1;
        self.suspects = making;
        Some(None)
    }
}

// ---- What the two processes tell each other ----------------------------------------------------------------------------------------------

/// How far it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Far {
    /// So many of those the engine creates have been looked at, to find out what is missing.
    looked: u32,
    /// So many pipelines have to be compiled, and so many of them are.
    missing: u32,
    made: u32,
    /// The same by what they cost ([`Pipelines::work`]): half of them take the driver a few seconds, and one alone may take it fifteen.
    work: u32,
    done: u32,
    /// So many of those made the driver had to compile: it had not kept them.
    fresh: u32,
}

/// (Noughts at first.)
#[repr(C)]
struct Sheet {
    /// [`Far`], in its order.
    far: [AtomicU32; 6],
    /// The game wants to begin now.
    stop: AtomicU32,
    /// Everything is kept that can be.
    whole: AtomicU32,
    /// The files the driver and Windows keep something of it in: so many bytes, a line for each.
    len: AtomicU32,
    text: [AtomicU8; 16 << 10],
    /// What each thread compiles just now, a [`Pair`] or noughts. It still says so when the process is gone.
    making: [[AtomicU64; 3]; 256],
    /// The game's word for the other process: these one by one, before all others.
    suspects: [[AtomicU64; 3]; 256],
}

impl Sheet {
    fn is(&self, far: Far) {
        let Far { looked, missing, made, work, done, fresh } = far;
        self.far.iter().zip([looked, missing, made, work, done, fresh]).for_each(|(to, n)| to.store(n, Release));
    }

    fn far(&self) -> Far {
        let [looked, missing, made, work, done, fresh] = std::array::from_fn(|i| self.far[i].load(Acquire));
        Far { looked, missing, made, work, done, fresh }
    }

    fn pairs(of: &[[AtomicU64; 3]]) -> Vec<Pair> {
        let all = of.iter().map(|one| [0, 1, 2].map(|i| one[i].load(Acquire)));
        all.filter(|one| one[0] != 0).map(|[first, pixel, quad]| (first, pixel, quad != 0)).collect()
    }

    fn suspect(&self, these: &[Pair]) {
        for (to, &(first, pixel, quad)) in self.suspects.iter().zip(these) {
            to.iter().zip([first, pixel, quad.into()]).for_each(|(to, n)| to.store(n, Release));
        }
    }

    /// A thread begins to compile `one`; its place, for when it is through ([`Self::ends`]).
    fn begins(&self, (first, pixel, quad): Pair) -> Option<usize> {
        let at = self.making.iter().position(|m| m[0].compare_exchange(0, first, Acquire, Relaxed).is_ok())?;
        self.making[at][1].store(pixel, Release);
        self.making[at][2].store(quad.into(), Release);
        Some(at)
    }

    fn ends(&self, at: Option<usize>) {
        if let Some(at) = at {
            self.making[at][0].store(0, Release);
        }
    }

    /// (As many of them as there is room for.)
    fn write(&self, names: &[String]) {
        let mut len = 0;
        for name in names.iter().map(|n| format!("{n}\n")) {
            let Some(room) = self.text.get(len..len + name.len()) else { break };
            room.iter().zip(name.bytes()).for_each(|(to, byte)| to.store(byte, Relaxed));
            len += name.len();
        }
        self.len.store(len as u32, Release);
    }

    fn names(&self) -> Vec<String> {
        let len = (self.len.load(Acquire) as usize).min(self.text.len());
        let text: Vec<u8> = self.text[..len].iter().map(|b| b.load(Relaxed)).collect();
        String::from_utf8_lossy(&text).lines().map(str::to_owned).collect()
    }
}

/// A handle that goes with its owner.
struct Owned(HANDLE);
// SAFETY: a number for something of Windows' that any thread may use.
unsafe impl Send for Owned {}
// SAFETY: as above.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: ours, once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Owned {
    /// Its number, for a process that inherits it.
    fn number(&self) -> usize {
        self.0.0 as usize
    }
}

/// The sheet in this process, for as long as this lives.
struct Shared {
    memory: Owned,
    at: *const Sheet,
}
// SAFETY: a view of memory that is all atomics.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    /// A new one. A process started from here on can have it, too.
    fn new() -> Result<Shared, String> {
        let inherited = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, bInheritHandle: true.into(), ..Default::default() };
        // SAFETY: a plain creation: memory without a file or a name.
        let memory = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&inherited), PAGE_READWRITE, 0, size_of::<Sheet>() as u32, None) };
        Self::of(Owned(memory.map_err(|e| format!("memory for two processes: {e}"))?))
    }

    fn of(memory: Owned) -> Result<Shared, String> {
        // SAFETY: a view of all of it.
        let at = unsafe { MapViewOfFile(memory.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size_of::<Sheet>()) }.Value;
        if at.is_null() {
            return Err(format!("memory of two processes: {}", windows::core::Error::from_thread()));
        }
        Ok(Shared { memory, at: at.cast() })
    }
}

impl Deref for Shared {
    type Target = Sheet;

    fn deref(&self) -> &Sheet {
        // SAFETY: a view as large as a sheet, there as long as this; whatever its bytes are, they are one.
        unsafe { &*self.at }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the view made in `of`, once.
        let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() }) };
    }
}

// ---- The game's side ---------------------------------------------------------------------------------------------------------------------

/// Before the game begins: has everything compiled that is missing for this card, its driver and these programs. Whatever comes of it, the game can
/// begin behind this; what is not kept is compiled when it is first drawn with.
pub(super) fn before_play(device: &ID3D12Device, places: &Places) {
    let mut amd_salt = Vec::new();
    if super::amd_shaders::enabled() {
        let amd_root = places.pipelines.parent().unwrap_or(&places.pipelines).join("shaders-amd");
        let Some((count, bytes)) = super::amd_shaders::AmdShaders::cache_fingerprint(
            &amd_root,
            card::is_rdna2(),
            larp_shader::emit::host_rx_9000(),
            card::supports_wave64(),
        )
        .filter(|&(count, _)| count > 0) else {
            tracing::info!("PC renderer: AMD-native shader translator active (cold first launch); in-game shader preparation progress will track initial world load");
            return;
        };
        amd_salt.extend_from_slice(b"AMDREADY2");
        amd_salt.extend_from_slice(&count.to_le_bytes());
        amd_salt.extend_from_slice(&bytes.to_le_bytes());
        tracing::info!(cached_shaders = count, "PC renderer: AMD-native shader cache detected; pre-compiling cached AMD pipelines before play");
    }
    let Some(folder) = folder(places) else { return };
    // (Why there is no card to name is said where what is kept is opened.)
    let Ok(head) = compiled::card(device) else { return };
    if std::env::var(LOOKS).is_ok_and(|v| v.trim() == "0") {
        return;
    }
    let Ok(program) = std::env::current_exe() else { return };
    let ready = Ready::new_with_salt(&folder, &program, &head, &depends(places), &amd_salt);
    if let Some(place) = ready.place().filter(|p| !super::finished::has_lost(&folder, &head, p)) {
        let before = looked_again(&folder, ready.of);
        let _ = LOOKED.set((before, ready.of));
        if before < IN_A_ROW {
            // (The last run was content.)
            let _ = std::fs::remove_file(folder.join(AGAINS));
        }
        if !place.name.is_empty() {
            let read = move || {
                let began = Instant::now();
                match place.read_ahead() {
                    Ok(Some(bytes)) => tracing::info!(
                        "PC renderer: the finished programs' {} MiB are read, in {:.0} ms",
                        bytes >> 20,
                        began.elapsed().as_secs_f64() * 1000.0
                    ),
                    Ok(None) => tracing::info!("PC renderer: the finished programs are not read ahead: the PC has too little memory for that"),
                    Err(why) => tracing::info!("PC renderer: the finished programs are not read ahead: {why}"),
                }
            };
            let _ = std::thread::Builder::new().name("pc-reads-programs".into()).spawn(read);
        }
        return;
    }
    let told = std::env::var(AGAIN_TOLD).ok();
    if told.as_deref() == Some("0") {
        tracing::info!("PC renderer: this start is behind the one that compiled, and nobody waited for the rest: the next start goes on there");
        return;
    }
    if !roomy(&folder) {
        tracing::warn!("PC renderer: whether pipelines are missing is not looked at: there is too little room for them in {}", folder.display());
        return;
    }
    ready.no_longer();
    let _ = LOOKED.set((looked_again(&folder, ready.of), ready.of));
    let (began, mut speed) = (Instant::now(), Speed::default());
    let (mut tried, mut shown, mut said, mut last, mut fresh) = (false, false, false, Far::default(), 0);
    let amds = if super::rays::maker(device) == super::rays::AMD { driver::files_of_amds() } else { Vec::new() };
    let (mut compiles, mut asked) = (None::<Instant>, Instant::now());
    let mut look = |far: Far| {
        if far.made < last.made {
            compiles = None;
        }
        last = far;
        fresh = fresh.max(far.fresh);
        if !tried && (far.work >= SEEN || began.elapsed() >= LONG) {
            tried = true;
            shown = waiting::open();
        }
        if !said && far.missing > 0 {
            said = true;
            let n = far.missing;
            tracing::info!("PC renderer: {n} of the engine's pipelines are not finished for this driver, these programs and this place: that is done before play");
        }
        if !shown {
            return true;
        }
        if far.made > 0 && !amds.is_empty() {
            let since = *compiles.get_or_insert_with(Instant::now);
            if asked.elapsed() >= SAID {
                if keeps_nothing(far.fresh, since.elapsed(), || driver::has_of_program(&amds)) {
                    tracing::warn!("PC renderer: the driver has compiled {} pipelines and keeps nothing of them in its files", far.fresh);
                    waiting::says(Says::NotKept);
                }
                asked = Instant::now();
            }
        }
        waiting::at(far.done as f32 / far.work.max(1) as f32, speed.left(Instant::now(), far));
        let wish = waiting::wish();
        // (What the other process has begun may take some more seconds.)
        match wish {
            Wish::Wait => {}
            Wish::GoOn => waiting::begins(),
            Wish::End => waiting::over(),
        }
        wish == Wish::Wait
    };
    let other = || {
        let mut other = Command::new(&program);
        other.env(COMPILES, "1");
        if let Some(log) = std::env::var_os("LARP_LOG_FILE").and_then(|p| own_log(Path::new(&p))) {
            other.env("LARP_LOG_FILE", log);
        }
        other
    };
    if super::rays::maker(device) == super::rays::AMD && driver::are_new(&amds) {
        opens(other());
    }
    let mut fallen = Fallen::read(&folder, ready.of);
    // (Only a driver that has the finished code in files of its own.)
    let forget = |names: &[String]| Place::among(names).is_some_and(|place| !place.beside.is_empty() && Finished::forget(&folder, &place));
    let came = have_all(&other, &mut fallen, &mut look, &forget);
    let (Far { looked, missing, made, work, done, .. }, minutes) = (last, began.elapsed().as_secs_f64() / 60.0);
    match came {
        Ok((true, names)) => {
            tracing::info!("PC renderer: everything is compiled before play: {missing} pipelines, {minutes:.1} minutes");
            if let Err(why) = ready.say(Place::among(&names).as_ref()) {
                tracing::warn!("PC renderer: {}: {why}; the next start looks again", folder.display());
            }
        }
        Ok(_) if missing == 0 => {
            tracing::info!("PC renderer: {looked} pipelines were looked at in {minutes:.1} minutes, and nobody waited for the rest; the next start looks again");
        }
        Ok(_) => {
            let part = f64::from(done) / f64::from(work.max(1)) * 100.0;
            tracing::info!(
                "PC renderer: {made} of {missing} pipelines ({part:.0} % of the work) are compiled before play, {minutes:.1} minutes; the next start goes \
                 on there"
            );
        }
        Err(why) => tracing::warn!(why, "PC renderer: pipelines are not compiled before play"),
    }
    if shown && waiting::wish() == Wish::End {
        tracing::info!("the player closed the window before the game had begun");
        gone(0);
    }
    if starts_again(super::rays::maker(device), fresh, told.as_deref()) {
        tracing::info!("PC renderer: this process cannot see the {fresh} pipelines the driver has just got: the game ends here and is started once more");
        waiting::over();
        gone(STARTS);
    }
    // (It goes when the game's own window is there.)
    waiting::begins();
}

/// Has another process make the files the driver keeps finished code in, and end. (Whatever comes of it: the one that compiles is looked after by [`have_all`].)
fn opens(mut other: Command) {
    let began = Instant::now();
    let ended = other.env(ONLY_OPENS, "1").spawn().and_then(|mut other| {
        loop {
            if let Some(ended) = other.try_wait()? {
                return Ok(ended);
            }
            if began.elapsed() >= SILENT {
                other.kill()?;
            }
            std::thread::sleep(LOOK);
        }
    });
    match ended {
        Ok(ended) => tracing::info!("PC renderer: the driver had no files for finished code yet: a process of their own made them in {:.1} s ({ended})", began.elapsed().as_secs_f64()),
        Err(why) => tracing::warn!(%why, "PC renderer: the driver has no files for finished code yet, and no process could make them"),
    }
}

/// Whether the driver compiled `fresh` pipelines over `time` without keeping meaningful bytes on disk.
fn keeps_nothing(fresh: u32, time: Duration, has: impl FnOnce() -> Option<u64>) -> bool {
    fresh >= KEEPS.0 && time >= KEEPS.1 && has().is_some_and(|bytes| bytes < driver::NEW)
}

/// Whether the game is to be started once more behind `fresh` pipelines another process compiled.
fn starts_again(maker: u32, fresh: u32, told: Option<&str>) -> bool {
    maker == super::rays::AMD && fresh >= WORTH && told == Some("1")
}

/// What the names of kept pipelines come from: the programs, and the lists that do not grow while the game runs. (This PC's own is looked at beside
/// the game: [`Programs::keep`](super::programs::Programs::keep).)
fn depends(places: &Places) -> Vec<PathBuf> {
    let own = own_list(places);
    std::iter::once(places.programs.clone()).chain(known(places).into_iter().filter(|list| *list != own)).collect()
}

/// This PC's own list ([`super::met`]).
pub(super) fn own_list(places: &Places) -> PathBuf {
    places.pipelines.join("pc").join(super::met::PIPELINES)
}

/// Why another process did not do it.
#[derive(Debug)]
struct Ended {
    why: String,
    /// What it was at, if it fell.
    making: Vec<Pair>,
}

impl From<String> for Ended {
    fn from(why: String) -> Ended {
        Ended { why, making: Vec::new() }
    }
}

/// [`persist`], and then the same once more, to find out whether the driver has kept what it compiled: `forget` has all of it looked at as if nothing were finished, and says
/// whether there is anything to find out.
fn have_all(
    other: &dyn Fn() -> Command,
    fallen: &mut Fallen,
    look: &mut dyn FnMut(Far) -> bool,
    forget: &dyn Fn(&[String]) -> bool,
) -> Result<(bool, Vec<String>), String> {
    let off = std::env::var(CHECKS).is_ok_and(|v| v.trim() == "0");
    for time in 0.. {
        // (Of all processes there were, if some fell.)
        let mut fresh = 0;
        let mut heard = |far: Far| {
            fresh = fresh.max(far.fresh);
            look(far)
        };
        if time > 0 {
            waiting::says(Says::Checks);
        }
        let came = persist(other, fallen, &mut heard)?;
        if time > 0 {
            tracing::info!("PC renderer: looked at once more: the driver had not kept {fresh} of the pipelines it had compiled");
        }
        let enough = fresh < if time == 0 { MUCH } else { MANY };
        if !came.0 || off || enough || time == CHECKED || !forget(&came.1) {
            return Ok(came);
        }
    }
    unreachable!("it ends after some times")
}

/// Beside the lists of what is finished: how many starts in a row found that some of it is not.
const AGAINS: &str = "looked-again.txt";
/// The same, as it was when this start began, and for which driver and programs.
static LOOKED: OnceLock<(u32, Name)> = OnceLock::new();

fn looked_again(folder: &Path, of: Name) -> u32 {
    let said = std::fs::read_to_string(folder.join(AGAINS)).unwrap_or_default();
    said.split_once(' ').filter(|(_, whose)| *whose == format!("{of:032x}")).and_then(|(n, _)| n.parse().ok()).unwrap_or(0)
}


/// 3f038a6, GPL v3, where 2,835 were missing on an RX 9070 XT after its compiler had fallen.)
pub(super) fn look_again(places: &Places) {
    let (Some(folder), Some(&(before, of))) = (folder(places), LOOKED.get()) else { return };
    match forget_all(&folder, before, of) {
        true => tracing::warn!("PC renderer: the driver compiles much again that it had finished: the next start has it look at everything before play"),
        false => tracing::warn!("PC renderer: the driver compiles much again that it had finished, start after start: it does not keep it, and nothing is done about that"),
    }
}

/// `before`: so many starts in a row did it already. Whether it was of any use to do it again.
fn forget_all(folder: &Path, before: u32, of: Name) -> bool {
    if before >= IN_A_ROW {
        return false;
    }
    for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        if name.ends_with(".bin") && (name.starts_with("ready-") || name.starts_with("finished-")) {
            let _ = std::fs::remove_file(file.path());
        }
    }
    let _ = std::fs::write(folder.join(AGAINS), format!("{} {of:032x}", before + 1));
    true
}

/// [`by_another`], by one process after another where the driver's compiler falls over something: what that is comes to `fallen`, and the rest is compiled.
fn persist(other: &dyn Fn() -> Command, fallen: &mut Fallen, look: &mut dyn FnMut(Far) -> bool) -> Result<(bool, Vec<String>), String> {
    let mut culprits = Culprits::default();
    loop {
        let Ended { why, making } = match by_another(other(), &culprits.suspects, look) {
            Ok(came) => return Ok(came),
            Err(ended) => ended,
        };
        let n = making.len();
        match culprits.after(making) {
            Some(Some(one)) if fallen.pairs.len() < FALLEN => {
                tracing::warn!(why, "PC renderer: the driver's compiler falls over {:016x} with {:016x}: nothing is drawn with them", one.0, one.1);
                fallen.add(one).map_err(|e| format!("{}: {e}", fallen.file.display()))?;
            }
            Some(None) => tracing::warn!(why, "PC renderer: the driver's compiler fell; the {n} pipelines it was at are compiled one by one now"),
            _ => return Err(why),
        }
    }
}

/// Has another process compile ([`compile_everything`]), `suspects` before all others. `look` gets how far it is, again and again, and says whether to go on. Then whether everything
/// is finished that can be, and the files the driver and Windows have of it.
fn by_another(mut other: Command, suspects: &[Pair], look: &mut dyn FnMut(Far) -> bool) -> Result<(bool, Vec<String>), Ended> {
    let sheet = Shared::new()?;
    sheet.suspect(suspects);
    // SAFETY: a handle of this process that says no more than whether it still runs; one started from here on can have it.
    let own = Owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, true, std::process::id()) }.map_err(|e| format!("a handle of this process: {e}"))?);
    other.env(SHARED, format!("{},{}", sheet.memory.number(), own.number())).creation_flags(BELOW_NORMAL_PRIORITY_CLASS.0);
    let mut other = other.spawn().map_err(|e| format!("another process: {e}"))?;
    let ((mut heard, mut last), mut stopped, mut killed) = ((Instant::now(), Far::default()), None::<Instant>, None::<Instant>);
    let ended = loop {
        match other.try_wait() {
            Ok(None) => {}
            Ok(Some(ended)) => break Some(ended),
            Err(e) => {
                let _ = other.kill();
                return Err(format!("the process that compiles: {e}").into());
            }
        }
        let far = sheet.far();
        if far != last {
            (heard, last) = (Instant::now(), far);
        }
        if !look(far) && stopped.is_none() {
            sheet.stop.store(1, Release);
            stopped = Some(Instant::now());
        }
        // (Later on one pipeline alone may take a slow processor longer than that, and there is a window to say so.)
        let hangs = far.missing == 0 && heard.elapsed() > SILENT;
        if killed.is_none() && (hangs || stopped.is_some_and(|since| since.elapsed() > PATIENCE)) {
            let _ = other.kill();
            killed = Some(Instant::now());
        }
        if killed.is_some_and(|since| since.elapsed() >= LEAVES) {
            tracing::warn!("PC renderer: the process that compiles did not exit within {} s after stop; continuing without waiting", LEAVES.as_secs());
            break None;
        }
        std::thread::sleep(LOOK);
    };
    look(sheet.far());
    let names = sheet.names();
    let freed = driver::forget(&names);
    if freed > 0 {
        tracing::info!("PC renderer: {} MiB that the driver had kept of the same are deleted", freed >> 20);
    }
    match (sheet.whole.load(Acquire) != 0, ended.is_some_and(|e| e.success()) || stopped.is_some()) {
        (whole, true) => Ok((whole, names)),
        (_, false) => {
            let Some(ended) = ended else {
                return Err(Ended {
                    why: "the process that compiles did not exit after hanging".to_owned(),
                    making: Sheet::pairs(&sheet.making),
                });
            };
            // (An error of ours has a small number, an exception one with the highest bit.)
            let fell = ended.code().is_some_and(|code| code < 0);
            Err(Ended { why: format!("the process that compiles ended with {ended}"), making: if fell { Sheet::pairs(&sheet.making) } else { Vec::new() } })
        }
    }
}

/// How fast it goes, by the last half minute.
#[derive(Default)]
struct Speed(VecDeque<(Instant, u32)>);

impl Speed {
    /// How long the rest takes; nothing: that is not known yet.
    fn left(&mut self, now: Instant, Far { done, work, .. }: Far) -> Option<Duration> {
        const BACK: Duration = Duration::from_secs(30);
        const FIRST: Duration = Duration::from_secs(5);
        if self.0.back().is_none_or(|(then, _)| now - *then >= Duration::from_secs(1)) {
            self.0.push_back((now, done));
        }
        while self.0.get(1).is_some_and(|(then, _)| now - *then >= BACK) {
            self.0.pop_front();
        }
        let &(then, was) = self.0.front()?;
        let (time, made) = (now - then, done.saturating_sub(was));
        (time >= FIRST && made > 0).then(|| time.mul_f64(f64::from(work.saturating_sub(done)) / f64::from(made)))
    }
}

// ---- The other process -------------------------------------------------------------------------------------------------------------------

/// Whether this process only compiles, and on how many threads.
pub fn only_compiles() -> Option<usize> {
    match std::env::var(COMPILES).ok()?.trim().parse().ok()? {
        0 => None,
        1 => Some(std::thread::available_parallelism().map_or(4, |n| n.get().saturating_sub(2)).max(1)),
        n => Some(n),
    }
}

/// The game that started this process.
struct ByGame {
    sheet: Shared,
    process: Owned,
}

impl ByGame {
    /// (Without one somebody started the step by hand.)
    fn handed() -> Option<ByGame> {
        let of = std::env::var(SHARED).ok()?;
        let (sheet, process) = of.split_once(',')?;
        let [sheet, process] = [sheet, process].map(|n| n.parse::<usize>().ok().map(|n| Owned(HANDLE(n as *mut _))));
        Some(ByGame { sheet: Shared::of(sheet?).inspect_err(|why| tracing::warn!(why, "nobody hears how far it is")).ok()?, process: process? })
    }

    /// Tells it how far it is. Whether it wants more. (If it is gone, so is this process.)
    fn goes_on(&self, far: Far) -> bool {
        self.sheet.is(far);
        // SAFETY: a handle that is ours.
        if unsafe { WaitForSingleObject(self.process.0, 0) } != WAIT_TIMEOUT {
            tracing::info!("the game that wanted this is gone");
            gone(0);
        }
        self.sheet.stop.load(Acquire) == 0
    }
}

/// Compiles everything that is missing. This is all such a process does; behind [`super::card`].
pub fn compile_everything(places: &Places, threads: usize) -> Result<(), String> {
    super::filling::watch(super::filling::Memory::is_too_much);
    let card::Card { device, graphics, .. } = card::get().ok_or("PC renderer: there is no device")?;
    if std::env::var_os(ONLY_OPENS).is_some() {
        driver::wake(device)?;
        let files = driver::files_of_amds();
        tracing::info!("PC renderer: this process only has the driver make its files: {}", driver::said(&files));
        return Ok(());
    }
    let (compiled, _, drawn) = kept(device, graphics, folder(places).as_deref());
    let compiled = compiled.ok_or("PC renderer: pipelines cannot be kept")?;
    let finished = finished(device, folder(places).as_deref());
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
    pack.read_ahead();
    let pipelines = Pipelines::with(device, Arc::new(pack), 0, Some(compiled))?.finishing(finished).leaving(fallen(device, places));
    if let Some(over) = trial::asked(&pipelines, &drawn, &known(places), threads) {
        return over;
    }
    let threads = if card::is_amd() && std::env::var(COMPILES).ok().as_deref().map(str::trim) == Some("1") {
        threads.min(12)
    } else {
        threads
    };
    work(pipelines, &known(places), drawn, threads, ByGame::handed(), folder(places).as_deref())
}

/// What Windows has finished of what is kept in `folder`, for this program.
fn finished(device: &ID3D12Device, folder: Option<&Path>) -> Option<Finished> {
    let folder = folder?;
    let is_amd = super::rays::maker(device) == super::rays::AMD;
    // Disable NVIDIA's implicit driver cache before waking the compiler so the driver does not
    // latch onto its private cache process-wide and leave Windows `D3DSCache` empty.
    let mut place = None;
    let woke = if is_amd {
        driver::wake(device).map(|_| {
            place = Place::among(&driver::files_of_amds());
            place.is_some()
        })
    } else {
        driver::woken_without_its_own(
            |on| {
                driver::its_own(device, on);
            },
            || {
                driver::wake(device).map(|_| {
                    place = Place::among(&driver::files());
                    place.is_some()
                })
            },
        )
    };
    woke.inspect_err(|why| tracing::warn!(why, "PC renderer: the driver's compiler")).ok()?;
    let Some(place) = place else {
        tracing::info!("PC renderer: Windows keeps nothing for this driver");
        return None;
    };
    let opened = compiled::card(device).and_then(|head| {
        super::finished::settles(folder, &head, &place);
        Finished::open(folder, &head, &place).map_err(|e| e.to_string())
    });
    opened.inspect_err(|why| tracing::warn!(why, "PC renderer: what is finished cannot be written down")).ok()
}

fn work(pipelines: Pipelines, lists: &[PathBuf], drawn: Vec<Wanted>, threads: usize, game: Option<ByGame>, folder: Option<&Path>) -> Result<(), String> {
    let first = Place::among(&driver::files()).unwrap_or_default().beside;
    let (said, whole) = all(&pipelines, lists, drawn, threads, game.as_ref().map(|g| &*g.sheet), &|far| game.as_ref().is_none_or(|g| g.goes_on(far)))?;
    // (While they are open.)
    let files = driver::files();
    let gone = first.gone();
    if !gone.is_empty() {
        tracing::warn!("PC renderer: the driver let go of files while it compiled, and of what was finished in them: {}", gone.join("; "));
    }
    if let (Some(folder), Some(place)) = (folder, Place::among(&files)) {
        // (Not written: then the next start looks at everything again.)
        let _ = Finished::note(folder, &place).inspect_err(|why| tracing::warn!(%why, "PC renderer: the driver's files are not written down"));
    }
    // Behind this all of it is on disk.
    drop(pipelines);
    if let Some(game) = &game {
        game.sheet.write(&files);
        game.sheet.whole.store(whole.into(), Release);
    }
    tracing::info!("PC renderer: the driver and Windows have something of it in: {}", driver::said(&files));
    let end = if whole { "every pipeline is compiled and there is nothing else to do" } else { "not every pipeline is compiled" };
    tracing::info!("PC renderer: {end}: {said}");
    Ok(())
}

/// Compiles every pipeline the engine is known to create (`lists`: [`created`]; one that is not there is passed over) that is not kept on disk yet.
/// It can be broken off at any time: what is written stays. `sheet`: says what goes first, and gets what each thread is at. `look` gets how far it is, again and again, and says whether to go on. What came of it, in
/// words, and whether it came to its end.
fn all(
    pipelines: &Pipelines,
    lists: &[PathBuf],
    drawn: Vec<Wanted>,
    threads: usize,
    sheet: Option<&Sheet>,
    look: &dyn Fn(Far) -> bool,
) -> Result<(String, bool), String> {
    let mut listed = Vec::new();
    for list in lists.iter().filter(|l| l.exists()) {
        match created::pipelines(list) {
            Ok(some) => listed.extend(some),
            Err(why) => tracing::warn!(why, "PC renderer: a list of pipelines is passed over"),
        }
    }
    if listed.is_empty() {
        return Err(format!("no list of the engine's pipelines is there: {lists:?}"));
    }
    let wanted = in_order(listed, drawn);
    let (failed, missing) = (Mutex::new(Vec::<String>::new()), Mutex::new(Vec::<(usize, Missing)>::new()));
    let skipped_unready = AtomicUsize::new(0);
    let mut looks = |n: usize| look(Far { looked: n as u32, ..Far::default() });
    let looked = each(wanted.len(), threads, &mut looks, &|i| {
        if !pipelines.pack_ready(&wanted[i].1.0, wanted[i].1.1) {
            skipped_unready.fetch_add(1, Relaxed);
            return;
        }
        match pipelines.missing(&wanted[i].1.0, wanted[i].1.1) {
            Ok(Missing::Nothing) => {}
            Ok(what) => lock(&missing).push((i, what)),
            Err(why) => lock(&failed).push(why),
        }
    });
    let unready = skipped_unready.load(Relaxed);
    if unready > 0 {
        tracing::info!(
            unready,
            total = wanted.len(),
            "PC renderer: AMD-native shader cache is partial; deferring ready marker until remaining shaders are translated"
        );
    }
    let mut missing = missing.into_inner().unwrap_or_else(PoisonError::into_inner);
    missing.sort_unstable_by_key(|(i, _)| *i);
    let there = wanted.len() - missing.len() - lock(&failed).len();
    let mut turn = in_turn(&wanted, &missing, &|of| pipelines.work(of));
    let suspects = sheet.map_or(Vec::new(), |sheet| Sheet::pairs(&sheet.suspects));
    let named = |i: usize| pair(&wanted[i].1.0, wanted[i].1.1);
    turn.sort_by_key(|&(i, _)| !suspects.contains(&named(i)));
    let alone = turn.iter().take_while(|&&(i, _)| suspects.contains(&named(i))).count();
    let work: u32 = turn.iter().map(|(_, work)| work).sum();
    let (done, took, fresh, began) = (AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), Instant::now());
    let rest: HashSet<usize> = missing.iter().filter(|(_, what)| *what == Missing::Rest).map(|(i, _)| *i).collect();
    let said = |made: usize| {
        let (done, took, minutes, failed) = (done.load(Relaxed), took.load(Relaxed), began.elapsed().as_secs_f64() / 60.0, lock(&failed));
        format!(
            "{made} of {} compiled in {minutes:.1} minutes, {:.0} % of the work ({done} ms expected, {took} on {threads} threads), {there} of {} were \
             there, {} cannot be; {}{}",
            turn.len(),
            f64::from(done) / f64::from(work.max(1)) * 100.0,
            wanted.len(),
            failed.len(),
            pipelines.kept(),
            failed.first().map_or(String::new(), |f| format!("; the first that cannot be: {f}"))
        )
    };
    let (mut last, mut at) = (Instant::now(), 0);
    let mut looks = |made: usize| {
        at = made;
        if last.elapsed() >= SAID {
            last = Instant::now();
            tracing::info!("PC renderer: compiling before play: {}", said(made));
        }
        let far = Far { looked: wanted.len() as u32, missing: turn.len() as u32, made: made as u32, work, done: done.load(Relaxed), fresh: fresh.load(Relaxed) };
        look(far) && pipelines.not_kept() < LOST
    };
    let compile = |k: usize| {
        let (i, work) = turn[k];
        let (_, (of, quad)) = &wanted[i];
        let began = Instant::now();
        let at = sheet.and_then(|sheet| sheet.begins(named(i)));
        #[cfg(test)]
        tests::falls_over(named(i));
        if let Err(why) = pipelines.keep(of, *quad) {
            lock(&failed).push(why);
        }
        if let Some(sheet) = sheet {
            sheet.ends(at);
        }
        took.fetch_add(began.elapsed().as_millis() as u32, Relaxed);
        if !rest.contains(&i) || began.elapsed() >= COMPILED {
            fresh.fetch_add(1, Relaxed);
        }
        done.fetch_add(work, Relaxed);
    };
    let whole = looked
        && each(alone, 1, &mut looks, &compile)
        && each(turn.len() - alone, threads, &mut |made| looks(alone + made), &|k| compile(alone + k));
    if whole && !turn.is_empty() {
        // (What it gives Windows it betters behind everybody's back.)
        let since = Instant::now();
        driver::quiet(&mut |_| since.elapsed() < BETTERED && looks(turn.len()));
    }
    if pipelines.not_kept() >= LOST {
        tracing::warn!("PC renderer: what is compiled cannot be written: is the disk full?");
    }
    Ok((said(at), whole && unready == 0))
}

/// The order to compile `missing` in (places in `wanted`: [`in_order`]), each with what it costs.
///
/// When the driver has just had the programs of a pipeline it is through with it in no time; but two threads with the same programs at the same time do
/// all of it twice. So of what is wanted alike, one with each pair of programs goes first, and of these the largest: the game would stand still for
/// longest because of them, and at the end the last of them would keep everybody waiting for one thread.
fn in_turn(wanted: &[(u8, Wanted)], missing: &[(usize, Missing)], work: &dyn Fn(&Pipeline) -> u32) -> Vec<(usize, u32)> {
    let mut known = HashSet::new();
    let costs = |&(i, what): &(usize, Missing)| {
        let (of, quad) = &wanted[i].1;
        let new = known.insert(([of.compute, of.mesh, of.vertex, of.pixel], *quad));
        let whole = if new { work(of).max(AGAIN) } else { AGAIN };
        (i, if what == Missing::Rest { whole.div_ceil(REST) } else { whole })
    };
    let mut turn: Vec<_> = missing.iter().map(costs).collect();
    turn.sort_by_key(|&(i, work)| (wanted[i].0, Reverse(work)));
    turn
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does something for every number below `n`, on so many threads. Meanwhile `look` gets how many are done and says whether to go on; if not, what
/// is begun is brought to its end. Whether all were done.
fn each(n: usize, threads: usize, look: &mut dyn FnMut(usize) -> bool, does: &(dyn Fn(usize) + Sync)) -> bool {
    let (next, done, goes_on) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(true));
    std::thread::scope(|s| {
        let work = || {
            while goes_on.load(Relaxed) {
                let i = next.fetch_add(1, Relaxed);
                if i >= n {
                    break;
                }
                does(i);
                done.fetch_add(1, Relaxed);
            }
        };
        let all: Vec<_> = (0..threads.max(1)).map(|_| s.spawn(work)).collect();
        while all.iter().any(|t| !t.is_finished()) {
            if !look(done.load(Relaxed)) {
                goes_on.store(false, Relaxed);
            }
            std::thread::sleep(LOOK);
        }
    });
    look(done.load(Relaxed));
    done.load(Relaxed) == n
}

#[cfg(test)]
#[path = "prepare_tests.rs"]
mod tests;
