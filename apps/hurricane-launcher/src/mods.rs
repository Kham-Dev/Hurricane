//! Pure-Rust Mod Manager, PE32+ Import Table Dependency Detector, and Verified
//! GitHub Release Catalog for Hurricane.
//!
//! - Zero external crates, zero `unsafe`, zero web scraping.
//! - Reads real PE32/PE32+ import tables from `.asi` / `.dll` mods to detect
//!   required runtime DLLs (`ViceHook.dll`, `ScriptHookVI.dll`).
//! - Installs mods safely into `mods\` from either verified official GitHub
//!   releases (SHA-256 checked) or local `.zip` / `.asi` / `.dll` / folder drops.
//! - Blocks `.rpf` files, path traversal, game binaries, and unsafe proxy DLLs
//!   (`xinput1_4.dll`, `dxgi.dll`, `dinput8.dll`, `winmm.dll`, `version.dll`, `SDL3.dll`).
//! - Tracks every installed file in `mods\mods-manifest.json` for clean uninstall
//!   while protecting shared runtime DLLs still imported by remaining mods.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::updater::{find_json_string_after, http_download_file, http_get_string, sha256_file_hex};
use crate::zipio;

/// Official Hurricane community Fluxer support invite link.
pub const FLUXER_SUPPORT_URL: &str = "https://fluxer.gg/q9FQZZRX";

/// Live curated mod catalog hosted in the Hurricane GitHub repository.
/// Falls back cleanly to [`builtin_catalog`] whenever offline or unavailable.
pub const MODS_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/Kham-Dev/Hurricane/main/mods-catalog.json";

const MANIFEST_FILE: &str = "mods-manifest.json";
const INSTALLERS_DIR: &str = "mod-installers";

/// Known proxy / injector / graphics-interposer DLLs that MUST NEVER be placed
/// into `mods\` because Hurricane loads `.asi` / runtime DLLs natively.
const BLOCKED_PROXY_DLLS: &[&str] = &[
    "xinput1_4.dll",
    "xinput1_3.dll",
    "xinput9_1_0.dll",
    "dxgi.dll",
    "dinput8.dll",
    "winmm.dll",
    "version.dll",
    "sdl3.dll",
    "d3d12.dll",
    "d3d12core.dll",
    "nvngx_dlss.dll",
    "nvngx_dlssg.dll",
    "nvngx_dlssd.dll",
    "amd_fidelityfx_dx12.dll",
    "amd_fidelityfx_framegeneration_dx12.dll",
    "amd_fidelityfx_loader_dx12.dll",
    "amd_fidelityfx_upscaler_dx12.dll",
    "sl.interposer.dll",
    "sl.dlss.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "libxess.dll",
    "libxess_fg.dll",
    "libxell.dll",
];

/// Archive subdirectories that belong to SDKs, source trees, alternative loaders, or docs
/// rather than Hurricane's `mods\` folder.
const SKIP_DIRS: &[&str] = &[
    "sdk",
    "docs",
    "doc",
    "source",
    "src",
    "licenses",
    "license",
    "installer",
    "other-names",
    "reshade",
    "vise",
    "vicerpf",
    "sdl3",
    "winmm",
    "__macosx",
    ".git",
    ".github",
];

/// File extensions that should never be copied into `mods\`.
const ALWAYS_SKIP_EXTS: &[&str] = &[
    "bat", "cmd", "ps1", "sh", "pdb", "lib", "exp", "h", "hpp", "c", "cpp", "rs",
];

/// Root-level clutter files skipped when unpacking archives into `mods\`.
const ROOT_SKIP_EXTS: &[&str] = &["md", "url", "lnk", "exe"];

/// Root-level package manifests & cover art skipped so they never litter `mods\`.
const ROOT_SKIP_FILENAMES: &[&str] = &[
    "6mods.json",
    "vicemod.json",
    "mod-manifest.json",
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "thumbnail.jpg",
    "thumbnail.jpeg",
    "thumbnail.png",
    "thumbnail.webp",
];

const ROOT_DOC_TXT_PREFIXES: &[&str] = &[
    "readme",
    "license",
    "licence",
    "changelog",
    "changes",
    "credits",
    "install",
    "instructions",
    "third-party",
    "notice",
    "sha256",
    "copying",
    "authors",
    "how-to",
    "howto",
    "notes",
];

/// Game / launcher executables that must never be overwritten by a mod archive.
const FORBIDDEN_FILENAMES: &[&str] = &[
    "game_scarlett_master.exe",
    "hurricane.exe",
    "larp-hurricane.exe",
    "larp-khamcity.exe",
    "larp.exe",
    "larp.pgo-gen.exe",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogMod {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub summary: String,
    pub download_url: String,
    pub sha256: String,
    pub homepage_url: String,
    pub requires: Vec<String>,
    pub is_runtime: bool,
    pub runtime_dll: Option<String>,
    /// Primary filename expected in `mods\` when installed (used to show Installed state).
    pub primary_file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledModRecord {
    pub id: String,
    pub name: String,
    pub version: String,
    pub primary_file: String,
    pub catalog_id: Option<String>,
    pub files: Vec<String>,
    /// Subfolder name under `<root>\mod-installers\` when installed via a batch installer package
    /// (`Install.bat` / `Uninstall.bat`), so `Remove` invokes `Uninstall.bat` cleanly.
    pub installer_dir: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ModInstallOutcome {
    pub message: String,
}

/// Built-in SHA-256-verified catalog of official GitHub releases.
/// Works 100% offline for metadata and verifies every downloaded archive byte-for-byte.
pub fn builtin_catalog() -> Vec<CatalogMod> {
    vec![
        CatalogMod {
            id: "vicehook".to_owned(),
            name: "ViceHook (Runtime + ViceMenu + ViceLua)".to_owned(),
            version: "v0.31.0".to_owned(),
            author: "0x000NULL".to_owned(),
            summary: "Core ASI + Lua runtime required by modern .asi and Lua mods (full 0.31 SDK exports), plus ViceMenu trainer. Installs cleanly without proxy DLLs.".to_owned(),
            download_url: "https://github.com/0x000NULL/vicehook/releases/download/v0.31.0/ViceHook-0.31.0-windows-x64.zip".to_owned(),
            sha256: "f28c4b142b94ff1127463a40ebeed7840bb9ad4f5985aed4bb51d05098b0f367".to_owned(),
            homepage_url: "https://github.com/0x000NULL/vicehook/releases/tag/v0.31.0".to_owned(),
            requires: Vec::new(),
            is_runtime: true,
            runtime_dll: Some("ViceHook.dll".to_owned()),
            primary_file: "ViceHook.dll".to_owned(),
        },
        CatalogMod {
            id: "scripthookvi".to_owned(),
            name: "ScriptHookVI".to_owned(),
            version: "v0.10.0".to_owned(),
            author: "nanoeray".to_owned(),
            summary: "Native script hook runtime + NativeTrainerVI + Lua scripting. Installs cleanly into mods\\ without xinput/winmm proxy DLLs.".to_owned(),
            download_url: "https://github.com/nanoeray/ScriptHookVI/releases/download/v0.10.0/ScriptHookVI-v0.10.0.zip".to_owned(),
            sha256: "3cc720477c3968c5d65c5a36f9082c2472827b1078fd0faf832792c86a479f67".to_owned(),
            homepage_url: "https://github.com/nanoeray/ScriptHookVI/releases/tag/v0.10.0".to_owned(),
            requires: Vec::new(),
            is_runtime: true,
            runtime_dll: Some("ScriptHookVI.dll".to_owned()),
            primary_file: "ScriptHookVI.dll".to_owned(),
        },
        CatalogMod {
            id: "vise".to_owned(),
            name: "VISE Loader".to_owned(),
            version: "v0.9.9".to_owned(),
            author: "letilav0".to_owned(),
            summary: "VISE mod loader, Luau script runtime, packages, VFS, and trainer menu. Installs cleanly into bin\\ without shadowing mods\\ViceHook.dll or clashing with TrueKeys.".to_owned(),
            download_url: "https://github.com/letilav0/VISE/releases/download/v0.9.9/VISE-Runner-Bundle-0.9.9-windows-x64.zip".to_owned(),
            sha256: "7889c68a31f7b776918aaeafe818ec5568b9f1dc57898ec33d30ccd3dfaa92f1".to_owned(),
            homepage_url: "https://github.com/letilav0/VISE/releases/tag/v0.9.9".to_owned(),
            requires: Vec::new(),
            is_runtime: true,
            runtime_dll: Some("vise_core.dll".to_owned()),
            primary_file: "vise_core.dll".to_owned(),
        },
        CatalogMod {
            id: "kerosene".to_owned(),
            name: "Kerosene Mod Menu".to_owned(),
            version: "v0.13.1-alpha".to_owned(),
            author: "ACDevkit".to_owned(),
            summary: "Full-featured trainer, vehicle spawner, teleport, weather, and world menu. Auto-installs ViceHook.dll if missing.".to_owned(),
            download_url: "https://github.com/ACDevkit/Kerosene/releases/download/v0.13.1-alpha/Kerosene-0.13.1-alpha-larp.zip".to_owned(),
            sha256: "c52a9c74a5204abc10d77c9ac7b42534f9a026adea42d8bdcd27c3c6240cf1ba".to_owned(),
            homepage_url: "https://github.com/ACDevkit/Kerosene/releases/tag/v0.13.1-alpha".to_owned(),
            requires: vec!["vicehook".to_owned()],
            is_runtime: false,
            runtime_dll: None,
            primary_file: "Kerosene.asi".to_owned(),
        },
        CatalogMod {
            id: "simple-camera".to_owned(),
            name: "Simple Camera".to_owned(),
            version: "v0.5.1".to_owned(),
            author: "crxhvrd".to_owned(),
            summary: "Free-cam & cinematic photo camera mod. Automatically picks the ViceHook build, skips VISE/ReShade, and installs ViceHook.dll if missing.".to_owned(),
            download_url: "https://github.com/crxhvrd/simplecameraVI/releases/download/v0.5.1/SimpleCamera_0.5.1.zip".to_owned(),
            sha256: "7c4f72c40d23cc600d6afac9d3ad64f3074632f8847c2343d8d1d4bf45b63e91".to_owned(),
            homepage_url: "https://github.com/crxhvrd/simplecameraVI/releases/tag/v0.5.1".to_owned(),
            requires: vec!["vicehook".to_owned()],
            is_runtime: false,
            runtime_dll: None,
            primary_file: "SimpleCamera.asi".to_owned(),
        },
    ]
}

/// Parses a `major.minor.patch` semver tuple from tags like `"v0.31.0"`, `"0.9.9"`, or `"v1.2"`.
pub fn parse_runtime_semver(ver: &str) -> Option<(u32, u32, u32)> {
    let clean = ver.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next().unwrap_or(clean);
    let mut parts = core.split('.');
    let maj = parts.next()?.parse::<u32>().ok()?;
    let min = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let pat = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    Some((maj, min, pat))
}

/// Parses a GitHub `/releases/latest` JSON payload for a core runtime (`vicehook`, `scripthookvi`,
/// or `vise`), extracting `tag_name`, matching `.zip` download URL, and GitHub's native
/// `"digest": "sha256:<64-hex>"` checksum.
fn parse_github_runtime_release(body: &str, mod_id: &str) -> Option<(String, String, String, String)> {
    let (tag, _) = find_json_string_after(body, "tag_name", 0)?;
    parse_runtime_semver(&tag)?;
    let html_url = find_json_string_after(body, "html_url", 0)
        .map(|(u, _)| u)
        .unwrap_or_default();

    let assets_pos = body.find("\"assets\"")?;
    let mut pos = assets_pos;
    while let Some((name, after_name)) = find_json_string_after(body, "name", pos) {
        let low = name.to_ascii_lowercase();
        let next_name = body[after_name..].find("\"name\"").map(|d| after_name + d);
        let obj_end = next_name.unwrap_or(body.len());
        let matches_asset = match mod_id {
            "vicehook" => low.starts_with("vicehook-") && low.ends_with("-windows-x64.zip"),
            "scripthookvi" => low.starts_with("scripthookvi-") && low.ends_with(".zip") && !low.contains("-sdk-"),
            "vise" => low.starts_with("vise-runner-bundle-") && low.ends_with("-windows-x64.zip"),
            _ => false,
        };
        if matches_asset {
            let slice = &body[after_name..obj_end];
            if let Some((dl_url, _)) = find_json_string_after(slice, "browser_download_url", 0)
                && dl_url.starts_with("https://github.com/")
                && let Some((digest_raw, _)) = find_json_string_after(slice, "digest", 0)
                && let Some(hex) = digest_raw.strip_prefix("sha256:")
                && hex.len() == 64
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Some((tag, dl_url, hex.to_ascii_lowercase(), html_url));
            }
        }
        pos = obj_end;
        if next_name.is_none() {
            break;
        }
    }
    None
}

fn refresh_core_runtimes_from_github(catalog: &mut [CatalogMod]) {
    const REPOS: [(&str, &str); 3] = [
        ("vicehook", "https://api.github.com/repos/0x000NULL/vicehook/releases/latest"),
        ("scripthookvi", "https://api.github.com/repos/nanoeray/ScriptHookVI/releases/latest"),
        ("vise", "https://api.github.com/repos/letilav0/VISE/releases/latest"),
    ];
    for (id, api_url) in REPOS {
        let Ok((status, body)) = http_get_string(api_url, 4_000) else {
            continue;
        };
        if !(200..300).contains(&status) {
            continue;
        }
        if let Some((tag, dl_url, sha, html_url)) = parse_github_runtime_release(&body, id)
            && let Some(entry) = catalog.iter_mut().find(|m| m.id.eq_ignore_ascii_case(id))
        {
            entry.version = tag;
            entry.download_url = dl_url;
            entry.sha256 = sha;
            if html_url.starts_with("https://github.com/") {
                entry.homepage_url = html_url;
            }
        }
    }
}

/// Returns the locally installed version string for a core runtime (`vicehook`, `scripthookvi`, `vise`),
/// when known from `bin\vise-bundle.json` or `mods\mods-manifest.json`.
pub fn installed_runtime_version(
    root_dir: &Path,
    mod_id: &str,
    manifest: &[InstalledModRecord],
) -> Option<String> {
    if mod_id.eq_ignore_ascii_case("vise") {
        return installed_vise_version(root_dir);
    }
    manifest
        .iter()
        .find(|r| {
            r.id.eq_ignore_ascii_case(mod_id)
                || r.catalog_id
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(mod_id))
        })
        .map(|r| r.version.clone())
        .filter(|v| parse_runtime_semver(v).is_some())
}

/// True when `cm` is an installed core runtime (`ViceHook`, `ScriptHookVI`, `VISE`) and a newer
/// verified release is available from GitHub (or a manually dropped `ViceHook.dll` predates v0.30).
pub fn runtime_update_available(
    root_dir: &Path,
    cm: &CatalogMod,
    manifest: &[InstalledModRecord],
) -> bool {
    if !cm.is_runtime || !is_catalog_mod_installed(root_dir, cm, manifest) {
        return false;
    }
    let Some(latest) = parse_runtime_semver(&cm.version) else {
        return false;
    };
    if let Some(installed) = installed_runtime_version(root_dir, &cm.id, manifest)
        && let Some(cur) = parse_runtime_semver(&installed)
    {
        return cur < latest;
    }
    // Fallback for manually installed `mods\ViceHook.dll` without a manifest record:
    // check for the modern `moneyGet` export so stale pre-0.30 DLLs surface an update prompt.
    if cm.id.eq_ignore_ascii_case("vicehook") {
        let vh = root_dir.join("mods").join("ViceHook.dll");
        if let Ok(bytes) = fs::read(&vh) {
            let exports = pe_exported_symbols_from_bytes(&bytes);
            if !exports.is_empty() && !exports.iter().any(|e| e.eq_ignore_ascii_case("moneyGet")) {
                return true;
            }
        }
    }
    false
}

/// Fetches the latest `mods-catalog.json` (if hosted) and refreshes all core runtime pins
/// (`ViceHook`, `ScriptHookVI`, `VISE`) directly from official GitHub Releases API with
/// native SHA-256 asset digests, falling back cleanly to [`builtin_catalog`] when offline.
pub fn fetch_remote_catalog() -> Vec<CatalogMod> {
    let mut catalog = match http_get_string(MODS_CATALOG_URL, 3_500) {
        Ok((status, body)) if (200..300).contains(&status) => {
            let parsed = parse_catalog_json(&body);
            if parsed.is_empty() { builtin_catalog() } else { parsed }
        }
        _ => builtin_catalog(),
    };
    refresh_core_runtimes_from_github(&mut catalog);
    catalog
}

/// Maps a runtime dependency id (e.g. `"vicehook"`) to its expected DLL filename in `mods\`.
pub fn runtime_dll_for_dep(dep_id: &str) -> Option<&'static str> {
    match dep_id.to_ascii_lowercase().as_str() {
        "vicehook" | "vicehook.dll" => Some("ViceHook.dll"),
        "scripthookvi" | "scripthookvi.dll" => Some("ScriptHookVI.dll"),
        _ => None,
    }
}

/// Returns a human-readable label for a runtime dependency id.
pub fn runtime_label(dep_id: &str) -> &'static str {
    match dep_id.to_ascii_lowercase().as_str() {
        "vicehook" | "vicehook.dll" => "ViceHook.dll",
        "scripthookvi" | "scripthookvi.dll" => "ScriptHookVI.dll",
        "vise" | "vise_core.dll" => "VISE Loader",
        _ => "Runtime DLL",
    }
}

/// True when VISE core (`bin\vise_core.dll`) is installed beside the engine.
pub fn is_vise_installed(root_dir: &Path) -> bool {
    root_dir.join("bin").join("vise_core.dll").is_file()
}

/// True when VISE is installed AND active (`bin\xinput1_4.dll` present, not paused as `.off`).
pub fn is_vise_enabled(root_dir: &Path) -> bool {
    let bin = root_dir.join("bin");
    bin.join("vise_core.dll").is_file() && bin.join("xinput1_4.dll").is_file()
}

/// Reads the installed VISE bundle version from `bin\vise-bundle.json`, if present.
pub fn installed_vise_version(root_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(root_dir.join("bin").join("vise-bundle.json")).ok()?;
    let (ver, _) = find_json_string_after(&text, "version", 0)?;
    let trimmed = ver.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('v') || trimmed.starts_with('V') {
        Some(trimmed.to_owned())
    } else {
        Some(format!("v{trimmed}"))
    }
}

/// True when the installed `bin\vise-bundle.json` advertises `"packages"` in `"features"`.
pub fn vise_supports_packages(root_dir: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root_dir.join("bin").join("vise-bundle.json")) else {
        return false;
    };
    let Some(pos) = text.find("\"features\"") else {
        return false;
    };
    let tail = &text[pos..];
    let Some(open) = tail.find('[') else {
        return false;
    };
    let Some(close) = tail[open..].find(']') else {
        return false;
    };
    tail[open..open + close].contains("\"packages\"")
}

/// True for first-party plugins bundled with VISE Runner Bundles.
pub fn is_vise_bundled_plugin(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "vise-menu.asi"
            | "vise-luau.asi"
            | "vise-mnk.asi"
            | "vise-vfs.asi"
            | "vise-textures.asi"
            | "vise-console.asi"
            | "hello.asi"
    )
}

/// True for internal VISE runtime/sample modules that belong to VISE Loader itself rather
/// than appearing as individual user-installed mods in the Installed Mods list.
/// (`vise-menu.asi` stays visible as "VISE Trainer Menu" so users can toggle it separately.)
pub fn is_vise_internal_runtime_plugin(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "vise-luau.asi"
            | "vise-mnk.asi"
            | "vise-vfs.asi"
            | "vise-textures.asi"
            | "vise-console.asi"
            | "hello.asi"
    )
}

