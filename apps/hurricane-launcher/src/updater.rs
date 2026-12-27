//! Native WinHTTP GitHub Releases auto-updater for `Hurricane.exe`.
//!
//! Zero external crate dependencies: queries `Kham-Dev/Hurricane` latest
//! release over Windows SChannel HTTPS (automatically following redirects if renamed),
//! streams the release `.zip` with live progress, safely updates
//! `bin\larp-hurricane.exe` + runtime DLLs/shaders (archiving the previous build for
//! instant rollback), and self-updates `Hurricane.exe` via atomic rename
//! (`Hurricane.exe` -> `Hurricane.exe.old`) while keeping `data\`, `saves`, `cache\`,
//! `mods\`, `loading\`, and `*.ini` untouched.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const GITHUB_OWNER: &str = "Kham-Dev";
pub const GITHUB_REPO: &str = "Hurricane";
const API_URL: &str = "https://api.github.com/repos/Kham-Dev/Hurricane/releases/latest";

/// Pinned static Native DX12 shader pack (`bin\D3D12\render.pack` + `render.pipelines`)
/// hosted once on the `dx12-pack-v1` GitHub release so regular Hurricane update zips stay
/// ~25 MB instead of ~680 MB. Existing installs keep their local pack across updates;
/// fresh installs or upgrades from pre-v2.0 auto-fetch it once with SHA-256 verification.
pub const DX12_PACK_URL: &str =
    "https://github.com/Kham-Dev/Hurricane/releases/download/dx12-pack-v1/Hurricane-dx12-pack-v1.zip";
pub const DX12_PACK_SHA256: &str = "dcb1751db8a3fa01f5954b4354726f972b76bcdd5919780e8e25cffd6cdba05f";

/// Verified Intel XeSS SDK 3.0.2 runtime pins (matching upstream `upstream v0.7.7`).
pub const XESS_SDK_URL: &str = "https://github.com/intel/xess/releases/download/v3.0.2/XeSS_SDK_3.0.2.zip";
pub const XESS_ARCHIVE_SHA256: &str = "88b8a373f30e33f3558a77a93e634f11b8132fc3047ea1a8edeead32b8471990";
pub const XESS_FILES_SHA256: [(&str, &str); 4] = [
    ("libxess.dll", "251659dd84a3e84de67c886a4186e01f3eca49b00641906fe38bb6b807e5d5b7"),
    ("libxess_fg.dll", "ec5e0c65e075570c6ede72618bb666d0be0c2e10b2ea9762c0fe8cb8e375ab27"),
    ("libxell.dll", "d2030dcd694fda8f2ec7e044b13e6db8f0b56d4ba9113a5efad334e3f3ded8c7"),
    ("LICENSE.txt", "784be42c39a4a4d03cf85d88e15e59d75828fca773ce45b8dbfffbd7eaf208df"),
];

const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
const WINHTTP_QUERY_FLAG_NUMBER64: u32 = 0x0800_0000;

#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpOpen(
        agent: *const u16,
        access_type: u32,
        proxy: *const u16,
        bypass: *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpSetTimeouts(
        handle: *mut c_void,
        resolve_ms: i32,
        connect_ms: i32,
        send_ms: i32,
        receive_ms: i32,
    ) -> i32;
    fn WinHttpConnect(
        session: *mut c_void,
        server_name: *const u16,
        server_port: u16,
        reserved: u32,
    ) -> *mut c_void;
    fn WinHttpOpenRequest(
        connect: *mut c_void,
        verb: *const u16,
        object_name: *const u16,
        version: *const u16,
        referrer: *const u16,
        accept_types: *const *const u16,
        flags: u32,
    ) -> *mut c_void;
    fn WinHttpSendRequest(
        request: *mut c_void,
        headers: *const u16,
        headers_len: u32,
        optional: *const c_void,
        optional_len: u32,
        total_len: u32,
        context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(
        request: *mut c_void,
        info_level: u32,
        name: *const u16,
        buffer: *mut c_void,
        buffer_len: *mut u32,
        index: *mut u32,
    ) -> i32;
    fn WinHttpReadData(
        request: *mut c_void,
        buffer: *mut c_void,
        to_read: u32,
        bytes_read: *mut u32,
    ) -> i32;
    fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub asset_name: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub html_url: String,
    pub notes: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate(String),
    Available(ReleaseInfo),
    Downloading(String),
    Installed(String),
    Error(String),
}

#[derive(Clone, Debug)]
pub enum CheckOutcome {
    UpToDate(String),
    UpdateAvailable(ReleaseInfo),
    /// Installed files are outdated, mismatched, or missing and GitHub has a
    /// release that can automatically repair them.
    RepairNeeded(ReleaseInfo, String),
    /// Installed files are outdated, mismatched, or missing and GitHub is
    /// unreachable (or does not yet carry this newer dev tag).
    InstallBrokenOffline(String),
    Unavailable(String),
}

/// Retired/broken shader-replace prefixes that must never linger in
/// `bin\shader-replace\` after in-place updates (mirrors `retired_shaders.rs`).
pub const RETIRED_SHADERS: &[&str] = &[
    "adc5c689b0552cc2.mesh",
    "89a622617919c92a.mesh",
    "a6a6702e5c2a8ba9.mesh",
    "b7a81f5b96f4ca93.mesh",
    "64ea0f3428db6a24.pixel",
    "6539386abadf88c7.pixel",
    "43e24028d4a1faef.pixel",
    "43fc2af1f70920f1.pixel",
    "456f02b52910aabc.pixel",
    "2d0cace65bc05bb2.pixel",
    "e732a8b4bea4c0dd.vertex",
    "1d7b30217b395cd8.vertex",
    "23f70fe3863757dc.vertex",
    "25ebc92075b62822.vertex",
    "72c739b61097456d.vertex",
    "f841ad74ec6e7367.mesh",
    "5bd95fdec765c0d6.mesh",
    "6697dff15287e544.compute",
    "1cd9bc634417a981.pixel",
    "78a7a69c077ecfdc.pixel",
    "0452fc2d2e2fc4c3.compute",
    "87bf9e3f2bf2f052.compute",
    "9f017d9011377efa.compute",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartupRepairSummary {
    pub pgo_restored: bool,
    pub retired_shaders_removed: usize,
    pub stale_defines_removed: bool,
    pub settings_xml_refreshed: bool,
    pub driver_cache_cleared: Option<(String, String)>,
}

impl StartupRepairSummary {
    pub fn any(&self) -> bool {
        self.pgo_restored
            || self.retired_shaders_removed > 0
            || self.stale_defines_removed
            || self.settings_xml_refreshed
            || self.driver_cache_cleared.is_some()
    }

    pub fn summary(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.pgo_restored {
            parts.push("restored PGO backup binary".to_owned());
        }
        if self.retired_shaders_removed > 0 {
            parts.push(format!("removed {} retired shader file(s)", self.retired_shaders_removed));
        }
        if self.stale_defines_removed {
            parts.push("removed stale shader-replace.defines".to_owned());
        }
        if self.settings_xml_refreshed {
            parts.push("refreshed stale settings.xml clock".to_owned());
        }
        if let Some((old, new)) = &self.driver_cache_cleared {
            parts.push(format!("cleared stale pipeline cache after GPU driver update ({old} -> {new})"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(", "))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallIntegrity {
    pub engine_tag: Option<String>,
    pub engine_arch: Option<String>,
    pub needs_repair: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ApplyResult {
    pub message: String,
    pub relaunch_exe: Option<PathBuf>,
}

fn wide_str(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
}

fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("Only HTTPS URLs are permitted: {url}"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().unwrap_or(443)),
        None => (authority, 443),
    };
    if host.is_empty() {
        return Err("Empty host in URL".to_owned());
    }
    Ok((host.to_owned(), port, path.to_owned()))
}

/// Only official GitHub release hosts are permitted for executable/update downloads.
fn is_allowed_github_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    matches!(
        h.as_str(),
        "github.com"
            | "api.github.com"
            | "raw.githubusercontent.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "codeload.github.com"
    )
}

/// Read-only community Mod Browser hosts permitted ONLY for JSON metadata and
/// image thumbnails (never for executable/archive downloads).
fn is_allowed_mod_browser_host(_host: &str) -> bool {
    false
}

fn open_https_request(
    url: &str,
    accept: &str,
    timeout_ms: i32,
    allow_mod_browser: bool,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32, u64), String> {
    let (host, port, path) = parse_https_url(url)?;
    let allowed = is_allowed_github_host(&host) || (allow_mod_browser && is_allowed_mod_browser_host(&host));
    if !allowed {
        return Err(format!("Blocked non-GitHub update host: {host}"));
    }
    let agent = wide_str(&format!("Hurricane-Launcher/{}", crate::config::BUILD_TAG));
    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err("WinHttpOpen failed".to_owned());
    }
    unsafe {
        WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    let whost = wide_str(&host);
    let conn = WinHttpHandle(unsafe { WinHttpConnect(session.0, whost.as_ptr(), port, 0) });
    if conn.0.is_null() {
        return Err(format!("Cannot connect to {host}"));
    }

    let wverb = wide_str("GET");
    let wpath = wide_str(&path);
    let req = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            conn.0,
            wverb.as_ptr(),
            wpath.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    });
    if req.0.is_null() {
        return Err("WinHttpOpenRequest failed".to_owned());
    }

    let hdrs = if accept == "application/vnd.github+json" {
        wide_str(&format!("Accept: {accept}\r\nX-GitHub-Api-Version: 2022-11-28\r\n"))
    } else {
        wide_str(&format!("Accept: {accept}\r\n"))
    };
    let hdr_len = (hdrs.len().saturating_sub(1)) as u32;
    let sent = unsafe { WinHttpSendRequest(req.0, hdrs.as_ptr(), hdr_len, std::ptr::null(), 0, 0, 0) };
    if sent == 0 {
        return Err(format!("Network request failed ({host})"));
    }
    if unsafe { WinHttpReceiveResponse(req.0, std::ptr::null_mut()) } == 0 {
        return Err(format!("No response from {host}"));
    }

    let mut status: u32 = 0;
    let mut status_len = size_of::<u32>() as u32;
    let ok_st = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut status_len,
            std::ptr::null_mut(),
        )
    };
    if ok_st == 0 {
        return Err("Failed reading HTTP status".to_owned());
    }

    let mut content_len: u64 = 0;
    let mut cl_sz = size_of::<u64>() as u32;
    let _ = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            std::ptr::null(),
            (&mut content_len as *mut u64).cast(),
            &mut cl_sz,
            std::ptr::null_mut(),
        )
    };

    Ok((session, conn, req, status, content_len))
}

fn http_get_bytes_inner(
    url: &str,
    accept: &str,
    timeout_ms: i32,
    max_bytes: usize,
    allow_mod_browser: bool,
) -> Result<(u32, Vec<u8>), String> {
    let (_sess, _conn, req, status, _) = open_https_request(url, accept, timeout_ms, allow_mod_browser)?;
    let mut out = Vec::with_capacity(16 * 1024);
    let mut buf = [0u8; 8192];
    loop {
        let mut read = 0u32;
        if unsafe { WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) } == 0 {
            return Err("Failed reading response body".to_owned());
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
        if out.len() > max_bytes {
            break;
        }
    }
    Ok((status, out))
}

pub(crate) fn http_get_bytes(url: &str, accept: &str, timeout_ms: i32, max_bytes: usize) -> Result<(u32, Vec<u8>), String> {
    http_get_bytes_inner(url, accept, timeout_ms, max_bytes, true)
}

pub(crate) fn http_get_string(url: &str, timeout_ms: i32) -> Result<(u32, String), String> {
    let accept = if url.contains("api.github.com") {
        "application/vnd.github+json"
    } else {
        "application/json, text/plain, */*"
    };
    let (status, out) = http_get_bytes_inner(url, accept, timeout_ms, 2 * 1024 * 1024, false)?;
    Ok((status, String::from_utf8_lossy(&out).into_owned()))
}

pub(crate) fn http_get_mod_json(url: &str, timeout_ms: i32) -> Result<(u32, String), String> {
    let (status, out) = http_get_bytes_inner(url, "application/json, */*", timeout_ms, 2 * 1024 * 1024, true)?;
    Ok((status, String::from_utf8_lossy(&out).into_owned()))
}

pub(crate) fn http_download_file<F: FnMut(u64, u64)>(url: &str, dest: &Path, expected_size: u64, mut on_progress: F) -> Result<u64, String> {
    let (_sess, _conn, req, status, content_len) = open_https_request(url, "application/octet-stream", 60_000, false)?;
    if !(200..300).contains(&status) {
        return Err(format!("Download returned HTTP {status}"));
    }
    let total = if content_len > 0 { content_len } else { expected_size };
    let mut file = File::create(dest).map_err(|e| format!("Cannot create {}: {e}", crate::config::redact_user_path(&dest.display().to_string())))?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;
    let mut last_report = 0u64;
    loop {
        let mut read = 0u32;
        if unsafe { WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) } == 0 {
            return Err("Download interrupted".to_owned());
        }
        if read == 0 {
            break;
        }
        file.write_all(&buf[..read as usize])
            .map_err(|e| format!("Disk write error: {e}"))?;
        downloaded = downloaded.saturating_add(u64::from(read));
        if downloaded.saturating_sub(last_report) >= 512 * 1024 {
            last_report = downloaded;
            on_progress(downloaded, total);
        }
    }
    file.flush().map_err(|e| format!("Disk flush error: {e}"))?;
    on_progress(downloaded, total);
    Ok(downloaded)
}

/// Extracts `(major, minor, patch)` from release tags such as
/// `Hurricane-v71`, `Hurricane-v72.1`, `v71`, or `v1.2.4`.
pub fn parse_version_tuple(tag: &str) -> Option<(u32, u32, u32)> {
    let bytes = tag.as_bytes();
    let mut start = None;
    for i in 0..bytes.len() {
        if (bytes[i] == b'v' || bytes[i] == b'V') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            start = Some(i + 1);
            break;
        }
    }
    let start = start.or_else(|| bytes.iter().position(u8::is_ascii_digit))?;
    let mut nums = [0u32; 3];
    let mut count = 0usize;
    let mut i = start;
    while i < bytes.len() && count < 3 {
        if !bytes[i].is_ascii_digit() {
            break;
        }
        let mut val = 0u32;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            val = val.saturating_mul(10).saturating_add(u32::from(bytes[i] - b'0'));
            i += 1;
        }
        nums[count] = val;
        count += 1;
        if bytes.get(i) == Some(&b'.') {
            i += 1;
        } else {
            break;
        }
    }
    (count > 0).then_some((nums[0], nums[1], nums[2]))
}

