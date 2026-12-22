//! Built-in Discord Rich Presence (`Vice | Hurricane`) running out-of-process
//! inside `Hurricane.exe` so it adds zero CPU overhead and zero hooks to the game.
//!
//! Read-only process memory inspection, code-signature verification,
//! text-dictionary probing, and overlapped Discord IPC framing. Every read
//! goes through `ReadProcessMemory` on the launched child process handle;
//! nothing writes title memory or executes title code.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_MORE_DATA, FALSE, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HMODULE,
    INVALID_HANDLE_VALUE, TRUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModules, GetModuleFileNameExW, GetModuleInformation, MODULEINFO,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, WaitForSingleObject,
};

/// Discord Application ID for "Vice | Hurricane" (Rich Presence asset key: `"logo"`).
pub const APP_ID: &str = "1583901211881382011";
const LARGE_IMAGE_KEY: &str = "logo";
const LARGE_TEXT: &str = "Vice | Hurricane";

/// Presence refresh cadence (Discord allows at most 5 updates per 20 s).
const TICK: Duration = Duration::from_secs(15);
const TIMEOUT_MS: u32 = 3000;
const MAX_FRAME: usize = 1 << 20;
const MAX_LOG_LINES: usize = 1000;

struct RpcLogger {
    path: PathBuf,
    lines: AtomicUsize,
}

impl RpcLogger {
    fn new(logs_dir: &Path) -> Self {
        let _ = std::fs::create_dir_all(logs_dir);
        let path = logs_dir.join("discord-rpc.log");
        let _ = std::fs::write(&path, b"");
        Self { path, lines: AtomicUsize::new(0) }
    }

    fn log(&self, msg: &str) {
        if self.lines.fetch_add(1, Ordering::Relaxed) >= MAX_LOG_LINES {
            return;
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.path) {
            let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let clean: String = msg.chars().take(500).map(|c| if c.is_control() { ' ' } else { c }).collect();
            let _ = writeln!(f, "{:>6} {clean}", t % 100_000);
        }
    }
}

/// Spawns the out-of-process Discord Rich Presence thread for `pid`.
/// Flip `stop` to `true` when the child process exits to clear presence and exit promptly.
pub fn spawn(pid: u32, logs_dir: PathBuf, stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name("hurricane-rpc".into())
        .spawn(move || {
            let log = RpcLogger::new(&logs_dir);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(pid, &log, &stop);
            }));
        });
}

