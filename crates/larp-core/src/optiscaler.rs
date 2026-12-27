//! OptiScaler double-Frame-Generation conflict guard.
//!
//! Detects whether OptiScaler is loaded in the process (by PE `VERSIONINFO`
//! `ProductName`/`OriginalFilename`, or by a foreign proxy DLL beside `OptiScaler.ini`)
//! and parses its `[FrameGen]` settings. When OptiScaler is configured to generate its
//! own frames (e.g. `FGInput=upscaler` / `fsrfg` + `FGOutput=xefg` / `fsrfg`), Hurricane's
//! own frame generation stays off for the entire session so two frame generators never
//! run simultaneously (which causes out-of-step frames or GPU device removal).
//!
//! When OptiScaler has `FGInput=dlssg` or `nukems`, it hooks the game's DLSS-G path
//! cleanly rather than running a second generator, so Hurricane's FG remains allowed.
//! Set `LARP_FG_WITH_OPTISCALER=1` to override the guard explicitly.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const INI: &str = "OptiScaler.ini";
const MOST_INI: u64 = 256 * 1024;
const PROXY_NAMES: &[&str] = &[
    "dxgi.dll",
    "winmm.dll",
    "version.dll",
    "dbghelp.dll",
    "d3d12.dll",
    "wininet.dll",
    "winhttp.dll",
];

/// What OptiScaler's `[FrameGen]` section says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Off, `auto`, or missing input/output.
    Off,
    /// Replaces DLSS-G cleanly (`FGInput=dlssg` or `nukems`): Hurricane FG may run.
    ForDlss(String),
    /// Generates frames independently (`FGInput`, `FGOutput`): conflicts with Hurricane FG.
    Own(String, String),
}

/// Parses `OptiScaler.ini` text (`[FrameGen]` section, case-insensitive, BOM-safe, `;`/`#` comments).
#[must_use]
pub fn parse_route(ini: &str) -> Route {
    let (mut section, mut on, mut input, mut output) = (String::new(), false, None, None);
    for line in ini.lines() {
        let line = line
            .trim_start_matches('\u{feff}')
            .split([';', '#'])
            .next()
            .unwrap_or_default()
            .trim();
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(name) = rest.strip_suffix(']') {
                section = name.trim().to_ascii_lowercase();
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| section == "framegen") else {
            continue;
        };
        let value = value.trim().to_ascii_lowercase();
        let val = |v: String| Some(v).filter(|s| !matches!(s.as_str(), "" | "auto" | "nofg"));
        match key.trim().to_ascii_lowercase().as_str() {
            "enabled" => on = matches!(value.as_str(), "true" | "1"),
            "fginput" => input = val(value),
            "fgoutput" => output = val(value),
            _ => {}
        }
    }
    match (on, input, output) {
        (true, Some(input), Some(_)) if matches!(input.as_str(), "dlssg" | "nukems") => {
            Route::ForDlss(input)
        }
        (true, Some(input), Some(output)) => Route::Own(input, output),
        _ => Route::Off,
    }
}

/// Whether `VERSIONINFO` strings identify OptiScaler.
#[must_use]
pub fn is_optiscaler_version_text(texts: &[Option<String>]) -> bool {
    texts.iter().flatten().any(|t| t.to_ascii_lowercase().contains("optiscaler"))
}

/// Judges whether Hurricane's own FG must be held off for `route`, plus an explanation string.
#[must_use]
pub fn judge(route: &Route, allow_both: bool) -> (bool, Option<String>) {
    match route {
        Route::Off => (false, None),
        Route::ForDlss(_) => (false, None),
        Route::Own(input, output) if allow_both => (
            false,
            Some(format!(
                "OptiScaler.ini enables FrameGen (FGInput={input}, FGOutput={output}), \
                 but LARP_FG_WITH_OPTISCALER=1 allows Hurricane FG to run beside it"
            )),
        ),
        Route::Own(input, output) => (
            true,
            Some(format!(
                "Hurricane frame generation stays off in this run because OptiScaler.ini enables \
                 its own FrameGen (FGInput={input}, FGOutput={output}), and two frame generators \
                 at once conflict; disable [FrameGen] Enabled=false in OptiScaler.ini, or set \
                 LARP_FG_WITH_OPTISCALER=1 to override"
            )),
        ),
    }
}

fn read_capped(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MOST_INI).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn ini_near(dll: &Path) -> Option<(PathBuf, String)> {
    let mut candidates = Vec::new();
    if let Some(dir) = dll.parent() {
        candidates.push(dir.join(INI));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let p = dir.join(INI);
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    }
    candidates.into_iter().find_map(|p| read_capped(&p).map(|text| (p, text)))
}