/// Formats a raw mod archive name, folder slug, or filename (`trunk_outfits.asi`,
/// `VendreArmes.asi`, `my-cool-mod_v1.2.zip`) into a clean human-readable display name.
pub fn prettify_mod_name(raw: &str) -> String {
    let mut s = raw.trim();
    if s.eq_ignore_ascii_case("vise-menu.asi") || s.eq_ignore_ascii_case("vise-menu") {
        return "VISE Trainer Menu".to_owned();
    }
    for suffix in [".disabled", ".zip", ".7z", ".rar", ".asi", ".dll", ".luau", ".lua"] {
        if s.len() > suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix) {
            s = &s[..s.len() - suffix.len()];
        }
    }
    s = strip_trailing_version(s);
    // Split `_`, `-`, and CamelCase boundaries while preserving acronyms (e.g. `VI`, `UI`, `VISE`).
    let chars: Vec<char> = s.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == '_' || ch == '-' || ch.is_whitespace() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1).copied();
        let camel_break = ch.is_ascii_uppercase()
            && prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
            || (ch.is_ascii_uppercase()
                && prev.is_some_and(|p| p.is_ascii_uppercase())
                && next.is_some_and(|n| n.is_ascii_lowercase())
                && cur.len() >= 2);
        if camel_break && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    if words.is_empty() {
        return raw.trim().to_owned();
    }
    words
        .into_iter()
        .map(|w| {
            let low = w.to_ascii_lowercase();
            if matches!(low.as_str(), "vi" | "ui" | "hud" | "fov" | "npc" | "fps" | "ai" | "vise" | "vfs") {
                return low.to_ascii_uppercase();
            }
            let mut cs = w.chars();
            match cs.next() {
                Some(first) if first.is_ascii_lowercase() => {
                    let mut out = String::with_capacity(w.len());
                    out.push(first.to_ascii_uppercase());
                    out.push_str(cs.as_str());
                    out
                }
                _ => w,
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Removes a stale VISE-only duplicate `<filename>` from `mods\` (and its manifest record)
/// once the plugin has been installed cleanly into `bin\plugins\`.
fn cleanup_stale_vise_copy_in_mods(root_dir: &Path, filename: &str) {
    let mods_dir = root_dir.join("mods");
    let mut removed_any = false;
    for candidate in [mods_dir.join(filename), mods_dir.join(format!("{filename}.disabled"))] {
        if candidate.is_file() && is_vise_only_plugin(&candidate) && fs::remove_file(&candidate).is_ok() {
            removed_any = true;
        }
    }
    if removed_any {
        let mut records = load_manifest(root_dir);
        let before = records.len();
        records.retain(|r| !r.primary_file.eq_ignore_ascii_case(filename));
        if records.len() != before {
            let _ = save_manifest(root_dir, &records);
        }
    }
}

/// Toggles VISE Loader on/off without uninstalling (`bin\xinput1_4.dll` <-> `bin\xinput1_4.dll.off`),
/// following VISE's official launcher integration specification.
pub fn toggle_vise_loader(root_dir: &Path) -> Result<String, String> {
    let bin = root_dir.join("bin");
    if !bin.join("vise_core.dll").is_file() {
        return Err("VISE Loader is not installed yet — click Install VISE first.".to_owned());
    }
    let active = bin.join("xinput1_4.dll");
    let paused = bin.join("xinput1_4.dll.off");
    if active.is_file() {
        if paused.is_file() {
            let _ = fs::remove_file(&paused);
        }
        fs::rename(&active, &paused)
            .map_err(|e| format!("Failed pausing VISE (is the game closed?): {e}"))?;
        Ok("VISE Loader paused (bin\\xinput1_4.dll.off) — plugins & scripts preserved".to_owned())
    } else if paused.is_file() {
        fs::rename(&paused, &active)
            .map_err(|e| format!("Failed enabling VISE: {e}"))?;
        Ok("VISE Loader enabled (bin\\xinput1_4.dll active)".to_owned())
    } else {
        Err("VISE entry proxy (bin\\xinput1_4.dll) is missing — click VISE ✓ below to repair.".to_owned())
    }
}

/// True when `catalog_mod` is currently detected (enabled, disabled, or tracked in manifest).
pub fn is_catalog_mod_installed(root_dir: &Path, m: &CatalogMod, manifest: &[InstalledModRecord]) -> bool {
    if m.id.eq_ignore_ascii_case("vise") {
        return is_vise_installed(root_dir);
    }
    let mods_dir = root_dir.join("mods");
    if let Some(dll) = &m.runtime_dll {
        if mods_dir.join(dll).is_file() {
            return true;
        }
    }
    if !m.primary_file.is_empty() {
        if mods_dir.join(&m.primary_file).is_file()
            || mods_dir.join(format!("{}.disabled", m.primary_file)).is_file()
        {
            return true;
        }
    }
    manifest.iter().any(|rec| {
        rec.catalog_id
            .as_deref()
            .is_some_and(|cid| cid.eq_ignore_ascii_case(&m.id))
            && rec.files.iter().any(|rel| {
                let p = mods_dir.join(rel);
                p.is_file() || mods_dir.join(format!("{rel}.disabled")).is_file()
            })
    })
}

// ============================================================================
// Pure-Rust PE32 / PE32+ Import Table Parser (Zero unsafe)
// ============================================================================

fn read_u16_le(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Parses a Windows PE32 / PE32+ binary in memory and returns its imported DLL names
/// (e.g. `["ViceHook.dll", "KERNEL32.dll"]`). Returns an empty list for non-PE or
/// truncated inputs without ever panicking.
pub fn pe_imported_dlls_from_bytes(bytes: &[u8]) -> Vec<String> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return Vec::new();
    }
    let Some(pe_off_u32) = read_u32_le(bytes, 0x3C) else {
        return Vec::new();
    };
    let pe_off = pe_off_u32 as usize;
    if bytes.get(pe_off..pe_off.saturating_add(4)) != Some(b"PE\0\0") {
        return Vec::new();
    }
    let Some(num_sections) = read_u16_le(bytes, pe_off + 6).map(usize::from) else {
        return Vec::new();
    };
    let Some(opt_size) = read_u16_le(bytes, pe_off + 20).map(usize::from) else {
        return Vec::new();
    };
    let opt_off = pe_off + 24;
    if opt_size < 96 || opt_off.saturating_add(opt_size) > bytes.len() {
        return Vec::new();
    }
    let Some(magic) = read_u16_le(bytes, opt_off) else {
        return Vec::new();
    };
    let (num_rva_off, data_dir_off) = match magic {
        0x20B => (opt_off + 108, opt_off + 112), // PE32+ (x64)
        0x10B => (opt_off + 92, opt_off + 96),   // PE32 (x86)
        _ => return Vec::new(),
    };
    let Some(num_rva) = read_u32_le(bytes, num_rva_off) else {
        return Vec::new();
    };
    if num_rva < 2 || data_dir_off + 16 > opt_off + opt_size {
        return Vec::new();
    }
    // Data Directory[1] = Import Table
    let Some(import_rva) = read_u32_le(bytes, data_dir_off + 8) else {
        return Vec::new();
    };
    if import_rva == 0 {
        return Vec::new();
    }

    // Parse section headers (40 bytes each) to translate RVAs to file offsets.
    let sec_off = opt_off + opt_size;
    let mut sections: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(num_sections.min(128));
    for idx in 0..num_sections.min(128) {
        let base = sec_off + idx * 40;
        if base + 40 > bytes.len() {
            break;
        }
        let Some(vsize) = read_u32_le(bytes, base + 8) else { break };
        let Some(vaddr) = read_u32_le(bytes, base + 12) else { break };
        let Some(rsize) = read_u32_le(bytes, base + 16) else { break };
        let Some(rptr) = read_u32_le(bytes, base + 20) else { break };
        sections.push((vaddr, vsize, rptr, rsize));
    }
    let rva_to_off = |rva: u32| -> Option<usize> {
        for &(vaddr, vsize, rptr, rsize) in &sections {
            let span = vsize.max(rsize);
            if rva >= vaddr && rva < vaddr.saturating_add(span) {
                let delta = rva - vaddr;
                if delta < rsize {
                    let off = rptr.checked_add(delta)? as usize;
                    if off < bytes.len() {
                        return Some(off);
                    }
                }
            }
        }
        None
    };

    let Some(mut desc_off) = rva_to_off(import_rva) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..512 {
        if desc_off + 20 > bytes.len() {
            break;
        }
        let orig_thunk = read_u32_le(bytes, desc_off).unwrap_or(0);
        let stamp = read_u32_le(bytes, desc_off + 4).unwrap_or(0);
        let fwd = read_u32_le(bytes, desc_off + 8).unwrap_or(0);
        let name_rva = read_u32_le(bytes, desc_off + 12).unwrap_or(0);
        let first_thunk = read_u32_le(bytes, desc_off + 16).unwrap_or(0);
        if orig_thunk == 0 && stamp == 0 && fwd == 0 && name_rva == 0 && first_thunk == 0 {
            break;
        }
        if name_rva != 0
            && let Some(name_off) = rva_to_off(name_rva)
        {
            let slice = &bytes[name_off..bytes.len().min(name_off + 256)];
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            if end > 0
                && let Ok(name) = std::str::from_utf8(&slice[..end])
            {
                let trimmed = name.trim();
                if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
                    out.push(trimmed.to_owned());
                }
            }
        }
        desc_off += 20;
    }
    out
}

/// Reads `path` and extracts its PE imported DLL names.
pub fn pe_imported_dlls(path: &Path) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    pe_imported_dlls_from_bytes(&bytes)
}

/// Parses a Windows PE32 / PE32+ binary in memory and returns its exported symbol names
/// (from DataDirectory[0]). Returns an empty list for non-PE or truncated inputs without panicking.
pub fn pe_exported_symbols_from_bytes(bytes: &[u8]) -> Vec<String> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return Vec::new();
    }
    let Some(pe_off_u32) = read_u32_le(bytes, 0x3C) else {
        return Vec::new();
    };
    let pe_off = pe_off_u32 as usize;
    if bytes.get(pe_off..pe_off.saturating_add(4)) != Some(b"PE\0\0") {
        return Vec::new();
    }
    let Some(num_sections) = read_u16_le(bytes, pe_off + 6).map(usize::from) else {
        return Vec::new();
    };
    let Some(opt_size) = read_u16_le(bytes, pe_off + 20).map(usize::from) else {
        return Vec::new();
    };
    let opt_off = pe_off + 24;
    if opt_size < 96 || opt_off.saturating_add(opt_size) > bytes.len() {
        return Vec::new();
    }
    let Some(magic) = read_u16_le(bytes, opt_off) else {
        return Vec::new();
    };
    let (num_rva_off, data_dir_off) = match magic {
        0x20B => (opt_off + 108, opt_off + 112), // PE32+ (x64)
        0x10B => (opt_off + 92, opt_off + 96),   // PE32 (x86)
        _ => return Vec::new(),
    };
    let Some(num_rva) = read_u32_le(bytes, num_rva_off) else {
        return Vec::new();
    };
    if num_rva < 1 || data_dir_off + 8 > opt_off + opt_size {
        return Vec::new();
    }
    // Data Directory[0] = Export Table
    let Some(export_rva) = read_u32_le(bytes, data_dir_off) else {
        return Vec::new();
    };
    if export_rva == 0 {
        return Vec::new();
    }

    let sec_off = opt_off + opt_size;
    let mut sections: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(num_sections.min(128));
    for idx in 0..num_sections.min(128) {
        let base = sec_off + idx * 40;
        if base + 40 > bytes.len() {
            break;
        }
        let Some(vsize) = read_u32_le(bytes, base + 8) else { break };
        let Some(vaddr) = read_u32_le(bytes, base + 12) else { break };
        let Some(rsize) = read_u32_le(bytes, base + 16) else { break };
        let Some(rptr) = read_u32_le(bytes, base + 20) else { break };
        sections.push((vaddr, vsize, rptr, rsize));
    }
    let rva_to_off = |rva: u32| -> Option<usize> {
        for &(vaddr, vsize, rptr, rsize) in &sections {
            let span = vsize.max(rsize);
            if rva >= vaddr && rva < vaddr.saturating_add(span) {
                let delta = rva - vaddr;
                if delta < rsize {
                    let off = rptr.checked_add(delta)? as usize;
                    if off < bytes.len() {
                        return Some(off);
                    }
                }
            }
        }
        None
    };

    let Some(exp_off) = rva_to_off(export_rva) else {
        return Vec::new();
    };
    if exp_off.saturating_add(40) > bytes.len() {
        return Vec::new();
    }
    let Some(num_names) = read_u32_le(bytes, exp_off + 24).map(|n| (n as usize).min(512)) else {
        return Vec::new();
    };
    let Some(names_rva) = read_u32_le(bytes, exp_off + 32) else {
        return Vec::new();
    };
    if num_names == 0 || names_rva == 0 {
        return Vec::new();
    }
    let Some(names_off) = rva_to_off(names_rva) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(num_names.min(64));
    for i in 0..num_names {
        let Some(ptr_off) = names_off.checked_add(i * 4) else { break };
        let Some(sym_rva) = read_u32_le(bytes, ptr_off) else { break };
        if let Some(sym_off) = rva_to_off(sym_rva) {
            let slice = &bytes[sym_off..bytes.len().min(sym_off + 256)];
            let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            if end > 0
                && let Ok(name) = std::str::from_utf8(&slice[..end])
            {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
            }
        }
    }
    out
}

/// Returns `true` when `bytes` is a PE binary built exclusively for the VISE plugin loader
/// (exports `vise_plugin_init` or `vise_menu_get_ext_v1` without importing `ViceHook.dll`
/// or `ScriptHookVI.dll`).
pub fn is_vise_only_plugin_bytes(bytes: &[u8]) -> bool {
    let exports = pe_exported_symbols_from_bytes(bytes);
    let has_vise_export = exports.iter().any(|e| {
        e.eq_ignore_ascii_case("vise_plugin_init")
            || e.eq_ignore_ascii_case("vise_menu_get_ext_v1")
    });
    if !has_vise_export {
        return false;
    }
    let imports = pe_imported_dlls_from_bytes(bytes);
    !imports.iter().any(|dll| {
        dll.eq_ignore_ascii_case("vicehook.dll") || dll.eq_ignore_ascii_case("scripthookvi.dll")
    })
}

/// Returns `true` when the `.asi` / `.dll` at `path` is a VISE-only plugin that will not
/// initialize under Hurricane's ViceHook / ScriptHookVI loader.
pub fn is_vise_only_plugin(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    is_vise_only_plugin_bytes(&bytes)
}

/// Returns known Hurricane mod runtime dependency IDs (`"vicehook"`, `"scripthookvi"`)
/// directly imported by the PE binary at `path`.
pub fn required_runtime_deps(path: &Path) -> Vec<String> {
    let imports = pe_imported_dlls(path);
    let mut deps = Vec::new();
    for dll in imports {
        let low = dll.to_ascii_lowercase();
        if low == "vicehook.dll" && !deps.iter().any(|d| d == "vicehook") {
            deps.push("vicehook".to_owned());
        } else if low == "scripthookvi.dll" && !deps.iter().any(|d| d == "scripthookvi") {
            deps.push("scripthookvi".to_owned());
        }
    }
    deps
}

// ============================================================================
// Smart Drop Classification (Distinguishes Mods vs Hurricane Update Archives)
// ============================================================================

fn is_engine_support_dll(low: &str) -> bool {
    low.starts_with("nvngx_")
        || low.starts_with("amd_fidelityfx")
        || low.starts_with("sl.")
        || low.starts_with("libxess")
        || low.starts_with("libxell")
        || matches!(low, "d3d12.dll" | "d3d12core.dll" | "dxcompiler.dll")
}

/// Returns `true` for a standalone `.dll` mod binary (excludes shared plugin host
/// runtimes `ViceHook.dll` / `ScriptHookVI.dll` / `vise_core.dll`, blocked proxy DLLs, and engine/upscaler DLLs).
pub fn is_standalone_mod_dll(filename: &str) -> bool {
    let low = filename.to_ascii_lowercase();
    low.ends_with(".dll")
        && low != "vise_core.dll"
        && !is_runtime_dll_name(&low)
        && !is_blocked_proxy_dll(&low)
        && !is_engine_support_dll(&low)
}

/// Ensures `mods\ViceHook.ini` has `[updates]` -> `check=0` whenever `ViceHook.dll` is present,
/// preventing unimmersive in-game update-check toast popups (Hurricane checks ViceHook updates
/// directly in the Mods tab). Preserves all other sections, keys, and comments, and writes UTF-8
/// without BOM (required by ViceHook's INI parser).
pub fn ensure_vicehook_updates_disabled(root_dir: &Path) {
    let mods_dir = root_dir.join("mods");
    if !mods_dir.join("ViceHook.dll").is_file() {
        return;
    }
    let ini_path = mods_dir.join("ViceHook.ini");
    let raw_bytes = fs::read(&ini_path).ok();
    let existing = raw_bytes
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let stripped = existing.strip_prefix('\u{feff}').unwrap_or(&existing);

    let mut out_lines: Vec<String> = Vec::new();
    let mut in_updates = false;
    let mut saw_updates = false;
    let mut wrote_check = false;

    for raw_line in stripped.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_updates && !wrote_check {
                out_lines.push("check=0".to_owned());
                wrote_check = true;
            }
            let sec = trimmed[1..trimmed.len() - 1].trim();
            in_updates = sec.eq_ignore_ascii_case("updates");
            if in_updates {
                saw_updates = true;
            }
            out_lines.push(line.to_owned());
            continue;
        }
        if in_updates
            && let Some((k, _)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("check")
        {
            if !wrote_check {
                out_lines.push("check=0".to_owned());
                wrote_check = true;
            }
            continue;
        }
        out_lines.push(line.to_owned());
    }

    if in_updates && !wrote_check {
        out_lines.push("check=0".to_owned());
    } else if !saw_updates {
        if !out_lines.is_empty() && !out_lines.last().is_some_and(|l| l.is_empty()) {
            out_lines.push(String::new());
        }
        out_lines.push("[updates]".to_owned());
        out_lines.push("check=0".to_owned());
    }

    let next_text = format!("{}\r\n", out_lines.join("\r\n"));
    if raw_bytes.as_deref() != Some(next_text.as_bytes()) {
        let _ = fs::write(&ini_path, next_text.as_bytes());
    }
}

/// Returns `true` when `path` looks like a mod drop (`.asi`, mod `.dll`, `.lua` / `.luau`,
/// mod `.zip` / `.7z` / `.rar`, or mod folder) rather than a Hurricane release/update archive
/// or engine `.exe`.
pub fn is_mod_drop(path: &Path) -> bool {
    if path.is_file() {
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            return false;
        };
        let low = fname.to_ascii_lowercase();
        if low.ends_with(".asi")
            || low.ends_with(".asi.disabled")
            || low.ends_with(".luau")
            || low.ends_with(".luau.disabled")
            || low.ends_with(".lua")
            || low.ends_with(".lua.disabled")
        {
            return true;
        }
        if low.ends_with(".dll") {
            // Route mod DLLs and proxy DLLs to the mod installer (proxy DLLs get a helpful message).
            return !is_engine_support_dll(&low);
        }
        if let Some(stem) = low.strip_suffix(".disabled")
            && is_standalone_mod_dll(stem)
        {
            return true;
        }
        if zipio::is_supported_archive(path) {
            let Ok(entries) = zipio::list_archive_entries(path) else {
                return false;
            };
            let mut has_mod_payload = false;
            let mut has_install_bat = false;
            let mut has_uninstall_bat = false;
            let mut has_setup_dir = false;
            for raw in entries {
                let norm = raw.replace('\\', "/").to_ascii_lowercase();
                let trimmed = norm.trim_matches('/');
                let base = trimmed.rsplit('/').next().unwrap_or("");
                if matches!(
                    base,
                    "hurricane.exe"
                        | "larp-hurricane.exe"
                        | "larp-khamcity.exe"
                        | "larp.exe"
                        | "larp.pgo-gen.exe"
                ) {
                    return false;
                }
                if base.ends_with(".asi")
                    || base.ends_with(".luau")
                    || base.ends_with(".lua")
                    || base == "vise_core.dll"
                    || base == "vise.mod.json"
                    || base == "6mods.json"
                    || base == "vicemod.json"
                    || is_runtime_dll_name(base)
                    || is_standalone_mod_dll(base)
                {
                    has_mod_payload = true;
                }
                let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
                if segs.len() <= 2 {
                    if base == "install.bat" {
                        has_install_bat = true;
                    } else if base == "uninstall.bat" {
                        has_uninstall_bat = true;
                    }
                }
                if segs.first().copied() == Some("setup")
                    || (segs.len() >= 2 && segs[1] == "setup")
                {
                    has_setup_dir = true;
                }
            }
            return has_mod_payload || (has_install_bat && (has_uninstall_bat || has_setup_dir));
        }
        return false;
    }

    if path.is_dir() {
        let mut found_mod = false;
        let mut found_hurricane = false;
        scan_drop_dir(path, 0, &mut found_mod, &mut found_hurricane);
        if found_hurricane {
            return false;
        }
        return found_mod || detect_installer_dir(path).is_some();
    }
    false
}

fn scan_drop_dir(dir: &Path, depth: usize, found_mod: &mut bool, found_hurricane: &mut bool) {
    if depth > 3 || *found_hurricane {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            scan_drop_dir(&p, depth + 1, found_mod, found_hurricane);
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            let low = name.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "hurricane.exe"
                    | "larp-hurricane.exe"
                    | "larp-khamcity.exe"
                    | "larp.exe"
                    | "larp.pgo-gen.exe"
            ) {
                *found_hurricane = true;
                return;
            }
            if low.ends_with(".asi")
                || low.ends_with(".luau")
                || low.ends_with(".lua")
                || low == "vise_core.dll"
                || low == "vise.mod.json"
                || low == "6mods.json"
                || low == "vicemod.json"
                || is_runtime_dll_name(&low)
                || is_standalone_mod_dll(&low)
            {
                *found_mod = true;
            }
        }
    }
}

// ============================================================================
// Smart Archive & File Installation + Auto-Dependency Resolution
// ============================================================================

fn is_blocked_proxy_dll(filename: &str) -> bool {
    let low = filename.to_ascii_lowercase();
    BLOCKED_PROXY_DLLS.iter().any(|&p| p == low)
}

fn is_skip_dir_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    SKIP_DIRS.iter().any(|&d| d == low)
}

fn is_runtime_dll_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low == "vicehook.dll" || low == "scripthookvi.dll"
}

fn is_root_doc_txt(filename: &str) -> bool {
    let p = Path::new(filename);
    if !p
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
    {
        return false;
    }
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    ROOT_DOC_TXT_PREFIXES.iter().any(|&pre| stem.starts_with(pre))
}

fn should_skip_file(filename: &str, is_root_level: bool) -> bool {
    if is_blocked_proxy_dll(filename) {
        return true;
    }
    let low = filename.to_ascii_lowercase();
    if is_root_level && ROOT_SKIP_FILENAMES.iter().any(|&f| f == low) {
        return true;
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ALWAYS_SKIP_EXTS.iter().any(|&e| e == ext) {
        return true;
    }
    if is_root_level && (ROOT_SKIP_EXTS.iter().any(|&e| e == ext) || is_root_doc_txt(filename)) {
        return true;
    }
    false
}

/// Rejects archives containing `.rpf` asset packs or forbidden game/launcher binaries.
fn validate_stage_safety(dir: &Path, depth: usize) -> Result<(), String> {
    if depth > 12 {
        return Ok(());
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            validate_stage_safety(&p, depth + 1)?;
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            let low = name.to_ascii_lowercase();
            if low.ends_with(".rpf") {
                return Err(
                    "Archive contains .rpf game asset files — Hurricane only installs script/.asi mods into mods\\ and never modifies game\\."
                        .to_owned(),
                );
            }
            if FORBIDDEN_FILENAMES.iter().any(|&f| f == low) {
                return Err(format!(
                    "Refusing mod archive containing protected executable ({name}) — drop Hurricane updates on Updates & Saves instead."
                ));
            }
        }
    }
    Ok(())
}

/// Unwraps single top-level wrapper folders (e.g. `ModArchive-1.0/`).
fn unwrap_single_root_dir(start: &Path) -> PathBuf {
    let mut cur = start.to_path_buf();
    for _ in 0..3 {
        let Ok(rd) = fs::read_dir(&cur) else {
            break;
        };
        let mut dirs = Vec::new();
        let mut files = 0usize;
        for entry in rd.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name == "__macosx" {
                continue;
            }
            if p.is_dir() {
                dirs.push(p);
            } else if p.is_file() {
                files += 1;
            }
        }
        if files == 0 && dirs.len() == 1 {
            let sub = dirs.remove(0);
            let sub_name = sub
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            // Do not unwrap semantic target folders (`mods`, `ViceHook`, `ScriptHookVI`, `bin`,
            // `plugins`, `scripts`, `packages`, `VISE`, `game`, `asi`, `lua`) or a ViceLua mod
            // folder whose direct `main.lua` requires keeping the folder name (`scripts\<mod>\main.lua`).
            if matches!(
                sub_name.as_str(),
                "mods"
                    | "vicehook"
                    | "scripthookvi"
                    | "bin"
                    | "plugins"
                    | "scripts"
                    | "packages"
                    | "vise"
                    | "game"
                    | "asi"
                    | "lua"
            ) || find_child_file_ci(&sub, "main.lua").is_some()
            {
                break;
            }
            cur = sub;
        } else {
            break;
        }
    }
    cur
}

fn find_child_dir_ci(dir: &Path, target: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir()
            && p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(target))
        {
            return Some(p);
        }
    }
    None
}

fn find_child_file_ci(dir: &Path, target: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(target))
        {
            return Some(p);
        }
    }
    None
}

fn dir_has_mod_binary(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file()
            && let Some(name) = p.file_name().and_then(|s| s.to_str())
        {
            let low = name.to_ascii_lowercase();
            if low.ends_with(".asi") || is_runtime_dll_name(&low) || is_standalone_mod_dll(&low) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` when `dir` contains mod binaries and every single one of them is a
/// VISE-only plugin (exports `vise_plugin_init` or `vise_menu_get_ext_v1` without importing
/// `ViceHook.dll` or `ScriptHookVI.dll`).
fn dir_is_all_vise_only(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    let mut total_bins = 0usize;
    let mut vise_bins = 0usize;
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if low.ends_with(".asi") || is_standalone_mod_dll(&low) {
            total_bins += 1;
            if is_vise_only_plugin(&p) {
                vise_bins += 1;
            }
        }
    }
    total_bins > 0 && vise_bins == total_bins
}

fn dir_has_luau_files(dir: &Path, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if dir_has_luau_files(&p, depth + 1) {
                return true;
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("luau"))
        {
            return true;
        }
    }
    false
}

fn dir_has_lua_files(dir: &Path, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            if is_skip_dir_name(name) {
                continue;
            }
            if dir_has_lua_files(&p, depth + 1) {
                return true;
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lua"))
        {
            return true;
        }
    }
    false
}

fn dir_has_any_installable_payload(dir: &Path, depth: usize) -> bool {
    if depth > 5 {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            if is_skip_dir_name(name) {
                continue;
            }
            if dir_has_any_installable_payload(&p, depth + 1) {
                return true;
            }
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            let low = name.to_ascii_lowercase();
            if low.ends_with(".asi")
                || low.ends_with(".lua")
                || low.ends_with(".luau")
                || low == "vise_core.dll"
                || low == "vise.mod.json"
                || is_runtime_dll_name(&low)
                || is_standalone_mod_dll(&low)
            {
                return true;
            }
        }
    }
    false
}

/// Unwraps manifest-packaged mod archives (e.g. `6mods.json` + `game/` payload folder) so both
/// VISE and native ViceHook/ScriptHookVI routers inspect the true payload root directly.
/// Rejects `6mods.json` RPF/base-asset patcher packs cleanly when no script/plugin payload exists.
fn resolve_manifest_payload_root(src: &Path) -> Result<PathBuf, String> {
    let has_sixmods = find_child_file_ci(src, "6mods.json").is_some();
    if let Some(game_dir) = find_child_dir_ci(src, "game") {
        if dir_has_any_installable_payload(&game_dir, 0) {
            return Ok(unwrap_single_root_dir(&game_dir));
        }
        if has_sixmods && !dir_has_any_installable_payload(src, 0) {
            return Err(
                "This archive patches base game asset/.rpf files (6mods.json) — Hurricane only installs .asi, .dll, Lua, and Luau script mods and keeps game files untouched."
                    .to_owned(),
            );
        }
    } else if has_sixmods && !dir_has_any_installable_payload(src, 0) {
        return Err(
            "This archive patches base game asset/.rpf files (6mods.json) — Hurricane only installs .asi, .dll, Lua, and Luau script mods and keeps game files untouched."
                .to_owned(),
        );
    }
    Ok(src.to_path_buf())
}

/// Fallback payload locator: scans non-skipped subdirectories up to depth 2 and returns the
/// directory if **exactly one** subdirectory directly contains `.asi` or standalone `.dll` binaries.
/// Prevents arbitrary author wrapper folders (`PutInGameFolder/`, `x64/Release/`, `files/`, etc.)
/// from dumping plugins into dead `mods\<wrapper>\` subfolders.
fn find_single_binary_payload_dir(src: &Path) -> Option<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > 2 {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let low = name.to_ascii_lowercase();
            if is_skip_dir_name(&low)
                || matches!(
                    low.as_str(),
                    "optional" | "backup" | "backups" | "examples" | "sample" | "samples"
                )
            {
                continue;
            }
            if dir_has_mod_binary(&p) {
                out.push(p);
            } else {
                walk(&p, depth + 1, out);
            }
        }
    }

    let mut found = Vec::new();
    walk(src, 1, &mut found);
    if found.len() == 1 {
        found.pop()
    } else {
        None
    }
}

// ============================================================================
// VISE Loader Runtime Installer & VISE Mod Router (`bin\`)
// ============================================================================

#[derive(Clone, Debug)]
struct VisePackageMeta {
    id: String,
    name: String,
    #[allow(dead_code)]
    version: Option<String>,
    root_dir: PathBuf,
}

#[derive(Clone, Debug)]
enum ViseStageInstall {
    Bundle {
        version: String,
        files: usize,
        mnk_paused_for_truekeys: bool,
    },
    Package {
        id: String,
        name: String,
        files: usize,
    },
    Content {
        primary: String,
        dest_label: &'static str,
        files: usize,
        tracked: Vec<String>,
    },
}

fn is_valid_vise_package_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 || id.ends_with('.') || id.contains("..") {
        return false;
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let low = id.to_ascii_lowercase();
    !matches!(
        low.as_str(),
        "lib"
            | "examples"
            | ".data"
            | ".disabled"
            | "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "lpt1"
            | "lpt2"
            | "lpt3"
    )
}

/// Detects an extracted VISE Runner Bundle (`vise_core.dll` + `xinput1_4.dll` or `vise-bundle.json`).
fn detect_vise_bundle_dir(stage_dir: &Path) -> Option<PathBuf> {
    let src = unwrap_single_root_dir(stage_dir);
    let has_core = find_child_file_ci(&src, "vise_core.dll").is_some();
    let has_entry = find_child_file_ci(&src, "xinput1_4.dll").is_some()
        || find_child_file_ci(&src, "vise-bundle.json").is_some();
    (has_core && has_entry).then_some(src)
}