fn sleep_until_stop(dur: Duration, stop: &AtomicBool) -> bool {
    let start = Instant::now();
    while start.elapsed() < dur {
        if stop.load(Ordering::Acquire) {
            return true;
        }
        let rem = dur.saturating_sub(start.elapsed());
        std::thread::sleep(rem.min(Duration::from_millis(250)));
    }
    stop.load(Ordering::Acquire)
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ============================================================================
// Remote read-only game process reader (build 1.0.2.1 signature verified)
// ============================================================================

struct RemoteProc(HANDLE);

impl RemoteProc {
    fn open(pid: u32) -> Option<Self> {
        // SAFETY: Win32 OpenProcess with read-only inspection flags.
        let h = unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
        (!h.is_null()).then_some(Self(h))
    }

    fn copy(&self, addr: usize, buf: &mut [u8]) -> bool {
        if addr <= 0x10000 || buf.is_empty() {
            return false;
        }
        let mut got = 0usize;
        // SAFETY: `self.0` is a valid process handle and `buf` is writable for `buf.len()` bytes.
        let ok = unsafe {
            ReadProcessMemory(self.0, addr as *const _, buf.as_mut_ptr().cast(), buf.len(), &mut got) != 0
        };
        ok && got == buf.len()
    }

    fn u32_at(&self, addr: usize) -> Option<u32> {
        let mut b = [0u8; 4];
        self.copy(addr, &mut b).then(|| u32::from_le_bytes(b))
    }

    fn u64_at(&self, addr: usize) -> Option<u64> {
        let mut b = [0u8; 8];
        self.copy(addr, &mut b).then(|| u64::from_le_bytes(b))
    }

    fn matches(&self, base: usize, size: usize, sites: &[Site]) -> (usize, usize) {
        let hits = sites
            .iter()
            .filter(|&&(rva, len, hash)| {
                let mut b = vec![0u8; len];
                rva + len <= size && self.copy(base + rva, &mut b) && fnv1a(&b) == hash
            })
            .count();
        (hits, sites.len())
    }

    fn scan_modules(&self) -> Scan {
        let mut mods = [std::ptr::null_mut::<core::ffi::c_void>(); 1024];
        let mut needed = 0u32;
        // SAFETY: `self.0` is a valid remote process handle opened with QUERY_INFORMATION | VM_READ.
        let ok = unsafe {
            EnumProcessModules(
                self.0,
                mods.as_mut_ptr().cast::<HMODULE>(),
                (mods.len() * std::mem::size_of::<HMODULE>()) as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return Scan::Nothing;
        }
        let n = (needed as usize / std::mem::size_of::<HMODULE>()).min(mods.len());
        let mut other = Scan::Nothing;
        for &m in &mods[..n] {
            let hmod = m as HMODULE;
            let mut info = MODULEINFO {
                lpBaseOfDll: std::ptr::null_mut(),
                SizeOfImage: 0,
                EntryPoint: std::ptr::null_mut(),
            };
            // SAFETY: queries metadata of a module reported by EnumProcessModules.
            if unsafe { GetModuleInformation(self.0, hmod, &mut info, std::mem::size_of::<MODULEINFO>() as u32) } == 0 {
                continue;
            }
            let (base, size) = (info.lpBaseOfDll as usize, info.SizeOfImage as usize);
            if size < 0x100_0000 {
                continue;
            }
            let mut buf = [0u16; 512];
            // SAFETY: reads remote module filename into our fixed UTF-16 buffer.
            let len = unsafe { GetModuleFileNameExW(self.0, hmod, buf.as_mut_ptr(), buf.len() as u32) } as usize;
            let path = String::from_utf16_lossy(&buf[..len]);
            let name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned();
            let sig = self.matches(base, size, &GAME_SITES);
            if is_game_sig(sig) {
                return Scan::Game { base, size, name, sig };
            }
            if name.to_ascii_lowercase().contains("-image-") {
                other = Scan::Other { name, sig };
            }
        }
        other
    }

    fn clock(&self, image: usize) -> Option<Clock> {
        let mut b = [0u8; 24];
        if !self.copy(image + CLOCK_RVA, &mut b) {
            return None;
        }
        let w = |i: usize| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
        let c = Clock { day: w(0), month: w(1), year: w(2), hour: w(3), minute: w(4), second: w(5) };
        c.plausible().then_some(c)
    }

    fn read_place(&self, image: usize) -> Option<Place> {
        let ped = self.u64_at(image + PLAYER_RVA)? as usize;
        let handle = self.u32_at(ped.checked_add(0x9c)?)?;
        let off = table_offset(handle, self.u32_at(image + POOL_STRIDE_RVA)?)?;
        let table = self.u64_at(image + POOL_TABLE_RVA)? as usize;
        let mut idx = [0u8; 2];
        if !self.copy(table.checked_add(off)?, &mut idx) {
            return None;
        }
        let idx = u16::from_le_bytes(idx);
        if idx == 0xffff {
            return None;
        }
        let pool = self.u64_at(image + POOL_RVA)? as usize;
        let (first, size) = (self.u64_at(pool.checked_add(0x330)?)?, self.u64_at(pool.checked_add(0x338)?)?);
        let obj = (idx as u64).checked_mul(size)?.checked_add(first)? as usize;
        if self.u64_at(obj.checked_add(8)?)? & !0xf != ped as u64 {
            return None;
        }
        let mut block = [0u8; FLAGS_OFF + 1 - SLOTS_OFF];
        if !self.copy(obj.checked_add(SLOTS_OFF)?, &mut block) {
            return None;
        }
        Some(Place { slots: usable_slots(&block), street: self.u32_at(image + STREET_RVA).unwrap_or(0) })
    }
}

impl Drop for RemoteProc {
    fn drop(&mut self) {
        // SAFETY: handle returned by OpenProcess.
        unsafe { CloseHandle(self.0) };
    }
}

type Site = (usize, usize, u64);

const CLOCK_RVA: usize = 0x74df88c;
const PLAYER_RVA: usize = 0xab56e38;
const STREET_RVA: usize = 0x7526bd4;
const POOL_STRIDE_RVA: usize = 0xabbeecc;
const POOL_TABLE_RVA: usize = 0xabbeed8;
const POOL_RVA: usize = 0xabbeee8;
const SLOTS_OFF: usize = 0x1428;
const SLOT_STRIDE: usize = 0x20;
const FLAGS_OFF: usize = 0x15ac;
const SLOT_COUNT: usize = 12;

const GAME_SITES: [Site; 8] = [
    (0x59f4b70, 32, 0x1a21b539ab841f9e),
    (0x59f3a40, 24, 0xfe3fb0ef23f3aaf9),
    (0x59f4720, 32, 0x7c86fd19f06f0393),
    (0x0350170, 24, 0x6f99a5715d7e8290),
    (0x2462c30, 24, 0xc5b72900c3a5faf3),
    (0x5103030, 24, 0x171265af782b0fb6),
    (0x1be5130, 24, 0x53472dac57eb83e0),
    (0x1977810, 24, 0xe8c9ae113d5285dc),
];

const PLACE_SITES: [Site; 10] = [
    (0x4da6540, 72, 0xe8da99882c2dae7e),
    (0x0388291, 31, 0x8b6ee6d48ffe4a28),
    (0x038a190, 57, 0x3851a1c99aae59ed),
    (0x0f431d0, 45, 0xfa09bbb9078bf620),
    (0x238c3c0, 26, 0xbb0e258e30e475e2),
    (0x04ffef0, 55, 0xf2eeb8ab902bd513),
    (0x04fff40, 46, 0x40fbe29cf00540e4),
    (0x003b530, 63, 0xabd3ae4c2ef590ae),
    (0x04ffe10, 93, 0xaf1c154d6cd05c8a),
    (0x04ffe86, 78, 0xb93909778878b3fb),
];

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

fn is_game_sig((hits, sites): (usize, usize)) -> bool {
    hits * 4 >= sites * 3
}

enum Scan {
    Game { base: usize, size: usize, name: String, sig: (usize, usize) },
    Other { name: String, sig: (usize, usize) },
    Nothing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Clock {
    day: u32,
    month: u32,
    year: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

impl Clock {
    fn text_12h(&self) -> String {
        let (h, ampm) = match self.hour {
            0 => (12, "AM"),
            1..=11 => (self.hour, "AM"),
            12 => (12, "PM"),
            h => (h - 12, "PM"),
        };
        format!("{h}:{:02} {ampm}", self.minute)
    }

    fn plausible(&self) -> bool {
        self.hour < 24
            && self.minute < 60
            && self.second < 60
            && (1..=31).contains(&self.day)
            && (1..=12).contains(&self.month)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Place {
    slots: [u32; SLOT_COUNT],
    street: u32,
}

fn table_offset(handle: u32, stride: u32) -> Option<usize> {
    if handle & 0x3e0000 != 0x60000 {
        return None;
    }
    Some((handle & 0x1ffff).wrapping_mul(stride).wrapping_add(0x33) as usize * 2)
}

fn usable_slots(block: &[u8; FLAGS_OFF + 1 - SLOTS_OFF]) -> [u32; SLOT_COUNT] {
    let mut keys = [0u32; SLOT_COUNT];
    for (n, k) in keys.iter_mut().enumerate() {
        let s = n * SLOT_STRIDE;
        let off = block[s + 0x18] != 0;
        if !off {
            *k = u32::from_le_bytes([block[s], block[s + 1], block[s + 2], block[s + 3]]);
        }
    }
    if block[FLAGS_OFF - SLOTS_OFF] & 1 == 0 {
        keys[7] = 0;
    }
    keys
}

// ============================================================================
// Read-only text dictionary lookup
// ============================================================================

const REGISTRY_RVA: usize = 0xab44380;
const GROUP_SIZE: usize = 0x110;
const EMPTY_TAG: u8 = 0x80;
const MAX_PROBE: u32 = 256;
const MAX_DICTS: usize = 1024;
const MAX_GROUP_READS: u32 = 4096;
const MAX_NAME: usize = 120;
const RETRY_MISS: Duration = Duration::from_secs(60);
const MAX_KEPT: usize = 4096;

fn probe_dict(n: u32, key: u32, mut group: impl FnMut(u32) -> Option<[u8; GROUP_SIZE]>) -> Option<u64> {
    if n == 0 || n & (n - 1) != 0 {
        return None;
    }
    let tag = (key & 0x7f) as u8;
    let mut g = (key >> 7) & (n - 1);
    for _ in 0..n.min(MAX_PROBE) {
        let b = group(g)?;
        for s in (0..16).filter(|&s| b[s] == tag) {
            let e = 0x10 + s * 16;
            if u32::from_le_bytes([b[e], b[e + 1], b[e + 2], b[e + 3]]) == key {
                let obj = u64::from_le_bytes(b[e + 8..e + 16].try_into().unwrap());
                return (obj != 0).then_some(obj);
            }
        }
        if b[..16].contains(&EMPTY_TAG) {
            return None;
        }
        g = (g + 1) & (n - 1);
    }
    None
}

fn valid_name(b: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(b).ok()?.trim();
    (!s.is_empty() && b.len() <= MAX_NAME && !s.chars().any(char::is_control)).then(|| s.to_owned())
}

fn text_of(proc: &RemoteProc, obj: usize) -> Option<String> {
    let p = proc.u64_at(obj.checked_add(8)?)? as usize;
    let mut buf = [0u8; MAX_NAME + 1];
    let first = (0x1000 - (p & 0xfff)).min(buf.len());
    if !proc.copy(p, &mut buf[..first]) {
        return None;
    }
    let mut len = first;
    if !buf[..first].contains(&0) && first < buf.len() && proc.copy(p.checked_add(first)?, &mut buf[first..]) {
        len = buf.len();
    }
    let end = buf[..len].iter().position(|&c| c == 0)?;
    valid_name(&buf[..end])
}

fn dictionaries(proc: &RemoteProc, image: usize) -> Vec<(usize, usize, u32)> {
    let r = image + REGISTRY_RVA;
    let (Some(arr), Some(stride), Some(count), Some(bitmap)) = (
        proc.u64_at(r + 0x38),
        proc.u32_at(r + 0x40),
        proc.u32_at(r + 0x44),
        proc.u64_at(r + 0x60),
    ) else {
        return Vec::new();
    };
    let (arr, stride, count, bitmap) = (arr as usize, stride as usize, count as usize, bitmap as usize);
    if count == 0 || count > 1 << 16 || stride == 0 || stride > 1 << 16 {
        return Vec::new();
    }
    let mut bits = vec![0u8; count.div_ceil(8)];
    if !proc.copy(bitmap, &mut bits) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in (0..count).filter(|i| bits[i >> 3] >> (i & 7) & 1 != 0) {
        let Some(p) = arr.checked_add(i * stride).and_then(|a| proc.u64_at(a)) else {
            continue;
        };
        let Some(d) = proc.u64_at(p as usize) else {
            continue;
        };
        let (Some(n), Some(groups)) = (proc.u32_at(d as usize), proc.u64_at((d as usize).wrapping_add(8))) else {
            continue;
        };
        if n != 0 && n & (n - 1) == 0 && n <= 1 << 20 && groups > 0x10000 {
            out.push((i, groups as usize, n));
        }
        if out.len() >= MAX_DICTS {
            break;
        }
    }
    out
}

#[derive(Default)]
struct Names {
    found: HashMap<u32, String>,
    missed: HashMap<u32, Instant>,
    hint: Option<usize>,
}

impl Names {
    fn get(&mut self, proc: &RemoteProc, image: usize, key: u32) -> Option<String> {
        if key == 0 {
            return None;
        }
        if let Some(s) = self.found.get(&key) {
            return Some(s.clone());
        }
        if self.missed.get(&key).is_some_and(|t| t.elapsed() < RETRY_MISS) {
            return None;
        }
        let mut dicts = dictionaries(proc, image);
        if let Some(h) = self.hint {
            dicts.sort_by_key(|d| d.0 != h);
        }
        let mut budget = MAX_GROUP_READS;
        for (i, groups, n) in dicts {
            let group = |g: u32| {
                budget = budget.checked_sub(1)?;
                let mut b = [0u8; GROUP_SIZE];
                proc.copy(groups.checked_add(g as usize * GROUP_SIZE)?, &mut b).then_some(b)
            };
            if let Some(name) = probe_dict(n, key, group).and_then(|obj| text_of(proc, obj as usize)) {
                self.hint = Some(i);
                if self.found.len() >= MAX_KEPT {
                    self.found.clear();
                }
                self.found.insert(key, name.clone());
                self.missed.remove(&key);
                return Some(name);
            }
            if budget == 0 {
                break;
            }
        }
        if self.missed.len() >= MAX_KEPT {
            self.missed.clear();
        }
        self.missed.insert(key, Instant::now());
        None
    }
}

// ============================================================================
// Presence text formatting
// ============================================================================

#[derive(Default)]
struct Here {
    slots: [Option<String>; SLOT_COUNT],
    street: Option<String>,
}

const BUILDING_SLOTS: [usize; 2] = [11, 9];
const AREA_SLOTS: [usize; 9] = [8, 7, 6, 5, 4, 3, 2, 1, 0];
const WIDER_SLOTS: [usize; 4] = [5, 4, 3, 1];

fn same_ci(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn contains_ci(outer: &str, inner: &str) -> bool {
    outer.to_lowercase().contains(&inner.to_lowercase())
}

fn place_line(here: &Here) -> Option<String> {
    let building = BUILDING_SLOTS.iter().find_map(|&i| here.slots[i].as_deref());
    let area = AREA_SLOTS.iter().find_map(|&i| here.slots[i].as_deref().map(|n| (i, n)));
    match (building, area) {
        (Some(b), Some((_, a))) if !same_ci(a, b) => Some(format!("In {b}, {a}")),
        (Some(b), _) => Some(format!("In {b}")),
        (None, Some((ai, a))) => {
            let wider = WIDER_SLOTS
                .iter()
                .filter(|&&i| i < ai)
                .find_map(|&i| here.slots[i].as_deref().filter(|w| !contains_ci(a, w)));
            Some(match wider {
                Some(w) => format!("Exploring {a}, {w}"),
                None => format!("Exploring {a}"),
            })
        }
        (None, None) => None,
    }
}

fn cut_128(s: String) -> String {
    if s.chars().count() <= 128 {
        s
    } else {
        s.chars().take(127).chain(Some('…')).collect()
    }
}

fn presence_text(clock: Option<Clock>, here: Option<&Here>) -> (String, String, String) {
    let Some(c) = clock else {
        return ("Loading".to_owned(), String::new(), String::new());
    };
    let time = c.text_12h();
    match here.and_then(|h| place_line(h).map(|l| (l, h.street.clone()))) {
        Some((line, street)) => {
            let shown = format!("{line} | {}", street.as_deref().unwrap_or("-"));
            let state = match street {
                Some(s) => format!("{s} · {time}"),
                None => time,
            };
            (cut_128(line), cut_128(state), shown)
        }
        None => (
            "Playing Story Mode".to_owned(),
            format!("Free Roam · {time}"),
            "Playing Story Mode | -".to_owned(),
        ),
    }
}

fn here_now(proc: &RemoteProc, image: usize, names: &mut Names) -> Option<Here> {
    let p = proc.read_place(image)?;
    let mut h = Here { street: names.get(proc, image, p.street), ..Default::default() };
    for &i in BUILDING_SLOTS.iter().chain(&AREA_SLOTS) {
        h.slots[i] = names.get(proc, image, p.slots[i]);
    }
    Some(h)
}

// ============================================================================
// Zero-dependency Discord IPC client (\\?\pipe\discord-ipc-0..9)
// ============================================================================

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn activity_json(details: &str, state: &str, start: i64) -> String {
    let state_part = if state.is_empty() {
        String::new()
    } else {
        format!(",\"state\":{}", json_escape(state))
    };
    format!(
        "{{\"details\":{}{},\"timestamps\":{{\"start\":{}}},\"assets\":{{\"large_image\":{},\"large_text\":{}}}}}",
        json_escape(details),
        state_part,
        start,
        json_escape(LARGE_IMAGE_KEY),
        json_escape(LARGE_TEXT),
    )
}

fn pack_frame(op: u32, payload: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(8 + payload.len());
    b.extend_from_slice(&op.to_le_bytes());
    b.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    b.extend_from_slice(payload);
    b
}

fn unpack_header(h: &[u8; 8]) -> (u32, usize) {
    (
        u32::from_le_bytes([h[0], h[1], h[2], h[3]]),
        u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize,
    )
}

struct DiscordClient {
    pipe: HANDLE,
    event: HANDLE,
    nonce: u64,
}

impl Drop for DiscordClient {
    fn drop(&mut self) {
        // SAFETY: valid handles created in `connect`.
        unsafe {
            CloseHandle(self.pipe);
            CloseHandle(self.event);
        }
    }
}

impl DiscordClient {
    fn connect(app_id: &str) -> Result<Self, String> {
        let mut last = "Discord is not running (no discord-ipc pipe)".to_owned();
        for i in 0..10 {
            let name: Vec<u16> = format!(r"\\?\pipe\discord-ipc-{i}").encode_utf16().chain(Some(0)).collect();
            // SAFETY: NUL-terminated UTF-16 pipe path.
            let pipe = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    std::ptr::null_mut(),
                )
            };
            if pipe == INVALID_HANDLE_VALUE || pipe.is_null() {
                continue;
            }
            // SAFETY: manual-reset unsignaled event.
            let event = unsafe { CreateEventW(std::ptr::null(), TRUE, FALSE, std::ptr::null()) };
            if event.is_null() {
                unsafe { CloseHandle(pipe) };
                return Err("CreateEventW failed".to_owned());
            }
            let mut c = Self { pipe, event, nonce: 0 };
            match c.handshake(app_id) {
                Ok(()) => return Ok(c),
                Err(e) => last = format!("discord-ipc-{i}: {e}"),
            }
        }
        Err(last)
    }

    fn handshake(&mut self, app_id: &str) -> Result<(), String> {
        let payload = format!("{{\"v\":1,\"client_id\":{}}}", json_escape(app_id));
        self.send_raw(0, payload.as_bytes())?;
        for _ in 0..8 {
            let (op, raw) = self.recv()?;
            let text = String::from_utf8_lossy(&raw);
            match op {
                3 => self.send_raw(4, &raw)?,
                1 if text.contains("\"evt\":\"READY\"") || text.contains("\"evt\": \"READY\"") => return Ok(()),
                2 => return Err(format!("Discord closed connection: {}", text.chars().take(180).collect::<String>())),
                _ => return Err(format!("unexpected handshake opcode {op}")),
            }
        }
        Err("no READY from Discord".to_owned())
    }

    fn set_activity(&mut self, pid: u32, activity: Option<&str>) -> Result<(), String> {
        self.nonce += 1;
        let nonce = self.nonce.to_string();
        let args = match activity {
            Some(act) => format!("{{\"pid\":{pid},\"activity\":{act}}}"),
            None => format!("{{\"pid\":{pid}}}"),
        };
        let payload = format!("{{\"cmd\":\"SET_ACTIVITY\",\"args\":{args},\"nonce\":{}}}", json_escape(&nonce));
        self.send_raw(1, payload.as_bytes())?;
        let needle1 = format!("\"nonce\":\"{nonce}\"");
        let needle2 = format!("\"nonce\": \"{nonce}\"");
        for _ in 0..8 {
            let (op, raw) = self.recv()?;
            let text = String::from_utf8_lossy(&raw);
            match op {
                3 => self.send_raw(4, &raw)?,
                2 => return Err(format!("Discord closed connection: {}", text.chars().take(180).collect::<String>())),
                1 => {
                    if !text.contains(&needle1) && !text.contains(&needle2) {
                        continue;
                    }
                    if text.contains("\"evt\":\"ERROR\"") || text.contains("\"evt\": \"ERROR\"") {
                        return Err(format!("Discord rejected activity: {}", text.chars().take(180).collect::<String>()));
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        Err("no answer to SET_ACTIVITY".to_owned())
    }

    fn send_raw(&mut self, op: u32, payload: &[u8]) -> Result<(), String> {
        let b = pack_frame(op, payload);
        let deadline = Instant::now() + Duration::from_millis(TIMEOUT_MS as u64);
        let mut done = 0;
        while done < b.len() {
            // SAFETY: `b` remains alive across `self.io`, which cancels and joins before returning.
            let n = unsafe { self.io(true, b.as_ptr().add(done) as *mut u8, (b.len() - done) as u32, deadline)? };
            if n == 0 {
                return Err("pipe took 0 bytes".to_owned());
            }
            done += n as usize;
        }
        Ok(())
    }

    fn recv(&mut self) -> Result<(u32, Vec<u8>), String> {
        let deadline = Instant::now() + Duration::from_millis(TIMEOUT_MS as u64);
        let mut h = [0u8; 8];
        self.read_exact(&mut h, deadline)?;
        let (op, len) = unpack_header(&h);
        if len > MAX_FRAME {
            return Err(format!("oversized frame {len}"));
        }
        let mut payload = vec![0u8; len];
        self.read_exact(&mut payload, deadline)?;
        Ok((op, payload))
    }

    fn read_exact(&mut self, buf: &mut [u8], deadline: Instant) -> Result<(), String> {
        let mut done = 0;
        while done < buf.len() {
            // SAFETY: `buf` remains alive across `self.io`.
            let n = unsafe { self.io(false, buf.as_mut_ptr().add(done), (buf.len() - done) as u32, deadline)? };
            if n == 0 {
                return Err("Discord closed pipe".to_owned());
            }
            done += n as usize;
        }
        Ok(())
    }

    unsafe fn io(&mut self, write: bool, buf: *mut u8, len: u32, deadline: Instant) -> Result<u32, String> {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis().min(TIMEOUT_MS as u128) as u32;
        if left == 0 {
            return Err("Discord pipe timed out".to_owned());
        }
        // SAFETY: zero-initialized Win32 OVERLAPPED with our live manual-reset event.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = self.event;
        let ok = unsafe {
            if write {
                WriteFile(self.pipe, buf.cast(), len, std::ptr::null_mut(), &mut ov)
            } else {
                ReadFile(self.pipe, buf.cast(), len, std::ptr::null_mut(), &mut ov)
            }
        };
        if ok == 0 {
            let e = unsafe { GetLastError() };
            if e == ERROR_MORE_DATA {
                return Ok(len);
            }
            if e != ERROR_IO_PENDING {
                return Err(format!("pipe {} failed ({e})", if write { "write" } else { "read" }));
            }
            if unsafe { WaitForSingleObject(self.event, left) } != WAIT_OBJECT_0 {
                unsafe {
                    CancelIoEx(self.pipe, &ov);
                    let mut n = 0u32;
                    GetOverlappedResult(self.pipe, &ov, &mut n, TRUE);
                }
                return Err("Discord pipe timed out".to_owned());
            }
        }
        let mut n = 0u32;
        if unsafe { GetOverlappedResult(self.pipe, &ov, &mut n, FALSE) } == 0 {
            let e = unsafe { GetLastError() };
            if e == ERROR_MORE_DATA {
                return Ok(n);
            }
            return Err(format!("pipe {} failed ({e})", if write { "write" } else { "read" }));
        }
        Ok(n)
    }
}

// ============================================================================
// Main presence loop
// ============================================================================

fn run(pid: u32, log: &RpcLogger, stop: &AtomicBool) {
    log.log(&format!("hurricane-rpc: started for child pid={pid} (app_id={APP_ID})"));
    let Some(proc) = RemoteProc::open(pid) else {
        log.log("hurricane-rpc: OpenProcess failed; exiting");
        return;
    };
    let start = unix_now();
    let mut ipc: Option<DiscordClient> = None;
    let mut next_try = Instant::now();
    let mut backoff = 5u64;
    let mut last_err = String::new();
    let mut last_logged = String::new();
    let mut sent = false;
    let mut last_sent_at: Option<Instant> = None;
    let mut last_sent_act = String::new();

    // Wait for `larp-image-*.dll` to load while already showing "Loading" on Discord.
    let mut image_found: Option<(usize, usize)> = None;
    let mut place_on: Option<bool> = None;
    let mut names = Names::default();
    let mut last_clock: Option<Clock> = None;
    let mut other_logged = false;

    while !stop.load(Ordering::Acquire) {
        if image_found.is_none() {
            match proc.scan_modules() {
                Scan::Game { base, size, name, sig } => {
                    log.log(&format!("hurricane-rpc: matched {name} at {base:#x} ({}/{} code sites)", sig.0, sig.1));
                    image_found = Some((base, size));
                }
                Scan::Other { name, sig } if !other_logged => {
                    log.log(&format!("hurricane-rpc: image {name} did not match 1.0.2.1 ({}/{} sites)", sig.0, sig.1));
                    other_logged = true;
                }
                _ => {}
            }
        }

        let (clock, here) = if let Some((image, size)) = image_found {
            let clock = proc.clock(image);
            if matches!((last_clock, clock), (Some(a), Some(b)) if a != b) && place_on.is_none() {
                let (hits, sites) = proc.matches(image, size, &PLACE_SITES);
                place_on = Some(hits == sites);
                log.log(&format!(
                    "hurricane-rpc: place names {} ({hits}/{sites} sites)",
                    if hits == sites { "enabled" } else { "disabled" }
                ));
            }
            last_clock = clock;
            let here = if place_on == Some(true) && clock.is_some() {
                here_now(&proc, image, &mut names)
            } else {
                None
            };
            (clock, here)
        } else {
            (None, None)
        };

        let (details, state, place) = presence_text(clock, here.as_ref());
        let shown = if place.is_empty() { details.clone() } else { place };
        if shown != last_logged {
            log.log(&format!("hurricane-rpc: presence = {shown}"));
            last_logged = shown;
        }

        if ipc.is_none() && Instant::now() >= next_try {
            match DiscordClient::connect(APP_ID) {
                Ok(c) => {
                    log.log("hurricane-rpc: connected to Discord IPC");
                    ipc = Some(c);
                    backoff = 5;
                    last_err.clear();
                    sent = false;
                }
                Err(e) => {
                    if e != last_err {
                        log.log(&format!("hurricane-rpc: Discord unreachable ({e})"));
                        last_err = e;
                    }
                    next_try = Instant::now() + Duration::from_secs(backoff);
                    backoff = (backoff * 2).min(60);
                }
            }
        }

        if let Some(c) = ipc.as_mut() {
            let act = activity_json(&details, &state, start);
            let changed = act != last_sent_act;
            let elapsed = last_sent_at.map(|t| t.elapsed());
            let should_send = !sent
                || (changed && elapsed.is_none_or(|e| e >= Duration::from_secs(4)))
                || elapsed.is_none_or(|e| e >= TICK);
            if should_send {
                match c.set_activity(pid, Some(&act)) {
                    Ok(()) => {
                        if !sent {
                            log.log(&format!("hurricane-rpc: heartbeat sent ({last_logged})"));
                            sent = true;
                        }
                        last_sent_at = Some(Instant::now());
                        last_sent_act = act;
                    }
                    Err(e) => {
                        log.log(&format!("hurricane-rpc: {e}; will reconnect"));
                        ipc = None;
                        sent = false;
                        last_sent_at = None;
                        last_sent_act.clear();
                        next_try = Instant::now() + Duration::from_secs(5);
                    }
                }
            }
        }

        // Poll faster while waiting for the image/world to boot, then every 15 s.
        let wait = if image_found.is_none() || (clock.is_some() && place_on.is_none()) {
            Duration::from_secs(2)
        } else {
            TICK
        };
        if sleep_until_stop(wait, stop) {
            break;
        }
    }

    if let Some(mut c) = ipc {
        let _ = c.set_activity(pid, None);
    }
    log.log("hurricane-rpc: stopped cleanly");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_frame_and_activity_json_escape_cleanly() {
        let f = pack_frame(1, br#"{"cmd":"SET_ACTIVITY"}"#);
        let h: [u8; 8] = f[..8].try_into().unwrap();
        assert_eq!(unpack_header(&h), (1, 22));
        assert_eq!(&f[8..], br#"{"cmd":"SET_ACTIVITY"}"#);

        let a = activity_json("In \"Club\" \\ Bayside", "Ocean Dr · 5:17 PM", 12345);
        assert!(a.contains(r#""details":"In \"Club\" \\ Bayside""#));
        assert!(a.contains(r#""state":"Ocean Dr · 5:17 PM""#));
        assert!(a.contains(r#""large_image":"logo""#));
        assert!(a.contains(r#""large_text":"Vice | Hurricane""#));
        let loading = activity_json("Loading", "", 12345);
        assert!(!loading.contains(r#""state":"#));
    }

    #[test]
    fn clock_and_place_layout_match_expected_format() {
        let c = Clock { day: 21, month: 6, year: 2026, hour: 17, minute: 17, second: 0 };
        assert_eq!(c.text_12h(), "5:17 PM");
        assert_eq!(
            presence_text(Some(c), None),
            ("Playing Story Mode".into(), "Free Roam · 5:17 PM".into(), "Playing Story Mode | -".into())
        );
        assert_eq!(presence_text(None, None), ("Loading".into(), String::new(), String::new()));

        let mut h = Here { street: Some("Ocean Beach Dr".into()), ..Default::default() };
        h.slots[4] = Some("Downtown".into());
        h.slots[5] = Some("Bayside".into());
        let (d, s, _) = presence_text(Some(c), Some(&h));
        assert_eq!(d, "Exploring Bayside, Downtown");
        assert_eq!(s, "Ocean Beach Dr · 5:17 PM");

        h.slots[11] = Some("Malibu Club".into());
        h.street = None;
        let (d2, s2, _) = presence_text(Some(c), Some(&h));
        assert_eq!(d2, "In Malibu Club, Bayside");
        assert_eq!(s2, "5:17 PM");
    }

    #[test]
    fn dictionary_probe_and_fnv1a_work() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(table_offset(0x0006_0002, 0x40), Some((2 * 0x40 + 0x33) * 2));
        assert_eq!(table_offset(0x0004_0002, 0x40), None);
        let key = 0x1234_5683u32;
        let tag = (key & 0x7f) as u8;
        let mut g1 = [0xfeu8; GROUP_SIZE];
        g1[0] = tag;
        g1[0x10..0x14].copy_from_slice(&key.to_le_bytes());
        g1[0x18..0x20].copy_from_slice(&0xabcu64.to_le_bytes());
        g1[15] = EMPTY_TAG;
        assert_eq!(probe_dict(4, key, |g| Some(if g == 1 { g1 } else { [EMPTY_TAG; GROUP_SIZE] })), Some(0xabc));
    }
}