/// Maps pre-1.0 legacy tags (`v50`..`v99.x`) into epoch 0 and `v1.0.0+` (plus the
/// `v100.x` bridge tags used so older `v99.x` auto-updaters still see `100 > 99`)
/// into epoch 1. Thus `v99.9 < v1.0.0 == v100.0 < v1.0.1`.
fn version_sort_key(tag: &str) -> Option<(u8, u32, u32, u32)> {
    let (maj, min, pat) = parse_version_tuple(tag)?;
    if (50..100).contains(&maj) {
        Some((0, maj, min, pat))
    } else if maj >= 100 {
        Some((1, maj - 99, min, pat))
    } else {
        Some((1, maj, min, pat))
    }
}

/// Returns `true` when `remote_tag` represents a strictly newer version than `current_tag`.
pub fn is_newer_tag(current_tag: &str, remote_tag: &str) -> bool {
    match (version_sort_key(current_tag), version_sort_key(remote_tag)) {
        (Some(cur), Some(rem)) => rem > cur,
        _ => false,
    }
}

/// Formats a release tag cleanly for UI display, normalizing `v100+` legacy-updater
/// bridge tags (e.g. `Hurricane-v101.3.3`) back to their human version (`Hurricane-v2.3.3`).
pub fn display_tag(tag: &str) -> String {
    if let Some((maj, min, pat)) = parse_version_tuple(tag)
        && maj >= 100
    {
        return format!("Hurricane-v{}.{}.{}", maj - 99, min, pat);
    }
    tag.to_owned()
}

pub(crate) fn find_json_string_after(src: &str, key: &str, from: usize) -> Option<(String, usize)> {
    let needle = format!("\"{key}\"");
    let mut pos = from;
    while let Some(rel) = src[pos..].find(&needle) {
        let mut i = pos + rel + needle.len();
        let bytes = src.as_bytes();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b':') {
            pos = i;
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'"') {
            pos = i;
            continue;
        }
        i += 1;
        let mut out = String::new();
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => {
                    i += 1;
                    if i >= bytes.len() {
                        break;
                    }
                    match bytes[i] {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' if i + 4 < bytes.len() => {
                            if let Ok(code) = u16::from_str_radix(&src[i + 1..i + 5], 16) {
                                i += 4;
                                if (0xD800..=0xDBFF).contains(&code)
                                    && i + 6 < bytes.len()
                                    && bytes[i + 1] == b'\\'
                                    && bytes[i + 2] == b'u'
                                    && let Ok(low) = u16::from_str_radix(&src[i + 3..i + 7], 16)
                                    && (0xDC00..=0xDFFF).contains(&low)
                                {
                                    i += 6;
                                    let cp = 0x10000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                    }
                                } else if let Some(ch) = char::from_u32(u32::from(code)) {
                                    out.push(ch);
                                }
                            } else {
                                out.push('u');
                            }
                        }
                        other => out.push(other as char),
                    }
                    i += 1;
                }
                b'"' => return Some((out, i + 1)),
                _ => {
                    let ch = src[i..].chars().next()?;
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        return None;
    }
    None
}

fn find_json_u64_after(src: &str, key: &str, from: usize, limit: usize) -> Option<u64> {
    let slice = &src[from..limit.min(src.len())];
    let needle = format!("\"{key}\"");
    let rel = slice.find(&needle)?;
    let mut i = rel + needle.len();
    let bytes = slice.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    slice[start..i].parse::<u64>().ok()
}