/// Detects a VISE package (`vise.mod.json` with `"schema": "vise.mod.v1"`) at archive root
/// or inside `packages/<id>/`.
fn detect_vise_package_dir(src: &Path) -> Option<VisePackageMeta> {
    let parse_manifest = |pkg_dir: &Path| -> Option<VisePackageMeta> {
        let manifest_path = find_child_file_ci(pkg_dir, "vise.mod.json")?;
        let text = fs::read_to_string(&manifest_path).ok()?;
        let (schema, _) = find_json_string_after(&text, "schema", 0)?;
        if !schema.eq_ignore_ascii_case("vise.mod.v1") {
            return None;
        }
        let (id, _) = find_json_string_after(&text, "id", 0)?;
        if !is_valid_vise_package_id(&id) {
            return None;
        }
        let name = find_json_string_after(&text, "name", 0)
            .map(|(s, _)| s)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        let version = find_json_string_after(&text, "version", 0)
            .map(|(s, _)| s)
            .filter(|s| !s.trim().is_empty());
        Some(VisePackageMeta {
            id,
            name,
            version,
            root_dir: pkg_dir.to_path_buf(),
        })
    };

    if let Some(meta) = parse_manifest(src) {
        return Some(meta);
    }
    if let Some(pkgs_dir) = find_child_dir_ci(src, "packages")
        && let Ok(rd) = fs::read_dir(&pkgs_dir)
    {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir()
                && let Some(meta) = parse_manifest(&p)
            {
                return Some(meta);
            }
        }
    }
    None
}

fn parse_vise_bundle_sums(bundle_root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(path) = find_child_file_ci(bundle_root, "SHA256SUMS.txt") else {
        return map;
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return map;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.len() < 67 || trimmed.starts_with('#') {
            continue;
        }
        let hash = &trimmed[..64];
        if !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let rel = trimmed[64..].trim().trim_start_matches('*').replace('\\', "/");
        if !rel.is_empty() && !rel.contains("..") {
            map.insert(rel.to_ascii_lowercase(), hash.to_ascii_lowercase());
        }
    }
    map
}

fn verify_vise_bundle_file(src: &Path, rel_posix: &str, sums: &HashMap<String, String>) -> Result<(), String> {
    let key = rel_posix.replace('\\', "/").to_ascii_lowercase();
    if let Some(expected) = sums.get(&key) {
        let actual = sha256_file_hex(src)?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!("VISE bundle integrity check failed for {rel_posix}"));
        }
    }
    Ok(())
}

fn copy_vise_file_checked(
    src: &Path,
    dst: &Path,
    rel_posix: &str,
    sums: &HashMap<String, String>,
) -> Result<(), String> {
    verify_vise_bundle_file(src, rel_posix, sums)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    fs::copy(src, dst).map_err(|e| format!("Failed writing {} (is the game closed?): {e}", dst.display()))?;
    Ok(())
}

fn copy_vise_tree_recursive(
    src_dir: &Path,
    dst_dir: &Path,
    rel_prefix: &str,
    sums: &HashMap<String, String>,
    preserve_existing: bool,
    count: &mut usize,
) -> Result<(), String> {
    let Ok(rd) = fs::read_dir(src_dir) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let rel = if rel_prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{rel_prefix}/{name}")
        };
        if p.is_dir() {
            copy_vise_tree_recursive(&p, &dst_dir.join(name), &rel, sums, preserve_existing, count)?;
        } else if p.is_file() {
            let target = dst_dir.join(name);
            if preserve_existing && target.is_file() {
                continue;
            }
            copy_vise_file_checked(&p, &target, &rel, sums)?;
            *count += 1;
        }
    }
    Ok(())
}

/// Installs or upgrades a VISE Runner Bundle cleanly into `<root>\bin\`:
/// - Verifies internal `SHA256SUMS.txt` entries if present.
/// - Skips VISE's partial compat `ViceHook.dll` so upstream `mods\ViceHook.dll` (full 0.21-0.30 SDK) is never shadowed.
/// - Places `vise-mnk.asi` into `bin\plugins\.disabled\` on fresh install so it never double-fires alongside TrueKeys.
/// - Preserves `vise.ini`, plugin configs, existing `.disabled\` state, and `xinput1_4.dll.off` disabled state.
pub fn install_vise_bundle_dir(stage_dir: &Path, root_dir: &Path) -> Result<(String, usize, bool), String> {
    validate_stage_safety(stage_dir, 0)?;
    let src = detect_vise_bundle_dir(stage_dir)
        .ok_or_else(|| "Archive is not a valid VISE Runner Bundle (missing vise_core.dll)".to_owned())?;
    let bin_dir = root_dir.join("bin");
    fs::create_dir_all(&bin_dir).map_err(|e| format!("Cannot create bin\\: {e}"))?;

    let sums = parse_vise_bundle_sums(&src);
    let had_vise_core = bin_dir.join("vise_core.dll").is_file();
    let was_paused = !bin_dir.join("xinput1_4.dll").is_file() && bin_dir.join("xinput1_4.dll.off").is_file();
    let mut copied = 0usize;
    let mut mnk_paused_for_truekeys = false;

    // 1. Core runtime + manifest
    if let Some(core) = find_child_file_ci(&src, "vise_core.dll") {
        copy_vise_file_checked(&core, &bin_dir.join("vise_core.dll"), "vise_core.dll", &sums)?;
        copied += 1;
    }
    if let Some(manifest) = find_child_file_ci(&src, "vise-bundle.json") {
        copy_vise_file_checked(&manifest, &bin_dir.join("vise-bundle.json"), "vise-bundle.json", &sums)?;
        copied += 1;
    }

    // 2. Entry proxy `xinput1_4.dll` (preserve foreign backup and paused `.off` state)
    if let Some(proxy) = find_child_file_ci(&src, "xinput1_4.dll") {
        let active = bin_dir.join("xinput1_4.dll");
        if !had_vise_core && active.is_file() {
            let bak = bin_dir.join("xinput1_4.dll.pre-vise.bak");
            if !bak.is_file() {
                let _ = fs::copy(&active, &bak);
            }
        }
        let target = if was_paused {
            bin_dir.join("xinput1_4.dll.off")
        } else {
            active
        };
        copy_vise_file_checked(&proxy, &target, "xinput1_4.dll", &sums)?;
        copied += 1;
    }

    // 3. Default `vise.ini` (preserve unconditionally if already present)
    if let Some(ini) = find_child_file_ci(&src, "vise.ini")
        && !bin_dir.join("vise.ini").is_file()
    {
        copy_vise_file_checked(&ini, &bin_dir.join("vise.ini"), "vise.ini", &sums)?;
        copied += 1;
    }

    // 4. `profiles/` (always refresh title profiles & native maps)
    if let Some(profiles) = find_child_dir_ci(&src, "profiles") {
        copy_vise_tree_recursive(&profiles, &bin_dir.join("profiles"), "profiles", &sums, false, &mut copied)?;
    }

    // 5. `plugins/` (preserve configs + `.disabled\` choices; keep `vise-mnk.asi` disabled on fresh install for TrueKeys)
    let plugins_dst = bin_dir.join("plugins");
    let plugins_dis = plugins_dst.join(".disabled");
    fs::create_dir_all(&plugins_dst).map_err(|e| format!("Cannot create bin\\plugins\\: {e}"))?;
    if let Some(plugins_src) = find_child_dir_ci(&src, "plugins")
        && let Ok(rd) = fs::read_dir(&plugins_src)
    {
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let rel = format!("plugins/{name}");
            let low = name.to_ascii_lowercase();
            if p.is_dir() {
                copy_vise_tree_recursive(&p, &plugins_dst.join(name), &rel, &sums, false, &mut copied)?;
            } else if p.is_file() {
                if matches!(low.as_str(), "vise-menu-settings.json" | "vise-mnk.ini")
                    && plugins_dst.join(name).is_file()
                {
                    continue;
                }
                if low.ends_with(".asi") {
                    let active_dst = plugins_dst.join(name);
                    let disabled_dst = plugins_dis.join(name);
                    let target = if low == "vise-mnk.asi" {
                        if active_dst.is_file() {
                            active_dst
                        } else {
                            mnk_paused_for_truekeys = true;
                            disabled_dst
                        }
                    } else if disabled_dst.is_file() && !active_dst.is_file() {
                        disabled_dst
                    } else {
                        active_dst
                    };
                    copy_vise_file_checked(&p, &target, &rel, &sums)?;
                    copied += 1;
                } else {
                    copy_vise_file_checked(&p, &plugins_dst.join(name), &rel, &sums)?;
                    copied += 1;
                }
            }
        }
    }

    // 6. `scripts/` (copy libs & starter scripts without clobbering user scripts or `.disabled\`)
    let scripts_dst = bin_dir.join("scripts");
    fs::create_dir_all(&scripts_dst).map_err(|e| format!("Cannot create bin\\scripts\\: {e}"))?;
    if let Some(scripts_src) = find_child_dir_ci(&src, "scripts")
        && let Ok(rd) = fs::read_dir(&scripts_src)
    {
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let rel = format!("scripts/{name}");
            if p.is_dir() {
                let preserve = !name.eq_ignore_ascii_case("lib");
                copy_vise_tree_recursive(&p, &scripts_dst.join(name), &rel, &sums, preserve, &mut copied)?;
            } else if p.is_file() {
                if scripts_dst.join(name).is_file() || scripts_dst.join(".disabled").join(name).is_file() {
                    continue;
                }
                copy_vise_file_checked(&p, &scripts_dst.join(name), &rel, &sums)?;
                copied += 1;
            }
        }
    }

    // 7. Prepare `bin\packages\` and `bin\mods\stream\` (never touch user content)
    let _ = fs::create_dir_all(bin_dir.join("packages"));
    let _ = fs::create_dir_all(bin_dir.join("mods").join("stream"));
    if let Some(src_mods) = find_child_dir_ci(&src, "mods")
        && let Some(readme) = find_child_file_ci(&src_mods, "README.txt")
        && !bin_dir.join("mods").join("README.txt").is_file()
    {
        let _ = fs::copy(&readme, bin_dir.join("mods").join("README.txt"));
    }

    let version = installed_vise_version(root_dir).unwrap_or_else(|| "installed".to_owned());
    Ok((version, copied, mnk_paused_for_truekeys))
}

fn copy_dir_for_vise(
    src: &Path,
    dst: &Path,
    skip_root_clutter: bool,
    track_prefix: Option<&str>,
    root_dir: Option<&Path>,
    tracked: &mut Vec<String>,
    count: &mut usize,
) -> Result<(), String> {
    let Ok(rd) = fs::read_dir(src) else {
        return Ok(());
    };
    fs::create_dir_all(dst).map_err(|e| format!("Cannot create {}: {e}", dst.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if p.is_dir() {
            if matches!(low.as_str(), "__macosx" | ".git" | ".github" | "docs" | "doc" | "sdk") {
                continue;
            }
            let sub_prefix = track_prefix.map(|pre| format!("{pre}/{name}"));
            copy_dir_for_vise(&p, &dst.join(name), false, sub_prefix.as_deref(), root_dir, tracked, count)?;
        } else if p.is_file() {
            if is_blocked_proxy_dll(name) || is_runtime_dll_name(name) {
                continue;
            }
            if skip_root_clutter && should_skip_file(name, true) && !low.ends_with(".luau") {
                continue;
            }
            let target = dst.join(name);
            fs::copy(&p, &target).map_err(|e| format!("Failed copying {name}: {e}"))?;
            // Clear any stale `.disabled/<name>` counterpart and stale `mods\<name>` copy.
            if low.ends_with(".asi") || low.ends_with(".luau") {
                let dis = dst.join(".disabled").join(name);
                if dis.is_file() {
                    let _ = fs::remove_file(dis);
                }
                if low.ends_with(".asi")
                    && let Some(r) = root_dir
                {
                    cleanup_stale_vise_copy_in_mods(r, name);
                }
            }
            if let Some(pre) = track_prefix {
                let rel = format!("{pre}/{name}");
                if !tracked.iter().any(|s| s.eq_ignore_ascii_case(&rel)) {
                    tracked.push(rel);
                }
            }
            *count += 1;
        }
    }
    Ok(())
}

/// Checks whether `stage_dir` is a VISE Runner Bundle, VISE Package (`vise.mod.json`),
/// VISE-only `.asi` plugin archive, or VISE `.luau` script archive and installs it cleanly
/// into `bin\` (`bin\`, `bin\packages\<id>\`, `bin\plugins\`, `bin\scripts\`, `bin\mods\`).
/// Returns `Ok(None)` when the archive belongs to Hurricane's native `mods\` pipeline instead.
fn try_install_vise_stage(stage_dir: &Path, root_dir: &Path) -> Result<Option<ViseStageInstall>, String> {
    validate_stage_safety(stage_dir, 0)?;
    let src = resolve_manifest_payload_root(&unwrap_single_root_dir(stage_dir))?;

    // 1. VISE Runner Bundle dropped locally
    if detect_vise_bundle_dir(&src).is_some() {
        let (version, files, mnk_paused_for_truekeys) = install_vise_bundle_dir(&src, root_dir)?;
        return Ok(Some(ViseStageInstall::Bundle {
            version,
            files,
            mnk_paused_for_truekeys,
        }));
    }

    // 2. VISE Package (`vise.mod.json` with `schema == "vise.mod.v1"`)
    if let Some(pkg) = detect_vise_package_dir(&src) {
        let pkgs_root = root_dir.join("bin").join("packages");
        let dst = pkgs_root.join(&pkg.id);
        let dis = pkgs_root.join(".disabled").join(&pkg.id);
        if dis.is_dir() {
            let _ = fs::remove_dir_all(&dis);
        }
        if dst.is_dir() {
            let _ = fs::remove_dir_all(&dst);
        }
        let mut files = 0usize;
        let mut tracked = Vec::new();
        copy_dir_for_vise(&pkg.root_dir, &dst, false, None, Some(root_dir), &mut tracked, &mut files)?;
        return Ok(Some(ViseStageInstall::Package {
            id: pkg.id,
            name: pkg.name,
            files,
        }));
    }

    let bin_dir = root_dir.join("bin");
    let plugins_dst = bin_dir.join("plugins");
    let scripts_dst = bin_dir.join("scripts");

    // 3. Explicit `VISE/` folder (when no `ViceHook/` folder exists, or when ViceHook isn't installed and VISE is)
    if let Some(vise_dir) = find_child_dir_ci(&src, "VISE") {
        let has_vh_dir = find_child_dir_ci(&src, "ViceHook").is_some();
        let prefer_vise = !has_vh_dir
            || (!root_dir.join("mods").join("ViceHook.dll").is_file() && is_vise_installed(root_dir));
        if prefer_vise {
            if let Some(pkg) = detect_vise_package_dir(&vise_dir) {
                let pkgs_root = bin_dir.join("packages");
                let dst = pkgs_root.join(&pkg.id);
                let _ = fs::remove_dir_all(pkgs_root.join(".disabled").join(&pkg.id));
                let _ = fs::remove_dir_all(&dst);
                let mut files = 0usize;
                let mut tracked = Vec::new();
                copy_dir_for_vise(&pkg.root_dir, &dst, false, None, Some(root_dir), &mut tracked, &mut files)?;
                return Ok(Some(ViseStageInstall::Package {
                    id: pkg.id,
                    name: pkg.name,
                    files,
                }));
            }
            let mut files = 0usize;
            let mut tracked = Vec::new();
            let mut primary = String::new();
            if let Some(p_sub) = find_child_dir_ci(&vise_dir, "plugins") {
                copy_dir_for_vise(&p_sub, &plugins_dst, true, Some("vise:plugins"), Some(root_dir), &mut tracked, &mut files)?;
                primary = first_file_with_ext(&p_sub, "asi").unwrap_or_default();
            }
            if let Some(s_sub) = find_child_dir_ci(&vise_dir, "scripts") {
                copy_dir_for_vise(&s_sub, &scripts_dst, true, Some("vise:scripts"), Some(root_dir), &mut tracked, &mut files)?;
                if primary.is_empty() {
                    primary = first_file_with_ext(&s_sub, "luau").unwrap_or_default();
                }
            }
            if files == 0 {
                let is_scripts = dir_has_luau_files(&vise_dir, 0) && !dir_has_mod_binary(&vise_dir);
                let (target, pre) = if is_scripts {
                    (&scripts_dst, "vise:scripts")
                } else {
                    (&plugins_dst, "vise:plugins")
                };
                copy_dir_for_vise(&vise_dir, target, true, Some(pre), Some(root_dir), &mut tracked, &mut files)?;
                primary = first_file_with_ext(&vise_dir, "asi")
                    .or_else(|| first_file_with_ext(&vise_dir, "luau"))
                    .unwrap_or_else(|| "VISE mod".to_owned());
            }
            if files > 0 {
                return Ok(Some(ViseStageInstall::Content {
                    primary,
                    dest_label: "bin\\plugins\\",
                    files,
                    tracked,
                }));
            }
        }
    }

    // 4. `plugins/`, `bin/plugins/`, `asi/`, or a single arbitrary payload subfolder containing
    //    VISE-only `.asi` plugins (optionally paired with `scripts/` or VFS `mods/`).
    let plugins_src = find_child_dir_ci(&src, "plugins")
        .or_else(|| find_child_dir_ci(&src, "bin").and_then(|b| find_child_dir_ci(&b, "plugins")))
        .or_else(|| find_child_dir_ci(&src, "asi"))
        .or_else(|| (!dir_has_mod_binary(&src)).then(|| find_single_binary_payload_dir(&src)).flatten());
    if let Some(ref p_src) = plugins_src
        && dir_is_all_vise_only(p_src)
    {
        let mut files = 0usize;
        let mut tracked = Vec::new();
        copy_dir_for_vise(p_src, &plugins_dst, true, Some("vise:plugins"), Some(root_dir), &mut tracked, &mut files)?;
        let primary = first_file_with_ext(p_src, "asi").unwrap_or_else(|| "VISE plugin".to_owned());
        if let Some(s_src) = find_child_dir_ci(&src, "scripts") {
            copy_dir_for_vise(&s_src, &scripts_dst, true, Some("vise:scripts"), Some(root_dir), &mut tracked, &mut files)?;
        }
        if let Some(m_src) = find_child_dir_ci(&src, "mods")
            && !dir_has_mod_binary(&m_src)
        {
            copy_dir_for_vise(&m_src, &bin_dir.join("mods"), true, Some("vise:mods"), Some(root_dir), &mut tracked, &mut files)?;
        }
        if files > 0 {
            return Ok(Some(ViseStageInstall::Content {
                primary,
                dest_label: "bin\\plugins\\",
                files,
                tracked,
            }));
        }
    }

    // 5. Flat folder / archive whose `.asi` binaries are all VISE-only
    if dir_is_all_vise_only(&src) {
        let mut files = 0usize;
        let mut tracked = Vec::new();
        copy_dir_for_vise(&src, &plugins_dst, true, Some("vise:plugins"), Some(root_dir), &mut tracked, &mut files)?;
        let primary = first_file_with_ext(&src, "asi").unwrap_or_else(|| "VISE plugin".to_owned());
        if files > 0 {
            return Ok(Some(ViseStageInstall::Content {
                primary,
                dest_label: "bin\\plugins\\",
                files,
                tracked,
            }));
        }
    }

    // 6. Luau script archive (`scripts/*.luau` or flat `*.luau` with zero native `.asi`/`.dll` binaries)
    if !dir_has_mod_binary(&src) && find_child_dir_ci(&src, "mods").is_none() && find_child_dir_ci(&src, "ViceHook").is_none() {
        if let Some(s_src) = find_child_dir_ci(&src, "scripts")
            && dir_has_luau_files(&s_src, 0)
        {
            let mut files = 0usize;
            let mut tracked = Vec::new();
            copy_dir_for_vise(&s_src, &scripts_dst, true, Some("vise:scripts"), Some(root_dir), &mut tracked, &mut files)?;
            let primary = first_file_with_ext(&s_src, "luau").unwrap_or_else(|| "VISE script".to_owned());
            if files > 0 {
                return Ok(Some(ViseStageInstall::Content {
                    primary,
                    dest_label: "bin\\scripts\\",
                    files,
                    tracked,
                }));
            }
        }
        if dir_has_luau_files(&src, 0) {
            let mut files = 0usize;
            let mut tracked = Vec::new();
            copy_dir_for_vise(&src, &scripts_dst, true, Some("vise:scripts"), Some(root_dir), &mut tracked, &mut files)?;
            let primary = first_file_with_ext(&src, "luau").unwrap_or_else(|| "VISE script".to_owned());
            if files > 0 {
                return Ok(Some(ViseStageInstall::Content {
                    primary,
                    dest_label: "bin\\scripts\\",
                    files,
                    tracked,
                }));
            }
        }
    }

    Ok(None)
}

fn first_file_with_ext(dir: &Path, ext: &str) -> Option<String> {
    let rd = fs::read_dir(dir).ok()?;
    let mut found: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_file()
                && p.extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case(ext))
            {
                p.file_name().and_then(|s| s.to_str()).map(str::to_owned)
            } else {
                None
            }
        })
        .collect();
    found.sort();
    found.into_iter().next()
}

/// Removes a VISE plugin (`bin\plugins\`), Luau script (`bin\scripts\`), or VISE package (`bin\packages\<id>\`).
pub fn uninstall_vise_mod(root_dir: &Path, kind: crate::config::ModKind, name: &str, path: &Path) -> Result<String, String> {
    let bin_dir = root_dir.join("bin");
    match kind {
        crate::config::ModKind::VisePackage => {
            let mut removed = false;
            if path.is_dir() && path.starts_with(bin_dir.join("packages")) {
                fs::remove_dir_all(path).map_err(|e| format!("Failed removing VISE package {name}: {e}"))?;
                removed = true;
            }
            for candidate in [
                bin_dir.join("packages").join(name),
                bin_dir.join("packages").join(".disabled").join(name),
            ] {
                if candidate.is_dir() {
                    fs::remove_dir_all(&candidate)
                        .map_err(|e| format!("Failed removing VISE package {name}: {e}"))?;
                    removed = true;
                }
            }
            if !removed {
                return Err(format!("Could not find VISE package {name} in bin\\packages\\"));
            }
            Ok(format!("Removed VISE package {name}"))
        }
        crate::config::ModKind::VisePlugin => {
            let mut removed = 0usize;
            for candidate in [
                path.to_path_buf(),
                bin_dir.join("plugins").join(name),
                bin_dir.join("plugins").join(".disabled").join(name),
            ] {
                if candidate.is_file() && candidate.starts_with(bin_dir.join("plugins")) {
                    fs::remove_file(&candidate)
                        .map_err(|e| format!("Failed removing VISE plugin {name} (is the game closed?): {e}"))?;
                    removed += 1;
                }
            }
            if removed == 0 {
                return Err(format!("Could not find VISE plugin {name} in bin\\plugins\\"));
            }
            Ok(format!("Removed VISE plugin {name}"))
        }
        crate::config::ModKind::ViseScript => {
            let mut removed = 0usize;
            for candidate in [
                path.to_path_buf(),
                bin_dir.join("scripts").join(name),
                bin_dir.join("scripts").join(".disabled").join(name),
            ] {
                if candidate.is_file() && candidate.starts_with(bin_dir.join("scripts")) {
                    fs::remove_file(&candidate)
                        .map_err(|e| format!("Failed removing VISE script {name}: {e}"))?;
                    removed += 1;
                }
            }
            if removed == 0 {
                return Err(format!("Could not find VISE script {name} in bin\\scripts\\"));
            }
            Ok(format!("Removed VISE script {name}"))
        }
        crate::config::ModKind::ViceLuaScript => {
            let scripts_root = root_dir.join("mods").join("scripts");
            let mod_dir = path
                .parent()
                .filter(|p| p.starts_with(&scripts_root) && *p != scripts_root)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| scripts_root.join(name));
            if mod_dir.is_dir() && mod_dir.starts_with(&scripts_root) {
                fs::remove_dir_all(&mod_dir)
                    .map_err(|e| format!("Failed removing ViceLua script {name}: {e}"))?;
                Ok(format!("Removed ViceLua script {name}"))
            } else {
                Err(format!("Could not find ViceLua script {name} in mods\\scripts\\"))
            }
        }
        crate::config::ModKind::Native => uninstall_mod(root_dir, name),
    }
}

/// Cleanly removes every member file of a grouped (or single-file) mod entry across both
/// `mods\` and VISE `bin\plugins\` / `bin\scripts\` / `bin\packages\`, plus any matching
/// `mods-manifest.json` record (including companion data files tracked for VISE archives).
pub fn uninstall_grouped_mod(root_dir: &Path, entry: &crate::config::ModEntry) -> Result<String, String> {
    if entry.members.len() <= 1 && entry.kind == crate::config::ModKind::Native {
        return uninstall_mod(root_dir, &entry.name);
    }
    let bin_dir = root_dir.join("bin");
    let mods_dir = root_dir.join("mods");
    let mut removed = 0usize;

    // 1. Remove every member binary / package directory in the group
    if entry.members.is_empty() {
        return uninstall_vise_mod(root_dir, entry.kind, &entry.name, &entry.path);
    }
    for m in &entry.members {
        match m.kind {
            crate::config::ModKind::Native => {
                if uninstall_mod(root_dir, &m.name).is_ok() {
                    removed += 1;
                }
            }
            _ => {
                if uninstall_vise_mod(root_dir, m.kind, &m.name, &m.path).is_ok() {
                    removed += 1;
                }
            }
        }
    }

    // 2. Also remove any companion files tracked under `vise:...` in `mods-manifest.json`
    let mut records = load_manifest(root_dir);
    let member_names: Vec<String> = entry
        .members
        .iter()
        .map(|m| m.name.to_ascii_lowercase())
        .collect();
    let mut removed_rec = false;
    records.retain(|r| {
        let matches = member_names.iter().any(|mn| {
            r.primary_file.eq_ignore_ascii_case(mn)
                || r.files.iter().any(|f| {
                    let clean = f.strip_prefix("vise:").unwrap_or(f);
                    Path::new(clean)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case(mn))
                })
        });
        if matches {
            for rel in &r.files {
                if let Some(vrel) = rel.strip_prefix("vise:") {
                    let p = bin_dir.join(vrel);
                    if p.is_file() && p.starts_with(&bin_dir) && fs::remove_file(&p).is_ok() {
                        removed += 1;
                    }
                } else {
                    let base = Path::new(rel).file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if !is_runtime_dll_name(base) {
                        let p = mods_dir.join(rel);
                        if p.is_file() && fs::remove_file(&p).is_ok() {
                            removed += 1;
                        }
                    }
                }
            }
            removed_rec = true;
            false
        } else {
            true
        }
    });
    if removed_rec {
        let _ = save_manifest(root_dir, &records);
    }

    if removed == 0 {
        return Err(format!("Could not find files for {}", entry.display_name));
    }
    Ok(format!("Removed {} ({removed} item(s))", entry.display_name))
}