#[cfg(windows)]
fn loaded_modules() -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::ProcessStatus::{
        K32EnumProcessModules, K32GetModuleFileNameExW,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: queries current process module list into owned Vecs.
    unsafe {
        let proc = GetCurrentProcess();
        let mut needed = 0u32;
        if K32EnumProcessModules(proc, std::ptr::null_mut(), 0, &mut needed) == 0 || needed == 0 {
            return Vec::new();
        }
        let count = (needed as usize / size_of::<HMODULE>()).saturating_add(16);
        let mut mods = vec![std::ptr::null_mut(); count];
        if K32EnumProcessModules(
            proc,
            mods.as_mut_ptr(),
            (mods.len() * size_of::<HMODULE>()) as u32,
            &mut needed,
        ) == 0
        {
            return Vec::new();
        }
        let got = (needed as usize / size_of::<HMODULE>()).min(mods.len());
        let mut out = Vec::with_capacity(got);
        let mut buf = [0u16; 1024];
        for &m in &mods[..got] {
            let len = K32GetModuleFileNameExW(proc, m, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if len > 0 && len < buf.len() {
                out.push(PathBuf::from(OsString::from_wide(&buf[..len])));
            }
        }
        out
    }
}

#[cfg(windows)]
fn version_texts(path: &Path, keys: &[&str]) -> Vec<Option<String>> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };

    let wide: Vec<u16> = OsStr::new(path).encode_wide().chain([0]).collect();
    let mut handle = 0u32;
    // SAFETY: NUL-terminated UTF-16 path.
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 {
        return vec![None; keys.len()];
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: `data` has `size` bytes.
    if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return vec![None; keys.len()];
    }
    // Query translation table first; fall back to US English Unicode (040904B0).
    let mut trans_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut trans_len = 0u32;
    let trans_q: Vec<u16> = r"\VarFileInfo\Translation".encode_utf16().chain([0]).collect();
    let (lang, codepage) = if unsafe {
        VerQueryValueW(data.as_ptr().cast(), trans_q.as_ptr(), &mut trans_ptr, &mut trans_len)
    } != 0
        && trans_len >= 4
        && !trans_ptr.is_null()
    {
        // SAFETY: `trans_len >= 4` bytes inside `data`.
        let pair = unsafe { std::slice::from_raw_parts(trans_ptr.cast::<u16>(), 2) };
        (pair[0], pair[1])
    } else {
        (0x0409u16, 0x04B0u16)
    };

    keys.iter()
        .map(|key| {
            let sub: Vec<u16> = format!(r"\StringFileInfo\{lang:04x}{codepage:04x}\{key}")
                .encode_utf16()
                .chain([0])
                .collect();
            let mut val_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let mut val_len = 0u32;
            // SAFETY: queries string value inside `data`.
            if unsafe {
                VerQueryValueW(data.as_ptr().cast(), sub.as_ptr(), &mut val_ptr, &mut val_len)
            } == 0
                || val_ptr.is_null()
                || val_len == 0
            {
                return None;
            }
            // SAFETY: `val_len` UTF-16 code units inside `data`.
            let slice = unsafe { std::slice::from_raw_parts(val_ptr.cast::<u16>(), val_len as usize) };
            let trimmed = slice.split(|&c| c == 0).next().unwrap_or(slice);
            Some(String::from_utf16_lossy(trimmed))
        })
        .collect()
}

#[cfg(windows)]
fn detect_dll() -> Option<PathBuf> {
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let win_prefix = format!(r"{}\", windows.trim_end_matches('\\').to_ascii_lowercase());
    let mods = loaded_modules();
    let outside: Vec<&PathBuf> = mods
        .iter()
        .filter(|p| {
            let s = p.to_string_lossy().to_ascii_lowercase();
            let norm = s.strip_prefix(r"\\?\").unwrap_or(&s);
            !norm.starts_with(&win_prefix)
        })
        .collect();
    if let Some(found) = outside.iter().find(|p| {
        let texts = version_texts(p, &["ProductName", "OriginalFilename"]);
        is_optiscaler_version_text(&texts)
    }) {
        return Some((*found).clone());
    }
    // Renamed OptiScaler proxy DLLs sitting right beside `OptiScaler.ini`.
    outside
        .iter()
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| PROXY_NAMES.iter().any(|k| k.eq_ignore_ascii_case(n)))
                && p.parent().is_some_and(|d| d.join(INI).is_file())
        })
        .map(|p| (*p).clone())
}

#[cfg(not(windows))]
fn detect_dll() -> Option<PathBuf> {
    None
}

struct GuardState {
    held: bool,
    reason: Option<String>,
}