/// Splits top-level JSON objects `{ ... }` inside an array starting after `[`.
fn split_json_array_objects(src: &str, array_open: usize) -> Vec<&str> {
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = array_open;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut obj_start = None;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => {
                if depth == 0 {
                    obj_start = Some(i);
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 && let Some(s) = obj_start.take() {
                    out.push(&src[s..=i]);
                }
            }
            b']' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    out
}

/// Turns a GitHub Markdown release body into clean, readable plain-text patch notes
/// for the in-launcher Update Ready popup (stopping before Downloads / Legal / Credits).
pub fn clean_release_notes(raw: &str) -> String {
    fn strip_md_links(line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let mut rest = line;
        while let Some(open_b) = rest.find('[') {
            out.push_str(&rest[..open_b]);
            let after_b = &rest[open_b + 1..];
            if let Some(close_b) = after_b.find("](") {
                let label = &after_b[..close_b];
                let after_p = &after_b[close_b + 2..];
                if let Some(close_p) = after_p.find(')') {
                    out.push_str(label);
                    rest = &after_p[close_p + 1..];
                    continue;
                }
            }
            out.push('[');
            rest = after_b;
        }
        out.push_str(rest);
        out
    }

    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("### downloads")
            || lower.starts_with("## downloads")
            || lower.starts_with("### legal")
            || lower.starts_with("## legal")
            || lower.starts_with("### credits")
            || lower.starts_with("## credits")
            || lower.starts_with("### zero donations")
        {
            break;
        }
        if trimmed == "---" || trimmed == "***" {
            continue;
        }
        if trimmed.is_empty() {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        let stripped = strip_md_links(raw_line)
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        let t = stripped.trim_start();
        let cleaned = if let Some(h) = t.strip_prefix("### ").or_else(|| t.strip_prefix("## ")).or_else(|| t.strip_prefix("# ")) {
            format!("§{}", h.trim())
        } else if let Some(q) = t.strip_prefix("> ") {
            q.trim().to_owned()
        } else if raw_line.starts_with("  - ") || raw_line.starts_with("    - ") || raw_line.starts_with("\t- ") {
            format!("  · {}", t.trim_start_matches("- ").trim())
        } else if let Some(b) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            format!("• {}", b.trim())
        } else {
            t.trim().to_owned()
        };
        if !cleaned.is_empty() {
            lines.push(cleaned);
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        "A new Hurricane update is ready to download and install. All saves, mods, and settings stay untouched.".to_owned()
    } else {
        lines.join("\n")
    }
}

/// Parses GitHub's `/releases/latest` JSON payload into [`ReleaseInfo`],
/// picking the best `.zip` release asset for the host CPU and extracting patch notes.
fn is_znver5_asset_name(lower_name: &str) -> bool {
    lower_name.contains("znver5") || lower_name.contains("zen5")
}

fn release_asset_score(lower_name: &str, prefer_znver5: bool) -> i32 {
    if lower_name.contains("symbols")
        || lower_name.contains("pdb")
        || lower_name.contains("source")
        || lower_name.contains("debug")
        || lower_name.contains("pgo")
        || lower_name.contains("dx12-pack")
        || lower_name.contains("shader-pack")
    {
        return -100;
    }
    let is_znver5 = is_znver5_asset_name(lower_name);
    if is_znver5 && !prefer_znver5 {
        return -100;
    }
    let mut score = 0;
    if lower_name.contains("hurricane") || lower_name.contains("khamcity") {
        score += 50;
    }
    if lower_name.contains("portable") || lower_name.contains("full") {
        score += 30;
    } else if lower_name.contains("update") {
        score += 15;
    }
    if is_znver5 && prefer_znver5 {
        score += 40;
    }
    if lower_name.contains("amd-only")
        || lower_name.contains("amd-test")
        || lower_name.contains("nvidia-only")
        || lower_name.contains("pre-pgo")
        || lower_name.contains("test")
    {
        score -= 40;
    }
    score
}

pub fn parse_release_json(json: &str) -> Option<ReleaseInfo> {
    parse_release_json_for_cpu(json, crate::hw::host_is_znver5())
}

pub fn parse_release_json_for_cpu(json: &str, prefer_znver5: bool) -> Option<ReleaseInfo> {
    let (tag, _) = find_json_string_after(json, "tag_name", 0)?;
    let html_url = find_json_string_after(json, "html_url", 0)
        .map(|(s, _)| s)
        .unwrap_or_else(|| format!("https://github.com/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tag/{tag}"));
    let raw_body = find_json_string_after(json, "body", 0)
        .map(|(s, _)| s)
        .unwrap_or_default();
    let notes = clean_release_notes(&raw_body);

    let assets_key = json.find("\"assets\"")?;
    let array_open = assets_key + json[assets_key..].find('[')? + 1;
    let mut best: Option<(i32, String, String, u64)> = None;
    for asset in split_json_array_objects(json, array_open) {
        let Some((url, _)) = find_json_string_after(asset, "browser_download_url", 0) else {
            continue;
        };
        let lower_url = url.to_ascii_lowercase();
        if !lower_url.ends_with(".zip")
            || !lower_url.starts_with("https://")
            || !parse_https_url(&url).is_ok_and(|(h, _, _)| is_allowed_github_host(&h))
        {
            continue;
        }
        let name = find_json_string_after(asset, "name", 0)
            .map(|(n, _)| n)
            .unwrap_or_else(|| url.rsplit('/').next().unwrap_or("release.zip").to_owned());
        let size = find_json_u64_after(asset, "size", 0, asset.len()).unwrap_or(0);
        let score = release_asset_score(&name.to_ascii_lowercase(), prefer_znver5);
        if score < 0 {
            continue;
        }
        let take = match &best {
            None => true,
            Some((prev_score, _, _, prev_size)) => {
                score > *prev_score || (score == *prev_score && size > *prev_size)
            }
        };
        if take {
            best = Some((score, name, url, size));
        }
    }
    let (_, asset_name, download_url, size_bytes) = best?;
    Some(ReleaseInfo {
        tag,
        asset_name,
        download_url,
        size_bytes,
        html_url,
        notes,
    })
}

/// Streams `exe` in 64 KiB chunks (with overlap across chunk boundaries) and
/// extracts an ASCII marker `<prefix><value>;`.
fn read_engine_marker(exe: &Path, prefix: &[u8]) -> Option<String> {
    use std::io::Read;
    const OVERLAP: usize = 80;
    let mut f = File::open(exe).ok()?;
    let mut buf = vec![0u8; 64 * 1024 + OVERLAP];
    let mut carry = 0usize;
    loop {
        let n = f.read(&mut buf[carry..]).ok()?;
        if n == 0 {
            return None;
        }
        let total = carry + n;
        let hay = &buf[..total];
        if let Some(pos) = hay.windows(prefix.len()).position(|w| w == prefix) {
            let start = pos + prefix.len();
            if let Some(rel_end) = hay[start..].iter().position(|&b| b == b';') {
                let raw = &hay[start..start + rel_end];
                if !raw.is_empty() && raw.len() <= 48 && raw.iter().all(|b| b.is_ascii_graphic()) {
                    return String::from_utf8(raw.to_vec()).ok();
                }
            }
        }
        carry = total.min(OVERLAP);
        buf.copy_within(total - carry..total, 0);
    }
}

/// Extracts the embedded `HURRICANE-BUILD-ID:<tag>;` marker written into `larp-hurricane.exe`.
pub fn read_engine_build_tag(exe: &Path) -> Option<String> {
    read_engine_marker(exe, b"HURRICANE-BUILD-ID:")
}

/// Extracts the embedded `HURRICANE-CPU-ARCH:<arch>;` marker (`znver5`, `x86-64-v3`, etc.).
pub fn read_engine_cpu_arch(exe: &Path) -> Option<String> {
    read_engine_marker(exe, b"HURRICANE-CPU-ARCH:")
}

/// True when the Native DX12 shader pack (`render.pack` + `render.pipelines`) is installed.
pub fn has_render_pack(root_dir: &Path) -> bool {
    let bin = root_dir.join("bin");
    (bin.join(r"D3D12\render.pack").is_file() && bin.join(r"D3D12\render.pipelines").is_file())
        || (bin.join("render.pack").is_file() && bin.join("render.pipelines").is_file())
}

/// Checks whether the installed engine binary (`bin\larp-hurricane.exe`),
/// `bin\shader-replace\`, and core vendor runtime DLLs match `launcher_tag`.
pub fn check_install_integrity(
    root_dir: &Path,
    launcher_tag: &str,
    vendor: crate::hw::GpuVendor,
) -> InstallIntegrity {
    let bin = root_dir.join("bin");
    let preferred = bin.join("larp-hurricane.exe");
    let exe = if preferred.is_file() {
        Some(preferred)
    } else if bin.join("larp.exe").is_file() {
        Some(bin.join("larp.exe"))
    } else {
        None
    };

    let Some(exe_path) = exe else {
        return InstallIntegrity {
            engine_tag: None,
            engine_arch: None,
            needs_repair: true,
            reason: Some("Missing engine binary bin\\larp-hurricane.exe".to_owned()),
        };
    };

    let engine_tag = read_engine_build_tag(&exe_path);
    let engine_arch = read_engine_cpu_arch(&exe_path);
    match engine_tag.as_deref() {
        None => {
            return InstallIntegrity {
                engine_tag: None,
                engine_arch,
                needs_repair: true,
                reason: Some(format!(
                    "bin\\larp-hurricane.exe does not match {launcher_tag} (unrecognized build)"
                )),
            };
        }
        Some(etag) => {
            if is_newer_tag(etag, launcher_tag) {
                return InstallIntegrity {
                    engine_tag: Some(etag.to_owned()),
                    engine_arch,
                    needs_repair: true,
                    reason: Some(format!(
                        "Outdated engine binary ({etag} on disk, launcher is {launcher_tag})"
                    )),
                };
            }
        }
    }

    if !crate::hw::host_is_znver5() && engine_arch.as_deref() == Some("znver5") {
        return InstallIntegrity {
            engine_tag,
            engine_arch,
            needs_repair: true,
            reason: Some(
                "Installed engine binary requires an AMD Zen 5 CPU; repair will switch to universal x86-64-v3"
                    .to_owned(),
            ),
        };
    }

    let mut missing: Vec<&'static str> = Vec::new();
    if !bin.join(r"D3D12\D3D12Core.dll").is_file() {
        missing.push("D3D12Core.dll");
    }
    if !bin.join("hurricane_dx12.dll").is_file() {
        missing.push("hurricane_dx12.dll");
    }
    if !has_render_pack(root_dir) {
        missing.push("Native DX12 shader pack");
    }
    if !bin.join("SDL3.dll").is_file() {
        missing.push("SDL3.dll");
    }
    if !root_dir.join("locales").join("en.json").is_file() {
        missing.push("locales\\en.json");
    }
    if crate::config::count_dxil_files(&bin.join("shader-replace")) == 0 {
        missing.push("shader-replace\\");
    }
    match vendor {
        crate::hw::GpuVendor::Nvidia => {
            if !bin.join(r"dlss\nvngx_dlss.dll").is_file() {
                missing.push("nvngx_dlss.dll");
            }
            if !bin.join(r"streamline\sl.interposer.dll").is_file() {
                missing.push("sl.interposer.dll");
            }
            if !bin.join(r"shader-replace\nvidia-od\191ecaed66eea3b1.compute.dxil").is_file() {
                missing.push("nvidia-od shader");
            }
        }
        crate::hw::GpuVendor::Amd | crate::hw::GpuVendor::Intel => {
            if !bin.join(r"fsr\amd_fidelityfx_upscaler_dx12.dll").is_file() {
                missing.push("FSR upscaler DLL");
            }
            if !bin.join(r"fsr\amd_fidelityfx_framegeneration_dx12.dll").is_file() {
                missing.push("FSR FrameGen DLL");
            }
            if !bin.join(r"fsr\amd_fidelityfx_loader_dx12.dll").is_file() {
                missing.push("FSR loader DLL");
            }
        }
        crate::hw::GpuVendor::Other => {}
    }
    if !missing.is_empty() {
        return InstallIntegrity {
            engine_tag,
            engine_arch,
            needs_repair: true,
            reason: Some(format!("Missing required runtime files: {}", missing.join(", "))),
        };
    }

    InstallIntegrity {
        engine_tag,
        engine_arch,
        needs_repair: false,
        reason: None,
    }
}

fn rewrite_xml_tag_value(xml: &str, tag: &str, expected: &str) -> (String, bool) {
    let needle = format!("<{tag}");
    let mut out = String::with_capacity(xml.len() + 16);
    let mut rest = xml;
    let mut changed = false;
    while let Some(pos) = rest.find(&needle) {
        let after_name = pos + needle.len();
        let next_byte = rest.as_bytes().get(after_name).copied();
        if !matches!(next_byte, Some(b' ' | b'\t')) {
            out.push_str(&rest[..after_name]);
            rest = &rest[after_name..];
            continue;
        }
        let Some(rel_end) = rest[after_name..].find('>') else {
            break;
        };
        let tag_end = after_name + rel_end + 1;
        let tag_slice = &rest[pos..tag_end];
        if let Some(val_pos) = tag_slice.find("value=\"") {
            let val_start = val_pos + "value=\"".len();
            if let Some(val_rel_end) = tag_slice[val_start..].find('"') {
                let cur_val = &tag_slice[val_start..val_start + val_rel_end];
                if cur_val != expected {
                    out.push_str(&rest[..pos]);
                    out.push_str(&tag_slice[..val_start]);
                    out.push_str(expected);
                    out.push_str(&tag_slice[val_start + val_rel_end..]);
                    changed = true;
                    rest = &rest[tag_end..];
                    continue;
                }
            }
        }
        out.push_str(&rest[..tag_end]);
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    (out, changed)
}

fn target_xml_frame_rate_limit(root_dir: &Path) -> u32 {
    let ini = root_dir.join("data").join("7952987A").join("settings.ini");
    if let Ok(text) = fs::read_to_string(ini)
        && let Some(raw) = crate::config::ini_get(&text, "frame_rate")
        && raw.trim().parse::<u32>().is_ok_and(|n| n > 120)
    {
        return 240;
    }
    120
}

/// Refreshes stale clock fields (`<desiredFPS>` and `<frameRateLimit>`) in the
/// saved title `data\7952987A\storage\settings\settings.xml` when present on disk,
/// preserving every other XML tag and user setting verbatim. Returns `true` if
/// the file was updated.
pub fn sanitize_title_settings_xml(root_dir: &Path, target_limit: u32) -> bool {
    let xml_path = root_dir
        .join("data")
        .join("7952987A")
        .join("storage")
        .join("settings")
        .join("settings.xml");
    let Ok(raw) = fs::read_to_string(&xml_path) else {
        return false;
    };
    if raw.contains('\0') || !raw.contains("<rage__fwSystemSettingsCollection") {
        return false;
    }
    let limit_str = target_limit.to_string();
    let (step1, c1) = rewrite_xml_tag_value(&raw, "desiredFPS", "60");
    let (step2, c2) = rewrite_xml_tag_value(&step1, "frameRateLimit", &limit_str);
    if !c1 && !c2 {
        return false;
    }
    let tmp = xml_path.with_extension(format!("xml.{}.tmp", std::process::id()));
    let ok = fs::write(&tmp, step2.as_bytes()).and_then(|()| fs::rename(&tmp, &xml_path));
    if ok.is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

fn prune_retired_shaders_in(dir: &Path, depth: usize) -> usize {
    if depth > 4 || !dir.is_dir() {
        return 0;
    }
    let mut removed = 0usize;
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                removed += prune_retired_shaders_in(&p, depth + 1);
            } else if p.is_file() {
                let name_low = entry.file_name().to_string_lossy().to_ascii_lowercase();
                let is_retired = RETIRED_SHADERS.iter().any(|prefix| {
                    name_low.starts_with(prefix)
                        && name_low.as_bytes().get(prefix.len()) == Some(&b'.')
                });
                if is_retired && fs::remove_file(&p).is_ok() {
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// Safe, silent startup self-repair (never touches saves, `cache\dstorage`,
/// `mods\`, or unrelated user preferences):
/// 1. Restores any leftover PGO backup binary (`bin\larp.pgo-saved.exe`).
/// 2. Deletes retired/broken files in `bin\shader-replace\` (including subdirs)
///    and stale non-empty `shader-replace.defines`.
/// 3. Refreshes stale `<desiredFPS>` / `<frameRateLimit>` tags in
///    `data\7952987A\storage\settings\settings.xml` (prevents 1.5x speed bug on
///    in-place updates from v88–v99.5).
/// 4. Clears stale `cache\pipelines` automatically if the GPU driver version
///    changed since the cache was stamped (preventing driver-mismatch PSO stutters/crashes).
pub fn auto_repair_local_install(root_dir: &Path, driver_version: Option<&str>) -> StartupRepairSummary {
    let mut out = StartupRepairSummary::default();

    // 1. Recover any leftover PGO backup binary.
    let pgo_bak = root_dir.join("bin").join("larp.pgo-saved.exe");
    if pgo_bak.is_file() {
        crate::config::restore_pgo_binary(root_dir);
        if !pgo_bak.is_file() {
            out.pgo_restored = true;
        }
    }

    // 1b. Clean up legacy external MFG-Unlocker DLL & overlay sidecars (`bin\mfg\`, `bin\RTX40MFG-*`, `bin\RTXMFG-*`)
    // now that Hurricane's built-in zero-UI Ada MFG handles 2x-6x natively out of the box.
    let bin_dir = root_dir.join("bin");
    let legacy_mfg = bin_dir.join("mfg");
    if legacy_mfg.is_dir() {
        let _ = fs::remove_dir_all(&legacy_mfg);
    }
    if let Ok(rd) = fs::read_dir(&bin_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Some(name) = p.file_name().and_then(|s| s.to_str())
            {
                let low = name.to_ascii_lowercase();
                if low.starts_with("rtx40mfg-") || low.starts_with("rtxmfg-") {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }

    // 2. Prune retired shader-replace entries (top-level & subdirs) + stale non-empty shader-replace.defines.
    let sr = root_dir.join("bin").join("shader-replace");
    if sr.is_dir() {
        out.retired_shaders_removed += prune_retired_shaders_in(&sr, 0);
        let defines = sr.join("shader-replace.defines");
        if defines.is_file()
            && fs::metadata(&defines).is_ok_and(|m| m.len() > 0)
            && fs::remove_file(&defines).is_ok()
        {
            out.stale_defines_removed = true;
        }
    }

    // 3. Refresh stale title settings.xml clock tags (desiredFPS=30, frameRateLimit=30/0/1000).
    let target_limit = target_xml_frame_rate_limit(root_dir);
    out.settings_xml_refreshed = sanitize_title_settings_xml(root_dir, target_limit);

    // 4. Detect GPU driver change against `cache\pipelines\driver-stamp.txt`.
    if let Some(cur_drv) = driver_version.map(str::trim).filter(|s| !s.is_empty()) {
        let pipe_dir = root_dir.join("cache").join("pipelines");
        if pipe_dir.is_dir() {
            let stamp = pipe_dir.join("driver-stamp.txt");
            match fs::read_to_string(&stamp) {
                Ok(prev) => {
                    let prev_trim = prev.trim();
                    if !prev_trim.is_empty() && !prev_trim.eq_ignore_ascii_case(cur_drv) {
                        if fs::remove_dir_all(&pipe_dir).is_ok() {
                            let _ = fs::create_dir_all(&pipe_dir);
                            let _ = fs::write(&stamp, cur_drv);
                            out.driver_cache_cleared = Some((prev_trim.to_owned(), cur_drv.to_owned()));
                        }
                    }
                }
                Err(_) => {
                    // First boot with stamp tracking: record current driver without wiping
                    // a healthy existing pipeline cache.
                    let _ = fs::write(&stamp, cur_drv);
                }
            }
        }
    }

    out
}

pub(crate) fn resolve_install_outcome_for_cpu(
    integrity: &InstallIntegrity,
    current_tag: &str,
    remote: Result<Option<ReleaseInfo>, String>,
    host_is_znver5: bool,
) -> CheckOutcome {
    if integrity.needs_repair {
        let reason = integrity
            .reason
            .clone()
            .unwrap_or_else(|| "Install is incomplete or out of sync".to_owned());
        return match remote {
            Ok(Some(rel)) => {
                // Only auto-repair from GitHub if the published release is at least as new
                // as our launcher tag (never downgrade a newer local dev build!).
                let can_fix = !is_newer_tag(&rel.tag, current_tag);
                if can_fix {
                    CheckOutcome::RepairNeeded(rel, reason)
                } else {
                    CheckOutcome::InstallBrokenOffline(reason)
                }
            }
            _ => CheckOutcome::InstallBrokenOffline(reason),
        };
    }

    match remote {
        Ok(Some(rel)) if is_newer_tag(current_tag, &rel.tag) => CheckOutcome::UpdateAvailable(rel),
        Ok(Some(mut rel))
            if host_is_znver5
                && !is_newer_tag(&rel.tag, current_tag)
                && is_znver5_asset_name(&rel.asset_name.to_ascii_lowercase())
                && integrity.engine_arch.as_deref() != Some("znver5") =>
        {
            rel.notes = format!(
                "§AMD Zen 5 CPU Detected\n• Upgrading engine binary to native Zen 5 (znver5 / AVX-512) build for your CPU.\n\n{}",
                rel.notes
            );
            CheckOutcome::UpdateAvailable(rel)
        }
        Ok(Some(rel)) => CheckOutcome::UpToDate(rel.tag),
        Ok(None) => CheckOutcome::UpToDate(current_tag.to_owned()),
        Err(e) => CheckOutcome::Unavailable(e),
    }
}

#[cfg(test)]
pub(crate) fn resolve_install_outcome(
    integrity: &InstallIntegrity,
    current_tag: &str,
    remote: Result<Option<ReleaseInfo>, String>,
) -> CheckOutcome {
    resolve_install_outcome_for_cpu(integrity, current_tag, remote, false)
}

/// Queries GitHub Releases for a newer Hurricane version and verifies the local
/// install's engine binary and runtime files actually match `current_tag`.
pub fn check_latest_release_for_install(
    root_dir: &Path,
    current_tag: &str,
    vendor: crate::hw::GpuVendor,
) -> CheckOutcome {
    let integrity = check_install_integrity(root_dir, current_tag, vendor);
    let host_znver5 = crate::hw::host_is_znver5();
    // If core runtime DLLs are missing, pull the full portable x86-64-v3 package first
    // so every static runtime file is restored; on healthy Zen 5 installs, pull znver5.
    let prefer_znver5 = host_znver5 && !integrity.needs_repair;
    let remote = match http_get_string(API_URL, 6_000) {
        Ok((200, body)) => Ok(parse_release_json_for_cpu(&body, prefer_znver5)),
        Ok((404, _)) => Err("No public GitHub release published yet".to_owned()),
        Ok((403, _)) => Err("GitHub API rate limit reached — try later".to_owned()),
        Ok((code, _)) => Err(format!("GitHub returned HTTP {code}")),
        Err(e) => Err(e),
    };
    resolve_install_outcome_for_cpu(&integrity, current_tag, remote, host_znver5)
}

/// Queries GitHub Releases for a newer Hurricane version.
#[allow(dead_code)]
pub fn check_latest_release(current_tag: &str) -> CheckOutcome {
    match http_get_string(API_URL, 6_000) {
        Ok((200, body)) => match parse_release_json(&body) {
            Some(rel) if is_newer_tag(current_tag, &rel.tag) => CheckOutcome::UpdateAvailable(rel),
            Some(rel) => CheckOutcome::UpToDate(rel.tag),
            None => CheckOutcome::UpToDate(current_tag.to_owned()),
        },
        Ok((404, _)) => CheckOutcome::Unavailable("No public GitHub release published yet".to_owned()),
        Ok((403, _)) => CheckOutcome::Unavailable("GitHub API rate limit reached — try later".to_owned()),
        Ok((code, _)) => CheckOutcome::Unavailable(format!("GitHub returned HTTP {code}")),
        Err(e) => CheckOutcome::Unavailable(e),
    }
}

fn remove_file_with_retry(path: &Path) {
    if !path.is_file() {
        return;
    }
    for attempt in 0..10 {
        if fs::remove_file(path).is_ok() || !path.exists() {
            break;
        }
        if attempt < 9 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// Cleans up `Hurricane.exe.old`, legacy `Khamcity.exe.old`, and any locked runtime
/// `*.old` files (such as `bin\D3D12\D3D12Core.dll.old`) left behind after a self-update
/// relaunch. Retries briefly while the exiting previous launcher releases its image locks.
pub fn cleanup_old_launcher(root_dir: &Path) {
    for name in ["Hurricane.exe.old", "Khamcity.exe.old"] {
        remove_file_with_retry(&root_dir.join(name));
    }
    let bin = root_dir.join("bin");
    for dir in [
        bin.clone(),
        bin.join("D3D12"),
        bin.join("dlss"),
        bin.join("fsr"),
        bin.join("xess"),
        bin.join("streamline"),
    ] {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with(".old"))
            {
                remove_file_with_retry(&p);
            }
        }
    }
}

fn find_dir_named(dir: &Path, target_lower: &str, depth: usize) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(target_lower))
            {
                return Some(p);
            }
            if depth > 0 {
                subdirs.push(p);
            }
        }
    }
    for sub in subdirs {
        if let Some(found) = find_dir_named(&sub, target_lower, depth - 1) {
            return Some(found);
        }
    }
    None
}

fn find_file_named(dir: &Path, target_lower: &str, depth: usize) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() {
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(target_lower))
            {
                return Some(p);
            }
        } else if depth > 0 && p.is_dir() {
            subdirs.push(p);
        }
    }
    for sub in subdirs {
        if let Some(found) = find_file_named(&sub, target_lower, depth - 1) {
            return Some(found);
        }
    }
    None
}

fn is_valid_pe(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else { return false };
    bytes.len() > 64 && bytes[0] == b'M' && bytes[1] == b'Z'
}

fn is_valid_zip(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let mut hdr = [0u8; 4];
    std::io::Read::read_exact(&mut f, &mut hdr).is_ok() && hdr[0] == b'P' && hdr[1] == b'K'
}

fn is_sharing_or_lock_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5 | 32 | 33)) || err.kind() == std::io::ErrorKind::PermissionDenied
}

