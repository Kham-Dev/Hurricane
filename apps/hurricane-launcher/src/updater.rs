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
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const GITHUB_OWNER: &str = "Kham-Dev";
pub const GITHUB_REPO: &str = "Hurricane";
const API_URL: &str = "https://api.github.com/repos/Kham-Dev/Hurricane/releases/latest";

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
    Unavailable(String),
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

/// Only official GitHub release hosts are permitted for HTTPS requests and downloads.
fn is_allowed_github_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    matches!(
        h.as_str(),
        "github.com"
            | "api.github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "codeload.github.com"
    )
}

fn open_https_request(url: &str, accept: &str, timeout_ms: i32) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32, u64), String> {
    let (host, port, path) = parse_https_url(url)?;
    if !is_allowed_github_host(&host) {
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

    let hdrs = wide_str(&format!("Accept: {accept}\r\nX-GitHub-Api-Version: 2022-11-28\r\n"));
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

fn http_get_string(url: &str, timeout_ms: i32) -> Result<(u32, String), String> {
    let (_sess, _conn, req, status, _) = open_https_request(url, "application/vnd.github+json", timeout_ms)?;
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
        if out.len() > 2 * 1024 * 1024 {
            break;
        }
    }
    Ok((status, String::from_utf8_lossy(&out).into_owned()))
}

fn http_download_file<F: FnMut(u64, u64)>(url: &str, dest: &Path, expected_size: u64, mut on_progress: F) -> Result<u64, String> {
    let (_sess, _conn, req, status, content_len) = open_https_request(url, "application/octet-stream", 30_000)?;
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

/// Returns `true` when `remote_tag` represents a strictly newer version than `current_tag`.
pub fn is_newer_tag(current_tag: &str, remote_tag: &str) -> bool {
    match (parse_version_tuple(current_tag), parse_version_tuple(remote_tag)) {
        (Some(cur), Some(rem)) => rem > cur,
        _ => false,
    }
}

fn find_json_string_after(src: &str, key: &str, from: usize) -> Option<(String, usize)> {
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
/// picking the update/portable `.zip` release asset and extracting patch notes.
pub fn parse_release_json(json: &str) -> Option<ReleaseInfo> {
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
    let mut best: Option<(String, String, u64)> = None;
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
        let lower_name = name.to_ascii_lowercase();
        let preferred = lower_name.contains("hurricane")
            || lower_name.contains("portable")
            || lower_name.contains("khamcity");
        if preferred || best.is_none() {
            best = Some((name, url, size));
            if preferred {
                break;
            }
        }
    }
    let (asset_name, download_url, size_bytes) = best?;
    Some(ReleaseInfo {
        tag,
        asset_name,
        download_url,
        size_bytes,
        html_url,
        notes,
    })
}

/// Queries GitHub Releases for a newer Hurricane version.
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

/// Cleans up `Hurricane.exe.old` (and legacy `Khamcity.exe.old`) left behind after a self-update relaunch.
pub fn cleanup_old_launcher(root_dir: &Path) {
    for name in ["Hurricane.exe.old", "Khamcity.exe.old"] {
        let old = root_dir.join(name);
        if old.is_file() {
            let _ = fs::remove_file(&old);
        }
    }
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

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<usize> {
    fs::create_dir_all(dst)?;
    let mut count = 0usize;
    for entry in fs::read_dir(src)?.flatten() {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            count += copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            fs::copy(&from, &to)?;
            count += 1;
        }
    }
    Ok(count)
}

fn files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else { return false };
    if ma.len() != mb.len() {
        return false;
    }
    match (fs::read(a), fs::read(b)) {
        (Ok(ba), Ok(bb)) => ba == bb,
        _ => false,
    }
}

/// Downloads `rel` from GitHub Releases and applies it cleanly in-place
/// (preserving saves, shader caches, mods, loading screens, and `.ini` files).
pub fn download_and_apply_update<F: FnMut(String)>(
    root_dir: &Path,
    rel: &ReleaseInfo,
    mut on_status: F,
) -> Result<ApplyResult, String> {
    let safe_tag: String = rel
        .tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_' { c } else { '_' })
        .collect();
    let zip_path = std::env::temp_dir().join(format!("hurricane-update-{safe_tag}-{}.zip", std::process::id()));
    let _ = fs::remove_file(&zip_path);

    on_status(format!("Downloading {}...", rel.tag));
    let dl_res = http_download_file(&rel.download_url, &zip_path, rel.size_bytes, |got, tot| {
        if tot > 0 {
            let pct = ((got as f64 / tot as f64) * 100.0).min(100.0);
            on_status(format!(
                "Downloading {} ({:.1} / {:.1} MB · {:.0}%)",
                rel.tag,
                got as f64 / 1_048_576.0,
                tot as f64 / 1_048_576.0,
                pct
            ));
        } else {
            on_status(format!("Downloading {} ({:.1} MB)...", rel.tag, got as f64 / 1_048_576.0));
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

    on_status(format!("Extracting {}...", rel.tag));
    let res = apply_update_zip(root_dir, &zip_path, &rel.tag);
    let _ = fs::remove_file(&zip_path);
    res
}

/// Extracts and applies a Hurricane release `.zip` into `root_dir`, updating
/// `bin\larp-hurricane.exe`, runtime DLLs/shaders, and (when present & changed) safely
/// self-updating `Hurricane.exe` via atomic rename.
pub fn apply_update_zip(root_dir: &Path, zip_path: &Path, tag: &str) -> Result<ApplyResult, String> {
    let stage = std::env::temp_dir().join(format!("hurricane-upd-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| format!("Failed creating staging folder: {e}"))?;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory($env:HURR_SRC_ZIP, $env:HURR_DST_DIR)",
        ])
        .env("HURR_SRC_ZIP", zip_path)
        .env("HURR_DST_DIR", &stage)
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let applied = (|| -> Result<ApplyResult, String> {
        let out = out.map_err(|e| format!("Failed starting zip extractor: {e}"))?;
        if !out.status.success() {
            return Err(format!("Zip extraction failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }

        let bin_dir = root_dir.join("bin");
        fs::create_dir_all(&bin_dir).map_err(|e| format!("Cannot create bin\\: {e}"))?;

        let mut updated_parts = 0usize;
        if let Some(new_larp) = find_file_named(&stage, "larp-hurricane.exe", 4)
            .or_else(|| find_file_named(&stage, "larp-khamcity.exe", 4))
            .or_else(|| find_file_named(&stage, "khamcity-larp.exe", 4))
            .or_else(|| find_file_named(&stage, "larp.exe", 4))
        {
            if !is_valid_pe(&new_larp) {
                return Err("Update archive contains an invalid bin\\larp-hurricane.exe".to_owned());
            }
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
            // Archive current live binary before overwriting so rollback stays intact.
            if prev_live.is_file() && !files_identical(prev_live, &new_larp) {
                let prev_tag: String = crate::config::BUILD_TAG
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' })
                    .collect();
                let bak = bin_dir.join(format!("larp-hurricane.prev-{prev_tag}.exe"));
                if !bak.is_file() {
                    let _ = fs::copy(prev_live, &bak);
                }
            }
            let safe_tag: String = tag
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' })
                .collect();
            let _ = fs::copy(&new_larp, bin_dir.join(format!("larp-hurricane.{safe_tag}.exe")));
            fs::copy(&new_larp, &live_larp)
                .map_err(|e| format!("Failed updating bin\\larp-hurricane.exe (is the game closed?): {e}"))?;
            for old in [&legacy_lk, &legacy_kl, &legacy_larp] {
                if old.is_file() {
                    let _ = fs::remove_file(old);
                }
            }
            updated_parts += 1;

            if let Some(src_bin) = new_larp.parent() {
                for sub in ["D3D12", "dlss", "fsr", "streamline", "shader-replace"] {
                    let s = src_bin.join(sub);
                    if s.is_dir() {
                        if let Ok(n) = copy_dir_recursive(&s, &bin_dir.join(sub)) {
                            updated_parts += n;
                        }
                    }
                }
                if let Ok(rd) = fs::read_dir(src_bin) {
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_file()
                            && p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("dll"))
                            && let Some(name) = p.file_name()
                            && fs::copy(&p, bin_dir.join(name)).is_ok()
                        {
                            updated_parts += 1;
                        }
                    }
                }
            }
        }

        let mut relaunch_exe = None;
        if let Some(new_launcher) = find_file_named(&stage, "hurricane.exe", 3)
            .or_else(|| find_file_named(&stage, "khamcity.exe", 3))
            && is_valid_pe(&new_launcher)
        {
            let live_launcher = root_dir.join("Hurricane.exe");
            if !live_launcher.is_file() || !files_identical(&live_launcher, &new_launcher) {
                let old_launcher = root_dir.join("Hurricane.exe.old");
                let _ = fs::remove_file(&old_launcher);
                if live_launcher.is_file() {
                    fs::rename(&live_launcher, &old_launcher)
                        .map_err(|e| format!("Failed staging old Hurricane.exe: {e}"))?;
                }
                if let Err(e) = fs::copy(&new_launcher, &live_launcher) {
                    let _ = fs::rename(&old_launcher, &live_launcher);
                    return Err(format!("Failed writing updated Hurricane.exe: {e}"));
                }
                relaunch_exe = Some(live_launcher);
                updated_parts += 1;
            }
        }

        if updated_parts == 0 {
            return Err("Update archive did not contain bin\\larp-hurricane.exe or Hurricane.exe".to_owned());
        }

        let message = if relaunch_exe.is_some() {
            format!("Updated to {tag} ({updated_parts} files) — relaunching Hurricane.exe...")
        } else {
            format!("Updated to {tag} ({updated_parts} files) — saves, shaders & mods preserved")
        };
        Ok(ApplyResult { message, relaunch_exe })
    })();

    let _ = fs::remove_dir_all(&stage);
    applied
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
        let st = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::CreateFromDirectory($env:T_SRC, $env:T_ZIP)",
            ])
            .env("T_SRC", base.join("pkg"))
            .env("T_ZIP", &zip_path)
            .status()
            .unwrap();
        assert!(st.success());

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
}