/// Rejects a staged mod directory cleanly if it contains mod binaries and every single one
/// of them is a VISE-only plugin (callers should route VISE-only packages via `try_install_vise_stage`).
fn reject_if_all_vise_only(dir: &Path) -> Result<(), String> {
    if dir_is_all_vise_only(dir) {
        return Err(
            "VISE-only plugin detected — drop into Hurricane to install into bin\\plugins\\ automatically."
                .to_owned(),
        );
    }
    Ok(())
}

/// Copies a single file into `mods_dir/rel_path`, removing any stale `.disabled` counterpart
/// when installing an `.asi`, and returning its normalized relative path if copied.
fn copy_file_to_mods(
    src_file: &Path,
    mods_dir: &Path,
    rel: &Path,
    is_runtime_install: bool,
    installed: &mut Vec<String>,
) -> Result<(), String> {
    let fname = src_file
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let dst = mods_dir.join(rel);

    // If a non-runtime mod archive bundles ViceHook.dll or ScriptHookVI.dll, never overwrite
    // an already-installed runtime DLL and never claim ownership of it in the dependent mod's
    // manifest (so uninstalling the mod will not break other mods).
    if !is_runtime_install && is_runtime_dll_name(fname) && rel.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        if !dst.is_file() {
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
            }
            fs::copy(src_file, &dst)
                .map_err(|e| format!("Failed copying {fname}: {e}"))?;
        }
        return Ok(());
    }

    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    fs::copy(src_file, &dst).map_err(|e| format!("Failed copying {fname}: {e}"))?;

    // If installing `Foo.asi` or a standalone `Foo.dll`, clear any old `.disabled` counterpart.
    let fname_low = fname.to_ascii_lowercase();
    if fname_low.ends_with(".asi") || is_standalone_mod_dll(&fname_low) {
        let disabled = dst.with_file_name(format!("{fname}.disabled"));
        if disabled.is_file() {
            let _ = fs::remove_file(disabled);
        }
    }

    // If installing ViceHook.dll, automatically keep its in-game update-check toast off.
    if fname.eq_ignore_ascii_case("ViceHook.dll")
        && let Some(root_dir) = mods_dir.parent()
    {
        ensure_vicehook_updates_disabled(root_dir);
    }

    let rel_str = rel.to_string_lossy().replace('\\', "/");
    if !installed.iter().any(|s| s.eq_ignore_ascii_case(&rel_str)) {
        installed.push(rel_str);
    }
    Ok(())
}

fn copy_tree_filtered(
    src_dir: &Path,
    mods_dir: &Path,
    rel_prefix: &Path,
    is_root: bool,
    is_runtime_install: bool,
    installed: &mut Vec<String>,
) -> Result<(), String> {
    let rd = fs::read_dir(src_dir)
        .map_err(|e| format!("Cannot read {}: {e}", src_dir.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if p.is_dir() {
            if is_skip_dir_name(name) {
                continue;
            }
            let next_rel = rel_prefix.join(name);
            copy_tree_filtered(&p, mods_dir, &next_rel, false, is_runtime_install, installed)?;
        } else if p.is_file() {
            if should_skip_file(name, is_root) {
                continue;
            }
            let next_rel = rel_prefix.join(name);
            copy_file_to_mods(&p, mods_dir, &next_rel, is_runtime_install, installed)?;
        }
    }
    Ok(())
}

/// Installs a ViceLua script package (`scripts/<mod>/main.lua`, `lua/<mod>/main.lua`,
/// `<mod>/main.lua`, or flat `*.lua`) cleanly into `mods\scripts\<mod>\`.
fn try_install_vicelua_stage(
    src: &Path,
    mods_dir: &Path,
    slug_hint: Option<&str>,
    installed: &mut Vec<String>,
) -> Result<bool, String> {
    if !dir_has_lua_files(src, 0) {
        return Ok(false);
    }
    let slug = slug_hint
        .map(installer_slug)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "lua-mod".to_owned());

    // Layout A / B: `scripts/...` or `lua/...` directory -> `mods\scripts\...`
    for folder in ["scripts", "lua"] {
        if let Some(sub) = find_child_dir_ci(src, folder)
            && dir_has_lua_files(&sub, 0)
        {
            // If `scripts/` or `lua/` directly holds `main.lua` or flat `.lua` without a `<mod>` subfolder,
            // wrap inside `mods\scripts\<slug>\` so ViceLua actually discovers `<mod>/main.lua`.
            let has_direct_lua = first_file_with_ext(&sub, "lua").is_some();
            if has_direct_lua {
                let dst_rel = Path::new("scripts").join(&slug);
                copy_tree_filtered(&sub, mods_dir, &dst_rel, true, false, installed)?;
                ensure_vicelua_main_entry(mods_dir, &dst_rel, installed)?;
            } else {
                copy_tree_filtered(&sub, mods_dir, Path::new("scripts"), false, false, installed)?;
            }
            return Ok(!installed.is_empty());
        }
    }

    // Layout C: Archive root contains one or more `<mod>/main.lua` subfolders directly.
    if let Ok(rd) = fs::read_dir(src) {
        let mut mod_dirs = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() && find_child_file_ci(&p, "main.lua").is_some() {
                mod_dirs.push(p);
            }
        }
        if !mod_dirs.is_empty() {
            for d in mod_dirs {
                let dname = d
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&slug);
                let dst_rel = Path::new("scripts").join(dname);
                copy_tree_filtered(&d, mods_dir, &dst_rel, false, false, installed)?;
            }
            return Ok(!installed.is_empty());
        }
    }

    // Layout D: Flat `main.lua` or `*.lua` at archive root -> wrap in `mods\scripts\<slug>\`.
    if first_file_with_ext(src, "lua").is_some() {
        let dst_rel = Path::new("scripts").join(&slug);
        copy_tree_filtered(src, mods_dir, &dst_rel, true, false, installed)?;
        ensure_vicelua_main_entry(mods_dir, &dst_rel, installed)?;
        return Ok(!installed.is_empty());
    }

    Ok(false)
}

/// If a flat Lua script drop placed a single `foo.lua` into `mods\scripts\<slug>\` without
/// `main.lua`, rename it to `main.lua` so ViceLua loads it automatically.
fn ensure_vicelua_main_entry(
    mods_dir: &Path,
    dst_rel: &Path,
    installed: &mut Vec<String>,
) -> Result<(), String> {
    let dir = mods_dir.join(dst_rel);
    if find_child_file_ci(&dir, "main.lua").is_some() {
        return Ok(());
    }
    let lua_files: Vec<String> = fs::read_dir(&dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_file()
                && p.extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case("lua"))
            {
                p.file_name().and_then(|s| s.to_str()).map(str::to_owned)
            } else {
                None
            }
        })
        .collect();
    if lua_files.len() == 1 {
        let only = &lua_files[0];
        let from = dir.join(only);
        let to = dir.join("main.lua");
        fs::rename(&from, &to).map_err(|e| format!("Failed renaming {only} to main.lua: {e}"))?;
        let old_rel = dst_rel.join(only).to_string_lossy().replace('\\', "/");
        let new_rel = dst_rel.join("main.lua").to_string_lossy().replace('\\', "/");
        for item in installed.iter_mut() {
            if item.eq_ignore_ascii_case(&old_rel) {
                *item = new_rel.clone();
            }
        }
    }
    Ok(())
}

/// Applies smart mod-archive layout rules to install files from an extracted `stage_dir`
/// into `root_dir\mods\`.
pub fn install_stage_dir_to_mods(
    stage_dir: &Path,
    root_dir: &Path,
    is_runtime_install: bool,
    dependency_only: bool,
) -> Result<Vec<String>, String> {
    install_stage_dir_to_mods_with_hint(stage_dir, root_dir, is_runtime_install, dependency_only, None)
}

fn install_stage_dir_to_mods_with_hint(
    stage_dir: &Path,
    root_dir: &Path,
    is_runtime_install: bool,
    dependency_only: bool,
    slug_hint: Option<&str>,
) -> Result<Vec<String>, String> {
    validate_stage_safety(stage_dir, 0)?;
    let unwrapped = unwrap_single_root_dir(stage_dir);
    let src = resolve_manifest_payload_root(&unwrapped)?;
    let mods_dir = root_dir.join("mods");
    fs::create_dir_all(&mods_dir)
        .map_err(|e| format!("Cannot create mods\\ folder: {e}"))?;

    let mut installed = Vec::new();

    // Case 1: Official ViceHook archive (`bin/ViceHook.dll` [+ `bin/ViceMenu.asi`]).
    if let Some(bin_dir) = find_child_dir_ci(&src, "bin")
        && let Some(vh) = find_child_file_ci(&bin_dir, "ViceHook.dll")
    {
        copy_file_to_mods(&vh, &mods_dir, Path::new("ViceHook.dll"), true, &mut installed)?;
        if !dependency_only {
            if let Ok(rd) = fs::read_dir(&bin_dir) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && let Some(name) = p.file_name().and_then(|s| s.to_str())
                        && name.to_ascii_lowercase().ends_with(".asi")
                        && !matches!(
                            name.to_ascii_lowercase().as_str(),
                            "vicejs.asi" | "viceluau.asi" | "vicemodsdk.asi"
                        )
                    {
                        copy_file_to_mods(&p, &mods_dir, Path::new(name), is_runtime_install, &mut installed)?;
                    }
                }
            }
        }
        return Ok(installed);
    }

    // Case 2: Archive has a `mods/` folder (e.g. Kerosene, ScriptHookVI).
    if let Some(sub_mods) = find_child_dir_ci(&src, "mods") {
        // Also copy any root-level runtime DLL (e.g. ScriptHookVI.dll beside `mods/`).
        for rt in ["ViceHook.dll", "ScriptHookVI.dll"] {
            if let Some(rt_file) = find_child_file_ci(&src, rt) {
                copy_file_to_mods(&rt_file, &mods_dir, Path::new(rt), is_runtime_install, &mut installed)?;
            }
        }
        if !dependency_only {
            reject_if_all_vise_only(&sub_mods)?;
            copy_tree_filtered(&sub_mods, &mods_dir, Path::new(""), true, is_runtime_install, &mut installed)?;
        }
        if !installed.is_empty() {
            return Ok(installed);
        }
    }

    // Case 3: Dual-variant archive with a `ViceHook/` folder (e.g. SimpleCamera `ViceHook/` vs `VISE/`).
    if let Some(vh_dir) = find_child_dir_ci(&src, "ViceHook") {
        copy_tree_filtered(&vh_dir, &mods_dir, Path::new(""), true, is_runtime_install, &mut installed)?;
        if !installed.is_empty() {
            return Ok(installed);
        }
    }

    // Case 4: Archive puts `.asi` / `ScriptHookVI.dll` inside `bin/` and not at root.
    if !dir_has_mod_binary(&src)
        && let Some(bin_dir) = find_child_dir_ci(&src, "bin")
        && dir_has_mod_binary(&bin_dir)
    {
        reject_if_all_vise_only(&bin_dir)?;
        copy_tree_filtered(&bin_dir, &mods_dir, Path::new(""), true, is_runtime_install, &mut installed)?;
        if !installed.is_empty() {
            return Ok(installed);
        }
    }

    // Case 4b: Archive wraps `.asi` / `.dll` plugins inside `game/` (6mods layout), `asi/`
    // (ViceMod layout), `plugins/`, or `ScriptHookVI/`.
    if !dir_has_mod_binary(&src) {
        for sub_name in ["game", "asi", "plugins", "scripthookvi"] {
            if let Some(sub_dir) = find_child_dir_ci(&src, sub_name)
                && dir_has_mod_binary(&sub_dir)
            {
                reject_if_all_vise_only(&sub_dir)?;
                copy_tree_filtered(&sub_dir, &mods_dir, Path::new(""), true, is_runtime_install, &mut installed)?;
                if !installed.is_empty() {
                    return Ok(installed);
                }
            }
        }
    }

    // Case 4c: Generalized single-payload-subfolder locator (depth 1-2). Handles arbitrary author
    // wrapper folders like `PutInGameFolder/`, `x64/Release/`, `files/`, etc., so plugins never
    // land inside a dead `mods\<wrapper>\` subfolder.
    if !dir_has_mod_binary(&src)
        && let Some(payload_dir) = find_single_binary_payload_dir(&src)
    {
        reject_if_all_vise_only(&payload_dir)?;
        copy_tree_filtered(&payload_dir, &mods_dir, Path::new(""), true, is_runtime_install, &mut installed)?;
        if !installed.is_empty() {
            return Ok(installed);
        }
    }

    // Case 4d: Pure ViceLua `.lua` script package (`scripts/<mod>/main.lua`, `lua/<mod>/main.lua`,
    // `<mod>/main.lua`, or flat `*.lua`).
    if !dir_has_mod_binary(&src)
        && try_install_vicelua_stage(&src, &mods_dir, slug_hint, &mut installed)?
    {
        return Ok(installed);
    }

    // Case 5: Flat archive or folder containing `.asi`, non-proxy `.dll`, and companion folders.
    if !dir_has_mod_binary(&src) {
        return Err(
            "No installable .asi, .dll, .lua, or .luau mod files found (proxy DLLs like xinput1_4.dll / dxgi.dll and base-game .rpf patches are skipped automatically)."
                .to_owned(),
        );
    }
    reject_if_all_vise_only(&src)?;
    copy_tree_filtered(&src, &mods_dir, Path::new(""), true, is_runtime_install, &mut installed)?;

    if installed.is_empty() {
        return Err(
            "No installable .asi or mod files found (proxy DLLs like xinput1_4.dll / dxgi.dll are skipped automatically because Hurricane loads mods natively)."
                .to_owned(),
        );
    }
    Ok(installed)
}

/// Scans every newly installed `.asi` / `.dll` under `mods\` via PE32+ import tables and
/// combines with `declared_requires` (plus ViceLua `.lua` scripts) to find missing runtime DLLs.
fn collect_missing_deps(root_dir: &Path, installed_rel: &[String], declared_requires: &[String]) -> Vec<String> {
    let mods_dir = root_dir.join("mods");
    let mut needed: Vec<String> = Vec::new();
    let mut needs_vicelua = false;
    for dep in declared_requires {
        let low = dep.to_ascii_lowercase();
        if runtime_dll_for_dep(&low).is_some() && !needed.iter().any(|d| d == &low) {
            needed.push(low);
        }
    }
    for rel in installed_rel {
        let low = rel.to_ascii_lowercase();
        if low.ends_with(".asi") || low.ends_with(".dll") {
            let full = mods_dir.join(rel);
            for dep in required_runtime_deps(&full) {
                if !needed.iter().any(|d| d == &dep) {
                    needed.push(dep);
                }
            }
        } else if low.ends_with(".lua") {
            needs_vicelua = true;
            if !needed.iter().any(|d| d == "vicehook") {
                needed.push("vicehook".to_owned());
            }
        }
    }
    needed
        .into_iter()
        .filter(|dep| {
            if dep == "vicehook" && needs_vicelua {
                !mods_dir.join("ViceHook.dll").is_file() || !mods_dir.join("ViceLua.asi").is_file()
            } else {
                runtime_dll_for_dep(dep).is_some_and(|dll| !mods_dir.join(dll).is_file())
            }
        })
        .collect()
}

// ============================================================================
// Generic Batch-Installer Mod Packages (`Install.bat` / `Uninstall.bat`)
// ============================================================================

fn strip_trailing_version(mut s: &str) -> &str {
    loop {
        let Some(sep_idx) = s.rfind(['-', '_', ' ']) else {
            break;
        };
        if sep_idx == 0 {
            break;
        }
        let tail = &s[sep_idx + 1..];
        let is_v_tag = (tail.starts_with('v') || tail.starts_with('V'))
            && tail.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
            && tail[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.');
        let is_dotted_num = tail.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && tail.contains('.')
            && tail.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        if is_v_tag || is_dotted_num {
            s = &s[..sep_idx];
        } else {
            break;
        }
    }
    s
}

/// Produces a stable, filesystem-safe folder slug under `mod-installers\` so updates to
/// the same installer package overwrite in place rather than leaving duplicate folders.
pub fn installer_slug(raw_name: &str) -> String {
    let trimmed = raw_name.trim();
    let without_ext = [".zip", ".7z", ".rar", ".asi", ".dll", ".luau", ".lua"]
        .iter()
        .find_map(|ext| {
            (trimmed.len() > ext.len()
                && trimmed[trimmed.len() - ext.len()..].eq_ignore_ascii_case(ext))
            .then(|| &trimmed[..trimmed.len() - ext.len()])
        })
        .unwrap_or(trimmed);
    let base = strip_trailing_version(without_ext);
    let mut out = String::with_capacity(base.len().min(64));
    let mut prev_dash = false;
    for ch in base.chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' {
            if !out.is_empty() && !prev_dash {
                out.push('_');
                prev_dash = true;
            }
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let clean = out.trim_matches(['-', '_']).to_owned();
    if clean.is_empty() {
        "mod-installer".to_owned()
    } else {
        clean
    }
}

/// Detects a batch-installer mod package after unwrapping any single top-level wrapper folder.
/// Requires `Install.bat` (case-insensitive) alongside either a `setup\` folder or `Uninstall.bat`
/// so plain `.asi` release archives with a helper `install.bat` keep using direct `mods\` installs.
fn detect_installer_dir(dir: &Path) -> Option<(PathBuf, String)> {
    let root = unwrap_single_root_dir(dir);
    let install_bat = find_child_file_ci(&root, "Install.bat")?;
    let has_setup = find_child_dir_ci(&root, "setup").is_some();
    let has_uninstall = find_child_file_ci(&root, "Uninstall.bat").is_some();
    if !has_setup && !has_uninstall {
        return None;
    }
    let bat_name = install_bat
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Install.bat")
        .to_owned();
    Some((root, bat_name))
}

/// Rejects installer archives that try to bundle or overwrite protected game/launcher binaries.
fn validate_installer_safety(dir: &Path, depth: usize) -> Result<(), String> {
    if depth > 12 {
        return Ok(());
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            validate_installer_safety(&p, depth + 1)?;
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            let low = name.to_ascii_lowercase();
            if FORBIDDEN_FILENAMES.iter().any(|&f| f == low) {
                return Err(format!(
                    "Refusing installer archive containing protected executable ({name})."
                ));
            }
        }
    }
    Ok(())
}

fn is_same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Copies an installer package directory intact into `dst`, overwriting updated package files
/// while preserving any existing user backup/state directories inside `dst`.
fn copy_dir_all_intact(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("Cannot create {}: {e}", dst.display()))?;
    let rd = fs::read_dir(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if low == "__macosx" || low == ".git" {
            continue;
        }
        let target = dst.join(name);
        if p.is_dir() {
            copy_dir_all_intact(&p, &target)?;
        } else if p.is_file() {
            fs::copy(&p, &target).map_err(|e| format!("Failed copying {name}: {e}"))?;
        }
    }
    Ok(())
}

fn collect_missing_deps_in_tree_inner(dir: &Path, depth: usize, needed: &mut Vec<String>) {
    if depth > 5 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if p.is_dir() {
            if matches!(low.as_str(), "python" | "__macosx" | ".git" | "sdk" | "docs" | "doc") {
                continue;
            }
            collect_missing_deps_in_tree_inner(&p, depth + 1, needed);
        } else if p.is_file() && (low.ends_with(".asi") || low.ends_with(".dll")) {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if size == 0 || size > 32 * 1024 * 1024 {
                continue;
            }
            for dep in required_runtime_deps(&p) {
                if !needed.iter().any(|d| d == &dep) {
                    needed.push(dep);
                }
            }
        }
    }
}

fn collect_missing_deps_in_tree(
    root_dir: &Path,
    dir: &Path,
    declared_requires: &[String],
) -> Vec<String> {
    let mods_dir = root_dir.join("mods");
    let mut needed = Vec::new();
    for dep in declared_requires {
        let low = dep.to_ascii_lowercase();
        if runtime_dll_for_dep(&low).is_some() && !needed.iter().any(|d| d == &low) {
            needed.push(low);
        }
    }
    collect_missing_deps_in_tree_inner(dir, 0, &mut needed);
    needed
        .into_iter()
        .filter(|dep| runtime_dll_for_dep(dep).is_some_and(|dll| !mods_dir.join(dll).is_file()))
        .collect()
}

fn collect_package_mod_filenames(dir: &Path, depth: usize, out: &mut HashSet<String>) {
    if depth > 5 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if p.is_dir() {
            if matches!(
                low.as_str(),
                "python" | "tools" | "vicerpf" | "sdk" | "docs" | "doc" | "other-names" | "reshade" | "vise" | "__macosx" | ".git"
            ) {
                continue;
            }
            collect_package_mod_filenames(&p, depth + 1, out);
        } else if p.is_file() && (low.ends_with(".asi") || is_standalone_mod_dll(&low)) {
            out.insert(low);
        }
    }
}

/// Searches `<root>\mod-installers\<slug>\` for a preserved installer package containing
/// `Uninstall.bat` that ships a plugin file matching `mod_name` (case-insensitive).
/// Acts as a fallback when a mod was installed by `Install.bat` without a manifest entry.
pub fn find_installer_slug_for_mod(root_dir: &Path, mod_name: &str) -> Option<String> {
    let base = root_dir.join(INSTALLERS_DIR);
    let rd = fs::read_dir(&base).ok()?;
    let target = mod_name.to_ascii_lowercase();
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if find_child_file_ci(&dir, "Uninstall.bat").is_none() {
            continue;
        }
        let mut names = HashSet::new();
        collect_package_mod_filenames(&dir, 0, &mut names);
        if names.contains(&target)
            && let Some(slug) = dir.file_name().and_then(|s| s.to_str())
        {
            return Some(slug.to_owned());
        }
    }
    None
}

type ModFileSig = (String, u64, Option<SystemTime>);

fn snapshot_mods_dir(mods_dir: &Path) -> HashMap<String, ModFileSig> {
    let mut map = HashMap::new();
    let Ok(rd) = fs::read_dir(mods_dir) else {
        return map;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if !low.ends_with(".asi") && !is_standalone_mod_dll(&low) {
            continue;
        }
        let meta = entry.metadata().ok();
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = meta.and_then(|m| m.modified().ok());
        map.insert(low, (name.to_owned(), len, mtime));
    }
    map
}

fn run_batch_script_interactive(
    installer_dir: &Path,
    script_name: &str,
    root_dir: &Path,
) -> Result<i32, String> {
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.args(["/c", script_name])
        .current_dir(installer_dir)
        .env("HURRICANE_ROOT", root_dir)
        .env("HURRICANE_MODS_DIR", root_dir.join("mods"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        cmd.creation_flags(CREATE_NEW_CONSOLE);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("Failed launching {script_name}: {e}"))?;
    Ok(status.code().unwrap_or(1))
}

struct InstallerPackageMeta<'a> {
    display_name: &'a str,
    slug_source: &'a str,
    catalog_id: Option<&'a str>,
    version: &'a str,
    primary_hint: Option<&'a str>,
    declared_requires: &'a [String],
}