fn old_sidecar_path(target: &Path, with_pid: bool) -> PathBuf {
    let mut name = target
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("file"));
    if with_pid {
        name.push(format!(".{}.old", std::process::id()));
    } else {
        name.push(".old");
    }
    target.with_file_name(name)
}

/// Copies `from` to `to` safely even when `to` is a DLL mapped into the running
/// launcher (for example `bin\D3D12\D3D12Core.dll` loaded by the Agility SDK probe):
/// 1. Skips overwriting when `to` is already byte-for-byte identical.
/// 2. If Windows returns a sharing/access violation on a changed DLL, atomically
///    renames `to` aside to `<name>.old` (cleaned up on next launch) before copying.
fn copy_file_safe(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.is_file() && files_identical(from, to) {
        return Ok(());
    }
    match fs::copy(from, to) {
        Ok(_) => Ok(()),
        Err(err) if to.is_file() && is_sharing_or_lock_error(&err) => {
            let mut backup = old_sidecar_path(to, false);
            let _ = fs::remove_file(&backup);
            if backup.exists() {
                backup = old_sidecar_path(to, true);
                let _ = fs::remove_file(&backup);
            }
            if fs::rename(to, &backup).is_err() {
                return Err(err);
            }
            match fs::copy(from, to) {
                Ok(_) => Ok(()),
                Err(copy_err) => {
                    let _ = fs::rename(&backup, to);
                    Err(copy_err)
                }
            }
        }
        Err(err) => Err(err),
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<usize> {
    fs::create_dir_all(dst)?;
    let mut count = 0usize;
    for entry in fs::read_dir(src)?.flatten() {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            count += copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            copy_file_safe(&from, &to)?;
            count += 1;
        }
    }
    Ok(count)
}

fn files_identical(a: &Path, b: &Path) -> bool {
    use std::io::Read;
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else { return false };
    if ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (File::open(a), File::open(b)) else { return false };
    let mut buf_a = vec![0u8; 64 * 1024];
    let mut buf_b = vec![0u8; 64 * 1024];
    loop {
        let Ok(na) = fa.read(&mut buf_a) else { return false };
        if na == 0 {
            let Ok(nb) = fb.read(&mut buf_b[..1]) else { return false };
            return nb == 0;
        }
        let mut filled = 0usize;
        while filled < na {
            let Ok(nb) = fb.read(&mut buf_b[filled..na]) else { return false };
            if nb == 0 {
                return false;
            }
            filled += nb;
        }
        if buf_a[..na] != buf_b[..na] {
            return false;
        }
    }
}

/// Downloads `rel` from GitHub Releases and applies it cleanly in-place
/// (preserving saves, shader caches, mods, loading screens, local `render.pack`, and `.ini` files).
/// If `bin\D3D12\render.{pack,pipelines}` is missing (e.g. fresh portable download or pre-v2.0 upgrade),
/// automatically fetches the pinned static `dx12-pack-v1` archive once with SHA-256 verification.
pub fn download_and_apply_update<F: FnMut(String)>(
    root_dir: &Path,
    rel: &ReleaseInfo,
    mut on_status: F,
) -> Result<ApplyResult, String> {
    // Fast path: if this install is already on `rel.tag` and ONLY missing the Native DX12 shader
    // pack (fresh lightweight portable extract clicking Repair), skip re-downloading the app zip.
    let bin = root_dir.join("bin");
    let exe_matches = read_engine_build_tag(&bin.join("larp-hurricane.exe"))
        .is_some_and(|etag| etag == rel.tag);
    if !has_render_pack(root_dir)
        && rel.tag == crate::config::BUILD_TAG
        && exe_matches
        && bin.join("hurricane_dx12.dll").is_file()
        && bin.join(r"D3D12\D3D12Core.dll").is_file()
    {
        download_and_install_dx12_pack(root_dir, &mut on_status)?;
        return Ok(ApplyResult {
            message: "Installed Native DX12 shader pack (bin\\D3D12\\render.pack + render.pipelines). Ready to play!".to_owned(),
            relaunch_exe: None,
        });
    }

    let safe_tag: String = rel
        .tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_' { c } else { '_' })
        .collect();
    let zip_path = std::env::temp_dir().join(format!("hurricane-update-{safe_tag}-{}.zip", std::process::id()));
    let _ = fs::remove_file(&zip_path);

    let shown_tag = display_tag(&rel.tag);
    on_status(format!("Downloading {shown_tag}..."));
    let dl_res = http_download_file(&rel.download_url, &zip_path, rel.size_bytes, |got, tot| {
        if tot > 0 {
            let pct = ((got as f64 / tot as f64) * 100.0).min(100.0);
            on_status(format!(
                "Downloading {shown_tag} ({:.1} / {:.1} MB · {:.0}%)",
                got as f64 / 1_048_576.0,
                tot as f64 / 1_048_576.0,
                pct
            ));
        } else {
            on_status(format!("Downloading {shown_tag} ({:.1} MB)...", got as f64 / 1_048_576.0));
        }
    });
    if let Err(e) = dl_res {
        let _ = fs::remove_file(&zip_path);
        return Err(e);
    }
    if !is_valid_zip(&zip_path) {
        let _ = fs::remove_file(&zip_path);
        return Err("Downloaded file is not a valid .zip archive".to_owned());
    }

    on_status(format!("Extracting {shown_tag}..."));
    let mut res = apply_update_zip(root_dir, &zip_path, &rel.tag)?;
    let _ = fs::remove_file(&zip_path);

    if !has_render_pack(root_dir) {
        download_and_install_dx12_pack(root_dir, &mut on_status)?;
        res.message.push_str(" + installed Native DX12 shader pack");
    }
    Ok(res)
}

/// Verifies `zip_path` (when `expected_sha256` is non-empty), extracts `render.pack` and
/// `render.pipelines` into `root_dir\bin\D3D12\`, and removes legacy top-level `bin\render.*`.
pub fn install_dx12_pack_from_zip(
    root_dir: &Path,
    zip_path: &Path,
    expected_sha256: Option<&str>,
) -> Result<usize, String> {
    if let Some(expected) = expected_sha256.filter(|s| !s.is_empty()) {
        let actual = sha256_file_hex(zip_path)?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "Native DX12 shader pack SHA-256 mismatch (got {actual}, expected {expected})"
            ));
        }
    }
    let stage = std::env::temp_dir().join(format!("hurricane-dx12-pack-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| format!("Failed creating shader pack staging dir: {e}"))?;

    let result = (|| -> Result<usize, String> {
        crate::zipio::extract_zip_to_dir(zip_path, &stage)
            .map_err(|e| format!("Failed extracting Native DX12 shader pack: {e}"))?;
        let pack_src = find_file_named(&stage, "render.pack", 4)
            .ok_or_else(|| "Shader pack archive is missing render.pack".to_owned())?;
        let pipe_src = find_file_named(&stage, "render.pipelines", 4)
            .ok_or_else(|| "Shader pack archive is missing render.pipelines".to_owned())?;

        let bin_dir = root_dir.join("bin");
        let d3d12_dir = bin_dir.join("D3D12");
        fs::create_dir_all(&d3d12_dir).map_err(|e| format!("Failed creating bin\\D3D12\\: {e}"))?;
        copy_file_safe(&pack_src, &d3d12_dir.join("render.pack"))
            .map_err(|e| format!("Failed installing bin\\D3D12\\render.pack: {e}"))?;
        copy_file_safe(&pipe_src, &d3d12_dir.join("render.pipelines"))
            .map_err(|e| format!("Failed installing bin\\D3D12\\render.pipelines: {e}"))?;

        let _ = fs::remove_file(bin_dir.join("render.pack"));
        let _ = fs::remove_file(bin_dir.join("render.pipelines"));
        Ok(2)
    })();

    let _ = fs::remove_dir_all(&stage);
    result
}

/// Streams the pinned static `Hurricane-dx12-pack-v1.zip` from GitHub Releases into `bin\D3D12\`.
pub fn download_and_install_dx12_pack<F: FnMut(String)>(
    root_dir: &Path,
    mut on_status: F,
) -> Result<usize, String> {
    let zip_path = std::env::temp_dir().join(format!("hurricane-dx12-pack-{}.zip", std::process::id()));
    let _ = fs::remove_file(&zip_path);
    on_status("Downloading Native DX12 shader pack (one-time)...".to_owned());
    let dl_res = http_download_file(DX12_PACK_URL, &zip_path, 0, |got, tot| {
        if tot > 0 {
            let pct = ((got as f64 / tot as f64) * 100.0).min(100.0);
            on_status(format!(
                "Downloading DX12 shader pack ({:.1} / {:.1} MB · {:.0}%)",
                got as f64 / 1_048_576.0,
                tot as f64 / 1_048_576.0,
                pct
            ));
        } else {
            on_status(format!(
                "Downloading DX12 shader pack ({:.1} MB)...",
                got as f64 / 1_048_576.0
            ));
        }
    });
    if let Err(e) = dl_res {
        let _ = fs::remove_file(&zip_path);
        return Err(format!("Failed downloading Native DX12 shader pack: {e}"));
    }
    if !is_valid_zip(&zip_path) {
        let _ = fs::remove_file(&zip_path);
        return Err("Downloaded Native DX12 shader pack is not a valid .zip archive".to_owned());
    }
    on_status("Verifying & extracting Native DX12 shader pack...".to_owned());
    let res = install_dx12_pack_from_zip(root_dir, &zip_path, Some(DX12_PACK_SHA256));
    let _ = fs::remove_file(&zip_path);
    res
}

/// Returns `true` ONLY for Hurricane's own engine executables (never the launcher
/// itself, generic `larp.exe`, or any unrelated Windows/user application).
pub(crate) fn is_hurricane_engine_exe(exe_name: &str) -> bool {
    let lower = exe_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "larp-hurricane.exe"
            | "hurricane-native.exe"
            | "larp.pgo-gen.exe"
            | "larp-khamcity.exe"
            | "khamcity-larp.exe"
    ) || (lower.starts_with("larp-hurricane.") && lower.ends_with(".exe"))
}

/// Terminates any lingering Hurricane engine processes matched strictly by
/// [`is_hurricane_engine_exe`], skipping PID 0, PID 4, and the current process.
/// Returns the number of processes signaled.
pub(crate) fn terminate_hurricane_engine_processes() -> usize {
    #[cfg(all(windows, not(test)))]
    {
        use std::ffi::c_void;

        const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
        const PROCESS_TERMINATE: u32 = 0x0001;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const INVALID_HANDLE: isize = -1;

        #[repr(C)]
        struct ProcessEntry32W {
            dw_size: u32,
            cnt_usage: u32,
            th32_process_id: u32,
            th32_default_heap_id: usize,
            th32_module_id: u32,
            cnt_threads: u32,
            th32_parent_process_id: u32,
            pc_pri_class_base: i32,
            dw_flags: u32,
            sz_exe_file: [u16; 260],
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
            fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
            fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
            fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
            fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }

        let self_pid = std::process::id();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap.is_null() || snap as isize == INVALID_HANDLE {
            return 0;
        }
        let mut entry = ProcessEntry32W {
            dw_size: size_of::<ProcessEntry32W>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0; 260],
        };
        let mut handles: Vec<*mut c_void> = Vec::new();
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            let pid = entry.th32_process_id;
            if pid > 4 && pid != self_pid {
                let nul = entry.sz_exe_file.iter().position(|&c| c == 0).unwrap_or(entry.sz_exe_file.len());
                let exe = String::from_utf16_lossy(&entry.sz_exe_file[..nul]);
                if is_hurricane_engine_exe(&exe) {
                    let h = unsafe { OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid) };
                    if !h.is_null() {
                        if unsafe { TerminateProcess(h, 0) } != 0 {
                            handles.push(h);
                        } else {
                            unsafe { let _ = CloseHandle(h); }
                        }
                    }
                }
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { let _ = CloseHandle(snap); }
        let count = handles.len();
        for h in handles {
            unsafe {
                let _ = WaitForSingleObject(h, 1500);
                let _ = CloseHandle(h);
            }
        }
        count
    }
    #[cfg(not(all(windows, not(test))))]
    {
        0
    }
}

fn sanitize_tag(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_' { c } else { '_' })
        .collect();
    if cleaned.is_empty() { "local".to_owned() } else { cleaned }
}

