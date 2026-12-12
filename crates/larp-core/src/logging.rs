//! One tracing setup for every binary.
//!
//! Filter with `LARP_LOG` (falls back to `RUST_LOG`), e.g.
//! `LARP_LOG=larp_loader=trace,info`. A plain release build logs info
//! and above whatever the filter asks for; a build with the `diagnostics`
//! feature can log every level and by default logs the layer's own debug
//! lines too.
//!
//! # Levels
//!
//! - `error`: something failed and has consequences the layer cannot
//!   cover (the device is removed, a call with no fallback fails).
//! - `warn`: something went wrong or is not supported and the layer fell
//!   back in a way that may show (a feature refused, a file missing, a view
//!   left null). Once per kind, with a count if it repeats; never for an
//!   expected event.
//! - `info`, what a release build shows: what is running (build, console,
//!   title, device, the settings and switches in effect, the upscaler),
//!   milestones (the world is running, the title exited), and the periodic
//!   frame line with the presents' timing. A few dozen lines at the start,
//!   then a few lines each report.
//! - `debug`, what a diagnostics build shows: the periodic reports of
//!   counters, once-per-kind notes, the debugging switches' states, and
//!   events that come at most a few hundred times a run.
//! - `trace`: one line per object, call or frame beyond that; shown only
//!   when `LARP_LOG` asks for it.
//!
//! # Form
//!
//! - A message starts with its subject and a colon (`copy queue: ...`,
//!   `pipelines: ...`): the thing it is about, in plain words, not the
//!   module, which the target already names.
//! - Then what happened, in plain words. A report says what it counts and
//!   over what (`per frame`, `since the last line`).
//! - Every number has a label and a unit (`sent 12.3 MB/frame`,
//!   `waited 0.4 ms`); identifiers are fields (`hash=...`).
//! - No history and no commentary: no "as before", run names, or why the
//!   code is as it is. That is for comments.
//! - A count that shows a wrong premise when it is not 0 says `expected 0`.
//! - A long report continues on lines indented two spaces; no line much
//!   past 200 characters.

use std::io::{self, Write};
use std::sync::OnceLock;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// The filter without `LARP_LOG`: info, and in a diagnostics build the
/// debug lines of the layer's own crates (every target starting `larp`).
const DEFAULT: &str = if cfg!(feature = "diagnostics") {
    "info,larp=debug"
} else {
    "info"
};

/// Cached `%USERPROFILE%` path (e.g. `C:\Users\Alice`) and its masked replacement
/// (`C:\Users\<user>`), read once at process start so log redaction never touches
/// environment locks on the hot path.
fn profile_redaction() -> Option<&'static (String, String)> {
    static PAIR: OnceLock<Option<(String, String)>> = OnceLock::new();
    PAIR.get_or_init(|| {
        let raw = std::env::var("USERPROFILE").ok()?;
        let trimmed = raw.trim().trim_end_matches(['\\', '/']);
        if trimmed.is_empty() {
            return None;
        }
        let sep = trimmed.rfind(['\\', '/'])?;
        let parent = &trimmed[..=sep];
        let masked = format!("{parent}<user>");
        Some((trimmed.to_owned(), masked))
    })
    .as_ref()
}

/// Convenience helper for `println!` / `eprintln!` sites that print a path
/// outside the `tracing` subscriber (masks `%USERPROFILE%` / `X:\Users\<name>`).
pub fn redact_path(path: &std::path::Path) -> String {
    let raw = path.display().to_string();
    let profile = profile_redaction().map(|(a, b)| (a.as_str(), b.as_str()));
    redact_user_paths(&raw, profile)
}

/// Masks Windows profile usernames in log text (`C:\Users\Name\...` ->
/// `C:\Users\<user>\...` and any explicit `%USERPROFILE%` prefix) so players
/// sharing `play.log` in Discord or issue reports never accidentally expose
/// their Windows account name.
pub fn redact_user_paths(input: &str, profile: Option<(&str, &str)>) -> String {
    let mut out = if let Some((raw, masked)) = profile {
        replace_ascii_icase(input, raw, masked)
    } else {
        input.to_owned()
    };
    out = mask_users_segments(&out);
    out
}