fn install_installer_package_with_runner<F, R>(
    root_dir: &Path,
    pkg_root: &Path,
    install_bat: &str,
    meta: InstallerPackageMeta<'_>,
    catalog: &[CatalogMod],
    visited: &mut HashSet<String>,
    on_progress: &mut F,
    mut runner: R,
) -> Result<ModInstallOutcome, String>
where
    F: FnMut(String),
    R: FnMut(&Path, &str, &Path) -> Result<i32, String>,
{
    validate_installer_safety(pkg_root, 0)?;

    let mods_dir = root_dir.join("mods");
    fs::create_dir_all(&mods_dir)
        .map_err(|e| format!("Cannot create mods\\ folder: {e}"))?;

    let slug = installer_slug(meta.slug_source);
    let installer_dir = root_dir.join(INSTALLERS_DIR).join(&slug);
    if !is_same_dir(pkg_root, &installer_dir) {
        on_progress(format!("Unpacking {} into {INSTALLERS_DIR}\\{slug}\\...", meta.display_name));
        copy_dir_all_intact(pkg_root, &installer_dir)?;
    }

    // 1. Pre-install missing PE32+ runtime deps (e.g. ViceHook.dll) before Install.bat runs.
    let mut installed_deps = Vec::new();
    let mut missing_deps = Vec::new();
    let pre_needed = collect_missing_deps_in_tree(root_dir, &installer_dir, meta.declared_requires);
    for dep in pre_needed {
        on_progress(format!(
            "Detected missing {} — auto-installing before running installer...",
            runtime_label(&dep)
        ));
        match install_catalog_mod_inner(root_dir, catalog, &dep, true, visited, on_progress) {
            Ok(_) => installed_deps.push(runtime_label(&dep).to_owned()),
            Err(_) => missing_deps.push(dep),
        }
    }

    // 2. Snapshot mods\ and run Install.bat interactively in its own console window.
    let prior_files: HashSet<String> = load_manifest(root_dir)
        .into_iter()
        .filter(|r| {
            r.installer_dir
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&slug))
        })
        .flat_map(|r| r.files.into_iter())
        .map(|f| {
            Path::new(&f)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&f)
                .to_ascii_lowercase()
        })
        .collect();
    let mut pkg_mod_names = HashSet::new();
    collect_package_mod_filenames(&installer_dir, 0, &mut pkg_mod_names);

    let before = snapshot_mods_dir(&mods_dir);
    on_progress(format!(
        "Running {} installer — follow the console window...",
        meta.display_name
    ));
    let exit_code = runner(&installer_dir, install_bat, root_dir)?;
    let after = snapshot_mods_dir(&mods_dir);

    let mut installed_files = Vec::new();
    for (low, (orig_name, len, mtime)) in &after {
        let changed_or_new = match before.get(low) {
            None => true,
            Some((_, prev_len, prev_mtime)) => prev_len != len || prev_mtime != mtime,
        };
        let belongs_to_pkg =
            exit_code == 0 && (pkg_mod_names.contains(low) || prior_files.contains(low));
        if changed_or_new || belongs_to_pkg {
            installed_files.push(orig_name.clone());
        }
    }
    installed_files.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));

    // 3. Re-check PE imports on newly installed files (in case Install.bat extracted/built an .asi).
    let post_needed = collect_missing_deps(root_dir, &installed_files, &[]);
    for dep in post_needed {
        on_progress(format!(
            "Detected missing {} — auto-installing...",
            runtime_label(&dep)
        ));
        match install_catalog_mod_inner(root_dir, catalog, &dep, true, visited, on_progress) {
            Ok(_) => {
                let lbl = runtime_label(&dep).to_owned();
                if !installed_deps.iter().any(|d| d == &lbl) {
                    installed_deps.push(lbl);
                }
            }
            Err(_) => {
                if !missing_deps.iter().any(|m| m.eq_ignore_ascii_case(&dep)) {
                    missing_deps.push(dep);
                }
            }
        }
    }

    if installed_files.is_empty() {
        if exit_code != 0 {
            return Err(format!(
                "{} installer exited with code {exit_code} before installing files into mods\\ (package kept in {INSTALLERS_DIR}\\{slug}\\)",
                meta.display_name
            ));
        }
        return Ok(ModInstallOutcome {
            message: format!(
                "Finished {} installer — no new .asi/.dll detected in mods\\ (kept in {INSTALLERS_DIR}\\{slug}\\ for Uninstall.bat)",
                meta.display_name
            ),
        });
    }

    let primary = pick_primary_file(&installed_files, meta.primary_hint);
    let rec_name = if meta.catalog_id.is_some() {
        meta.display_name.to_owned()
    } else {
        Path::new(&primary)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(meta.display_name)
            .to_owned()
    };
    let rec = InstalledModRecord {
        id: meta
            .catalog_id
            .map(|s| s.to_owned())
            .unwrap_or_else(|| slug.clone()),
        name: rec_name,
        version: meta.version.to_owned(),
        primary_file: primary.clone(),
        catalog_id: meta.catalog_id.map(|s| s.to_owned()),
        files: installed_files.clone(),
        installer_dir: Some(slug.clone()),
    };
    upsert_manifest_record(root_dir, rec);

    let has_uninstall = find_child_file_ci(&installer_dir, "Uninstall.bat").is_some();
    let dep_note = if !installed_deps.is_empty() {
        format!(" · auto-installed {}", installed_deps.join(", "))
    } else if !missing_deps.is_empty() {
        format!(
            " · missing {} (click Fix Missing Deps)",
            missing_deps
                .iter()
                .map(|d| runtime_label(d))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        String::new()
    };
    let uninstall_note = if has_uninstall {
        " · Remove runs Uninstall.bat"
    } else {
        ""
    };
    let exit_note = if exit_code != 0 {
        format!(" (installer exited {exit_code})")
    } else {
        String::new()
    };
    Ok(ModInstallOutcome {
        message: format!(
            "Installed {primary} ({} file(s)){dep_note}{uninstall_note}{exit_note}",
            installed_files.len()
        ),
    })
}

/// Installs a mod from the verified catalog (SHA-256 checked), automatically resolving
/// and installing any missing declared or PE-imported runtime dependencies.
pub fn install_catalog_mod<F: FnMut(String)>(
    root_dir: &Path,
    catalog: &[CatalogMod],
    mod_id: &str,
    dependency_only: bool,
    mut on_progress: F,
) -> Result<ModInstallOutcome, String> {
    let mut visited = HashSet::new();
    install_catalog_mod_inner(root_dir, catalog, mod_id, dependency_only, &mut visited, &mut on_progress)
}

fn install_catalog_mod_inner<F: FnMut(String)>(
    root_dir: &Path,
    catalog: &[CatalogMod],
    mod_id: &str,
    dependency_only: bool,
    visited: &mut HashSet<String>,
    on_progress: &mut F,
) -> Result<ModInstallOutcome, String> {
    let key = mod_id.to_ascii_lowercase();
    if !visited.insert(key.clone()) {
        return Err(format!("Cyclic mod dependency detected for {mod_id}"));
    }
    let item = catalog
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(mod_id))
        .ok_or_else(|| format!("Mod '{mod_id}' was not found in the verified catalog"))?;

    if item.sha256.len() != 64 || !item.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("Catalog entry '{}' has an invalid SHA-256 checksum", item.name));
    }

    // 1. Install missing declared runtime dependencies first (dependency_only = true).
    let mods_dir = root_dir.join("mods");
    let mut installed_deps = Vec::new();
    let mut missing_deps = Vec::new();
    for req in &item.requires {
        let already_present = if req.eq_ignore_ascii_case("vise") {
            is_vise_installed(root_dir)
        } else {
            runtime_dll_for_dep(req).is_some_and(|dll| mods_dir.join(dll).is_file())
        };
        if !already_present {
            on_progress(format!("Installing required dependency {}...", runtime_label(req)));
            match install_catalog_mod_inner(root_dir, catalog, req, true, visited, on_progress) {
                Ok(_) => installed_deps.push(runtime_label(req).to_owned()),
                Err(_) => missing_deps.push(req.clone()),
            }
        }
    }

    // 2. Download archive to temp dir and verify SHA-256 byte-for-byte.
    let tmp_dir = std::env::temp_dir().join(format!(
        "hurricane-mod-{}-{}",
        std::process::id(),
        item.id
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("Cannot create temporary staging folder: {e}"))?;

    let zip_path = tmp_dir.join("package.zip");
    let stage_dir = tmp_dir.join("stage");
    let item_name = item.name.clone();

    let result = (|| -> Result<ModInstallOutcome, String> {
        on_progress(format!("Downloading {item_name} ({})...", item.version));
        http_download_file(&item.download_url, &zip_path, 0, |got, total| {
            if total > 0 {
                let pct = ((got * 100) / total).min(100);
                on_progress(format!("Downloading {item_name}... {pct}%"));
            } else {
                let kb = got / 1024;
                on_progress(format!("Downloading {item_name}... {kb} KB"));
            }
        })?;

        on_progress(format!("Verifying SHA-256 for {item_name}..."));
        let actual_sha = sha256_file_hex(&zip_path)?;
        if !actual_sha.eq_ignore_ascii_case(&item.sha256) {
            return Err(format!(
                "SHA-256 verification failed for {item_name} — archive rejected for your safety"
            ));
        }

        on_progress(format!("Extracting {item_name}..."));
        zipio::extract_zip_to_dir(&zip_path, &stage_dir)?;
        if item.id.eq_ignore_ascii_case("vise") || detect_vise_bundle_dir(&stage_dir).is_some() {
            let (ver, count, mnk_paused) = install_vise_bundle_dir(&stage_dir, root_dir)?;
            let mnk_note = if mnk_paused {
                " · vise-mnk.asi paused for TrueKeys"
            } else {
                ""
            };
            return Ok(ModInstallOutcome {
                message: format!(
                    "Installed VISE Loader ({ver}) into bin\\ — {count} file(s){mnk_note}"
                ),
            });
        }
        if !dependency_only
            && let Some((pkg_root, install_bat)) = detect_installer_dir(&stage_dir)
        {
            let mut outcome = install_installer_package_with_runner(
                root_dir,
                &pkg_root,
                &install_bat,
                InstallerPackageMeta {
                    display_name: &item.name,
                    slug_source: &item.id,
                    catalog_id: Some(&item.id),
                    version: &item.version,
                    primary_hint: (!item.primary_file.is_empty()).then_some(item.primary_file.as_str()),
                    declared_requires: &item.requires,
                },
                catalog,
                visited,
                on_progress,
                run_batch_script_interactive,
            )?;
            if !installed_deps.is_empty() && !outcome.message.contains("auto-installed") {
                outcome
                    .message
                    .push_str(&format!(" · auto-installed {}", installed_deps.join(", ")));
            }
            return Ok(outcome);
        }
        let files = install_stage_dir_to_mods(&stage_dir, root_dir, item.is_runtime, dependency_only)?;

        // 3. Verify PE imports on newly installed files for any undeclared runtime deps.
        let extra_missing = collect_missing_deps(root_dir, &files, &[]);
        for dep in extra_missing {
            on_progress(format!("Auto-installing detected dependency {}...", runtime_label(&dep)));
            match install_catalog_mod_inner(root_dir, catalog, &dep, true, visited, on_progress) {
                Ok(_) => installed_deps.push(runtime_label(&dep).to_owned()),
                Err(_) => {
                    if !missing_deps.iter().any(|m| m.eq_ignore_ascii_case(&dep)) {
                        missing_deps.push(dep);
                    }
                }
            }
        }

        // 4. Record in mods-manifest.json for clean uninstall.
        let primary = pick_primary_file(&files, Some(&item.primary_file));
        let rec = InstalledModRecord {
            id: item.id.clone(),
            name: item.name.clone(),
            version: item.version.clone(),
            primary_file: primary,
            catalog_id: Some(item.id.clone()),
            files: files.clone(),
            installer_dir: None,
        };
        upsert_manifest_record(root_dir, rec);

        let dep_note = if !installed_deps.is_empty() {
            format!(" · auto-installed {}", installed_deps.join(", "))
        } else if !missing_deps.is_empty() {
            format!(
                " · missing {}",
                missing_deps
                    .iter()
                    .map(|d| runtime_label(d))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else {
            String::new()
        };
        Ok(ModInstallOutcome {
            message: format!("Installed {} ({}) — {} file(s){dep_note}", item.name, item.version, files.len()),
        })
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

/// Installs a local mod from a dropped or picked `.zip`, `.asi`, `.dll`, or folder,
/// then inspects PE32+ imports to auto-install missing `ViceHook.dll` / `ScriptHookVI.dll`.
/// Archives or folders packaged with `Install.bat` (+ `setup\` or `Uninstall.bat`) are unpacked
/// intact under `mod-installers\<slug>\` and run interactively so `Uninstall.bat` stays preserved.
pub fn install_local_mod<F: FnMut(String)>(
    root_dir: &Path,
    picked: &Path,
    catalog: &[CatalogMod],
    on_progress: F,
) -> Result<ModInstallOutcome, String> {
    install_local_mod_with_runner(
        root_dir,
        picked,
        catalog,
        on_progress,
        run_batch_script_interactive,
    )
}

fn install_local_mod_with_runner<F, R>(
    root_dir: &Path,
    picked: &Path,
    catalog: &[CatalogMod],
    mut on_progress: F,
    runner: R,
) -> Result<ModInstallOutcome, String>
where
    F: FnMut(String),
    R: FnMut(&Path, &str, &Path) -> Result<i32, String>,
{
    let mods_dir = root_dir.join("mods");
    fs::create_dir_all(&mods_dir)
        .map_err(|e| format!("Cannot create mods\\ folder: {e}"))?;

    let display_name = picked
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("mod")
        .to_owned();
    let mut installed = Vec::new();
    let mut is_runtime_install = false;

    let ensure_vise_runtime = |on_progress: &mut F| -> String {
        if is_vise_installed(root_dir) {
            return if is_vise_enabled(root_dir) {
                String::new()
            } else {
                " · VISE is paused (click VISE: OFF to enable)".to_owned()
            };
        }
        on_progress("Detected VISE mod — auto-installing VISE Loader into bin\\...".to_owned());
        let mut visited = HashSet::new();
        match install_catalog_mod_inner(root_dir, catalog, "vise", true, &mut visited, on_progress) {
            Ok(_) => " · auto-installed VISE Loader".to_owned(),
            Err(_) => " · offline/missing VISE Loader (click Install VISE when online)".to_owned(),
        }
    };

    let format_vise_outcome = |res: ViseStageInstall, on_progress: &mut F| -> ModInstallOutcome {
        match res {
            ViseStageInstall::Bundle {
                version,
                files,
                mnk_paused_for_truekeys,
            } => {
                let mnk_note = if mnk_paused_for_truekeys {
                    " · vise-mnk.asi paused for TrueKeys"
                } else {
                    ""
                };
                ModInstallOutcome {
                    message: format!(
                        "Installed VISE Loader ({version}) into bin\\ ({files} file(s)){mnk_note}"
                    ),
                }
            }
            ViseStageInstall::Package { id, name, files } => {
                let rt_note = ensure_vise_runtime(on_progress);
                ModInstallOutcome {
                    message: format!(
                        "Installed VISE package {name} -> bin\\packages\\{id}\\ ({files} file(s)){rt_note}"
                    ),
                }
            }
            ViseStageInstall::Content {
                primary,
                dest_label,
                files,
                tracked,
            } => {
                if !tracked.is_empty() {
                    let nice = prettify_mod_name(&display_name);
                    let id = format!("vise-{}", installer_slug(&display_name));
                    upsert_manifest_record(
                        root_dir,
                        InstalledModRecord {
                            id,
                            name: nice.clone(),
                            version: "local".to_owned(),
                            primary_file: primary.clone(),
                            catalog_id: None,
                            files: tracked,
                            installer_dir: None,
                        },
                    );
                }
                let rt_note = ensure_vise_runtime(on_progress);
                ModInstallOutcome {
                    message: format!(
                        "Installed VISE mod {} -> {dest_label} ({files} file(s)){rt_note}",
                        prettify_mod_name(&display_name)
                    ),
                }
            }
        }
    };

    if picked.is_dir() {
        if let Some((pkg_root, install_bat)) = detect_installer_dir(picked) {
            let mut visited = HashSet::new();
            return install_installer_package_with_runner(
                root_dir,
                &pkg_root,
                &install_bat,
                InstallerPackageMeta {
                    display_name: &display_name,
                    slug_source: &display_name,
                    catalog_id: None,
                    version: "installer",
                    primary_hint: None,
                    declared_requires: &[],
                },
                catalog,
                &mut visited,
                &mut on_progress,
                runner,
            );
        }
        on_progress(format!("Installing folder {display_name}..."));
        if let Some(vise_res) = try_install_vise_stage(picked, root_dir)? {
            return Ok(format_vise_outcome(vise_res, &mut on_progress));
        }
        installed = install_stage_dir_to_mods_with_hint(picked, root_dir, false, false, Some(&display_name))?;
    } else if picked.is_file() {
        let low = display_name.to_ascii_lowercase();
        if low.ends_with(".rpf") {
            return Err(
                "Hurricane's mod installer does not install .rpf archives — game\\ files are kept untouched."
                    .to_owned(),
            );
        }
        if is_blocked_proxy_dll(&display_name) {
            return Err(format!(
                "Skipped {display_name}: proxy DLLs are blocked in mods\\. For VISE Loader, click Install VISE or drop the VISE-Runner-Bundle .zip."
            ));
        }
        if zipio::is_supported_archive(picked) {
            static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp_dir = std::env::temp_dir().join(format!(
                "hurricane-local-mod-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&tmp_dir);
            fs::create_dir_all(&tmp_dir)
                .map_err(|e| format!("Cannot create temp folder: {e}"))?;
            on_progress(format!("Extracting {display_name}..."));
            let extract_res = zipio::extract_archive_to_dir(picked, &tmp_dir);
            if let Err(e) = extract_res {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(e);
            }
            if let Some((pkg_root, install_bat)) = detect_installer_dir(&tmp_dir) {
                let mut visited = HashSet::new();
                let res = install_installer_package_with_runner(
                    root_dir,
                    &pkg_root,
                    &install_bat,
                    InstallerPackageMeta {
                        display_name: &display_name,
                        slug_source: &display_name,
                        catalog_id: None,
                        version: "installer",
                        primary_hint: None,
                        declared_requires: &[],
                    },
                    catalog,
                    &mut visited,
                    &mut on_progress,
                    runner,
                );
                let _ = fs::remove_dir_all(&tmp_dir);
                return res;
            }
            match try_install_vise_stage(&tmp_dir, root_dir) {
                Ok(Some(vise_res)) => {
                    let _ = fs::remove_dir_all(&tmp_dir);
                    return Ok(format_vise_outcome(vise_res, &mut on_progress));
                }
                Err(e) => {
                    let _ = fs::remove_dir_all(&tmp_dir);
                    return Err(e);
                }
                Ok(None) => {}
            }
            let res = install_stage_dir_to_mods_with_hint(&tmp_dir, root_dir, false, false, Some(&display_name));
            let _ = fs::remove_dir_all(&tmp_dir);
            installed = res?;
        } else if low.ends_with(".luau") {
            let scripts_dir = root_dir.join("bin").join("scripts");
            fs::create_dir_all(&scripts_dir)
                .map_err(|e| format!("Cannot create bin\\scripts\\: {e}"))?;
            on_progress(format!("Copying {display_name} into bin\\scripts\\..."));
            fs::copy(picked, scripts_dir.join(&display_name))
                .map_err(|e| format!("Failed copying {display_name}: {e}"))?;
            let dis = scripts_dir.join(".disabled").join(&display_name);
            if dis.is_file() {
                let _ = fs::remove_file(dis);
            }
            let rt_note = ensure_vise_runtime(&mut on_progress);
            return Ok(ModInstallOutcome {
                message: format!("Installed VISE script {display_name} -> bin\\scripts\\{rt_note}"),
            });
        } else if low.ends_with(".lua") {
            let slug = installer_slug(&display_name);
            let rel = Path::new("scripts").join(&slug).join("main.lua");
            on_progress(format!("Installing ViceLua script {display_name} -> mods\\scripts\\{slug}\\main.lua..."));
            copy_file_to_mods(picked, &mods_dir, &rel, false, &mut installed)?;
            let dis = mods_dir.join("scripts").join(&slug).join("main.lua.disabled");
            if dis.is_file() {
                let _ = fs::remove_file(dis);
            }
        } else if low.ends_with(".asi") || low.ends_with(".dll") {
            if is_vise_only_plugin(picked) {
                let plugins_dir = root_dir.join("bin").join("plugins");
                fs::create_dir_all(&plugins_dir)
                    .map_err(|e| format!("Cannot create bin\\plugins\\: {e}"))?;
                on_progress(format!("Copying VISE plugin {display_name} into bin\\plugins\\..."));
                fs::copy(picked, plugins_dir.join(&display_name))
                    .map_err(|e| format!("Failed copying {display_name}: {e}"))?;
                let dis = plugins_dir.join(".disabled").join(&display_name);
                if dis.is_file() {
                    let _ = fs::remove_file(dis);
                }
                cleanup_stale_vise_copy_in_mods(root_dir, &display_name);
                let nice = prettify_mod_name(&display_name);
                upsert_manifest_record(
                    root_dir,
                    InstalledModRecord {
                        id: format!("vise-{}", installer_slug(&display_name)),
                        name: nice.clone(),
                        version: "local".to_owned(),
                        primary_file: display_name.clone(),
                        catalog_id: None,
                        files: vec![format!("vise:plugins/{display_name}")],
                        installer_dir: None,
                    },
                );
                let rt_note = ensure_vise_runtime(&mut on_progress);
                return Ok(ModInstallOutcome {
                    message: format!("Installed VISE plugin {nice} -> bin\\plugins\\{rt_note}"),
                });
            }
            is_runtime_install = is_runtime_dll_name(&display_name);
            on_progress(format!("Copying {display_name} into mods\\..."));
            copy_file_to_mods(
                picked,
                &mods_dir,
                Path::new(&display_name),
                is_runtime_install,
                &mut installed,
            )?;
        } else {
            return Err(format!(
                "Unsupported mod file '{display_name}' — pick or drop a .zip, .7z, .rar, .asi, .dll, .lua, .luau, or mod folder."
            ));
        }
    } else {
        return Err("Selected mod path does not exist".to_owned());
    }

    // Scan installed binaries' PE32+ import tables (and ViceLua `.lua` scripts) for missing runtimes
    // and auto-install them.
    let mut installed_deps = Vec::new();
    let mut missing_deps = Vec::new();
    let needs_vicelua_bundle = installed.iter().any(|f| f.to_ascii_lowercase().ends_with(".lua"));
    let needed = collect_missing_deps(root_dir, &installed, &[]);
    for dep in needed {
        on_progress(format!("Detected missing {} — auto-installing...", runtime_label(&dep)));
        let mut visited = HashSet::new();
        let dep_only = !(dep == "vicehook" && needs_vicelua_bundle);
        match install_catalog_mod_inner(root_dir, catalog, &dep, dep_only, &mut visited, &mut on_progress) {
            Ok(_) => installed_deps.push(runtime_label(&dep).to_owned()),
            Err(_) => missing_deps.push(dep),
        }
    }

    let primary = pick_primary_file(&installed, None);
    let nice_name = prettify_mod_name(&display_name);
    let id = installer_slug(&display_name);
    let rec = InstalledModRecord {
        id,
        name: nice_name.clone(),
        version: "local".to_owned(),
        primary_file: primary.clone(),
        catalog_id: None,
        files: installed.clone(),
        installer_dir: None,
    };
    if !is_runtime_install || !installed.is_empty() {
        upsert_manifest_record(root_dir, rec);
    }

    let dep_note = if !installed_deps.is_empty() {
        format!(" · auto-installed {}", installed_deps.join(", "))
    } else if !missing_deps.is_empty() {
        format!(
            " · offline/missing {} (click FIX DEPS when online)",
            missing_deps
                .iter()
                .map(|d| runtime_label(d))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        String::new()
    };
    Ok(ModInstallOutcome {
        message: format!("Installed {primary} ({} file(s)){dep_note}", installed.len()),
    })
}

/// Installs all missing runtime dependencies (e.g. `["vicehook", "scripthookvi"]`) in one click.
pub fn install_missing_deps<F: FnMut(String)>(
    root_dir: &Path,
    catalog: &[CatalogMod],
    missing_ids: &[String],
    mut on_progress: F,
) -> Result<String, String> {
    let mut installed = Vec::new();
    let mut failed = Vec::new();
    let mut unique = Vec::new();
    for id in missing_ids {
        let low = id.to_ascii_lowercase();
        if !unique.iter().any(|u| u == &low) {
            unique.push(low);
        }
    }
    for id in unique {
        let mut visited = HashSet::new();
        match install_catalog_mod_inner(root_dir, catalog, &id, true, &mut visited, &mut on_progress) {
            Ok(_) => installed.push(runtime_label(&id).to_owned()),
            Err(e) => failed.push(format!("{}: {e}", runtime_label(&id))),
        }
    }
    if !failed.is_empty() && installed.is_empty() {
        return Err(failed.join(" · "));
    }
    if installed.is_empty() {
        return Ok("All mod dependencies are already installed".to_owned());
    }
    if failed.is_empty() {
        Ok(format!("Installed missing runtime(s): {}", installed.join(", ")))
    } else {
        Ok(format!(
            "Installed {} (failed: {})",
            installed.join(", "),
            failed.join("; ")
        ))
    }
}

/// Cleanly uninstalls a mod by its filename (e.g. `Kerosene.asi`), removing all files
/// tracked in `mods-manifest.json` while never removing shared runtime DLLs (`ViceHook.dll`,
/// `ScriptHookVI.dll`) if another mod still depends on them.
/// When the mod was installed from a batch installer package (`Install.bat` / `Uninstall.bat`),
/// invokes its preserved `Uninstall.bat` interactively instead of blindly deleting `.asi` files.
pub fn uninstall_mod(root_dir: &Path, mod_name: &str) -> Result<String, String> {
    uninstall_mod_with_progress(root_dir, mod_name, |_| {})
}

/// Same as [`uninstall_mod`], reporting live progress updates while an interactive
/// `Uninstall.bat` runs on a background thread.
pub fn uninstall_mod_with_progress<F: FnMut(String)>(
    root_dir: &Path,
    mod_name: &str,
    on_progress: F,
) -> Result<String, String> {
    uninstall_mod_with_progress_and_runner(
        root_dir,
        mod_name,
        on_progress,
        run_batch_script_interactive,
    )
}

fn uninstall_mod_with_progress_and_runner<F, R>(
    root_dir: &Path,
    mod_name: &str,
    mut on_progress: F,
    mut runner: R,
) -> Result<String, String>
where
    F: FnMut(String),
    R: FnMut(&Path, &str, &Path) -> Result<i32, String>,
{
    let mods_dir = root_dir.join("mods");
    let mut records = load_manifest(root_dir);
    let mut removed_count = 0usize;

    let rec_idx = records.iter().position(|r| {
        r.primary_file.eq_ignore_ascii_case(mod_name)
            || r.files.iter().any(|f| {
                f.eq_ignore_ascii_case(mod_name)
                    || Path::new(f)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case(mod_name))
            })
    });

    let installer_match: Option<(Option<usize>, String, String, Vec<String>)> =
        if let Some(idx) = rec_idx
            && let Some(slug) = records[idx].installer_dir.clone()
        {
            Some((
                Some(idx),
                slug,
                records[idx].name.clone(),
                records[idx].files.clone(),
            ))
        } else {
            find_installer_slug_for_mod(root_dir, mod_name).map(|slug| {
                let mut pkg_names = HashSet::new();
                collect_package_mod_filenames(&root_dir.join(INSTALLERS_DIR).join(&slug), 0, &mut pkg_names);
                let mut files: Vec<String> = pkg_names.into_iter().collect();
                files.sort();
                let name = Path::new(mod_name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(mod_name)
                    .to_owned();
                (rec_idx, slug, name, files)
            })
        };

    if let Some((matched_idx, slug, rec_name, rec_files)) = installer_match {
        let installer_dir = root_dir.join(INSTALLERS_DIR).join(&slug);
        let Some(uninstall_bat) = find_child_file_ci(&installer_dir, "Uninstall.bat") else {
            return Err(format!(
                "{rec_name} was installed by an installer package, but {INSTALLERS_DIR}\\{slug}\\Uninstall.bat is missing — re-drop the mod archive to restore it before removing."
            ));
        };
        let uninst_name = uninstall_bat
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Uninstall.bat")
            .to_owned();

        // Collect all non-runtime relative paths owned by this installer package.
        let mut owned_files: Vec<String> = rec_files
            .iter()
            .filter(|rel| {
                let base = Path::new(rel)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                !is_runtime_dll_name(base)
            })
            .cloned()
            .collect();
        if !owned_files.iter().any(|f| f.eq_ignore_ascii_case(mod_name))
            && !is_runtime_dll_name(mod_name)
        {
            owned_files.push(mod_name.to_owned());
        }

        // If any tracked file was toggled off (`.disabled`), temporarily restore its active name
        // so `Uninstall.bat` finds and removes the exact file it installed.
        let mut temporarily_reenabled: Vec<(PathBuf, PathBuf)> = Vec::new();
        for rel in &owned_files {
            let active = mods_dir.join(rel);
            let disabled = mods_dir.join(format!("{rel}.disabled"));
            if !active.is_file() && disabled.is_file() && fs::rename(&disabled, &active).is_ok() {
                temporarily_reenabled.push((active, disabled));
            }
        }

        on_progress(format!(
            "Running {rec_name} uninstaller — follow the console window..."
        ));
        let exit_code = match runner(&installer_dir, &uninst_name, root_dir) {
            Ok(code) => code,
            Err(e) => {
                for (active, disabled) in &temporarily_reenabled {
                    if active.is_file() && !disabled.exists() {
                        let _ = fs::rename(active, disabled);
                    }
                }
                return Err(e);
            }
        };

        let still_present = owned_files.iter().any(|rel| {
            mods_dir.join(rel).is_file() || mods_dir.join(format!("{rel}.disabled")).is_file()
        });
        if still_present {
            for (active, disabled) in &temporarily_reenabled {
                if active.is_file() && !disabled.exists() {
                    let _ = fs::rename(active, disabled);
                }
            }
            return Err(format!(
                "{rec_name} is still present in mods\\ after {uninst_name} (exit code {exit_code}) — cancelled or incomplete; nothing was force-deleted."
            ));
        }

        if let Some(idx) = matched_idx {
            records.remove(idx);
            let _ = save_manifest(root_dir, &records);
        }
        if exit_code == 0 {
            let _ = fs::remove_dir_all(&installer_dir);
            let _ = fs::remove_dir(root_dir.join(INSTALLERS_DIR));
            return Ok(format!("Uninstalled {rec_name} via {uninst_name}"));
        }
        return Ok(format!(
            "Removed {rec_name} ({uninst_name} exited with code {exit_code})"
        ));
    }

    if let Some(idx) = rec_idx {
        let rec = records.remove(idx);
        let mut parent_dirs = Vec::new();
        for rel in &rec.files {
            // Never delete a shared runtime DLL from a non-runtime mod record.
            let base = Path::new(rel)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if is_runtime_dll_name(base) && !mod_name.eq_ignore_ascii_case(base) {
                continue;
            }
            let p = mods_dir.join(rel);
            if p.is_file() && fs::remove_file(&p).is_ok() {
                removed_count += 1;
                if let Some(parent) = p.parent() {
                    parent_dirs.push(parent.to_path_buf());
                }
            }
            let dis = mods_dir.join(format!("{rel}.disabled"));
            if dis.is_file() && fs::remove_file(&dis).is_ok() {
                removed_count += 1;
            }
        }
        // Clean up any now-empty subfolders under mods\ (deepest first).
        parent_dirs.sort_by(|a, b| b.as_os_str().len().cmp(&a.as_os_str().len()));
        for dir in parent_dirs {
            prune_empty_parents(&dir, &mods_dir);
        }
        let _ = save_manifest(root_dir, &records);
    }

    // Also remove the direct `.asi` / `.asi.disabled` file in case the mod was installed manually.
    for candidate in [mods_dir.join(mod_name), mods_dir.join(format!("{mod_name}.disabled"))] {
        if candidate.is_file() {
            fs::remove_file(&candidate)
                .map_err(|e| format!("Failed removing {mod_name}: {e}"))?;
            removed_count += 1;
        }
    }

    if removed_count == 0 {
        return Err(format!("Could not find {mod_name} in mods\\"));
    }
    Ok(format!("Removed {mod_name} ({removed_count} file(s) deleted)"))
}

fn prune_empty_parents(start: &Path, stop_at: &Path) {
    let mut cur = start.to_path_buf();
    while cur != stop_at && cur.starts_with(stop_at) {
        let is_empty = fs::read_dir(&cur)
            .map(|mut rd| rd.next().is_none())
            .unwrap_or(false);
        if !is_empty {
            break;
        }
        if fs::remove_dir(&cur).is_err() {
            break;
        }
        let Some(parent) = cur.parent() else { break };
        cur = parent.to_path_buf();
    }
}

fn pick_primary_file(files: &[String], hint: Option<&str>) -> String {
    if let Some(h) = hint
        && !h.is_empty()
        && let Some(found) = files.iter().find(|f| {
            Path::new(f)
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(h))
        })
    {
        return Path::new(found)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(h)
            .to_owned();
    }
    if let Some(asi) = files.iter().find(|f| f.to_ascii_lowercase().ends_with(".asi")) {
        return Path::new(asi)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(asi)
            .to_owned();
    }
    if let Some(dll) = files.iter().find(|f| f.to_ascii_lowercase().ends_with(".dll")) {
        return Path::new(dll)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(dll)
            .to_owned();
    }
    if let Some(lua) = files.iter().find(|f| f.to_ascii_lowercase().ends_with(".lua")) {
        let parts: Vec<&str> = lua.split('/').collect();
        if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("scripts") {
            return parts[1].to_owned();
        }
        return Path::new(lua)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(lua)
            .to_owned();
    }
    files.first().cloned().unwrap_or_else(|| "mod".to_owned())
}

// ============================================================================
// Pure-Rust JSON Persistence (`mods-manifest.json` & `mods-catalog.json`)
// ============================================================================

pub fn load_manifest(root_dir: &Path) -> Vec<InstalledModRecord> {
    let path = root_dir.join("mods").join(MANIFEST_FILE);
    let Ok(text) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    parse_manifest_json(&text)
}

pub fn save_manifest(root_dir: &Path, records: &[InstalledModRecord]) -> Result<(), String> {
    let mods_dir = root_dir.join("mods");
    fs::create_dir_all(&mods_dir)
        .map_err(|e| format!("Cannot create mods\\ folder: {e}"))?;
    let json = serialize_manifest_json(records);
    fs::write(mods_dir.join(MANIFEST_FILE), json)
        .map_err(|e| format!("Failed saving {MANIFEST_FILE}: {e}"))
}

fn upsert_manifest_record(root_dir: &Path, rec: InstalledModRecord) {
    let mut records = load_manifest(root_dir);
    records.retain(|r| {
        let same_installer = rec.installer_dir.as_deref().is_some_and(|slug| {
            r.installer_dir
                .as_deref()
                .is_some_and(|existing| existing.eq_ignore_ascii_case(slug))
        });
        !same_installer
            && !r.id.eq_ignore_ascii_case(&rec.id)
            && !r.primary_file.eq_ignore_ascii_case(&rec.primary_file)
    });
    records.push(rec);
    let _ = save_manifest(root_dir, &records);
}

fn escape_json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn serialize_manifest_json(records: &[InstalledModRecord]) -> String {
    let mut out = String::from("{\n  \"mods\": [\n");
    for (idx, r) in records.iter().enumerate() {
        out.push_str("    {\n");
        out.push_str(&format!("      \"id\": \"{}\",\n", escape_json_str(&r.id)));
        out.push_str(&format!("      \"name\": \"{}\",\n", escape_json_str(&r.name)));
        out.push_str(&format!("      \"version\": \"{}\",\n", escape_json_str(&r.version)));
        out.push_str(&format!(
            "      \"primary_file\": \"{}\",\n",
            escape_json_str(&r.primary_file)
        ));
        if let Some(cid) = &r.catalog_id {
            out.push_str(&format!("      \"catalog_id\": \"{}\",\n", escape_json_str(cid)));
        }
        if let Some(idir) = &r.installer_dir {
            out.push_str(&format!("      \"installer_dir\": \"{}\",\n", escape_json_str(idir)));
        }
        out.push_str("      \"files\": [");
        for (fi, f) in r.files.iter().enumerate() {
            if fi > 0 {
                out.push_str(", ");
            }
            out.push('"');
            out.push_str(&escape_json_str(f));
            out.push('"');
        }
        out.push_str("]\n    }");
        if idx + 1 < records.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n}\n");
    out
}

/// Splits top-level `{ ... }` object slices inside a named JSON array (e.g. `"mods": [ ... ]`).
fn extract_json_object_array<'a>(src: &'a str, key: &str) -> Vec<&'a str> {
    let needle = format!("\"{key}\"");
    let Some(start_key) = src.find(&needle) else {
        return Vec::new();
    };
    let Some(arr_rel) = src[start_key + needle.len()..].find('[') else {
        return Vec::new();
    };
    let bytes = src.as_bytes();
    let mut i = start_key + needle.len() + arr_rel + 1;
    let mut out = Vec::new();
    let mut in_str = false;
    let mut escape = false;
    let mut depth = 0usize;
    let mut obj_start = None;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => {
                    if depth == 0 {
                        obj_start = Some(i);
                    }
                    depth += 1;
                }
                b'}' => {
                    if depth > 0 {
                        depth -= 1;
                        if depth == 0
                            && let Some(s) = obj_start.take()
                        {
                            out.push(&src[s..=i]);
                        }
                    }
                }
                b']' if depth == 0 => break,
                _ => {}
            }
        }
        i += 1;
    }
    out
}

fn find_json_string_array(obj: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(pos) = obj.find(&needle) else {
        return Vec::new();
    };
    let rest = &obj[pos + needle.len()..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let bytes = rest.as_bytes();
    let mut i = open + 1;
    let mut items = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if bytes.get(i) == Some(&b']') || i >= bytes.len() {
            break;
        }
        if bytes[i] != b'"' {
            break;
        }
        i += 1;
        let mut s = String::new();
        while i < bytes.len() {
            match bytes[i] {
                b'\\' => {
                    i += 1;
                    if i >= bytes.len() {
                        break;
                    }
                    match bytes[i] {
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        b'/' => s.push('/'),
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        other => s.push(other as char),
                    }
                    i += 1;
                }
                b'"' => {
                    i += 1;
                    break;
                }
                _ => {
                    let Some(ch) = rest[i..].chars().next() else { break };
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
        items.push(s);
    }
    items
}

fn find_json_bool(obj: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let pos = obj.find(&needle)?;
    let rest = &obj[pos + needle.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    if val.starts_with("true") {
        Some(true)
    } else if val.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

pub fn parse_manifest_json(src: &str) -> Vec<InstalledModRecord> {
    let mut out = Vec::new();
    for obj in extract_json_object_array(src, "mods") {
        let Some((id, _)) = find_json_string_after(obj, "id", 0) else { continue };
        let name = find_json_string_after(obj, "name", 0)
            .map(|(s, _)| s)
            .unwrap_or_else(|| id.clone());
        let version = find_json_string_after(obj, "version", 0)
            .map(|(s, _)| s)
            .unwrap_or_else(|| "local".to_owned());
        let primary_file = find_json_string_after(obj, "primary_file", 0)
            .map(|(s, _)| s)
            .unwrap_or_default();
        let catalog_id = find_json_string_after(obj, "catalog_id", 0).map(|(s, _)| s);
        let installer_dir = find_json_string_after(obj, "installer_dir", 0)
            .map(|(s, _)| s)
            .filter(|s| !s.is_empty());
        let files = find_json_string_array(obj, "files");
        out.push(InstalledModRecord {
            id,
            name,
            version,
            primary_file,
            catalog_id,
            files,
            installer_dir,
        });
    }
    out
}

pub fn parse_catalog_json(src: &str) -> Vec<CatalogMod> {
    let mut out = Vec::new();
    for obj in extract_json_object_array(src, "mods") {
        let Some((id, _)) = find_json_string_after(obj, "id", 0) else { continue };
        let Some((name, _)) = find_json_string_after(obj, "name", 0) else { continue };
        let Some((version, _)) = find_json_string_after(obj, "version", 0) else { continue };
        let Some((download_url, _)) = find_json_string_after(obj, "download_url", 0) else { continue };
        let Some((sha256, _)) = find_json_string_after(obj, "sha256", 0) else { continue };
        if !download_url.starts_with("https://github.com/")
            || sha256.len() != 64
            || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        let author = find_json_string_after(obj, "author", 0)
            .map(|(s, _)| s)
            .unwrap_or_else(|| "Community".to_owned());
        let summary = find_json_string_after(obj, "summary", 0)
            .map(|(s, _)| s)
            .unwrap_or_default();
        let homepage_url = find_json_string_after(obj, "homepage_url", 0)
            .map(|(s, _)| s)
            .unwrap_or_else(|| download_url.clone());
        let requires = find_json_string_array(obj, "requires");
        let is_runtime = find_json_bool(obj, "is_runtime").unwrap_or(false);
        let runtime_dll = find_json_string_after(obj, "runtime_dll", 0)
            .map(|(s, _)| s)
            .filter(|s| !s.is_empty());
        let primary_file = find_json_string_after(obj, "primary_file", 0)
            .map(|(s, _)| s)
            .or_else(|| runtime_dll.clone())
            .unwrap_or_default();
        out.push(CatalogMod {
            id,
            name,
            version,
            author,
            summary,
            download_url,
            sha256,
            homepage_url,
            requires,
            is_runtime,
            runtime_dll,
            primary_file,
        });
    }
    out
}

/// Local-only mod browser mode (no third-party remote scraper URLs).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModBrowseFilter {
    All,
    OneClick,
    Scripts,
    Player,
    Tools,
    Graphics,
    Installed,
}

impl ModBrowseFilter {
    pub const ALL_FILTERS: [ModBrowseFilter; 7] = [
        Self::All,
        Self::OneClick,
        Self::Scripts,
        Self::Player,
        Self::Tools,
        Self::Graphics,
        Self::Installed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::OneClick => "1-Click",
            Self::Scripts => "Scripts",
            Self::Player => "Player",
            Self::Tools => "Tools",
            Self::Graphics => "Graphics",
            Self::Installed => "Installed",
        }
    }

    pub fn wp_category_id(self) -> Option<u32> {
        match self {
            Self::Scripts => Some(11),
            Self::Player => Some(10),
            Self::Tools => Some(9),
            Self::Graphics => Some(267),
            _ => None,
        }
    }
}

/// Unified Mod Browser card entry combining verified 1-click GitHub releases
/// and live `the title-mods.fr` community listings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowseMod {
    pub remote_id: u64,
    pub title: String,
    pub author: String,
    pub version: String,
    pub category: String,
    pub summary: String,
    pub loader: String,
    pub file_name: String,
    pub thumb_url: String,
    pub page_url: String,
    /// When present, installs directly via verified GitHub catalog in 1 click.
    pub catalog_idx: Option<usize>,
    pub catalog_id: Option<String>,
    pub primary_file: String,
}

pub fn decode_html_entities(input: &str) -> String {
    let mut s = input
        .replace("&amp;", "&")
        .replace("&#038;", "&")
        .replace("&#38;", "&")
        .replace("&quot;", "\"")
        .replace("&#8220;", "\"")
        .replace("&#8221;", "\"")
        .replace("&#8217;", "'")
        .replace("&#8216;", "'")
        .replace("&#039;", "'")
        .replace("&#8211;", "–")
        .replace("&#8212;", "—")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    // Strip any leftover HTML tags cleanly.
    if s.contains('<') {
        let mut clean = String::with_capacity(s.len());
        let mut in_tag = false;
        for ch in s.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => clean.push(ch),
                _ => {}
            }
        }
        s = clean;
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn url_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn category_name_for_wp_id(id: u32) -> &'static str {
    match id {
        11 => "Scripts",
        10 => "Player",
        9 => "Tools",
        267 => "Graphics",
        12 => "Maps",
        13 => "Weapons",
        8 => "Vehicles",
        15 => "Misc",
        _ => "Community",
    }
}

/// Splits top-level `{ ... }` objects inside a JSON array `[...]`.
fn split_json_array_objects(json: &str) -> Vec<&str> {
    let bytes = json.as_bytes();
    let Some(arr_start) = bytes.iter().position(|&b| b == b'[') else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut i = arr_start + 1;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut obj_start = None;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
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
                    if depth == 0
                        && let Some(s) = obj_start.take()
                    {
                        out.push(&json[s..=i]);
                    }
                }
                b']' if depth == 0 => break,
                _ => {}
            }
        }
        i += 1;
    }
    out
}