fn install_engine_exe(root_dir: &Path, new_larp: &Path, tag: &str) -> Result<(), String> {
    if !is_valid_pe(new_larp) {
        return Err("Engine binary is not a valid Windows PE executable".to_owned());
    }
    let bin_dir = root_dir.join("bin");
    fs::create_dir_all(&bin_dir).map_err(|e| format!("Cannot create bin\\: {e}"))?;
    let live_larp = bin_dir.join("larp-hurricane.exe");
    let legacy_lk = bin_dir.join("larp-khamcity.exe");
    let legacy_kl = bin_dir.join("khamcity-larp.exe");
    let legacy_larp = bin_dir.join("larp.exe");
    let prev_live = if live_larp.is_file() {
        &live_larp
    } else if legacy_lk.is_file() {
        &legacy_lk
    } else if legacy_kl.is_file() {
        &legacy_kl
    } else {
        &legacy_larp
    };
    if prev_live.is_file() && !files_identical(prev_live, new_larp) {
        let prev_tag = sanitize_tag(crate::config::BUILD_TAG);
        let bak = bin_dir.join(format!("larp-hurricane.prev-{prev_tag}.exe"));
        if !bak.is_file() {
            let _ = fs::copy(prev_live, &bak);
        }
    }
    if terminate_hurricane_engine_processes() > 0 {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let safe_tag = sanitize_tag(tag);
    let _ = fs::copy(new_larp, bin_dir.join(format!("larp-hurricane.{safe_tag}.exe")));
    fs::copy(new_larp, &live_larp)
        .map_err(|e| format!("Failed updating bin\\larp-hurricane.exe (is the game closed?): {e}"))?;
    for old in [&legacy_lk, &legacy_kl, &legacy_larp] {
        if old.is_file() {
            let _ = fs::remove_file(old);
        }
    }
    Ok(())
}

fn swap_launcher_exe(root_dir: &Path, new_launcher: &Path) -> Result<(bool, Option<PathBuf>), String> {
    if !is_valid_pe(new_launcher) {
        return Err("Launcher executable is not a valid Windows PE executable".to_owned());
    }
    let live_launcher = root_dir.join("Hurricane.exe");
    if live_launcher.is_file() && files_identical(&live_launcher, new_launcher) {
        return Ok((false, None));
    }
    let old_launcher = root_dir.join("Hurricane.exe.old");
    let _ = fs::remove_file(&old_launcher);
    if live_launcher.is_file() {
        fs::rename(&live_launcher, &old_launcher)
            .map_err(|e| format!("Failed staging old Hurricane.exe: {e}"))?;
    }
    if let Err(e) = fs::copy(new_launcher, &live_launcher) {
        let _ = fs::rename(&old_launcher, &live_launcher);
        return Err(format!("Failed writing updated Hurricane.exe: {e}"));
    }
    Ok((true, Some(live_launcher)))
}

fn is_standalone_launcher_name(fname_lower: &str) -> bool {
    fname_lower == "hurricane.exe"
        || fname_lower == "khamcity.exe"
        || (fname_lower.starts_with("hurricane") && !fname_lower.contains("larp"))
        || (fname_lower.contains("launcher") && !fname_lower.contains("larp"))
}

/// Applies an extracted/local Hurricane release directory onto `root_dir`, updating
/// `bin\larp-hurricane.exe`, runtime DLLs (`D3D12`, `dlss`, `fsr`, `xess`, `streamline`,
/// `shader-replace`, `truekeys`), `locales\`, and (when changed) self-updating `Hurricane.exe`.
/// Never modifies `data\`, `cache\`, `backups\`, `mods\`, `loading\`, `game\`, or `*.ini`.
pub fn apply_staged_dir(root_dir: &Path, stage: &Path, tag: &str) -> Result<ApplyResult, String> {
    let bin_dir = root_dir.join("bin");
    fs::create_dir_all(&bin_dir).map_err(|e| format!("Cannot create bin\\: {e}"))?;

    // Release file locks on engine binaries & runtime DLLs before updating (including DLL/shader-only drops).
    if terminate_hurricane_engine_processes() > 0 {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    let mut updated_parts = 0usize;
    let new_larp = find_file_named(stage, "larp-hurricane.exe", 4)
        .or_else(|| find_file_named(stage, "larp-khamcity.exe", 4))
        .or_else(|| find_file_named(stage, "khamcity-larp.exe", 4))
        .or_else(|| find_file_named(stage, "larp.exe", 4));

    if let Some(ref new_larp) = new_larp {
        install_engine_exe(root_dir, new_larp, tag)?;
        updated_parts += 1;
        if let Some(src_bin) = new_larp.parent() {
            for sub in ["D3D12", "dlss", "fsr", "xess", "streamline"] {
                let s = src_bin.join(sub);
                if s.is_dir() {
                    updated_parts += copy_dir_recursive(&s, &bin_dir.join(sub)).map_err(|e| {
                        format!("Failed updating bin\\{sub}\\ (close the game and try again): {e}")
                    })?;
                }
            }
            updated_parts += crate::config::sync_shader_replace_dir(
                &src_bin.join("shader-replace"),
                &bin_dir.join("shader-replace"),
                true,
            )?;
            updated_parts += crate::config::sync_truekeys_dir(&src_bin.join("truekeys"), &bin_dir.join("truekeys"));
            if let Ok(rd) = fs::read_dir(src_bin) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && let Some(name) = p.file_name()
                        && let Some(name_str) = name.to_str()
                        && (p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                            e.eq_ignore_ascii_case("dll")
                                || e.eq_ignore_ascii_case("pack")
                                || e.eq_ignore_ascii_case("pipelines")
                        }) || name_str.eq_ignore_ascii_case("SDL3-LICENSE.txt"))
                    {
                        copy_file_safe(&p, &bin_dir.join(name)).map_err(|e| {
                            format!("Failed updating bin\\{name_str} (is the game closed?): {e}")
                        })?;
                        updated_parts += 1;
                    }
                }
            }
            // If the update staged the Native DX12 shader pack inside `bin\D3D12\`, remove any
            // older duplicate top-level copies in `bin\` so users don't keep two 875 MB packs.
            if bin_dir.join(r"D3D12\render.pack").is_file() && !src_bin.join("render.pack").is_file() {
                let _ = fs::remove_file(bin_dir.join("render.pack"));
                let _ = fs::remove_file(bin_dir.join("render.pipelines"));
            }
        }
    } else {
        // Also support partial update zips/folders (e.g., shader-replace, xess SDK, SDL3, DLLs).
        for sub in ["D3D12", "dlss", "fsr", "xess", "streamline"] {
            if let Some(s) = find_dir_named(stage, sub, 3) {
                updated_parts += copy_dir_recursive(&s, &bin_dir.join(sub)).map_err(|e| {
                    format!("Failed updating bin\\{sub}\\ (close the game and try again): {e}")
                })?;
            }
        }
        if let Some(s) = find_dir_named(stage, "shader-replace", 3) {
            let prune = crate::config::count_dxil_files(&s) >= 50;
            updated_parts += crate::config::sync_shader_replace_dir(&s, &bin_dir.join("shader-replace"), prune)?;
        }
        if let Some(tk) = find_dir_named(stage, "truekeys", 3) {
            updated_parts += crate::config::sync_truekeys_dir(&tk, &bin_dir.join("truekeys"));
        }
        for runtime_file in ["SDL3.dll", "SDL3-LICENSE.txt"] {
            if let Some(found) = find_file_named(stage, &runtime_file.to_ascii_lowercase(), 3) {
                copy_file_safe(&found, &bin_dir.join(runtime_file)).map_err(|e| {
                    format!("Failed updating bin\\{runtime_file}: {e}")
                })?;
                updated_parts += 1;
            }
        }
    }

    // Install Intel XeSS runtime DLLs if dropped as XeSS SDK archive/folder.
    for xess_dll in ["libxess.dll", "libxess_fg.dll", "libxell.dll"] {
        if let Some(found_dll) = find_file_named(stage, xess_dll, 4) {
            let xess_dir = bin_dir.join("xess");
            fs::create_dir_all(&xess_dir).map_err(|e| format!("Cannot create bin\\xess\\: {e}"))?;
            copy_file_safe(&found_dll, &xess_dir.join(xess_dll))
                .map_err(|e| format!("Failed updating bin\\xess\\{xess_dll}: {e}"))?;
            updated_parts += 1;
            if xess_dll == "libxess.dll"
                && let Some(parent) = found_dll.parent()
            {
                for rel in [parent.join("LICENSE.txt"), parent.parent().map_or_else(|| parent.join("LICENSE.txt"), |p| p.join("LICENSE.txt"))] {
                    if rel.is_file() && copy_file_safe(&rel, &xess_dir.join("LICENSE.txt")).is_ok() {
                        updated_parts += 1;
                        break;
                    }
                }
            }
        }
    }

    if let Some(src_locales) = find_dir_named(stage, "locales", 3) {
        updated_parts += copy_dir_recursive(&src_locales, &root_dir.join("locales"))
            .map_err(|e| format!("Failed updating locales\\: {e}"))?;
    }

    if let Some(src_bat) = find_file_named(stage, "update-hurricane.bat", 3) {
        copy_file_safe(&src_bat, &root_dir.join("Update-Hurricane.bat"))
            .map_err(|e| format!("Failed updating Update-Hurricane.bat: {e}"))?;
        updated_parts += 1;
    }

    let mut relaunch_exe = None;
    let new_launcher = find_file_named(stage, "hurricane.exe", 3)
        .or_else(|| find_file_named(stage, "khamcity.exe", 3));
    let mut launcher_already_identical = false;
    if let Some(ref new_launcher) = new_launcher {
        let (swapped, relaunch) = swap_launcher_exe(root_dir, new_launcher)?;
        if swapped {
            relaunch_exe = relaunch;
            updated_parts += 1;
        } else {
            launcher_already_identical = true;
        }
    }

    if updated_parts == 0 && !launcher_already_identical {
        return Err("No Hurricane files (Hurricane.exe, bin\\larp-hurricane.exe, xess, shader-replace, or locales) found".to_owned());
    }

    // Immediately clean retired shaders, stale defines, and stale settings.xml clock tags
    // as part of every update so upgrading in-place leaves zero stale state behind.
    let _ = auto_repair_local_install(root_dir, None);

    let message = if relaunch_exe.is_some() {
        format!("Updated to {tag} ({updated_parts} files) — relaunching Hurricane.exe...")
    } else if updated_parts == 0 && launcher_already_identical {
        format!("{tag}: Hurricane is already up to date")
    } else {
        format!("Updated to {tag} ({updated_parts} files) — saves, shaders & mods preserved")
    };
    Ok(ApplyResult { message, relaunch_exe })
}