fn state() -> &'static GuardState {
    static STATE: OnceLock<GuardState> = OnceLock::new();
    STATE.get_or_init(|| {
        let allow_both = crate::switch::on("LARP_FG_WITH_OPTISCALER");
        let Some(dll) = detect_dll() else {
            return GuardState { held: false, reason: None };
        };
        let Some((ini_path, text)) = ini_near(&dll) else {
            tracing::info!(
                dll = %dll.display(),
                "frame generation guard: OptiScaler DLL detected with no OptiScaler.ini"
            );
            return GuardState { held: false, reason: None };
        };
        let route = parse_route(&text);
        let (held, reason) = judge(&route, allow_both);
        match (&route, &reason) {
            (Route::Own(..), Some(msg)) => {
                tracing::warn!(dll = %dll.display(), ini = %ini_path.display(), "{msg}");
            }
            (Route::ForDlss(input), _) => {
                tracing::info!(
                    dll = %dll.display(),
                    fg_input = input.as_str(),
                    "frame generation guard: OptiScaler detected in DLSS-G hook mode; Hurricane FG allowed"
                );
            }
            _ => {
                tracing::info!(
                    dll = %dll.display(),
                    ini = %ini_path.display(),
                    "frame generation guard: OptiScaler detected with FrameGen off"
                );
            }
        }
        GuardState { held, reason }
    })
}

/// True when OptiScaler owns frame generation and Hurricane's built-in FG must stay off
/// for the entire session (unless `LARP_FG_WITH_OPTISCALER=1` is set).
#[must_use]
pub fn holds_fg() -> bool {
    #[cfg(test)]
    if TEST_HELD.with(|c| c.get()) {
        return true;
    }
    state().held
}

/// Human-readable reason shown in F10 / logs when [`holds_fg`] is true.
#[must_use]
pub fn hold_reason() -> Option<&'static str> {
    #[cfg(test)]
    if TEST_HELD.with(|c| c.get()) {
        return Some("Off: OptiScaler generates frames itself (OptiScaler.ini); set LARP_FG_WITH_OPTISCALER=1 to override.");
    }
    state().reason.as_deref()
}

/// Compact F10 status line when OptiScaler holds Hurricane's FG off.
pub const F10_HOLD_STATUS: &str =
    "Off: OptiScaler generates frames itself (OptiScaler.ini). Disable [FrameGen] there or set LARP_FG_WITH_OPTISCALER=1.";

#[cfg(test)]
thread_local! {
    static TEST_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_optiscaler_framegen_modes() {
        assert_eq!(parse_route("[FrameGen]\nEnabled=auto\nFGInput=auto\nFGOutput=auto\n"), Route::Off);
        assert_eq!(parse_route("[FrameGen]\nEnabled=false\nFGInput=upscaler\nFGOutput=fsrfg\n"), Route::Off);
        assert_eq!(parse_route("[FrameGen]\nEnabled=true\nFGInput=nofg\nFGOutput=xefg\n"), Route::Off);
        assert_eq!(parse_route("[FSRFG]\nEnabled=true\nFGInput=upscaler\nFGOutput=fsrfg\n"), Route::Off);
        assert_eq!(parse_route("; [FrameGen]\n;Enabled=true\n;FGInput=upscaler\n"), Route::Off);
        assert_eq!(
            parse_route("\u{feff}[framegen]\r\nenabled = TRUE ; comment\r\nfginput = Upscaler\r\nFGOutput = XeFG\r\n[Log]\r\nEnabled=false\r\n"),
            Route::Own("upscaler".into(), "xefg".into())
        );
        assert_eq!(
            parse_route("[FrameGen]\nEnabled=1\nFGInput=fsrfg\nFGOutput=fsrfg\n"),
            Route::Own("fsrfg".into(), "fsrfg".into())
        );
        assert_eq!(
            parse_route("[FrameGen]\nEnabled=true\nFGInput=dlssg\nFGOutput=xefg\n"),
            Route::ForDlss("dlssg".into())
        );
        assert_eq!(
            parse_route("[FrameGen]\nEnabled=true\nFGInput=nukems\nFGOutput=nukems\n"),
            Route::ForDlss("nukems".into())
        );
    }

    #[test]
    fn judge_holds_only_own_fg_unless_overridden() {
        let own = Route::Own("upscaler".into(), "xefg".into());
        let (held, msg) = judge(&own, false);
        assert!(held);
        assert!(msg.as_deref().is_some_and(|s| s.contains("FGOutput=xefg") && s.contains("LARP_FG_WITH_OPTISCALER=1")));
        assert!(!judge(&own, true).0);
        assert!(!judge(&Route::Off, false).0);
        assert!(!judge(&Route::ForDlss("dlssg".into()), false).0);
    }

    #[test]
    fn version_text_matching_is_case_insensitive() {
        assert!(is_optiscaler_version_text(&[None, Some("OptiScaler.dll".into())]));
        assert!(is_optiscaler_version_text(&[Some("optiscaler".into())]));
        assert!(!is_optiscaler_version_text(&[Some("DXGI".into()), None]));
    }
}
