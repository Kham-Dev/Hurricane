//! `hurricane-builder <the game's exe> <the PC program> [<the version's name>]`: makes the game's program into one Windows starts
//! (`hurricane_dx12::system::program`, docs/PC_SYSTEM.md). The new file belongs beside `hurricane_dx12.dll`, in which it begins, and stays on this computer: it is the player's own game.
use std::path::Path;
use std::process::ExitCode;

use hurricane_dx12::system::program;
use hurricane_dx12::title;

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let (exe, out, name) = match &arguments[..] {
        [cmd, exe, out] if cmd == "pc-program" || cmd == "build" => (exe, out, String::new()),
        [cmd, exe, out, name] if cmd == "pc-program" || cmd == "build" => {
            (exe, out, name.to_string_lossy().into_owned())
        }
        [exe, out] => (exe, out, String::new()),
        [exe, out, name] => (exe, out, name.to_string_lossy().into_owned()),
        _ => {
            eprintln!("Usage: hurricane-builder <{}> <output.exe> [build_tag]", title::PROGRAM);
            return ExitCode::from(2);
        }
    };
    match make(exe.as_ref(), out.as_ref(), &name) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// Writes the program, unless it is there already.
fn make(exe: &Path, out: &Path, name: &str) -> Result<(), String> {
    let of = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let bytes = std::fs::read(exe).map_err(|e| of(exe, e))?;
    let hash = blake3::hash(&bytes);
    if hash.to_hex().as_str() != title::BUILD {
        return Err(format!("{} is not the build of the game this is for (its BLAKE3 is {hash}, not {})", exe.display(), title::BUILD));
    }
    let made = program::make(&bytes, *hash.as_bytes(), name, &program::windows_has)?;
    println!("asks Windows for {} functions, us for {}", made.from_windows, made.from_us);
    if std::fs::read(out).is_ok_and(|there| there == made.bytes) {
        println!("{} is up to date", out.display());
        return Ok(());
    }
    // (Whole or not at all.)
    let new = out.with_extension("new");
    std::fs::write(&new, &made.bytes).map_err(|e| of(&new, e))?;
    std::fs::rename(&new, out).map_err(|e| of(out, e))?;
    println!("wrote {} ({} bytes)", out.display(), made.bytes.len());
    Ok(())
}