/// Extracts and applies a Hurricane release `.zip` into `root_dir`, updating
/// `bin\larp-hurricane.exe`, runtime DLLs/shaders, `locales\`, and (when present & changed) safely
/// self-updating `Hurricane.exe` via atomic rename.
pub fn apply_update_zip(root_dir: &Path, zip_path: &Path, tag: &str) -> Result<ApplyResult, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);
    if !is_valid_zip(zip_path) {
        return Err("Selected file is not a valid .zip archive".to_owned());
    }
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage = std::env::temp_dir().join(format!("hurricane-upd-stage-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| format!("Failed creating staging folder: {e}"))?;

    let applied = (|| -> Result<ApplyResult, String> {
        crate::zipio::extract_zip_to_dir(zip_path, &stage)
            .map_err(|e| format!("Zip extraction failed: {e}"))?;
        apply_staged_dir(root_dir, &stage, tag)
    })();

    let _ = fs::remove_dir_all(&stage);
    applied
}

/// Imports a local update package dropped onto the window or picked via file dialog:
/// accepts a release `.zip`, an extracted build folder, standalone `Hurricane.exe` (atomic
/// self-update + relaunch), or a standalone engine `.exe` (`larp-hurricane.exe` / `larp.exe`).
pub fn apply_local_import<F: FnMut(String)>(root_dir: &Path, picked: &Path, mut on_status: F) -> Result<ApplyResult, String> {
    let redacted = crate::config::redact_user_path(&picked.display().to_string());
    if !picked.exists() {
        return Err(format!("Path does not exist: {redacted}"));
    }
    let tag = picked
        .file_stem()
        .or_else(|| picked.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("local-build")
        .to_owned();

    if picked.is_dir() {
        on_status(format!("Applying folder {tag}..."));
        return apply_staged_dir(root_dir, picked, &tag);
    }

    let ext = picked.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "zip" || is_valid_zip(picked) {
        on_status(format!("Extracting {tag}.zip..."));
        return apply_update_zip(root_dir, picked, &tag);
    }

    if ext == "exe" || is_valid_pe(picked) {
        let lower_name = picked
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if is_standalone_launcher_name(&lower_name) {
            on_status(format!("Updating Hurricane.exe from {tag}..."));
            let (swapped, relaunch_exe) = swap_launcher_exe(root_dir, picked)?;
            let message = if swapped {
                format!("Updated Hurricane.exe from {tag} — relaunching...")
            } else {
                format!("Hurricane.exe already matches {tag}")
            };
            return Ok(ApplyResult { message, relaunch_exe });
        }
        on_status(format!("Installing engine binary {tag}..."));
        install_engine_exe(root_dir, picked, &tag)?;
        return Ok(ApplyResult {
            message: format!("Installed {tag} -> bin\\larp-hurricane.exe — saves & shaders preserved"),
            relaunch_exe: None,
        });
    }

    Err("Drop a release .zip, extracted build folder, Hurricane.exe, or larp*.exe".to_owned())
}

/// Streaming pure-Rust FIPS-180-4 SHA-256 hasher (zero external crates, constant memory).
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(h: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, slot) in w[..16].iter_mut().enumerate() {
            let b = &block[i * 4..i * 4 + 4];
            *slot = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(Self::K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        let mut chunks = data.chunks_exact(64);
        for chunk in chunks.by_ref() {
            let block: &[u8; 64] = chunk.try_into().expect("64-byte chunk");
            Self::compress(&mut self.h, block);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.h, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.h, &block);

        let mut out = String::with_capacity(64);
        for word in self.h {
            use std::fmt::Write as _;
            let _ = write!(out, "{word:08x}");
        }
        out
    }
}

/// Pure-Rust FIPS-180-4 SHA-256 digest (zero external crates).
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

pub(crate) fn sha256_file_hex(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = File::open(path).map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// True when Intel XeSS 3.0.2 SR + FG + XeLL DLLs are all installed under `bin\xess\`.
pub fn xess_runtime_ready(root_dir: &Path) -> bool {
    let dir = root_dir.join("bin").join("xess");
    ["libxess.dll", "libxess_fg.dll", "libxell.dll"]
        .iter()
        .all(|name| dir.join(name).is_file())
}

/// Verifies `zip_path` against `XESS_ARCHIVE_SHA256`, extracts it, verifies every pinned
/// file in `XESS_FILES_SHA256`, and installs into `root_dir\bin\xess\`.
pub fn install_xess_from_zip(root_dir: &Path, zip_path: &Path) -> Result<usize, String> {
    let archive_hash = sha256_file_hex(zip_path)?;
    if !archive_hash.eq_ignore_ascii_case(XESS_ARCHIVE_SHA256) {
        return Err(format!(
            "XeSS archive SHA-256 mismatch (got {archive_hash}, expected {XESS_ARCHIVE_SHA256})"
        ));
    }
    let stage = std::env::temp_dir().join(format!("hurricane-xess-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| format!("Failed creating XeSS staging dir: {e}"))?;

    let result = (|| -> Result<usize, String> {
        crate::zipio::extract_zip_to_dir(zip_path, &stage)
            .map_err(|e| format!("XeSS zip extraction failed: {e}"))?;
        let mut verified = Vec::with_capacity(XESS_FILES_SHA256.len());
        for &(name, expected) in &XESS_FILES_SHA256 {
            let found = find_file_named(&stage, name, 6)
                .ok_or_else(|| format!("XeSS archive missing {name}"))?;
            let actual = sha256_file_hex(&found)?;
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(format!("XeSS {name} SHA-256 mismatch ({actual})"));
            }
            verified.push((name, found));
        }
        let dst = root_dir.join("bin").join("xess");
        fs::create_dir_all(&dst).map_err(|e| format!("Cannot create bin\\xess\\: {e}"))?;
        for (name, src) in &verified {
            let target = dst.join(name);
            let tmp = dst.join(format!("{name}.tmp"));
            fs::copy(src, &tmp).map_err(|e| format!("Failed staging {name}: {e}"))?;
            let _ = fs::remove_file(&target);
            fs::rename(&tmp, &target).map_err(|e| format!("Failed installing {name}: {e}"))?;
        }
        Ok(verified.len())
    })();

    let _ = fs::remove_dir_all(&stage);
    result
}

/// Restores `bin\truekeys\` automatically from the latest Hurricane GitHub release
/// whenever TrueKeys is enabled but missing on disk (for example after an in-app
/// update from a pre-v90 launcher that did not copy `bin\truekeys\`).
pub fn ensure_truekeys_runtime(root_dir: &Path) -> Result<usize, String> {
    let tk_dir = root_dir.join("bin").join("truekeys");
    if tk_dir.join("truekeys.dll").is_file()
        && tk_dir.join("input_icons_truekeys.gfx").is_file()
        && tk_dir.join("truekeys.ini").is_file()
    {
        return Ok(0);
    }
    let rel = match check_latest_release("Hurricane-v0") {
        CheckOutcome::UpdateAvailable(r) | CheckOutcome::RepairNeeded(r, _) => r,
        CheckOutcome::UpToDate(_) | CheckOutcome::InstallBrokenOffline(_) => {
            return Err("No GitHub release asset available to restore TrueKeys".to_owned());
        }
        CheckOutcome::Unavailable(e) => return Err(format!("Cannot reach GitHub to restore TrueKeys: {e}")),
    };
    let tmp = std::env::temp_dir().join(format!("hurricane-tk-restore-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("Cannot create temp folder: {e}"))?;
    let zip_path = tmp.join("release.zip");
    let stage_dir = tmp.join("stage");

    let res = (|| -> Result<usize, String> {
        http_download_file(&rel.download_url, &zip_path, rel.size_bytes, |_, _| {})?;
        crate::zipio::extract_zip_to_dir(&zip_path, &stage_dir)?;
        let Some(src_tk) = find_dir_named(&stage_dir, "truekeys", 4) else {
            return Err("Release archive did not contain bin\\truekeys\\".to_owned());
        };
        let copied = crate::config::sync_truekeys_dir(&src_tk, &tk_dir);
        if copied == 0 || !tk_dir.join("truekeys.dll").is_file() {
            return Err("Failed copying TrueKeys files into bin\\truekeys\\".to_owned());
        }
        Ok(copied)
    })();
    let _ = fs::remove_dir_all(&tmp);
    res
}

/// First-boot seamless migration helper for `v91 -> v92` upgraders: if `bin\xess\` is
/// missing, downloads the verified Intel XeSS 3.0.2 SDK silently in the background.
pub fn ensure_xess_runtime(root_dir: &Path) -> Result<bool, String> {
    if xess_runtime_ready(root_dir) {
        return Ok(false);
    }
    let zip_path = std::env::temp_dir().join(format!("hurricane-xess-3.0.2-{}.zip", std::process::id()));
    let _ = fs::remove_file(&zip_path);
    let dl = http_download_file(XESS_SDK_URL, &zip_path, 0, |_, _| {});
    if let Err(e) = dl {
        let _ = fs::remove_file(&zip_path);
        return Err(e);
    }
    let installed = install_xess_from_zip(root_dir, &zip_path);
    let _ = fs::remove_file(&zip_path);
    installed.map(|_| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_handles_hurricane_tags() {
        assert_eq!(parse_version_tuple("Hurricane-v71"), Some((71, 0, 0)));
        assert_eq!(parse_version_tuple("Hurricane-v72.1"), Some((72, 1, 0)));
        assert!(!is_newer_tag("Hurricane-v71", "Hurricane-v71"));
        assert!(!is_newer_tag("Hurricane-v71", "Hurricane-v70"));
        assert!(is_newer_tag("Hurricane-v71", "Hurricane-v72"));
        assert!(is_newer_tag("Hurricane-v71", "Hurricane-v71.1"));
        assert!(is_newer_tag("Hurricane-v71", "Hurricane-v100"));
        assert!(is_newer_tag("Khamcity-v71", "Hurricane-v72"));
        // Pre-1.0 -> 1.0.0 transition & v100.0 auto-updater bridge compatibility
        assert!(is_newer_tag("Hurricane-v99.9", "Hurricane-v1.0.0"));
        assert!(is_newer_tag("Hurricane-v99.9", "Hurricane-v100.0"));
        assert!(!is_newer_tag("Hurricane-v1.0.0", "Hurricane-v100.0"));
        assert!(!is_newer_tag("Hurricane-v100.0", "Hurricane-v1.0.0"));
        assert!(!is_newer_tag("Hurricane-v1.0.0", "Hurricane-v99.9"));
        assert!(is_newer_tag("Hurricane-v1.0.0", "Hurricane-v1.0.1"));
        // v101.3.3 bridge tag rescues v92..v99.x AND updates v2.3.2 without looping on v2.3.3.
        assert!(is_newer_tag("Hurricane-v99.5", "Hurricane-v101.3.3"));
        assert!(is_newer_tag("Hurricane-v2.3.2", "Hurricane-v101.3.3"));
        assert!(!is_newer_tag("Hurricane-v2.3.3", "Hurricane-v101.3.3"));
        assert!(!is_newer_tag("Hurricane-v101.3.3", "Hurricane-v2.3.3"));
        assert!(is_newer_tag("Hurricane-v101.3.3", "Hurricane-v2.3.4"));
        assert_eq!(display_tag("Hurricane-v101.3.3"), "Hurricane-v2.3.3");
        assert_eq!(display_tag("Hurricane-v2.3.3"), "Hurricane-v2.3.3");
        assert!(is_newer_tag("Hurricane-v100.0", "Hurricane-v1.0.1"));
        assert!(is_newer_tag("Hurricane-v1.0.1", "Hurricane-v1.0.2"));
        assert!(is_newer_tag("Hurricane-v100.0", "Hurricane-v1.0.2"));
        assert!(!is_newer_tag("Hurricane-v1.0.2", "Hurricane-v1.0.1"));
        assert!(is_newer_tag("Hurricane-v1.0.2", "Hurricane-v1.1.0"));
        assert!(is_newer_tag("Hurricane-v100.0", "Hurricane-v1.1.0"));
        assert!(!is_newer_tag("Hurricane-v1.1.0", "Hurricane-v1.0.2"));
    }

    #[test]
    fn parses_github_releases_latest_json() {
        let sample = r####"{
            "tag_name": "Hurricane-v72",
            "html_url": "https://github.com/Kham-Dev/Hurricane/releases/tag/Hurricane-v72",
            "body": "### What's New\r\n- **Smoke fix**: `CS_Visibility` \u2014 fixed.\r\n\r\n### Downloads\r\n- zip link",
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "size": 256,
                    "browser_download_url": "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v72/SHA256SUMS.txt"
                },
                {
                    "name": "Hurricane-v72-portable-x86_64-v3.zip",
                    "uploader": { "login": "Kham-Dev", "id": 42 },
                    "size": 138412032,
                    "browser_download_url": "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v72/Hurricane-v72-portable-x86_64-v3.zip"
                }
            ]
        }"####;
        let rel = parse_release_json(sample).expect("parsed release");
        assert_eq!(rel.tag, "Hurricane-v72");
        assert_eq!(rel.asset_name, "Hurricane-v72-portable-x86_64-v3.zip");
        assert_eq!(rel.size_bytes, 138_412_032);
        assert!(rel.download_url.ends_with(".zip"));
        assert!(rel.notes.contains("§What's New"));
        assert!(rel.notes.contains("Smoke fix: CS_Visibility — fixed."));
        assert!(!rel.notes.contains("Downloads"));
        assert!(is_newer_tag("Hurricane-v71", &rel.tag));
    }

    #[test]
    fn apply_update_zip_updates_larp_and_self_updates_launcher_while_preserving_saves() {
        let base = std::env::temp_dir().join(format!("hurricane_upd_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Larp");
        let pkg = base.join("pkg").join("Hurricane-v72-portable");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("data\\7952987A\\saves")).unwrap();
        fs::create_dir_all(pkg.join("bin\\shader-replace")).unwrap();

        let mut old_larp = vec![b'M', b'Z'];
        old_larp.extend_from_slice(&[1u8; 128]);
        let mut new_larp = vec![b'M', b'Z'];
        new_larp.extend_from_slice(&[2u8; 128]);
        let mut old_launcher = vec![b'M', b'Z'];
        old_launcher.extend_from_slice(&[3u8; 128]);
        let mut new_launcher = vec![b'M', b'Z'];
        new_launcher.extend_from_slice(&[4u8; 128]);

        fs::write(root.join("bin\\larp-hurricane.exe"), &old_larp).unwrap();
        fs::write(root.join("Hurricane.exe"), &old_launcher).unwrap();
        fs::write(root.join("data\\7952987A\\saves\\slot1.sav"), b"KEEP_ME").unwrap();
        fs::write(root.join("hurricane.ini"), b"skip_intro = 1\n").unwrap();

        fs::write(pkg.join("bin\\larp-hurricane.exe"), &new_larp).unwrap();
        fs::write(pkg.join("bin\\shader-replace\\test.dxil"), b"DXIL").unwrap();
        fs::write(pkg.join("Hurricane.exe"), &new_launcher).unwrap();

        let zip_path = base.join("Hurricane-v72-portable.zip");
        crate::zipio::create_zip_from_dir(&base.join("pkg"), &zip_path)
            .expect("create update zip");

        let res = apply_update_zip(&root, &zip_path, "Hurricane-v72").expect("update applied");
        assert!(res.relaunch_exe.is_some());
        assert_eq!(fs::read(root.join("bin\\larp-hurricane.exe")).unwrap(), new_larp);
        assert_eq!(fs::read(root.join("Hurricane.exe")).unwrap(), new_launcher);
        assert_eq!(fs::read(root.join("Hurricane.exe.old")).unwrap(), old_launcher);
        assert_eq!(fs::read(root.join("bin\\shader-replace\\test.dxil")).unwrap(), b"DXIL");
        assert_eq!(fs::read(root.join("data\\7952987A\\saves\\slot1.sav")).unwrap(), b"KEEP_ME");
        assert_eq!(fs::read(root.join("hurricane.ini")).unwrap(), b"skip_intro = 1\n");

        cleanup_old_launcher(&root);
        assert!(!root.join("Hurricane.exe.old").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn github_host_allowlist_blocks_third_party_urls() {
        assert!(is_allowed_github_host("github.com"));
        assert!(is_allowed_github_host("api.github.com"));
        assert!(is_allowed_github_host("objects.githubusercontent.com"));
        assert!(is_allowed_github_host("release-assets.githubusercontent.com"));
        assert!(!is_allowed_github_host("evil-github.com"));
        assert!(!is_allowed_github_host("example.com"));
        assert!(!is_allowed_github_host("github.com.evil.net"));
    }

    #[test]
    fn apply_local_import_handles_folder_launcher_exe_and_engine_exe_while_preserving_saves() {
        let base = std::env::temp_dir().join(format!("hurricane_local_imp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Larp");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("data\\7952987A\\saves")).unwrap();
        fs::write(root.join("data\\7952987A\\saves\\slot.sav"), b"KEEP").unwrap();
        fs::write(root.join("hurricane.ini"), b"keep=1\n").unwrap();

        let make_pe = |tag: u8| {
            let mut b = vec![b'M', b'Z'];
            b.extend_from_slice(&[tag; 128]);
            b
        };
        fs::write(root.join("Hurricane.exe"), make_pe(1)).unwrap();
        fs::write(root.join("bin\\larp-hurricane.exe"), make_pe(2)).unwrap();

        // 1. Standalone engine exe
        let ext_engine = base.join("drop").join("larp-hurricane-v92.exe");
        fs::create_dir_all(ext_engine.parent().unwrap()).unwrap();
        fs::write(&ext_engine, make_pe(3)).unwrap();
        let r1 = apply_local_import(&root, &ext_engine, |_| {}).expect("engine exe import");
        assert!(r1.relaunch_exe.is_none());
        assert_eq!(fs::read(root.join("bin\\larp-hurricane.exe")).unwrap(), make_pe(3));

        // 2. Standalone Hurricane.exe atomic swap + relaunch
        let ext_launcher = base.join("drop").join("Hurricane.exe");
        fs::write(&ext_launcher, make_pe(4)).unwrap();
        let r2 = apply_local_import(&root, &ext_launcher, |_| {}).expect("launcher exe import");
        assert!(r2.relaunch_exe.is_some());
        assert_eq!(fs::read(root.join("Hurricane.exe")).unwrap(), make_pe(4));
        assert_eq!(fs::read(root.join("Hurricane.exe.old")).unwrap(), make_pe(1));

        // 3. Extracted folder with bin/xess, locales, and updated engine exe
        let folder = base.join("drop_folder").join("Hurricane-v92");
        fs::create_dir_all(folder.join("bin\\xess")).unwrap();
        fs::create_dir_all(folder.join("locales")).unwrap();
        fs::write(folder.join("bin\\larp-hurricane.exe"), make_pe(5)).unwrap();
        fs::write(folder.join("bin\\xess\\libxess.dll"), b"XESS").unwrap();
        fs::write(folder.join("locales\\en.ini"), b"lang=en\n").unwrap();
        let r3 = apply_local_import(&root, &folder, |_| {}).expect("folder import");
        assert!(r3.relaunch_exe.is_none());
        assert_eq!(fs::read(root.join("bin\\larp-hurricane.exe")).unwrap(), make_pe(5));
        assert_eq!(fs::read(root.join("bin\\xess\\libxess.dll")).unwrap(), b"XESS");
        assert_eq!(fs::read(root.join("locales\\en.ini")).unwrap(), b"lang=en\n");

        // Saves and ini completely untouched
        assert_eq!(fs::read(root.join("data\\7952987A\\saves\\slot.sav")).unwrap(), b"KEEP");
        assert_eq!(fs::read(root.join("hurricane.ini")).unwrap(), b"keep=1\n");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn xess_runtime_ready_and_hash_guard_work() {
        let base = std::env::temp_dir().join(format!("hurricane_xess_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let xess = base.join("bin\\xess");
        fs::create_dir_all(&xess).unwrap();
        assert!(!xess_runtime_ready(&base));
        fs::write(xess.join("libxess.dll"), b"1").unwrap();
        fs::write(xess.join("libxess_fg.dll"), b"2").unwrap();
        assert!(!xess_runtime_ready(&base));
        fs::write(xess.join("libxell.dll"), b"3").unwrap();
        assert!(xess_runtime_ready(&base));

        let bad_zip = base.join("bad.zip");
        fs::write(&bad_zip, b"not-the-xess-sdk").unwrap();
        let err = install_xess_from_zip(&base, &bad_zip).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn upgrade_from_older_install_delivers_all_v94_assets_without_touching_saves_or_mods() {
        let base = std::env::temp_dir().join(format!("hurricane_legacy_upgrade_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("Larp");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("data\\7952987A\\saves\\0009000000000001")).unwrap();
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::create_dir_all(root.join("cache")).unwrap();
        fs::create_dir_all(root.join("backups")).unwrap();

        // Simulate legacy v85/v91 user install with real saves, mods, cache & custom ini
        let make_pe = |tag: u8| {
            let mut b = vec![b'M', b'Z'];
            b.extend_from_slice(&[tag; 128]);
            b
        };
        fs::write(root.join("Hurricane.exe"), make_pe(85)).unwrap();
        fs::write(root.join("bin\\larp-hurricane.exe"), make_pe(85)).unwrap();
        fs::write(root.join("data\\7952987A\\saves\\0009000000000001\\SAVE0000"), b"REAL_SAVE_BYTES").unwrap();
        fs::write(root.join("mods\\Kerosene.asi"), b"USER_MOD").unwrap();
        fs::write(root.join("cache\\pipelines.bin"), b"WARM_CACHE").unwrap();
        fs::write(root.join("backups\\old_backup.zip"), b"BACKUP").unwrap();
        fs::write(root.join("hurricane.ini"), b"console = series-x\nskip_intro = 1\n").unwrap();
        fs::write(root.join("controls.ini"), b"Jump = Space\n").unwrap();
        fs::create_dir_all(root.join("bin\\truekeys")).unwrap();
        fs::write(root.join("bin\\truekeys\\truekeys.ini"), b"USER_TK_INI").unwrap();
        fs::create_dir_all(root.join("bin\\shader-replace")).unwrap();
        fs::write(root.join("bin\\shader-replace\\1cd9bc634417a981.pixel.dxil"), b"STALE").unwrap();
        fs::write(root.join("bin\\shader-replace\\78a7a69c077ecfdc.pixel.dxil"), b"STALE").unwrap();
        fs::write(root.join("bin\\shader-replace\\obsolete.pixel.views"), b"STALE").unwrap();
        fs::write(root.join("bin\\shader-replace\\obsolete.pixel.interface"), b"STALE").unwrap();

        // Build a complete Hurricane-v94 release zip (including every runtime dir, truekeys, locales, updater bat)
        let pkg = base.join("pkg");
        for sub in ["bin\\D3D12", "bin\\dlss", "bin\\fsr", "bin\\xess", "bin\\streamline", "bin\\shader-replace", "bin\\truekeys", "locales"] {
            fs::create_dir_all(pkg.join(sub)).unwrap();
        }
        fs::write(pkg.join("Hurricane.exe"), make_pe(94)).unwrap();
        fs::write(pkg.join("bin\\larp-hurricane.exe"), make_pe(94)).unwrap();
        fs::write(pkg.join("bin\\D3D12\\D3D12Core.dll"), b"D3D12").unwrap();
        fs::write(pkg.join("bin\\dlss\\nvngx_dlss.dll"), b"DLSS").unwrap();
        fs::write(pkg.join("bin\\fsr\\amd_fidelityfx_dx12.dll"), b"FSR").unwrap();
        fs::write(pkg.join("bin\\xess\\libxess.dll"), b"XESS").unwrap();
        fs::write(pkg.join("bin\\streamline\\sl.interposer.dll"), b"SL").unwrap();
        fs::write(pkg.join("bin\\shader-replace\\fix.dxil"), b"DXIL").unwrap();
        fs::write(pkg.join("bin\\truekeys\\truekeys.dll"), b"TK_DLL").unwrap();
        fs::write(pkg.join("bin\\truekeys\\input_icons_truekeys.gfx"), b"TK_GFX").unwrap();
        fs::write(pkg.join("bin\\truekeys\\truekeys.ini"), b"DEFAULT_TK_INI").unwrap();
        fs::write(pkg.join("locales\\en.ini"), b"lang=en\n").unwrap();
        fs::write(pkg.join("Update-Hurricane.bat"), b"@echo off\r\n").unwrap();

        let zip_path = base.join("Hurricane-v94-portable-x86_64-v3.zip");
        crate::zipio::create_zip_from_dir(&pkg, &zip_path).expect("pack v94 zip");

        let res = apply_update_zip(&root, &zip_path, "Hurricane-v94").expect("apply v94 update");
        assert!(res.relaunch_exe.is_some());

        // Every single v94 component must be delivered
        assert_eq!(fs::read(root.join("Hurricane.exe")).unwrap(), make_pe(94));
        assert_eq!(fs::read(root.join("bin\\larp-hurricane.exe")).unwrap(), make_pe(94));
        assert_eq!(fs::read(root.join("bin\\D3D12\\D3D12Core.dll")).unwrap(), b"D3D12");
        assert_eq!(fs::read(root.join("bin\\dlss\\nvngx_dlss.dll")).unwrap(), b"DLSS");
        assert_eq!(fs::read(root.join("bin\\fsr\\amd_fidelityfx_dx12.dll")).unwrap(), b"FSR");
        assert_eq!(fs::read(root.join("bin\\xess\\libxess.dll")).unwrap(), b"XESS");
        assert_eq!(fs::read(root.join("bin\\streamline\\sl.interposer.dll")).unwrap(), b"SL");
        assert_eq!(fs::read(root.join("bin\\shader-replace\\fix.dxil")).unwrap(), b"DXIL");
        assert!(!root.join("bin\\shader-replace\\1cd9bc634417a981.pixel.dxil").exists(), "stale v88.8 shader must be pruned");
        assert!(!root.join("bin\\shader-replace\\78a7a69c077ecfdc.pixel.dxil").exists(), "stale v88.8 shader must be pruned");
        assert!(!root.join("bin\\shader-replace\\obsolete.pixel.views").exists(), "stale .views must be pruned");
        assert!(!root.join("bin\\shader-replace\\obsolete.pixel.interface").exists(), "stale .interface must be pruned");
        assert_eq!(fs::read(root.join("bin\\truekeys\\truekeys.dll")).unwrap(), b"TK_DLL");
        assert_eq!(fs::read(root.join("bin\\truekeys\\input_icons_truekeys.gfx")).unwrap(), b"TK_GFX");
        assert_eq!(fs::read(root.join("bin\\truekeys\\truekeys.ini")).unwrap(), b"USER_TK_INI");
        assert_eq!(fs::read(root.join("locales\\en.ini")).unwrap(), b"lang=en\n");
        assert_eq!(fs::read(root.join("Update-Hurricane.bat")).unwrap(), b"@echo off\r\n");

        // User saves, mods, cache, backups, hurricane.ini & controls.ini MUST be byte-for-byte untouched!
        assert_eq!(fs::read(root.join("data\\7952987A\\saves\\0009000000000001\\SAVE0000")).unwrap(), b"REAL_SAVE_BYTES");
        assert_eq!(fs::read(root.join("mods\\Kerosene.asi")).unwrap(), b"USER_MOD");
        assert_eq!(fs::read(root.join("cache\\pipelines.bin")).unwrap(), b"WARM_CACHE");
        assert_eq!(fs::read(root.join("backups\\old_backup.zip")).unwrap(), b"BACKUP");
        assert_eq!(fs::read(root.join("hurricane.ini")).unwrap(), b"console = series-x\nskip_intro = 1\n");
        assert_eq!(fs::read(root.join("controls.ini")).unwrap(), b"Jump = Space\n");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn hurricane_engine_exe_allowlist_matches_only_hurricane_binaries() {
        for allowed in [
            "larp-hurricane.exe",
            "LARP-HURRICANE.EXE",
            "hurricane-native.exe",
            "HURRICANE-NATIVE.EXE",
            "larp.pgo-gen.exe",
            "larp-khamcity.exe",
            "khamcity-larp.exe",
            "larp-hurricane.prev-Hurricane-v93.exe",
            "larp-hurricane.Hurricane-v94.exe",
        ] {
            assert!(is_hurricane_engine_exe(allowed), "{allowed} should match");
        }
        for blocked in [
            "Hurricane.exe",
            "larp.exe",
            "other-runtime.exe",
            "explorer.exe",
            "svchost.exe",
            "discord.exe",
            "steam.exe",
            "chrome.exe",
            "notepad.exe",
            "hurricane-helper.exe",
            "larp-hurricane.exe.bak",
            "",
        ] {
            assert!(!is_hurricane_engine_exe(blocked), "{blocked} must NOT match");
        }
    }

    #[test]
    fn read_engine_build_tag_handles_chunk_boundaries() {
        let base = std::env::temp_dir().join("hurricane_test_read_engine_tag");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let exe = base.join("larp-hurricane.exe");
        // Place the marker straddling the 64 KiB read boundary.
        let mut payload = vec![0x90u8; 64 * 1024 - 8];
        payload.extend_from_slice(b"HURRICANE-BUILD-ID:Hurricane-v99.6;");
        payload.extend_from_slice(&[0u8; 1024]);
        fs::write(&exe, &payload).unwrap();
        assert_eq!(read_engine_build_tag(&exe).as_deref(), Some("Hurricane-v99.6"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn startup_auto_repair_prunes_retired_shaders_defines_and_stale_driver_cache() {
        let base = std::env::temp_dir().join("hurricane_test_auto_repair");
        let _ = fs::remove_dir_all(&base);
        let sr = base.join("bin\\shader-replace");
        let pipe = base.join("cache\\pipelines");
        let dstorage = base.join("cache\\dstorage");
        fs::create_dir_all(&sr).unwrap();
        fs::create_dir_all(&pipe).unwrap();
        fs::create_dir_all(&dstorage).unwrap();

        fs::write(sr.join("1cd9bc634417a981.pixel.dxil"), b"STALE").unwrap();
        fs::write(sr.join("78a7a69c077ecfdc.pixel.views"), b"STALE").unwrap();
        fs::write(sr.join("good_shader.compute.dxil"), b"KEEP").unwrap();
        fs::write(sr.join("shader-replace.defines"), b"FOREIGN=1\n").unwrap();
        fs::write(pipe.join("driver-stamp.txt"), "572.16").unwrap();
        fs::write(pipe.join("old.blob"), b"STALE_PSO").unwrap();
        fs::write(dstorage.join("keep.bin"), b"DSTORAGE_OK").unwrap();

        let rep = auto_repair_local_install(&base, Some("576.28"));
        assert_eq!(rep.retired_shaders_removed, 2);
        assert!(rep.stale_defines_removed);
        assert_eq!(rep.driver_cache_cleared, Some(("572.16".to_owned(), "576.28".to_owned())));
        assert!(!sr.join("1cd9bc634417a981.pixel.dxil").exists());
        assert!(!sr.join("78a7a69c077ecfdc.pixel.views").exists());
        assert!(sr.join("good_shader.compute.dxil").is_file());
        assert!(!sr.join("shader-replace.defines").exists());
        assert!(!pipe.join("old.blob").exists());
        assert_eq!(fs::read_to_string(pipe.join("driver-stamp.txt")).unwrap(), "576.28");
        assert_eq!(fs::read(dstorage.join("keep.bin")).unwrap(), b"DSTORAGE_OK");

        // Second run with same driver must be a clean no-op!
        let rep2 = auto_repair_local_install(&base, Some("576.28"));
        assert!(!rep2.any());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_integrity_catches_outdated_engine_and_never_downgrades_dev_build() {
        let base = std::env::temp_dir().join("hurricane_test_integrity");
        let _ = fs::remove_dir_all(&base);
        for sub in [
            "bin\\D3D12",
            "bin\\dlss",
            "bin\\streamline",
            "bin\\shader-replace\\nvidia-od",
            "bin\\fsr",
            "locales",
        ] {
            fs::create_dir_all(base.join(sub)).unwrap();
        }
        fs::write(base.join("bin\\D3D12\\D3D12Core.dll"), b"1").unwrap();
        fs::write(base.join("bin\\D3D12\\render.pack"), b"1").unwrap();
        fs::write(base.join("bin\\D3D12\\render.pipelines"), b"1").unwrap();
        fs::write(base.join("bin\\hurricane_dx12.dll"), b"1").unwrap();
        fs::write(base.join("bin\\SDL3.dll"), b"1").unwrap();
        fs::write(base.join("locales\\en.json"), b"{}").unwrap();
        fs::write(base.join("bin\\dlss\\nvngx_dlss.dll"), b"1").unwrap();
        fs::write(base.join("bin\\streamline\\sl.interposer.dll"), b"1").unwrap();
        fs::write(base.join("bin\\shader-replace\\ok.dxil"), b"1").unwrap();
        fs::write(base.join("bin\\shader-replace\\nvidia-od\\191ecaed66eea3b1.compute.dxil"), b"1").unwrap();

        // Outdated engine binary (v92) with v99.5 launcher -> triggers RepairNeeded when GitHub has v99.5!
        fs::write(base.join("bin\\larp-hurricane.exe"), b"MZ..HURRICANE-BUILD-ID:Hurricane-v92;").unwrap();
        let integrity = check_install_integrity(&base, "Hurricane-v99.5", crate::hw::GpuVendor::Nvidia);
        assert!(integrity.needs_repair);
        assert_eq!(integrity.engine_tag.as_deref(), Some("Hurricane-v92"));

        let rel995 = ReleaseInfo {
            tag: "Hurricane-v99.5".into(),
            asset_name: "Hurricane-v99.5.zip".into(),
            download_url: "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v99.5/Hurricane-v99.5.zip".into(),
            size_bytes: 1000,
            html_url: "https://github.com/Kham-Dev/Hurricane/releases/tag/Hurricane-v99.5".into(),
            notes: String::new(),
        };
        assert!(matches!(
            resolve_install_outcome(&integrity, "Hurricane-v99.5", Ok(Some(rel995.clone()))),
            CheckOutcome::RepairNeeded(_, _)
        ));
        // If running a newer dev launcher (v99.6) while GitHub only has v99.5, NEVER downgrade!
        assert!(matches!(
            resolve_install_outcome(&integrity, "Hurricane-v99.6", Ok(Some(rel995.clone()))),
            CheckOutcome::InstallBrokenOffline(_)
        ));

        // Matching engine binary (v99.6) -> healthy & UpToDate against v99.5!
        fs::write(base.join("bin\\larp-hurricane.exe"), b"MZ..HURRICANE-BUILD-ID:Hurricane-v99.6;").unwrap();
        let ok = check_install_integrity(&base, "Hurricane-v99.6", crate::hw::GpuVendor::Nvidia);
        assert!(!ok.needs_repair, "unexpected repair reason: {:?}", ok.reason);
        assert!(matches!(
            resolve_install_outcome(&ok, "Hurricane-v99.6", Ok(Some(rel995))),
            CheckOutcome::UpToDate(_)
        ));

        // AMD check must require FSR FrameGen DLL in addition to upscaler & loader!
        fs::write(base.join("bin\\fsr\\amd_fidelityfx_upscaler_dx12.dll"), b"1").unwrap();
        fs::write(base.join("bin\\fsr\\amd_fidelityfx_loader_dx12.dll"), b"1").unwrap();
        let amd_missing_fg = check_install_integrity(&base, "Hurricane-v99.6", crate::hw::GpuVendor::Amd);
        assert!(amd_missing_fg.needs_repair);
        assert!(amd_missing_fg.reason.as_deref().unwrap_or("").contains("FSR FrameGen DLL"));

        fs::write(base.join("bin\\fsr\\amd_fidelityfx_framegeneration_dx12.dll"), b"1").unwrap();
        let amd_ok = check_install_integrity(&base, "Hurricane-v99.6", crate::hw::GpuVendor::Amd);
        assert!(!amd_ok.needs_repair, "unexpected AMD repair reason: {:?}", amd_ok.reason);

        // Missing locales\en.json must flag repair on both AMD and NVIDIA!
        fs::remove_file(base.join("locales\\en.json")).unwrap();
        let missing_loc = check_install_integrity(&base, "Hurricane-v99.6", crate::hw::GpuVendor::Amd);
        assert!(missing_loc.needs_repair);
        assert!(missing_loc.reason.as_deref().unwrap_or("").contains("locales\\en.json"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn auto_repair_and_update_refresh_stale_settings_xml_and_prune_all_shader_sidecars() {
        let base = std::env::temp_dir().join("hurricane_test_xml_and_sidecars");
        let _ = fs::remove_dir_all(&base);
        let root = base.join("install");
        let stage = base.join("stage");
        let xml_dir = root.join("data\\7952987A\\storage\\settings");
        let dst_sr = root.join("bin\\shader-replace");
        let src_sr = stage.join("bin\\shader-replace");
        fs::create_dir_all(&xml_dir).unwrap();
        fs::create_dir_all(dst_sr.join("nvidia-od")).unwrap();
        fs::create_dir_all(src_sr.join("nvidia-od")).unwrap();
        fs::create_dir_all(stage.join("locales")).unwrap();

        let stale_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<rage__fwSystemSettingsCollection>\r\n  <graphics>\r\n    <desiredFPS value=\"30\" />\r\n    <gamma value=\"17\" />\r\n  </graphics>\r\n  <video>\r\n    <frameRateLimit value=\"1000\" />\r\n    <vSync value=\"2\" />\r\n  </video>\r\n</rage__fwSystemSettingsCollection>";
        fs::write(xml_dir.join("settings.xml"), stale_xml).unwrap();
        // Stale sidecar extensions (.cbvs/.srvs/.tsrvs/.tuavs) + retired shader in subdir
        fs::write(dst_sr.join("obsolete.compute.cbvs"), b"STALE").unwrap();
        fs::write(dst_sr.join("obsolete.compute.srvs"), b"STALE").unwrap();
        fs::write(dst_sr.join("obsolete.compute.tsrvs"), b"STALE").unwrap();
        fs::write(dst_sr.join("obsolete.compute.tuavs"), b"STALE").unwrap();
        fs::write(dst_sr.join("nvidia-od\\old_od.compute.dxil"), b"STALE").unwrap();
        fs::write(dst_sr.join("shader-replace.defines"), b"STALE=1\n").unwrap();

        let mut fake_pe = vec![0u8; 128];
        fake_pe[0] = b'M';
        fake_pe[1] = b'Z';
        fs::write(stage.join("bin\\larp-hurricane.exe"), &fake_pe).unwrap();
        fs::write(src_sr.join("active.compute.dxil"), b"DXIL").unwrap();
        fs::write(src_sr.join("nvidia-od\\191ecaed66eea3b1.compute.dxil"), b"OD").unwrap();
        fs::write(stage.join("locales\\en.json"), b"{\"ok\":true}").unwrap();

        apply_staged_dir(&root, &stage, "Hurricane-v99.7").expect("apply_staged_dir");

        assert!(!dst_sr.join("obsolete.compute.cbvs").exists());
        assert!(!dst_sr.join("obsolete.compute.srvs").exists());
        assert!(!dst_sr.join("obsolete.compute.tsrvs").exists());
        assert!(!dst_sr.join("obsolete.compute.tuavs").exists());
        assert!(!dst_sr.join("nvidia-od\\old_od.compute.dxil").exists());
        assert!(!dst_sr.join("shader-replace.defines").exists());
        assert_eq!(fs::read(dst_sr.join("nvidia-od\\191ecaed66eea3b1.compute.dxil")).unwrap(), b"OD");

        let refreshed_xml = fs::read_to_string(xml_dir.join("settings.xml")).unwrap();
        assert!(refreshed_xml.contains("<desiredFPS value=\"60\" />"));
        assert!(refreshed_xml.contains("<frameRateLimit value=\"120\" />"));
        assert!(refreshed_xml.contains("<gamma value=\"17\" />"));
        assert!(!auto_repair_local_install(&root, None).any(), "post-update state must be completely clean");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_release_json_prefers_universal_portable_zip_over_test_or_debug_assets() {
        let sample = r#"{
            "tag_name": "Hurricane-v99.7",
            "html_url": "https://github.com/Kham-Dev/Hurricane/releases/tag/Hurricane-v99.7",
            "body": "Notes",
            "assets": [
                {
                    "name": "Hurricane-v99.7-pre-pgo-test-update-x86_64-v3.zip",
                    "size": 45000000,
                    "browser_download_url": "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v99.7/Hurricane-v99.7-pre-pgo-test-update-x86_64-v3.zip"
                },
                {
                    "name": "Hurricane-v99.7-Portable-x86_64-v3.zip",
                    "size": 120000000,
                    "browser_download_url": "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v99.7/Hurricane-v99.7-Portable-x86_64-v3.zip"
                }
            ]
        }"#;
        let rel = parse_release_json(sample).expect("parsed");
        assert_eq!(rel.asset_name, "Hurricane-v99.7-Portable-x86_64-v3.zip");
    }

    #[test]
    fn znver5_asset_selection_and_same_version_cpu_upgrade() {
        let sample = r#"{
            "tag_name": "Hurricane-v1.1.1",
            "html_url": "https://github.com/Kham-Dev/Hurricane/releases/tag/Hurricane-v1.1.1",
            "body": "Release notes",
            "assets": [
                {
                    "name": "Hurricane-v1.1.1-portable-x86_64-v3.zip",
                    "size": 120000000,
                    "browser_download_url": "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v1.1.1/Hurricane-v1.1.1-portable-x86_64-v3.zip"
                },
                {
                    "name": "Hurricane-v1.1.1-update-x86_64-v3.zip",
                    "size": 45000000,
                    "browser_download_url": "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v1.1.1/Hurricane-v1.1.1-update-x86_64-v3.zip"
                },
                {
                    "name": "Hurricane-v1.1.1-update-znver5.zip",
                    "size": 45000000,
                    "browser_download_url": "https://github.com/Kham-Dev/Hurricane/releases/download/Hurricane-v1.1.1/Hurricane-v1.1.1-update-znver5.zip"
                }
            ]
        }"#;

        // Non-Zen 5 host strictly ignores znver5 and selects portable x86_64-v3.
        let v3 = parse_release_json_for_cpu(sample, false).expect("v3");
        assert_eq!(v3.asset_name, "Hurricane-v1.1.1-portable-x86_64-v3.zip");

        // Zen 5 host prefers update-znver5.zip when install is healthy.
        let z5 = parse_release_json_for_cpu(sample, true).expect("znver5");
        assert_eq!(z5.asset_name, "Hurricane-v1.1.1-update-znver5.zip");

        // Healthy Zen 5 host currently on v3 engine gets offered the znver5 upgrade.
        let on_v3 = InstallIntegrity {
            engine_tag: Some("Hurricane-v1.1.1".to_owned()),
            engine_arch: Some("x86-64-v3".to_owned()),
            needs_repair: false,
            reason: None,
        };
        match resolve_install_outcome_for_cpu(&on_v3, "Hurricane-v1.1.1", Ok(Some(z5.clone())), true) {
            CheckOutcome::UpdateAvailable(rel) => {
                assert_eq!(rel.asset_name, "Hurricane-v1.1.1-update-znver5.zip");
                assert!(rel.notes.contains("Zen 5"));
            }
            other => panic!("expected Zen 5 upgrade offer, got {other:?}"),
        }

        // Once already running the znver5 binary, stays UpToDate (no update loop).
        let on_z5 = InstallIntegrity {
            engine_tag: Some("Hurricane-v1.1.1".to_owned()),
            engine_arch: Some("znver5".to_owned()),
            needs_repair: false,
            reason: None,
        };
        match resolve_install_outcome_for_cpu(&on_z5, "Hurricane-v1.1.1", Ok(Some(z5)), true) {
            CheckOutcome::UpToDate(tag) => assert_eq!(tag, "Hurricane-v1.1.1"),
            other => panic!("expected UpToDate, got {other:?}"),
        }

        // Marker reader extracts HURRICANE-CPU-ARCH:<arch>; cleanly.
        let tmp = std::env::temp_dir().join("hurricane_arch_marker_test.bin");
        fs::write(&tmp, b"padHURRICANE-BUILD-ID:Hurricane-v1.1.1;padHURRICANE-CPU-ARCH:znver5;end").unwrap();
        assert_eq!(read_engine_build_tag(&tmp).as_deref(), Some("Hurricane-v1.1.1"));
        assert_eq!(read_engine_cpu_arch(&tmp).as_deref(), Some("znver5"));
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn files_identical_streams_across_chunk_boundaries() {
        let base = std::env::temp_dir().join(format!("hurricane_stream_eq_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let a = base.join("a.bin");
        let b = base.join("b.bin");
        let mut data = vec![0x5Au8; 150 * 1024];
        fs::write(&a, &data).unwrap();
        fs::write(&b, &data).unwrap();
        assert!(files_identical(&a, &b));

        // Differ only on the very last byte past two 64 KiB chunks.
        *data.last_mut().unwrap() ^= 0xFF;
        fs::write(&b, &data).unwrap();
        assert!(!files_identical(&a, &b));

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn copy_file_safe_handles_locked_identical_and_changed_d3d12_dlls() {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_DELETE: u32 = 0x0000_0004;

        let base = std::env::temp_dir().join(format!("hurricane_d3d12_lock_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("install");
        let stage = base.join("stage");
        let dst_d3d12 = root.join("bin\\D3D12");
        let src_d3d12 = stage.join("bin\\D3D12");
        fs::create_dir_all(&dst_d3d12).unwrap();
        fs::create_dir_all(&src_d3d12).unwrap();

        let dst_dll = dst_d3d12.join("D3D12Core.dll");
        let src_dll = src_d3d12.join("D3D12Core.dll");

        // 1. Identical file held open without write sharing (exact Agility SDK mapped-DLL scenario).
        fs::write(&dst_dll, b"AGILITY_620_BYTES").unwrap();
        fs::write(&src_dll, b"AGILITY_620_BYTES").unwrap();
        {
            let _lock = fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .open(&dst_dll)
                .expect("open locked dst dll");
            // Prove plain fs::copy fails with os error 32 (ERROR_SHARING_VIOLATION).
            let raw_err = fs::copy(&src_dll, &dst_dll).expect_err("plain fs::copy must hit sharing violation");
            assert_eq!(raw_err.raw_os_error(), Some(32));

            // Safe copy skips identical file without even creating a .old sidecar.
            copy_dir_recursive(&src_d3d12, &dst_d3d12).expect("copy_dir_recursive must skip identical locked DLL");
            assert!(!dst_d3d12.join("D3D12Core.dll.old").exists());
        }

        // 2. Changed file held open without write sharing -> atomically renames aside to .old and copies new DLL.
        fs::write(&src_dll, b"AGILITY_621_UPDATED_BYTES").unwrap();
        {
            let _lock = fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .open(&dst_dll)
                .expect("open locked dst dll for upgrade");
            copy_dir_recursive(&src_d3d12, &dst_d3d12).expect("copy_dir_recursive must rename-aside locked changed DLL");
            assert_eq!(fs::read(&dst_dll).unwrap(), b"AGILITY_621_UPDATED_BYTES");
            assert_eq!(fs::read(dst_d3d12.join("D3D12Core.dll.old")).unwrap(), b"AGILITY_620_BYTES");
        }

        // 3. Relaunched Hurricane.exe cleans up bin\D3D12\D3D12Core.dll.old before hardware probe.
        cleanup_old_launcher(&root);
        assert!(!dst_d3d12.join("D3D12Core.dll.old").exists());
        assert_eq!(fs::read(&dst_dll).unwrap(), b"AGILITY_621_UPDATED_BYTES");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_dx12_pack_verifies_sha256_installs_and_lightweight_update_preserves_pack() {
        let base = std::env::temp_dir().join(format!("hurricane-dx12-pack-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("install");
        let pack_src = base.join("pack-src");
        fs::create_dir_all(pack_src.join("bin\\D3D12")).unwrap();
        fs::write(pack_src.join("bin\\D3D12\\render.pack"), b"MOCK_RENDER_PACK_DATA").unwrap();
        fs::write(pack_src.join("bin\\D3D12\\render.pipelines"), b"MOCK_RENDER_PIPELINES_DATA").unwrap();
        let pack_zip = base.join("Hurricane-dx12-pack-v1.zip");
        crate::zipio::create_zip_from_dir(&pack_src, &pack_zip).expect("create pack zip");

        // Static pack archive name must never be picked as an app release asset.
        assert!(release_asset_score("hurricane-dx12-pack-v1.zip", false) < 0);
        assert!(release_asset_score("hurricane-dx12-pack-v1.zip", true) < 0);

        // Mismatched SHA-256 is rejected before extracting.
        let bad = install_dx12_pack_from_zip(&root, &pack_zip, Some("0".repeat(64).as_str()));
        assert!(bad.is_err(), "mismatched SHA-256 must fail");
        assert!(!has_render_pack(&root));

        // Legacy top-level bin\render.* is cleaned when installing into bin\D3D12\.
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin\\render.pack"), b"OLD").unwrap();
        fs::write(root.join("bin\\render.pipelines"), b"OLD").unwrap();

        let good_sha = sha256_file_hex(&pack_zip).unwrap();
        let count = install_dx12_pack_from_zip(&root, &pack_zip, Some(&good_sha)).expect("install dx12 pack");
        assert_eq!(count, 2);
        assert!(has_render_pack(&root));
        assert!(!root.join("bin\\render.pack").exists());
        assert_eq!(fs::read(root.join("bin\\D3D12\\render.pack")).unwrap(), b"MOCK_RENDER_PACK_DATA");

        // Lightweight app update zip (omitting render.pack/render.pipelines) preserves local pack.
        let upd_src = base.join("upd-src");
        fs::create_dir_all(upd_src.join("bin\\D3D12")).unwrap();
        let mut fake_exe = vec![b'M', b'Z'];
        fake_exe.extend_from_slice(b"HURRICANE-BUILD-ID:Hurricane-v2.3.10;");
        fake_exe.resize(256, 0);
        fs::write(upd_src.join("bin\\larp-hurricane.exe"), &fake_exe).unwrap();
        fs::write(upd_src.join("bin\\D3D12\\D3D12Core.dll"), b"AGILITY_NEW").unwrap();
        let upd_zip = base.join("Hurricane-v2.3.10-update-x86_64-v3.zip");
        crate::zipio::create_zip_from_dir(&upd_src, &upd_zip).expect("create update zip");

        apply_update_zip(&root, &upd_zip, "Hurricane-v2.3.10").expect("apply lightweight update");
        assert!(has_render_pack(&root), "lightweight update must preserve local render.pack");
        assert_eq!(fs::read(root.join("bin\\D3D12\\render.pack")).unwrap(), b"MOCK_RENDER_PACK_DATA");
        assert_eq!(fs::read(root.join("bin\\D3D12\\D3D12Core.dll")).unwrap(), b"AGILITY_NEW");

        let _ = fs::remove_dir_all(&base);
    }
}