fn replace_ascii_icase(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || haystack.len() < needle.len() {
        return haystack.to_owned();
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0usize;
    let mut last = 0usize;
    while i + nb.len() <= hb.len() {
        if hb[i..i + nb.len()].eq_ignore_ascii_case(nb) {
            // Avoid matching partial folder names (e.g. `C:\Users\Al` inside `C:\Users\Alice`).
            let next_ok = hb.get(i + nb.len()).is_none_or(|&b| {
                matches!(b, b'\\' | b'/' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b':')
            });
            if next_ok {
                out.push_str(&haystack[last..i]);
                out.push_str(replacement);
                i += nb.len();
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if last == 0 {
        return haystack.to_owned();
    }
    out.push_str(&haystack[last..]);
    out
}

fn mask_users_segments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut last = 0usize;
    let mut i = 0usize;
    while i + 7 <= bytes.len() {
        let sep_before = bytes[i] == b'\\' || bytes[i] == b'/';
        let sep_after = bytes[i + 6] == b'\\' || bytes[i + 6] == b'/';
        // Require a Windows drive prefix (`X:\Users\`) so URLs like `https://users/...` are untouched.
        let has_drive = i >= 2 && bytes[i - 1] == b':' && bytes[i - 2].is_ascii_alphabetic();
        if has_drive && sep_before && sep_after && bytes[i + 1..i + 6].eq_ignore_ascii_case(b"users") {
            let name_start = i + 7;
            let mut name_end = name_start;
            while name_end < bytes.len()
                && !matches!(
                    bytes[name_end],
                    b'\\' | b'/' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b':'
                )
            {
                name_end += 1;
            }
            let seg = &input[name_start..name_end];
            if !seg.is_empty() && seg != "<user>" && seg != "Public" && seg != "Default" {
                let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
                buf.push_str(&input[last..name_start]);
                buf.push_str("<user>");
                last = name_end;
                i = name_end;
                continue;
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[last..]);
            buf
        }
        None => input.to_owned(),
    }
}

#[derive(Clone, Copy)]
struct PrivacyStderr;

struct PrivacyStderrWriter;

impl<'a> MakeWriter<'a> for PrivacyStderr {
    type Writer = PrivacyStderrWriter;

    fn make_writer(&'a self) -> Self::Writer {
        PrivacyStderrWriter
    }
}

impl Write for PrivacyStderrWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Ok(text) = std::str::from_utf8(buf) else {
            return io::stderr().write(buf);
        };
        let profile = profile_redaction().map(|(a, b)| (a.as_str(), b.as_str()));
        // Fast path: skip allocation when the line cannot contain a user profile path.
        let may_match_users = text.as_bytes().windows(5).any(|w| w.eq_ignore_ascii_case(b"users"));
        let may_match_profile = profile.is_some_and(|(raw, _)| {
            text.len() >= raw.len()
                && text.as_bytes().windows(raw.len()).any(|w| w.eq_ignore_ascii_case(raw.as_bytes()))
        });
        if !may_match_users && !may_match_profile {
            return io::stderr().write(buf);
        }
        let redacted = redact_user_paths(text, profile);
        io::stderr().write_all(redacted.as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stderr().flush()
    }
}

pub fn init() {
    let filter = std::env::var("LARP_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT));
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(PrivacyStderr),
        )
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::redact_user_paths;

    #[test]
    fn redacts_windows_user_paths_without_altering_game_dirs_or_urls() {
        assert_eq!(
            redact_user_paths(r"path=C:\Users\Alice\Desktop\Hurricane\mods\Mod.asi", None),
            r"path=C:\Users\<user>\Desktop\Hurricane\mods\Mod.asi"
        );
        assert_eq!(
            redact_user_paths(r"settings C:\Users\Jane Doe\Downloads\Hurricane\data\7952987A\settings.ini", None),
            r"settings C:\Users\<user>\Downloads\Hurricane\data\7952987A\settings.ini"
        );
        assert_eq!(
            redact_user_paths(
                r"dir=D:\Profiles\John Doe\AppData\Local\cache",
                Some((r"D:\Profiles\John Doe", r"D:\Profiles\<user>")),
            ),
            r"dir=D:\Profiles\<user>\AppData\Local\cache"
        );
        assert_eq!(
            redact_user_paths(r"folder=C:\Games\Hurricane\bin\shader-replace https://users/example", None),
            r"folder=C:\Games\Hurricane\bin\shader-replace https://users/example"
        );
    }
}