fn find_json_u64_after(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn find_json_first_u32_in_array(json: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let lb = rest.find('[')?;
    let after = rest[lb + 1..].trim_start();
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[inline]
fn json_str(src: &str, key: &str) -> Option<String> {
    find_json_string_after(src, key, 0).map(|(s, _)| s)
}

/// Parses a `wp/v2/mods?per_page=N&_embed` JSON array into `BrowseMod` entries.
pub fn parse_wp_mods_json(json: &str, catalog: &[CatalogMod]) -> Vec<BrowseMod> {
    let mut out = Vec::new();
    for obj in split_json_array_objects(json) {
        let Some(id) = find_json_u64_after(obj, "id") else {
            continue;
        };
        let raw_title = obj
            .find("\"title\"")
            .and_then(|p| json_str(&obj[p..], "rendered"))
            .unwrap_or_default();
        let title = decode_html_entities(&raw_title);
        if title.is_empty() {
            continue;
        }
        let page_url = json_str(obj, "link")
            .unwrap_or_default()
            .replace("\\/", "/");
        if !page_url.starts_with("https://") {
            continue;
        }
        let cat_id = find_json_first_u32_in_array(obj, "mod_category").unwrap_or(0);
        let category = category_name_for_wp_id(cat_id).to_owned();

        // Extract featured thumbnail + author name from `_embedded` if present.
        let mut thumb_url = String::new();
        let mut author = "Community".to_owned();
        if let Some(emb) = obj.find("\"_embedded\"") {
            let emb_slice = &obj[emb..];
            if let Some(fm) = emb_slice.find("\"wp:featuredmedia\"")
                && let Some(src) = json_str(&emb_slice[fm..], "source_url")
            {
                let clean = src.replace("\\/", "/");
                if clean.starts_with("https://") {
                    thumb_url = clean;
                }
            }
            if let Some(au) = emb_slice.find("\"author\"")
                && let Some(nm) = json_str(&emb_slice[au..], "name")
            {
                let clean = decode_html_entities(&nm);
                if !clean.is_empty() {
                    author = clean;
                }
            }
        }

        // Check if this listing matches one of our verified 1-click GitHub catalog mods.
        let low = title.to_ascii_lowercase();
        let matched = catalog.iter().enumerate().find(|(_, c)| {
            (c.id == "kerosene" && low.contains("kerosene"))
                || (c.id == "vicehook" && low.starts_with("vicehook"))
                || (c.id == "scripthookvi" && low.contains("scripthookvi"))
                || (c.id == "simple-camera" && low.contains("simple camera"))
        });

        out.push(BrowseMod {
            remote_id: id,
            title,
            author: matched.map_or(author, |(_, c)| c.author.clone()),
            version: matched.map_or_else(String::new, |(_, c)| c.version.clone()),
            category,
            summary: matched.map_or_else(
                || "Community mod — click to open download page & auto-detect archive.".to_owned(),
                |(_, c)| c.summary.clone(),
            ),
            loader: matched.map_or_else(|| "Community".to_owned(), |(_, c)| {
                if c.id == "scripthookvi" { "ScriptHookVI".to_owned() } else { "ViceHook".to_owned() }
            }),
            file_name: String::new(),
            thumb_url,
            page_url,
            catalog_idx: matched.map(|(i, _)| i),
            catalog_id: matched.map(|(_, c)| c.id.clone()),
            primary_file: matched.map_or_else(String::new, |(_, c)| c.primary_file.clone()),
        });
    }
    out
}

/// Applies richer metadata from `sixmods/v1/mod/{id}` (author, version, loader,
/// crisp 480x270 thumbnail, exact zip filename, and install description).
pub fn apply_sixmods_detail_json(m: &mut BrowseMod, json: &str) {
    if let Some(v) = json_str(json, "version")
        && !v.trim().is_empty()
        && m.version.is_empty()
    {
        m.version = if v.starts_with('v') || v.starts_with('V') {
            v
        } else {
            format!("v{v}")
        };
    }
    if let Some(a) = json_str(json, "author")
        && !a.trim().is_empty()
    {
        m.author = decode_html_entities(&a);
    }
    if let Some(t) = json_str(json, "thumb") {
        let clean = t.replace("\\/", "/");
        if clean.starts_with("https://") {
            m.thumb_url = clean;
        }
    }
    if let Some(fnm) = json_str(json, "file_name")
        && !fnm.trim().is_empty()
    {
        m.file_name = fnm;
    }
    if let Some(ld) = json_str(json, "loader") {
        let low = ld.trim().to_ascii_lowercase();
        if low.contains("vicehook") {
            m.loader = "ViceHook".to_owned();
        } else if low.contains("scripthook") {
            m.loader = "ScriptHookVI".to_owned();
        } else if low.contains("vise") {
            m.loader = "VISE".to_owned();
        }
    }
    if m.catalog_idx.is_none()
        && let Some(txt) = json_str(json, "install_text")
    {
        let clean = decode_html_entities(&txt.replace("\\n", " ").replace("\\r", " "));
        if !clean.is_empty() {
            m.summary = clean.chars().take(180).collect();
        }
    }
}

/// Builds default offline / instant 1-click catalog cards (shown immediately
/// before network fetch finishes or when filtering by `1-Click`).
pub fn catalog_as_browse_mods(catalog: &[CatalogMod]) -> Vec<BrowseMod> {
    catalog
        .iter()
        .enumerate()
        .map(|(i, c)| BrowseMod {
            remote_id: 100_000 + i as u64,
            title: c.name.clone(),
            author: c.author.clone(),
            version: c.version.clone(),
            category: if c.is_runtime { "Runtime".to_owned() } else { "Scripts".to_owned() },
            summary: c.summary.clone(),
            loader: if c.id == "scripthookvi" {
                "ScriptHookVI".to_owned()
            } else {
                "ViceHook".to_owned()
            },
            file_name: c.primary_file.clone(),
            thumb_url: String::new(),
            page_url: c.homepage_url.clone(),
            catalog_idx: Some(i),
            catalog_id: Some(c.id.clone()),
            primary_file: c.primary_file.clone(),
        })
        .collect()
}

/// Returns the local built-in catalog without contacting third-party mod sites.
pub fn fetch_remote_mods(
    _search: &str,
    _filter: ModBrowseFilter,
    _page: u32,
    _per_page: u32,
    catalog: &[CatalogMod],
) -> Result<Vec<BrowseMod>, String> {
    Ok(catalog_as_browse_mods(catalog))
}

/// Returns the current user's Windows `Downloads` directory if present.
pub fn user_downloads_dir() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE")?;
    let p = PathBuf::from(profile).join("Downloads");
    p.is_dir().then_some(p)
}

/// Checks `Downloads` for either the exact `expected_file` (if non-empty) or
/// a newly created `.zip` / `.asi` mod archive modified after `since`.
pub fn find_recent_mod_download(expected_file: &str, since: std::time::SystemTime) -> Option<PathBuf> {
    let dl = user_downloads_dir()?;
    let expected_low = expected_file.trim().to_ascii_lowercase();
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    let rd = fs::read_dir(&dl).ok()?;
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if low.ends_with(".crdownload") || low.ends_with(".part") || low.ends_with(".tmp") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() == 0 {
            continue;
        }
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        if mtime < since {
            continue;
        }
        let exact = !expected_low.is_empty() && low == expected_low;
        let mod_ext = low.ends_with(".zip") || low.ends_with(".asi");
        if !exact && !mod_ext {
            continue;
        }
        if !exact && !is_mod_drop(&path) {
            continue;
        }
        if exact {
            return Some(path);
        }
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Disables every active `.asi` / standalone `.dll` mod inside `<root>\mods\` (renaming to
/// `.disabled`) AND pauses VISE Loader (`bin\xinput1_4.dll` -> `bin\xinput1_4.dll.off`) if active,
/// so the user can launch cleanly and capture an unmodded `play.log` for Fluxer Support.
pub fn disable_all_installed_mods(root_dir: &Path) -> Result<usize, String> {
    let mut disabled = 0usize;
    let mods_dir = root_dir.join("mods");
    if mods_dir.is_dir() {
        let rd = fs::read_dir(&mods_dir).map_err(|e| format!("Cannot read mods\\: {e}"))?;
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let low = name.to_ascii_lowercase();
            if low.ends_with(".asi") || is_standalone_mod_dll(&low) {
                let target = mods_dir.join(format!("{name}.disabled"));
                if target.exists() {
                    let _ = fs::remove_file(&target);
                }
                fs::rename(&path, &target).map_err(|e| format!("Failed disabling {name}: {e}"))?;
                disabled += 1;
            }
        }
    }
    if is_vise_enabled(root_dir) {
        let _ = toggle_vise_loader(root_dir)?;
        disabled += 1;
    }
    Ok(disabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Constructs a minimal valid PE32+ binary in memory importing the given DLL names.
    fn build_synthetic_pe64(dll_names: &[&str]) -> Vec<u8> {
        let mut buf = vec![0u8; 0x600];
        // DOS header
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());

        // PE signature + COFF header at 0x80
        let pe = 0x80usize;
        buf[pe..pe + 4].copy_from_slice(b"PE\0\0");
        buf[pe + 4..pe + 6].copy_from_slice(&0x8664u16.to_le_bytes()); // AMD64
        buf[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes()); // 1 section
        let opt_size: u16 = 240;
        buf[pe + 20..pe + 22].copy_from_slice(&opt_size.to_le_bytes());

        // Optional header (PE32+) at pe + 24
        let opt = pe + 24;
        buf[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        buf[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
        // DataDirectory[1] = Import table at RVA 0x2000
        let import_rva: u32 = 0x2000;
        buf[opt + 112 + 8..opt + 112 + 12].copy_from_slice(&import_rva.to_le_bytes());
        buf[opt + 112 + 12..opt + 112 + 16].copy_from_slice(&0x100u32.to_le_bytes());

        // Section header `.rdata` at opt + 240: RVA 0x2000 -> file offset 0x200, size 0x400
        let sec = opt + opt_size as usize;
        buf[sec..sec + 6].copy_from_slice(b".rdata");
        buf[sec + 8..sec + 12].copy_from_slice(&0x400u32.to_le_bytes()); // VirtualSize
        buf[sec + 12..sec + 16].copy_from_slice(&0x2000u32.to_le_bytes()); // VirtualAddress
        buf[sec + 16..sec + 20].copy_from_slice(&0x400u32.to_le_bytes()); // SizeOfRawData
        buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData

        // Import descriptors at file offset 0x200 (RVA 0x2000), strings at file offset 0x300 (RVA 0x2100)
        let mut str_off = 0x300usize;
        for (i, name) in dll_names.iter().enumerate() {
            let desc = 0x200 + i * 20;
            let name_rva = 0x2000 + (str_off - 0x200) as u32;
            buf[desc + 12..desc + 16].copy_from_slice(&name_rva.to_le_bytes());
            buf[desc + 16..desc + 20].copy_from_slice(&0x20F0u32.to_le_bytes()); // non-zero FirstThunk
            let nb = name.as_bytes();
            buf[str_off..str_off + nb.len()].copy_from_slice(nb);
            buf[str_off + nb.len()] = 0;
            str_off += nb.len() + 1;
        }
        buf
    }

    #[test]
    fn pe64_import_parser_detects_vicehook_and_scripthookvi() {
        let pe = build_synthetic_pe64(&["ViceHook.dll", "KERNEL32.dll", "USER32.dll"]);
        let imports = pe_imported_dlls_from_bytes(&pe);
        assert_eq!(imports, vec!["ViceHook.dll", "KERNEL32.dll", "USER32.dll"]);

        let tmp = std::env::temp_dir().join(format!("hurricane_pe_test_{}.asi", std::process::id()));
        fs::write(&tmp, &pe).unwrap();
        assert_eq!(required_runtime_deps(&tmp), vec!["vicehook"]);
        let _ = fs::remove_file(&tmp);

        let pe2 = build_synthetic_pe64(&["ScriptHookVI.dll", "KERNEL32.dll"]);
        assert_eq!(pe_imported_dlls_from_bytes(&pe2), vec!["ScriptHookVI.dll", "KERNEL32.dll"]);

        // Invalid / truncated inputs return empty cleanly without panicking.
        assert!(pe_imported_dlls_from_bytes(&[]).is_empty());
        assert!(pe_imported_dlls_from_bytes(b"MZshort").is_empty());
        assert!(pe_imported_dlls_from_bytes(&[0x4D, 0x5A, 0xFF, 0xFF]).is_empty());
    }

    #[test]
    fn smart_installer_handles_vicehook_simplecamera_and_strips_proxies() {
        let base = std::env::temp_dir().join(format!("hurricane_mods_layout_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");

        // 1. ViceHook archive (`bin/ViceHook.dll` + `bin/ViceMenu.asi` + `SDK/` + `install.bat`)
        let vh_stage = base.join("stage_vh");
        fs::create_dir_all(vh_stage.join("bin")).unwrap();
        fs::create_dir_all(vh_stage.join("SDK")).unwrap();
        fs::write(vh_stage.join("bin").join("ViceHook.dll"), b"vh").unwrap();
        fs::write(vh_stage.join("bin").join("ViceMenu.asi"), b"vm").unwrap();
        fs::write(vh_stage.join("bin").join("ViceLua.asi"), b"vl").unwrap();
        fs::write(vh_stage.join("SDK").join("vicehook.h"), b"hdr").unwrap();
        fs::write(vh_stage.join("install.bat"), b"echo hi").unwrap();

        // dependency_only = true installs ONLY ViceHook.dll
        let files_dep = install_stage_dir_to_mods(&vh_stage, &root, true, true).unwrap();
        assert_eq!(files_dep, vec!["ViceHook.dll"]);
        assert!(root.join("mods").join("ViceHook.dll").is_file());
        assert!(!root.join("mods").join("ViceMenu.asi").is_file());
        assert!(!root.join("mods").join("ViceLua.asi").is_file());

        // dependency_only = false installs ViceHook.dll + ViceMenu.asi + ViceLua.asi, skips SDK & .bat
        let files_full = install_stage_dir_to_mods(&vh_stage, &root, true, false).unwrap();
        assert!(files_full.iter().any(|f| f == "ViceHook.dll"));
        assert!(files_full.iter().any(|f| f == "ViceMenu.asi"));
        assert!(files_full.iter().any(|f| f == "ViceLua.asi"));
        assert!(!root.join("mods").join("SDK").exists());
        assert!(!root.join("mods").join("install.bat").exists());

        // 2. Dual-variant SimpleCamera (`ViceHook/` vs `VISE/` + `ReShade/`)
        let cam_stage = base.join("stage_cam");
        fs::create_dir_all(cam_stage.join("ViceHook")).unwrap();
        fs::create_dir_all(cam_stage.join("VISE")).unwrap();
        fs::create_dir_all(cam_stage.join("ReShade")).unwrap();
        fs::write(cam_stage.join("ViceHook").join("SimpleCamera.asi"), b"vh-cam").unwrap();
        fs::write(cam_stage.join("VISE").join("SimpleCamera.asi"), b"vise-cam").unwrap();
        fs::write(cam_stage.join("ReShade").join("preset.ini"), b"rs").unwrap();
        let cam_files = install_stage_dir_to_mods(&cam_stage, &root, false, false).unwrap();
        assert_eq!(cam_files, vec!["SimpleCamera.asi"]);
        assert_eq!(fs::read(root.join("mods").join("SimpleCamera.asi")).unwrap(), b"vh-cam");
        assert!(!root.join("mods").join("VISE").exists());
        assert!(!root.join("mods").join("ReShade").exists());

        // 3. Wrapper folder + `mods/` + proxy DLLs (Kerosene / ScriptHookVI pattern)
        let wrap_stage = base.join("stage_wrap").join("CoolMod-1.0");
        fs::create_dir_all(wrap_stage.join("mods").join("CoolMod")).unwrap();
        fs::create_dir_all(wrap_stage.join("bin")).unwrap();
        fs::write(wrap_stage.join("mods").join("CoolMod.asi"), b"cm").unwrap();
        fs::write(wrap_stage.join("mods").join("CoolMod").join("config.json"), b"{}").unwrap();
        fs::write(wrap_stage.join("mods").join("xinput1_4.dll"), b"proxy").unwrap();
        fs::write(wrap_stage.join("mods").join("ViceHook.dll"), b"old-vh").unwrap();
        fs::write(wrap_stage.join("bin").join("xinput1_4.dll"), b"proxy").unwrap();

        let wrap_files = install_stage_dir_to_mods(&base.join("stage_wrap"), &root, false, false).unwrap();
        assert!(wrap_files.iter().any(|f| f == "CoolMod.asi"));
        assert!(wrap_files.iter().any(|f| f == "CoolMod/config.json"));
        // Proxy DLL stripped, and existing ViceHook.dll was NOT overwritten or claimed!
        assert!(!root.join("mods").join("xinput1_4.dll").exists());
        assert_eq!(fs::read(root.join("mods").join("ViceHook.dll")).unwrap(), b"vh");
        assert!(!wrap_files.iter().any(|f| f.eq_ignore_ascii_case("ViceHook.dll")));

        // 4. Rejects `.rpf` archives cleanly
        let rpf_stage = base.join("stage_rpf");
        fs::create_dir_all(&rpf_stage).unwrap();
        fs::write(rpf_stage.join("update.rpf"), b"rpf").unwrap();
        assert!(install_stage_dir_to_mods(&rpf_stage, &root, false, false).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn manifest_round_trip_and_clean_uninstall_preserves_shared_runtime() {
        let root = std::env::temp_dir().join(format!("hurricane_manifest_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mods_dir = root.join("mods");
        fs::create_dir_all(mods_dir.join("Kerosene")).unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"vh").unwrap();
        fs::write(mods_dir.join("Kerosene.asi"), b"k").unwrap();
        fs::write(mods_dir.join("Kerosene").join("settings.json"), b"{}").unwrap();

        let rec = InstalledModRecord {
            id: "kerosene".to_owned(),
            name: "Kerosene Mod Menu".to_owned(),
            version: "v0.13.1-alpha".to_owned(),
            primary_file: "Kerosene.asi".to_owned(),
            catalog_id: Some("kerosene".to_owned()),
            files: vec!["Kerosene.asi".to_owned(), "Kerosene/settings.json".to_owned()],
            installer_dir: None,
        };
        save_manifest(&root, &[rec.clone()]).unwrap();
        let loaded = load_manifest(&root);
        assert_eq!(loaded, vec![rec]);

        let msg = uninstall_mod(&root, "Kerosene.asi").unwrap();
        assert!(msg.contains("Removed Kerosene.asi"));
        assert!(!mods_dir.join("Kerosene.asi").exists());
        assert!(!mods_dir.join("Kerosene").exists());
        assert!(mods_dir.join("ViceHook.dll").is_file(), "shared ViceHook.dll must stay intact");
        assert!(load_manifest(&root).is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn is_mod_drop_distinguishes_mods_from_hurricane_updates() {
        let base = std::env::temp_dir().join(format!("hurricane_drop_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let mod_src = base.join("mod_src");
        fs::create_dir_all(mod_src.join("mods")).unwrap();
        fs::write(mod_src.join("mods").join("Demo.asi"), b"asi").unwrap();
        let mod_zip = base.join("DemoMod.zip");
        zipio::create_zip_from_dir(&mod_src, &mod_zip).unwrap();
        assert!(is_mod_drop(&mod_zip));
        assert!(is_mod_drop(&mod_src));
        assert!(is_mod_drop(&mod_src.join("mods").join("Demo.asi")));

        let upd_src = base.join("upd_src");
        fs::create_dir_all(upd_src.join("bin")).unwrap();
        fs::write(upd_src.join("Hurricane.exe"), b"exe").unwrap();
        fs::write(upd_src.join("bin").join("larp-hurricane.exe"), b"eng").unwrap();
        let upd_zip = base.join("Hurricane-v94-update.zip");
        zipio::create_zip_from_dir(&upd_src, &upd_zip).unwrap();
        assert!(!is_mod_drop(&upd_zip));
        assert!(!is_mod_drop(&upd_src));
        assert!(!is_mod_drop(&upd_src.join("Hurricane.exe")));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn catalog_json_parses_verified_entries_and_rejects_unverified() {
        let sample = r#"{
  "schema_version": 1,
  "mods": [
    {
      "id": "vicehook",
      "name": "ViceHook",
      "version": "v0.14.2",
      "author": "0x000NULL",
      "summary": "Core runtime",
      "download_url": "https://github.com/0x000NULL/vicehook/releases/download/v0.14.2/ViceHook-0.14.2-windows-x64.zip",
      "sha256": "4f49292fbbd9d245a2abe21ee5958385a3c66d6228f0fe56c822621a4e96fc9e",
      "homepage_url": "https://github.com/0x000NULL/vicehook/releases/tag/v0.14.2",
      "requires": [],
      "is_runtime": true,
      "runtime_dll": "ViceHook.dll",
      "primary_file": "ViceHook.dll"
    },
    {
      "id": "bad-no-hash",
      "name": "Bad",
      "version": "v1",
      "download_url": "https://github.com/evil/mod/releases/download/v1/a.zip",
      "sha256": "not-a-sha"
    },
    {
      "id": "bad-host",
      "name": "BadHost",
      "version": "v1",
      "download_url": "https://example.com/mod.zip",
      "sha256": "4f49292fbbd9d245a2abe21ee5958385a3c66d6228f0fe56c822621a4e96fc9e"
    }
  ]
}"#;
        let parsed = parse_catalog_json(sample);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "vicehook");
        assert!(parsed[0].is_runtime);
        assert_eq!(parsed[0].runtime_dll.as_deref(), Some("ViceHook.dll"));

        // Verify built-in catalog entries all have valid 64-hex SHA-256 and official GitHub URLs.
        let builtin = builtin_catalog();
        assert_eq!(builtin.len(), 5);
        assert!(builtin.iter().any(|m| m.id == "vise" && m.is_runtime));
        for m in &builtin {
            assert_eq!(m.sha256.len(), 64, "bad sha len for {}", m.id);
            assert!(m.download_url.starts_with("https://github.com/"), "bad url for {}", m.id);
        }
    }

    #[test]
    fn wp_mods_json_and_sixmods_detail_parse_cleanly() {
        let wp = r#"[{
            "id": 9251,
            "link": "https:\/\/example.invalid\/en\/quick-arsenal-weapon-menu\/",
            "title": { "rendered": "Quick Arsenal &#8211; weapon &amp; loadout menu" },
            "mod_category": [11],
            "_embedded": {
                "author": [{ "name": "Hax0r" }],
                "wp:featuredmedia": [{ "source_url": "https:\/\/img.example.invalid\/test\/a.webp" }]
            }
        }]"#;
        let cat = builtin_catalog();
        let mut parsed = parse_wp_mods_json(wp, &cat);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].remote_id, 9251);
        assert_eq!(parsed[0].title, "Quick Arsenal – weapon & loadout menu");
        assert_eq!(parsed[0].category, "Scripts");
        assert_eq!(parsed[0].author, "Hax0r");
        assert_eq!(parsed[0].thumb_url, "https://img.example.invalid/test/a.webp");

        let detail = r#"{"id":9251,"version":"1.1","author":"Hax0r","loader":"vicehook","file_name":"QuickArsenal-1-1.zip","thumb":"https:\/\/img.example.invalid\/test\/a-480x270.webp","install_text":"Press U on foot."}"#;
        apply_sixmods_detail_json(&mut parsed[0], detail);
        assert_eq!(parsed[0].version, "v1.1");
        assert_eq!(parsed[0].loader, "ViceHook");
        assert_eq!(parsed[0].file_name, "QuickArsenal-1-1.zip");
        assert_eq!(parsed[0].thumb_url, "https://img.example.invalid/test/a-480x270.webp");
        assert_eq!(url_encode_query("quick arsenal"), "quick%20arsenal");
    }

    #[test]
    fn disable_all_installed_mods_renames_only_active_asi_files() {
        let root = std::env::temp_dir().join(format!("hurricane_disall_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mods_dir = root.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::write(mods_dir.join("Kerosene.asi"), b"k").unwrap();
        fs::write(mods_dir.join("ViceMenu.asi"), b"v").unwrap();
        fs::write(mods_dir.join("LoomTrainer.dll"), b"lt").unwrap();
        fs::write(mods_dir.join("AlreadyOff.asi.disabled"), b"o").unwrap();
        fs::write(mods_dir.join("AlreadyOff.dll.disabled"), b"od").unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"dll").unwrap();
        fs::write(mods_dir.join("ScriptHookVI.dll"), b"sh").unwrap();

        let n = disable_all_installed_mods(&root).unwrap();
        assert_eq!(n, 3);
        assert!(!mods_dir.join("Kerosene.asi").exists());
        assert!(mods_dir.join("Kerosene.asi.disabled").is_file());
        assert!(mods_dir.join("ViceMenu.asi.disabled").is_file());
        assert!(!mods_dir.join("LoomTrainer.dll").exists());
        assert!(mods_dir.join("LoomTrainer.dll.disabled").is_file());
        assert!(mods_dir.join("ViceHook.dll").is_file());
        assert!(mods_dir.join("ScriptHookVI.dll").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn installer_slug_normalizes_and_strips_version_suffix() {
        assert_eq!(installer_slug("CustomPack-v1.2.3.zip"), "custompack");
        assert_eq!(installer_slug("Sample_Pack_0.9.4.zip"), "sample_pack");
        assert_eq!(installer_slug("My Mod v2"), "my-mod");
        assert_eq!(installer_slug("Pack-A-1.0"), "pack-a");
        assert_eq!(installer_slug("v1.0.zip"), "v1-0");
        assert_eq!(installer_slug("..."), "mod-installer");
    }

    #[test]
    fn is_mod_drop_detects_installer_zip_and_dir_and_rejects_hurricane_exe() {
        let base = std::env::temp_dir().join(format!("hurricane_inst_drop_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // Installer archive with NO top-level .asi (only Install.bat + setup/ + Uninstall.bat)
        let pkg_dir = base.join("pkg").join("SampleInstaller-v1.0");
        fs::create_dir_all(pkg_dir.join("setup")).unwrap();
        fs::write(pkg_dir.join("Install.bat"), b"@echo off\r\n").unwrap();
        fs::write(pkg_dir.join("Uninstall.bat"), b"@echo off\r\n").unwrap();
        fs::write(pkg_dir.join("setup").join("setup.py"), b"# setup\n").unwrap();

        let pkg_zip = base.join("SampleInstaller-v1.0.zip");
        zipio::create_zip_from_dir(&base.join("pkg"), &pkg_zip).unwrap();

        assert!(is_mod_drop(&pkg_zip));
        assert!(is_mod_drop(&base.join("pkg")));
        assert!(is_mod_drop(&pkg_dir));
        assert!(detect_installer_dir(&base.join("pkg")).is_some());

        // Plain archive with only install.bat (no setup/ and no Uninstall.bat) is NOT an installer pkg
        let plain_dir = base.join("plain");
        fs::create_dir_all(plain_dir.join("bin")).unwrap();
        fs::write(plain_dir.join("install.bat"), b"@echo off\r\n").unwrap();
        fs::write(plain_dir.join("bin").join("ViceHook.dll"), b"vh").unwrap();
        assert!(detect_installer_dir(&plain_dir).is_none());

        // Installer archive sneaking Hurricane.exe MUST be rejected as a mod drop
        let bad_dir = base.join("bad_pkg");
        fs::create_dir_all(bad_dir.join("setup")).unwrap();
        fs::write(bad_dir.join("Install.bat"), b"@echo off\r\n").unwrap();
        fs::write(bad_dir.join("Hurricane.exe"), b"nope").unwrap();
        let bad_zip = base.join("BadInstaller.zip");
        zipio::create_zip_from_dir(&bad_dir, &bad_zip).unwrap();
        assert!(!is_mod_drop(&bad_zip));
        assert!(!is_mod_drop(&bad_dir));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn manifest_round_trip_preserves_installer_dir() {
        let root = std::env::temp_dir().join(format!("hurricane_inst_manifest_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        let rec = InstalledModRecord {
            id: "sample-pack".to_owned(),
            name: "SamplePlugin".to_owned(),
            version: "installer".to_owned(),
            primary_file: "SamplePlugin.asi".to_owned(),
            catalog_id: None,
            files: vec!["SamplePlugin.asi".to_owned()],
            installer_dir: Some("sample-pack".to_owned()),
        };
        save_manifest(&root, &[rec.clone()]).unwrap();
        let loaded = load_manifest(&root);
        assert_eq!(loaded, vec![rec]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn installer_package_extracts_intact_tracks_diff_and_runs_uninstaller() {
        let base = std::env::temp_dir().join(format!("hurricane_inst_lifecycle_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let mods_dir = root.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"vh").unwrap();
        fs::write(mods_dir.join("Unrelated.asi"), b"other").unwrap();

        // Build an installer .zip containing Install.bat, Uninstall.bat, setup/recipe/pack.rpf, and mods/SamplePlugin.asi
        let src_pkg = base.join("src").join("SamplePack-v1.0");
        fs::create_dir_all(src_pkg.join("setup").join("recipe")).unwrap();
        fs::create_dir_all(src_pkg.join("mods")).unwrap();
        fs::write(src_pkg.join("Install.bat"), b"@echo off\r\n").unwrap();
        fs::write(src_pkg.join("Uninstall.bat"), b"@echo off\r\n").unwrap();
        fs::write(src_pkg.join("setup").join("recipe").join("patch.rpf"), b"rpf-recipe").unwrap();
        let pe = build_synthetic_pe64(&["ViceHook.dll", "KERNEL32.dll"]);
        fs::write(src_pkg.join("mods").join("SamplePlugin.asi"), &pe).unwrap();
        let pkg_zip = base.join("SamplePack-v1.0.zip");
        zipio::create_zip_from_dir(&base.join("src"), &pkg_zip).unwrap();

        // 1. Install via injectable runner (simulates Install.bat copying SamplePlugin.asi into mods\)
        let mut ran_script = String::new();
        let outcome = install_local_mod_with_runner(
            &root,
            &pkg_zip,
            &[],
            |_| {},
            |installer_dir, script, r| {
                ran_script = script.to_owned();
                assert!(installer_dir.join("Uninstall.bat").is_file());
                assert!(installer_dir.join("setup").join("recipe").join("patch.rpf").is_file());
                fs::copy(
                    installer_dir.join("mods").join("SamplePlugin.asi"),
                    r.join("mods").join("SamplePlugin.asi"),
                )
                .unwrap();
                Ok(0)
            },
        )
        .unwrap();
        assert_eq!(ran_script, "Install.bat");
        assert!(outcome.message.contains("SamplePlugin.asi"));
        assert!(outcome.message.contains("Uninstall.bat"));

        let saved_installer = root.join(INSTALLERS_DIR).join("samplepack");
        assert!(saved_installer.join("Uninstall.bat").is_file());
        let manifest = load_manifest(&root);
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].primary_file, "SamplePlugin.asi");
        assert_eq!(manifest[0].files, vec!["SamplePlugin.asi"]);
        assert_eq!(manifest[0].installer_dir.as_deref(), Some("samplepack"));

        // 2. Disable SamplePlugin.asi and simulate a CANCELLED Uninstall.bat -> must keep manifest & restore .disabled
        fs::rename(
            mods_dir.join("SamplePlugin.asi"),
            mods_dir.join("SamplePlugin.asi.disabled"),
        )
        .unwrap();
        let cancel_err = uninstall_mod_with_progress_and_runner(
            &root,
            "SamplePlugin.asi",
            |_| {},
            |_, script, r| {
                assert_eq!(script, "Uninstall.bat");
                // Temporarily re-enabled so Uninstall.bat can see it
                assert!(r.join("mods").join("SamplePlugin.asi").is_file());
                Ok(1)
            },
        );
        assert!(cancel_err.is_err());
        assert!(mods_dir.join("SamplePlugin.asi.disabled").is_file());
        assert_eq!(load_manifest(&root).len(), 1);
        assert!(saved_installer.join("Uninstall.bat").is_file());

        // 3. Simulate successful Uninstall.bat -> removes manifest entry & installer folder, keeps ViceHook.dll & Unrelated.asi
        let ok_msg = uninstall_mod_with_progress_and_runner(
            &root,
            "SamplePlugin.asi",
            |_| {},
            |_, script, r| {
                assert_eq!(script, "Uninstall.bat");
                fs::remove_file(r.join("mods").join("SamplePlugin.asi")).unwrap();
                Ok(0)
            },
        )
        .unwrap();
        assert!(ok_msg.contains("Uninstall.bat"));
        assert!(!mods_dir.join("SamplePlugin.asi").exists());
        assert!(!mods_dir.join("SamplePlugin.asi.disabled").exists());
        assert!(mods_dir.join("ViceHook.dll").is_file());
        assert!(mods_dir.join("Unrelated.asi").is_file());
        assert!(load_manifest(&root).is_empty());
        assert!(!saved_installer.exists());

        // 4. Rejects installer package bundling protected executable
        let evil_pkg = base.join("evil_pkg");
        fs::create_dir_all(evil_pkg.join("setup")).unwrap();
        fs::write(evil_pkg.join("Install.bat"), b"@echo off\r\n").unwrap();
        fs::write(evil_pkg.join("game_scarlett_master.exe"), b"evil").unwrap();
        let evil_res = install_local_mod_with_runner(&root, &evil_pkg, &[], |_| {}, |_, _, _| Ok(0));
        assert!(evil_res.is_err());

        let _ = fs::remove_dir_all(&base);
    }

    /// Builds a minimal PE32+ binary with both optional imports and optional exported symbols.
    fn build_synthetic_pe64_with_exports(dll_names: &[&str], export_names: &[&str]) -> Vec<u8> {
        let mut buf = build_synthetic_pe64(dll_names);
        if export_names.is_empty() {
            return buf;
        }
        // DataDirectory[0] = Export Table at RVA 0x2200 (file offset 0x400 inside `.rdata`)
        let opt = 0x80usize + 24;
        buf[opt + 112..opt + 116].copy_from_slice(&0x2200u32.to_le_bytes());
        buf[opt + 116..opt + 120].copy_from_slice(&0x180u32.to_le_bytes());
        // IMAGE_EXPORT_DIRECTORY at file offset 0x400 (RVA 0x2200)
        let exp = 0x400usize;
        buf[exp + 24..exp + 28].copy_from_slice(&(export_names.len() as u32).to_le_bytes()); // NumberOfNames
        buf[exp + 32..exp + 36].copy_from_slice(&0x2240u32.to_le_bytes()); // AddressOfNames -> file 0x440
        let mut str_off = 0x480usize;
        for (i, sym) in export_names.iter().enumerate() {
            let rva = 0x2000 + (str_off - 0x200) as u32;
            buf[0x440 + i * 4..0x440 + i * 4 + 4].copy_from_slice(&rva.to_le_bytes());
            let sb = sym.as_bytes();
            buf[str_off..str_off + sb.len()].copy_from_slice(sb);
            buf[str_off + sb.len()] = 0;
            str_off += sb.len() + 1;
        }
        buf
    }

    #[test]
    fn smart_installer_flattens_asi_and_plugins_subfolders_and_blocks_vise_only() {
        let base = std::env::temp_dir().join(format!("hurricane_flat_vise_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");

        // 1. `asi/` ViceMod layout (`asi/FairMod.asi` + `vicemod.json`) flattens cleanly to `mods\FairMod.asi`
        let asi_stage = base.join("stage_asi");
        fs::create_dir_all(asi_stage.join("asi")).unwrap();
        let vh_pe = build_synthetic_pe64(&["ViceHook.dll", "KERNEL32.dll"]);
        fs::write(asi_stage.join("asi").join("FairMod.asi"), &vh_pe).unwrap();
        fs::write(asi_stage.join("vicemod.json"), b"{\"id\":\"fair\"}").unwrap();
        let asi_files = install_stage_dir_to_mods(&asi_stage, &root, false, false).unwrap();
        assert_eq!(asi_files, vec!["FairMod.asi"]);
        assert!(root.join("mods").join("FairMod.asi").is_file());
        assert!(!root.join("mods").join("asi").exists());
        assert!(!root.join("mods").join("vicemod.json").exists());

        // 2. `plugins/` layout with a standalone `.asi` flattens cleanly to `mods\`
        let plug_stage = base.join("stage_plug");
        fs::create_dir_all(plug_stage.join("plugins")).unwrap();
        let standalone_pe = build_synthetic_pe64(&["KERNEL32.dll"]);
        fs::write(plug_stage.join("plugins").join("TrunkMod.asi"), &standalone_pe).unwrap();
        fs::write(plug_stage.join("plugins").join("TrunkMod.txt"), b"trunk=10").unwrap();
        fs::write(plug_stage.join("README.txt"), b"readme").unwrap();
        let plug_files = install_stage_dir_to_mods(&plug_stage, &root, false, false).unwrap();
        assert!(plug_files.iter().any(|f| f == "TrunkMod.asi"));
        assert!(plug_files.iter().any(|f| f == "TrunkMod.txt"));
        assert!(root.join("mods").join("TrunkMod.asi").is_file());
        assert!(!root.join("mods").join("plugins").exists());

        // 3. VISE-only plugin (exports `vise_plugin_init`, no ViceHook import) is kept out of `mods\`
        //    and routed cleanly into `bin\plugins\` by the local mod installer.
        let vise_pe = build_synthetic_pe64_with_exports(&["KERNEL32.dll"], &["vise_plugin_init", "vise_menu_get_ext_v1"]);
        assert!(is_vise_only_plugin_bytes(&vise_pe));
        let dual_pe = build_synthetic_pe64_with_exports(&["ViceHook.dll", "KERNEL32.dll"], &["vise_plugin_init"]);
        assert!(!is_vise_only_plugin_bytes(&dual_pe));

        let vise_stage = base.join("stage_vise");
        fs::create_dir_all(vise_stage.join("plugins")).unwrap();
        fs::write(vise_stage.join("plugins").join("ViseOnly.asi"), &vise_pe).unwrap();
        let err = install_stage_dir_to_mods(&vise_stage, &root, false, false).unwrap_err();
        assert!(err.contains("VISE-only"), "unexpected err: {err}");
        assert!(!root.join("mods").join("ViseOnly.asi").exists());

        // 4. Direct `.asi` and folder drops of a VISE-only plugin route into `bin\plugins\` cleanly
        let out = install_local_mod_with_runner(
            &root,
            &vise_stage.join("plugins").join("ViseOnly.asi"),
            &[],
            |_| {},
            |_, _, _| Ok(0),
        )
        .unwrap();
        assert!(out.message.contains("bin\\plugins\\"), "unexpected msg: {}", out.message);
        assert!(root.join("bin").join("plugins").join("ViseOnly.asi").is_file());
        assert!(!root.join("mods").join("ViseOnly.asi").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn vise_bundle_packages_scripts_toggle_and_disable_all_work_cleanly() {
        let base = std::env::temp_dir().join(format!("hurricane_vise_e2e_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");

        // 1. Synthetic VISE Runner Bundle with ViceHook.dll compat + vise-mnk.asi + vise-menu.asi
        let bundle = base.join("VISE-Runner-Bundle-0.9.9-windows-x64");
        fs::create_dir_all(bundle.join("plugins")).unwrap();
        fs::create_dir_all(bundle.join("profiles")).unwrap();
        fs::create_dir_all(bundle.join("scripts").join("lib")).unwrap();
        fs::write(bundle.join("vise_core.dll"), b"core").unwrap();
        fs::write(bundle.join("xinput1_4.dll"), b"proxy").unwrap();
        fs::write(bundle.join("ViceHook.dll"), b"partial-compat-vh").unwrap();
        fs::write(
            bundle.join("vise-bundle.json"),
            r#"{"schema":"vise.bundle_manifest.v1","version":"0.9.9","features":["packages"]}"#,
        )
        .unwrap();
        fs::write(bundle.join("vise.ini"), b"[vise]\nenable_overlay = true\n").unwrap();
        fs::write(bundle.join("profiles").join("1.0.2.1.json"), b"{}").unwrap();
        fs::write(bundle.join("plugins").join("vise-menu.asi"), b"menu").unwrap();
        fs::write(bundle.join("plugins").join("vise-mnk.asi"), b"mnk").unwrap();
        fs::write(bundle.join("scripts").join("lib").join("helper.luau"), b"return {}").unwrap();

        assert!(is_mod_drop(&bundle));
        let b_out = install_local_mod_with_runner(&root, &bundle, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(b_out.message.contains("v0.9.9"), "unexpected msg: {}", b_out.message);
        assert!(is_vise_installed(&root));
        assert!(is_vise_enabled(&root));
        assert!(vise_supports_packages(&root));
        assert_eq!(installed_vise_version(&root).as_deref(), Some("v0.9.9"));
        // Coexistence safeguards: no bin\ViceHook.dll shadow, and vise-mnk.asi paused for TrueKeys
        assert!(!root.join("bin").join("ViceHook.dll").exists());
        assert!(!root.join("bin").join("plugins").join("vise-mnk.asi").exists());
        assert!(root.join("bin").join("plugins").join(".disabled").join("vise-mnk.asi").is_file());
        assert!(root.join("bin").join("plugins").join("vise-menu.asi").is_file());

        // 2. Drop a standalone `.luau` script -> `bin\scripts\`
        let luau_file = base.join("quick_tp.luau");
        fs::write(&luau_file, b"print('hi')").unwrap();
        assert!(is_mod_drop(&luau_file));
        let s_out = install_local_mod_with_runner(&root, &luau_file, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(s_out.message.contains("bin\\scripts\\"), "{}", s_out.message);
        assert!(root.join("bin").join("scripts").join("quick_tp.luau").is_file());

        // 3. Drop a VISE package (`vise.mod.json`) -> `bin\packages\<id>\`
        let pkg_dir = base.join("demo_pkg_archive");
        fs::create_dir_all(pkg_dir.join("scripts")).unwrap();
        fs::write(
            pkg_dir.join("vise.mod.json"),
            r#"{"schema":"vise.mod.v1","id":"demo_pkg","name":"Demo Package","version":"1.0.0","entry":"scripts/main.luau"}"#,
        )
        .unwrap();
        fs::write(pkg_dir.join("scripts").join("main.luau"), b"return true").unwrap();
        assert!(is_mod_drop(&pkg_dir));
        let p_out = install_local_mod_with_runner(&root, &pkg_dir, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(p_out.message.contains("bin\\packages\\demo_pkg\\"), "{}", p_out.message);
        assert!(root.join("bin").join("packages").join("demo_pkg").join("vise.mod.json").is_file());

        // 4. Toggle VISE loader ON <-> OFF, and verify `disable_all_installed_mods` pauses VISE too
        let _ = toggle_vise_loader(&root).unwrap();
        assert!(is_vise_installed(&root) && !is_vise_enabled(&root));
        let _ = toggle_vise_loader(&root).unwrap();
        assert!(is_vise_enabled(&root));
        let disabled_cnt = disable_all_installed_mods(&root).unwrap();
        assert_eq!(disabled_cnt, 1);
        assert!(!is_vise_enabled(&root));

        // 5. Uninstall VISE package & script cleanly
        let _ = uninstall_vise_mod(
            &root,
            crate::config::ModKind::VisePackage,
            "demo_pkg",
            &root.join("bin").join("packages").join("demo_pkg"),
        )
        .unwrap();
        assert!(!root.join("bin").join("packages").join("demo_pkg").exists());
        let _ = uninstall_vise_mod(
            &root,
            crate::config::ModKind::ViseScript,
            "quick_tp.luau",
            &root.join("bin").join("scripts").join("quick_tp.luau"),
        )
        .unwrap();
        assert!(!root.join("bin").join("scripts").join("quick_tp.luau").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mods_get_human_names_group_multifile_and_hide_vise_internals() {
        assert_eq!(prettify_mod_name("trunk_outfits.asi"), "Trunk Outfits");
        assert_eq!(prettify_mod_name("VendreArmes.asi"), "Vendre Armes");
        assert_eq!(prettify_mod_name("awesome-pack_v1.2.3.zip"), "Awesome Pack");
        assert_eq!(prettify_mod_name("vise-menu.asi"), "VISE Trainer Menu");

        let base = std::env::temp_dir().join(format!("hurricane_mod_group_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let mods_dir = root.join("mods");
        let inst_dir = root.join(INSTALLERS_DIR).join("outfit-pack");
        let plugins_dir = root.join("bin").join("plugins");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(inst_dir.join("mods")).unwrap();
        fs::create_dir_all(plugins_dir.join(".disabled")).unwrap();
        fs::write(root.join("bin").join("vise_core.dll"), b"core").unwrap();
        fs::write(root.join("bin").join("xinput1_4.dll"), b"proxy").unwrap();
        // Multi-file installer package -> should collapse into 1 grouped entry "Outfit Pack"
        fs::write(inst_dir.join("Uninstall.bat"), b"@echo off\r\n").unwrap();
        for f in ["PartA.asi", "PartB.asi", "HelperKit.dll"] {
            fs::write(inst_dir.join("mods").join(f), b"bin").unwrap();
            fs::write(mods_dir.join(f), b"bin").unwrap();
        }
        // Internal VISE runtime modules should stay hidden, while vise-menu.asi stays visible as "VISE Trainer Menu"
        for f in ["vise-luau.asi", "vise-vfs.asi", "vise-textures.asi", "vise-menu.asi"] {
            fs::write(plugins_dir.join(f), b"vise").unwrap();
        }
        for f in ["hello.asi", "vise-console.asi", "vise-mnk.asi"] {
            fs::write(plugins_dir.join(".disabled").join(f), b"vise").unwrap();
        }

        let hw = crate::hw::HardwareInfo {
            gpu_name: "Test GPU".into(),
            vendor: crate::hw::GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 16384,
            shared_vram_mb: 0,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w: 2560,
            monitor_h: 1440,
            native_dx12: Default::default(),
        };
        let mut cfg = crate::config::LauncherConfig::load(root.clone(), &hw);
        assert_eq!(cfg.mods.len(), 2, "expected 1 grouped installer mod + VISE Trainer Menu, got {:?}", cfg.mods.iter().map(|m| &m.display_name).collect::<Vec<_>>());
        assert_eq!(cfg.mods[0].display_name, "Outfit Pack");
        assert_eq!(cfg.mods[0].members.len(), 3);
        assert_eq!(cfg.mods[1].display_name, "VISE Trainer Menu");

        // Toggling the grouped mod disables all 3 member files together
        let _ = cfg.toggle_mod(0).unwrap();
        assert!(!cfg.mods[0].enabled);
        for f in ["PartA.asi", "PartB.asi", "HelperKit.dll"] {
            assert!(!mods_dir.join(f).exists());
            assert!(mods_dir.join(format!("{f}.disabled")).is_file());
        }
        let _ = cfg.toggle_mod(0).unwrap();
        assert!(cfg.mods[0].enabled);
        for f in ["PartA.asi", "PartB.asi", "HelperKit.dll"] {
            assert!(mods_dir.join(f).is_file());
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn runtime_github_release_parser_and_update_detector_work() {
        let vh_json = r#"{
            "tag_name": "v0.32.0",
            "html_url": "https://github.com/0x000NULL/vicehook/releases/tag/v0.32.0",
            "assets": [
                {"name": "garage-1.2.0.zip", "digest": "sha256:0000000000000000000000000000000000000000000000000000000000000000", "browser_download_url": "https://github.com/0x000NULL/vicehook/releases/download/v0.32.0/garage-1.2.0.zip"},
                {"name": "ViceHook-0.32.0-windows-x64.zip", "digest": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "browser_download_url": "https://github.com/0x000NULL/vicehook/releases/download/v0.32.0/ViceHook-0.32.0-windows-x64.zip"}
            ]
        }"#;
        let parsed = parse_github_runtime_release(vh_json, "vicehook").unwrap();
        assert_eq!(parsed.0, "v0.32.0");
        assert!(parsed.1.ends_with("ViceHook-0.32.0-windows-x64.zip"));
        assert_eq!(parsed.2, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");

        let sh_json = r#"{
            "tag_name": "v0.11.0",
            "assets": [
                {"name": "ScriptHookVI-SDK-v0.11.0.zip", "digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "browser_download_url": "https://github.com/nanoeray/ScriptHookVI/releases/download/v0.11.0/ScriptHookVI-SDK-v0.11.0.zip"},
                {"name": "ScriptHookVI-v0.11.0.zip", "digest": "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc", "browser_download_url": "https://github.com/nanoeray/ScriptHookVI/releases/download/v0.11.0/ScriptHookVI-v0.11.0.zip"}
            ]
        }"#;
        let sh = parse_github_runtime_release(sh_json, "scripthookvi").unwrap();
        assert_eq!(sh.0, "v0.11.0");
        assert!(sh.1.ends_with("ScriptHookVI-v0.11.0.zip"));

        // Verify update detection for outdated VISE bundle & outdated ViceHook manifest
        let base = std::env::temp_dir().join(format!("hurricane_rt_upd_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("bin")).unwrap();
        fs::create_dir_all(base.join("mods")).unwrap();
        fs::write(base.join("bin").join("vise_core.dll"), b"core").unwrap();
        fs::write(base.join("bin").join("vise-bundle.json"), r#"{"version":"0.9.8"}"#).unwrap();
        fs::write(base.join("mods").join("ViceHook.dll"), b"vh").unwrap();
        let manifest = vec![InstalledModRecord {
            id: "vicehook".into(),
            name: "ViceHook".into(),
            version: "v0.14.2".into(),
            primary_file: "ViceHook.dll".into(),
            catalog_id: Some("vicehook".into()),
            files: vec!["ViceHook.dll".into()],
            installer_dir: None,
        }];
        let cat = builtin_catalog();
        let vh_cm = cat.iter().find(|m| m.id == "vicehook").unwrap();
        let vise_cm = cat.iter().find(|m| m.id == "vise").unwrap();
        assert!(runtime_update_available(&base, vh_cm, &manifest));
        assert!(runtime_update_available(&base, vise_cm, &manifest));

        // Once updated to match catalog version, update badge clears
        fs::write(base.join("bin").join("vise-bundle.json"), r#"{"version":"0.9.9"}"#).unwrap();
        assert!(!runtime_update_available(&base, vise_cm, &manifest));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fallback_installer_slug_links_unmanifested_mod_to_uninstaller() {
        let base = std::env::temp_dir().join(format!("hurricane_inst_fallback_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let mods_dir = root.join("mods");
        let inst_dir = root.join(INSTALLERS_DIR).join("sample-suite");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::create_dir_all(inst_dir.join("mods")).unwrap();
        fs::write(inst_dir.join("Uninstall.bat"), b"@echo off\r\n").unwrap();
        fs::write(inst_dir.join("mods").join("SuitePlugin.asi"), b"asi").unwrap();
        fs::write(mods_dir.join("SuitePlugin.asi"), b"asi").unwrap();

        // No mods-manifest.json at all, yet fallback discovers `sample-suite` and invokes Uninstall.bat
        assert_eq!(find_installer_slug_for_mod(&root, "SuitePlugin.asi").as_deref(), Some("sample-suite"));
        let msg = uninstall_mod_with_progress_and_runner(
            &root,
            "SuitePlugin.asi",
            |_| {},
            |_, script, r| {
                assert_eq!(script, "Uninstall.bat");
                fs::remove_file(r.join("mods").join("SuitePlugin.asi")).unwrap();
                Ok(0)
            },
        )
        .unwrap();
        assert!(msg.contains("Uninstall.bat"));
        assert!(!inst_dir.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sixmods_game_folder_installs_cleanly_and_rejects_rpf_only_manifests() {
        let base = std::env::temp_dir().join(format!("hurricane_6mods_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let mods_dir = root.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"vh").unwrap();

        // 1. Valid `6mods.json` + `game/RealisticTrunks.asi` + `game/RealisticTrunks.ini` + `cover.jpg`
        let valid_src = base.join("valid_src");
        fs::create_dir_all(valid_src.join("game")).unwrap();
        fs::write(
            valid_src.join("6mods.json"),
            r#"{"format":1,"cover":"cover.jpg","operations":[{"op":"add","target":"RealisticTrunks.asi"}]}"#,
        )
        .unwrap();
        fs::write(valid_src.join("INSTALL.txt"), b"copy from game").unwrap();
        fs::write(valid_src.join("cover.jpg"), b"jpg").unwrap();
        let vh_pe = build_synthetic_pe64(&["ViceHook.dll", "KERNEL32.dll"]);
        fs::write(valid_src.join("game").join("RealisticTrunks.asi"), &vh_pe).unwrap();
        fs::write(valid_src.join("game").join("RealisticTrunks.ini"), b"[trunks]\ncapacity=10\n").unwrap();
        let valid_zip = base.join("realistic-trunks.zip");
        zipio::create_zip_from_dir(&valid_src, &valid_zip).unwrap();

        assert!(is_mod_drop(&valid_zip));
        let out = install_local_mod_with_runner(&root, &valid_zip, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(out.message.contains("RealisticTrunks.asi"), "unexpected: {}", out.message);
        assert!(mods_dir.join("RealisticTrunks.asi").is_file());
        assert!(mods_dir.join("RealisticTrunks.ini").is_file());
        assert!(!mods_dir.join("game").exists());
        assert!(!mods_dir.join("6mods.json").exists());
        assert!(!mods_dir.join("cover.jpg").exists());

        // 2. RPF/asset-only `6mods.json` archive is recognized as a drop and rejected with a clear error
        let rpf_src = base.join("rpf_src");
        fs::create_dir_all(rpf_src.join("game").join("update")).unwrap();
        fs::write(
            rpf_src.join("6mods.json"),
            r#"{"format":1,"operations":[{"op":"replace","target":"update/handling.meta"}]}"#,
        )
        .unwrap();
        fs::write(rpf_src.join("game").join("update").join("handling.meta"), b"<meta/>").unwrap();
        let rpf_zip = base.join("asset-patch.zip");
        zipio::create_zip_from_dir(&rpf_src, &rpf_zip).unwrap();

        assert!(is_mod_drop(&rpf_zip));
        let err = install_local_mod_with_runner(&root, &rpf_zip, &[], |_| {}, |_, _, _| Ok(0)).unwrap_err();
        assert!(err.contains("6mods.json"), "unexpected err: {err}");
        assert!(!mods_dir.join("game").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn arbitrary_wrapper_and_vise_in_game_folder_route_correctly() {
        let base = std::env::temp_dir().join(format!("hurricane_wrap_smart_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let mods_dir = root.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"vh").unwrap();

        // 1. Arbitrary author subfolder (`README.txt` + `PutInGameFolder/CustomMod.asi` + `.ini`)
        let wrap = base.join("wrap_src");
        fs::create_dir_all(wrap.join("PutInGameFolder")).unwrap();
        fs::create_dir_all(wrap.join("source")).unwrap();
        fs::write(wrap.join("README.txt"), b"instructions").unwrap();
        fs::write(wrap.join("source").join("main.cpp"), b"int main(){}").unwrap();
        let vh_pe = build_synthetic_pe64(&["ViceHook.dll", "KERNEL32.dll"]);
        fs::write(wrap.join("PutInGameFolder").join("CustomMod.asi"), &vh_pe).unwrap();
        fs::write(wrap.join("PutInGameFolder").join("CustomMod.ini"), b"k=1").unwrap();

        let files = install_stage_dir_to_mods(&wrap, &root, false, false).unwrap();
        assert!(files.iter().any(|f| f == "CustomMod.asi"));
        assert!(files.iter().any(|f| f == "CustomMod.ini"));
        assert!(mods_dir.join("CustomMod.asi").is_file());
        assert!(!mods_dir.join("PutInGameFolder").exists());
        assert!(!mods_dir.join("source").exists());

        // 2. VISE-only `.asi` inside `6mods.json` + `game/` routes cleanly into `bin\plugins\`
        let vise_6 = base.join("vise_6mods");
        fs::create_dir_all(vise_6.join("game")).unwrap();
        fs::write(vise_6.join("6mods.json"), r#"{"format":1,"operations":[]}"#).unwrap();
        let vise_pe = build_synthetic_pe64_with_exports(&["KERNEL32.dll"], &["vise_plugin_init"]);
        fs::write(vise_6.join("game").join("ViseInGame.asi"), &vise_pe).unwrap();
        let out = install_local_mod_with_runner(&root, &vise_6, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(out.message.contains("bin\\plugins\\"), "unexpected: {}", out.message);
        assert!(root.join("bin").join("plugins").join("ViseInGame.asi").is_file());
        assert!(!mods_dir.join("ViseInGame.asi").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn vicelua_scripts_install_from_multiple_layouts_and_toggle_cleanly() {
        let base = std::env::temp_dir().join(format!("hurricane_vlua_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let mods_dir = root.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"vh").unwrap();
        fs::write(mods_dir.join("ViceLua.asi"), b"vl").unwrap();

        // 1. `lua/<mod>/main.lua` layout maps to `mods\scripts\<mod>\main.lua`
        let lua_dir = base.join("lua_layout");
        fs::create_dir_all(lua_dir.join("lua").join("speed_hud")).unwrap();
        fs::write(lua_dir.join("vicemod.json"), r#"{"id":"speed_hud"}"#).unwrap();
        fs::write(lua_dir.join("lua").join("speed_hud").join("main.lua"), b"print('hud')").unwrap();
        let lua_zip = base.join("speed-hud.zip");
        zipio::create_zip_from_dir(&lua_dir, &lua_zip).unwrap();
        assert!(is_mod_drop(&lua_zip));
        let _ = install_local_mod_with_runner(&root, &lua_zip, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(mods_dir.join("scripts").join("speed_hud").join("main.lua").is_file());

        // 2. Single-folder `<mod>/main.lua` preserves `<mod>` folder name
        let folder_zip_src = base.join("folder_src");
        fs::create_dir_all(folder_zip_src.join("weather_ctl")).unwrap();
        fs::write(folder_zip_src.join("weather_ctl").join("main.lua"), b"print('w')").unwrap();
        let folder_zip = base.join("weather-ctl.zip");
        zipio::create_zip_from_dir(&folder_zip_src, &folder_zip).unwrap();
        let _ = install_local_mod_with_runner(&root, &folder_zip, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(mods_dir.join("scripts").join("weather_ctl").join("main.lua").is_file());

        // 3. Single `.lua` file drop wraps into `mods\scripts\<slug>\main.lua`
        let single_lua = base.join("quick_tp.lua");
        fs::write(&single_lua, b"print('tp')").unwrap();
        assert!(is_mod_drop(&single_lua));
        let _ = install_local_mod_with_runner(&root, &single_lua, &[], |_| {}, |_, _, _| Ok(0)).unwrap();
        assert!(mods_dir.join("scripts").join("quick_tp").join("main.lua").is_file());

        // 4. `scan_mods()` detects ViceLua scripts and `toggle_mod` flips `main.lua` <-> `main.lua.disabled`
        let hw = crate::hw::HardwareInfo {
            gpu_name: "Test GPU".into(),
            vendor: crate::hw::GpuVendor::Nvidia,
            device_id: 0,
            vram_mb: 16384,
            shared_vram_mb: 0,
            cpu_threads: 16,
            ram_gb: 32,
            commit_gb: 64,
            monitor_w: 2560,
            monitor_h: 1440,
            native_dx12: Default::default(),
        };
        let mut cfg = crate::config::LauncherConfig::load(root.clone(), &hw);
        let idx = cfg
            .mods
            .iter()
            .position(|m| m.kind == crate::config::ModKind::ViceLuaScript && m.name == "speed_hud")
            .expect("speed_hud ViceLua script scanned");
        let _ = cfg.toggle_mod(idx).unwrap();
        assert!(mods_dir.join("scripts").join("speed_hud").join("main.lua.disabled").is_file());
        assert!(!mods_dir.join("scripts").join("speed_hud").join("main.lua").exists());
        let _ = cfg.toggle_mod(idx).unwrap();
        assert!(mods_dir.join("scripts").join("speed_hud").join("main.lua").is_file());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn vicehook_ini_updates_disabled_preserves_other_sections_and_strips_bom() {
        let base = std::env::temp_dir().join(format!("hurricane_vh_ini_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let mods_dir = base.join("mods");
        fs::create_dir_all(&mods_dir).unwrap();
        fs::write(mods_dir.join("ViceHook.dll"), b"vh").unwrap();

        // 1. Creates ViceHook.ini with [updates] check=0 when missing
        ensure_vicehook_updates_disabled(&base);
        let created = fs::read_to_string(mods_dir.join("ViceHook.ini")).unwrap();
        assert!(created.contains("[updates]") && created.contains("check=0"), "got: {created}");

        // 2. Strips UTF-8 BOM, rewrites check=1 -> check=0, preserves [keys] and comments
        let with_bom = "\u{feff}[keys]\r\nconsole_key=F8\r\n\r\n[updates]\r\ncheck=1\r\n; keep comment\r\n";
        fs::write(mods_dir.join("ViceHook.ini"), with_bom.as_bytes()).unwrap();
        ensure_vicehook_updates_disabled(&base);
        let raw = fs::read(mods_dir.join("ViceHook.ini")).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]), "BOM must be stripped");
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("console_key=F8"), "lost [keys]: {text}");
        assert!(text.contains("check=0") && !text.contains("check=1"), "check not disabled: {text}");
        assert!(text.contains("; keep comment"), "lost comment: {text}");

        let _ = fs::remove_dir_all(&base);
    }
}
