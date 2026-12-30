//! From Windows' first call into our library to the engine's own entry point (`docs/PC_SYSTEM.md`, "The start").
//!
//! The game's program starts like any other: Windows maps it and calls its entry point. In the PC version of the file that one is ours
//! ([`crate::system::program`]), so all the parts of the engine that reached for the console are replaced while nothing of it has run, on the thread
//! its own beginning runs on. Then that thread goes on there.
//!
//! The order counts. What aims the engine's instructions elsewhere comes before what copies some of them; the settings before whom they concern;
//! the card before the renderer; and last the system, which fills in what the program asks others for.
use std::path::PathBuf;

use larp_core::Config;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

use crate::system::{self, Game};
use crate::{dlss, engine, mods, panels, render, scale, scene, session, settings, streamline, title};

/// Everything of ours is in place when this comes back: with where the thread goes on, at the engine's own entry point. If the game cannot start, the
/// process ends here and says why.
pub fn begin() -> usize {
    larp_core::logging::init();
    tracing::info!(
        "Hurricane Native DX12 Core, build {}",
        option_env!("LARP_BUILD")
            .or(option_env!("HURRICANE_BUILD_ID"))
            .unwrap_or("Hurricane-v2.0.0-dev")
    );
    let why = match std::panic::catch_unwind(set_up) {
        Ok(Ok(Some(entry))) => return entry,
        // (It was started to do something for the game, and that is done.)
        Ok(Ok(None)) => system::gone(0),
        Ok(Err(why)) => mods::blamed(why),
        // (What it was stands in the panic's own message.)
        Err(_) => "something of ours failed while starting".into(),
    };
    tracing::error!("the game cannot start: {why}");
    // (Without what was to be compiled before play it starts all the same, and is waiting.)
    if render::only_compiles().is_none() {
        tell(&why);
    }
    system::gone(1)
}

/// Says it in a window if nobody can read the log.
fn tell(why: &str) {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    // SAFETY: plain calls, with texts that have an end.
    unsafe {
        if GetStdHandle(STD_ERROR_HANDLE).is_null() {
            let (text, name) = (wide(&format!("The game cannot start: {why}.")), wide("Hurricane"));
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), name.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }
}

/// Where everything is.
struct Folders {
    /// The game's own files.
    game: PathBuf,
    /// Ours beside the program.
    program: PathBuf,
    /// What the player would miss: saves, settings, what else the game keeps.
    data: PathBuf,
    /// What can be made again.
    cache: Config,
}

impl Folders {
    fn find() -> Result<Folders, String> {
        let config = Config::load().map_err(said)?;
        let program = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned())).ok_or("the program does not know where it is")?;
        // The game's folder is the one named, else that of the program.
        let game = config.game_dir.clone().unwrap_or_else(|| program.clone());
        if !game.join(title::PROGRAM).is_file() {
            return Err(format!("the game's files are not in {} (LARP_GAME_DIR names their folder)", game.display()));
        }
        let data = config.data_subdir(&format!("{:08X}", title::ID)).map_err(said)?;
        Ok(Folders { game, program, data, cache: config })
    }

    /// A folder of the player's, which is there afterwards.
    fn kept(&self, name: &str) -> Result<PathBuf, String> {
        let folder = self.data.join(name);
        std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        Ok(folder)
    }

    fn made(&self, name: &str) -> Result<PathBuf, String> {
        self.cache.cache_subdir(name).map_err(said)
    }
}

fn said(why: impl Into<Box<dyn std::error::Error>>) -> String {
    let why = why.into();
    let causes = std::iter::successors(Some(&*why), |e| e.source());
    causes.map(ToString::to_string).collect::<Vec<_>>().join(": ")
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|text| !text.trim().is_empty())
}

/// The game as the system is told of it.
fn game(at: &Folders) -> Result<Game, String> {
    // The engine has its settings for two consoles, and asks which of them it is on: the larger one's are the usual, `LARP_CONSOLE=series-s` asks for
    // the smaller one's, which cost less.
    let small = variable("LARP_CONSOLE").is_some_and(|which| which.trim().eq_ignore_ascii_case("series-s"));
    // The add-ons the player has, as they name them.
    let owned = variable("LARP_OWNED").or_else(|| variable("LARP_XSTORE_LOCAL_DURABLE_IDS")).unwrap_or_default();
    // Textures are kept as they are once unpacked, up to so many bytes.
    let gigabytes = variable("LARP_DSTORAGE_CACHE_GB").and_then(|text| text.trim().parse::<u64>().ok()).unwrap_or(20);
    Ok(Game {
        id: title::ID,
        folder: at.game.clone(),
        temporary: at.kept("temp")?,
        unpacked: if gigabytes == 0 { None } else { Some((at.made("dstorage")?, gigabytes.saturating_mul(1 << 30))) },
        saves: at.kept("saves")?,
        storage: at.kept("storage")?,
        storage_bytes: title::STORAGE_BYTES,
        model: if small { "Xbox Series S" } else { "Xbox Series X" },
        owned: owned.split(',').map(|id| id.trim().to_owned()).filter(|id| !id.is_empty()).collect(),
        copies: at.made("images")?,
        answers: hurricane_input::imports().into_iter().chain(hurricane_sound::imports()).collect(),
        messages: |window, message, wparam, lparam| hurricane_input::window_message(window as isize, message, wparam, lparam),
        stop: hurricane_input::shut_down,
        says: hurricane_sound::line,
        stream_budget: variable("LARP_STREAM_BUDGET_MB").and_then(|text| text.trim().parse::<u64>().ok()).map(|mb| mb << 20),
    })
}

/// Where the game begins; nothing: this process is not for playing.
fn set_up() -> Result<Option<usize>, String> {
    system::after_the_one_before();
    system::process();
    let own = system::program::own().ok_or("this is not the game's PC program (`hurricane-builder` makes it)")?;
    let is = own.hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    if is != title::BUILD {
        return Err(format!("the program was made from another build of the game ({is})"));
    }
    if !own.name.is_empty() {
        tracing::info!("this version: {}", own.name);
    }
    let at = Folders::find()?;
    tracing::info!("the game's files: {}; the player's: {}; what can be made again: {}", at.game.display(), at.data.display(), at.cache.cache_dir.display());
    let programs = variable("LARP_PC_RENDER_PACK").map(PathBuf::from).unwrap_or_else(|| {
        let d3d12 = at.program.join("D3D12").join("render.pack");
        if d3d12.is_file() {
            d3d12
        } else {
            at.program.join("render.pack")
        }
    });
    let places = render::Places {
        programs,
        pipelines: at.made("pipelines")?,
    };
    if let Some(threads) = render::only_compiles() {
        render::card()?;
        return render::compile_everything(&places, threads).map(|()| None);
    }
    if !system::alone(&at.data)? {
        tracing::warn!("the game runs already, with what is in {}: it is in front now", at.data.display());
        return Ok(None);
    }
    // Snapshot the main title PE spans BEFORE loading mods so mod VirtualQuery probes
    // hit the lock-free cache immediately (even from early DllMain/worker threads).
    // SAFETY: GetModuleHandleW(NULL) returns the process image base without taking a ref.
    let main_base = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } as usize;
    let live_size_of_image = pe_size_of_image(main_base).unwrap_or(own.info.size_of_image);
    mods::register_title_image(main_base, live_size_of_image as usize);
    // If VISE loaded early via bin\xinput1_4.dll, accelerate its VirtualQuery IAT and align its
    // SizeOfImage check immediately so it attaches on the first tick instead of scanning forever.
    mods::patch_loaded_module("vise_core.dll");
    let _ = mods::patch_vise_image_size_gate(live_size_of_image);
    // (Others' changes go into the program as it is, before ours.)
    mods::load_mods();
    let image = larp_loader::own_program(own.info, at.game.join(title::PROGRAM)).map_err(said)?;
    let base = image.base();
    streamline::set_camera_source(title::BUILD, base);
    settings::load(at.data.join("settings.ini"));
    let _ = larp_core::storage::log_once(&at.game);
    crashes(&at, base);
    let game = game(&at)?;
    session::begins(&game, &at.data);
    let truekeys = load_truekeys(&at.program);
    let host = hurricane_input::Host {
        image: image.clone(),
        frame: render::frames::now,
        world_drawn: render::frames::world_drawn,
        held_out: panels::open,
        native_controls: truekeys.is_some(),
    };
    // SAFETY: the program of this build, by the hash of the file it was made from; nothing of it has run, and this is its first thread.
    unsafe {
        engine::fast_simulation::verify_before_reloc(base);
        engine::scene_queue::room(base);
        engine::threads::recording_threads(base);
        render::wine::configure_vkd3d();
        streamline::start(&at.program);
        render::card()?;
        if let Some(device) = render::device() {
            streamline::device(&device);
            crate::fsrfg::start(&device, &at.program);
        }
        dlss::start(&at.program, &at.kept("temp")?);
        scale::install(base)?;
        start_ultrawide(base, &at.program, &at.game);
        hurricane_sound::install(base, hurricane_sound::Host::from_env())?;
        engine::install(base)?;
        // Invoke direct-init exports after core engine entry checks pass (mods may chain-hook shared locks).
        mods::run_deferred_inits(base, larp_loader::title_tls_index().unwrap_or(0));
        settings::install(base)?;
        render::install(base, &places)?;
        render::rr::filters_off(base);
        panels::install();
        // (Only with `LARP_SCENE`: a test's.)
        scene::install(base, image.info(), &game.temporary);
        system::install(title::BUILD, base, game)?;
        hurricane_input::install(base, host)?;
        // If VISE loaded lazily during hurricane_input::install via bin\xinput1_4.dll, accelerate
        // its VirtualQuery IAT and align its SizeOfImage gate before entering the title.
        mods::patch_loaded_module("vise_core.dll");
        let _ = mods::patch_vise_image_size_gate(live_size_of_image);
        // Install last: verifies whole-function hashes so any earlier engine hooks are respected.
        engine::fast_simulation::install(base)?;
        engine::finish(base, image.info());
    }
    // Now that Windows loader, D3D12 Agility SDK, and all internal PE scanners have completed,
    // restore in-memory `OptionalHeader.SizeOfImage` to the stock title's value (`0x0B06D000`)
    // so every mod/ASI checking PE build fingerprints matches automatically on Native DX12.
    let effective_size_of_image = restore_pe_size_of_image(main_base, live_size_of_image, image.info().size_of_image);
    let mut libraries = system::libraries().to_vec();
    if let Some(tk) = truekeys {
        if patch_truekeys_image_size_gate(tk.base(), tk.info().size_of_image as usize, effective_size_of_image) {
            libraries.push(("truekeys.dll".to_owned(), tk));
        } else {
            tracing::warn!("truekeys: SizeOfImage gate could not be aligned; skipping truekeys.dll entry");
        }
    }
    let programs: Vec<_> = std::iter::once((title::PROGRAM, &image)).chain(libraries.iter().map(|(name, library)| (&**name, library))).collect();
    // (Only with `LARP_PC_CENSUS`.)
    system::census::install(&programs)?;
    tracing::info!("everything is in place; the game begins");
    // SAFETY: all that the program and its libraries ask for is filled in.
    unsafe { image.enter(&libraries, || {}) }.map(Some).map_err(said)
}

/// Applies built-in `larp-ultrawide` any-resolution/aspect/HUD/pause-map patches synchronously
/// in-process for non-`TITLE_SIZES` outputs (21:9, 32:9, 16:10, 3:2, 4:3) or `LARP_ULTRAWIDE=1`.
/// Leaves render pools/budgets owned by `system::memory` & `engine::budget` (`hosted = true`)
/// and skips `D3D12XboxCreateDevice` lighting shader hooks (`render.pack` handles <= 4096 px wide).
fn start_ultrawide(base: usize, program_dir: &std::path::Path, game_dir: &std::path::Path) {
    let toggled = variable("LARP_ULTRAWIDE").is_some_and(|v| v.trim() == "1");
    let requested = settings::requested_output();
    let custom = match requested {
        Some((w, h)) if larp_game::settings::title_lists(w, h) => {
            if toggled {
                tracing::info!("ultrawide: explicit {w}x{h} is a listed 16:9 size; LARP_ULTRAWIDE ignored");
            }
            return;
        }
        Some(size) => Some(size),
        None if toggled => None,
        None => return,
    };
    if let Some((w, h)) = custom
        && !larp_ultrawide::host_covers_size((w, h))
    {
        tracing::warn!(
            width = w,
            height = h,
            "ultrawide: {w}x{h} exceeds hosted Native DX12 pool limits; keeping listed resolution"
        );
        return;
    }
    let dir = program_dir.join("ultrawide");
    let started = larp_ultrawide::apply_in_process(base, dir, Some(game_dir.to_path_buf()), custom, true);
    if started.patching
        && let Some(output) = started.res
    {
        let ui = started.ui.unwrap_or(output);
        settings::set_ultrawide(output, ui);
        tracing::info!(
            output = format_args!("{}x{}", output.0, output.1),
            ui = format_args!("{}x{}", ui.0, ui.1),
            hosted = started.hosted,
            toggled,
            "ultrawide: in-process Native DX12 patches active (camera aspect, HUD scale, pause map)"
        );
    } else {
        tracing::warn!(
            res = ?started.res,
            hosted = started.hosted,
            "ultrawide: patches were not applied in Native DX12; falling back to listed output size"
        );
    }
}

/// Restores the in-memory `OptionalHeader.SizeOfImage` of `hurricane-native.exe` back to the
/// unpatched title's `orig_size` (`0x0B06D000`) after Windows/D3D12 Agility SDK initialization
/// so every `.asi`/`.dll` mod that validates PE build fingerprints matches automatically.
/// Opt-out via `LARP_RESTORE_IMAGE_SIZE=0`. Returns the active in-memory `SizeOfImage`.
fn restore_pe_size_of_image(base: usize, live_size: u32, orig_size: u32) -> u32 {
    if base == 0 || live_size == orig_size || orig_size < 0x1000 {
        return live_size;
    }
    if variable("LARP_RESTORE_IMAGE_SIZE")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
    {
        tracing::info!("mods: in-memory OptionalHeader.SizeOfImage restore disabled (LARP_RESTORE_IMAGE_SIZE=0)");
        return live_size;
    }
    // SAFETY: `base` is the live process PE image base (`GetModuleHandleW(NULL)`), validated below.
    unsafe {
        if (base as *const u16).read_unaligned() != 0x5A4D {
            return live_size;
        }
        let pe_off = ((base + 0x3C) as *const u32).read_unaligned() as usize;
        if pe_off == 0 || pe_off > 0x1000 || ((base + pe_off) as *const u32).read_unaligned() != 0x0000_4550 {
            return live_size;
        }
        let field = (base + pe_off + 24 + 56) as *mut u32;
        if field.read_unaligned() != live_size {
            return field.read_unaligned();
        }
        use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
        let mut old_prot: u32 = 0;
        if VirtualProtect(field.cast(), 4, PAGE_READWRITE, &mut old_prot) == 0 {
            tracing::warn!("mods: VirtualProtect failed while restoring OptionalHeader.SizeOfImage");
            return live_size;
        }
        field.write_unaligned(orig_size);
        let mut _tmp = 0u32;
        let _ = VirtualProtect(field.cast(), 4, old_prot, &mut _tmp);
        tracing::info!(
            from = format_args!("{live_size:#x}"),
            to = format_args!("{orig_size:#x}"),
            "mods: restored in-memory OptionalHeader.SizeOfImage for universal mod/ASI build compatibility"
        );
        orig_size
    }
}

/// Reads live `OptionalHeader.SizeOfImage` from a mapped PE image base.
fn pe_size_of_image(base: usize) -> Option<u32> {
    if base == 0 {
        return None;
    }
    // SAFETY: `base` is the process PE image base from `GetModuleHandleW(NULL)`.
    unsafe {
        if (base as *const u16).read_unaligned() != 0x5A4D {
            return None;
        }
        let pe_off = ((base + 0x3C) as *const u32).read_unaligned() as usize;
        if pe_off == 0 || pe_off > 0x1000 {
            return None;
        }
        if ((base + pe_off) as *const u32).read_unaligned() != 0x0000_4550 {
            return None;
        }
        let sz = ((base + pe_off + 24 + 56) as *const u32).read_unaligned();
        (sz >= 0x1000).then_some(sz)
    }
}

/// Resolves a named export from a mapped PE image in memory (`base..base + size`) without
/// requiring the image to be registered in Windows's loader module list.
fn find_pe_export(base: usize, size: usize, target: &[u8]) -> Option<usize> {
    if base == 0 || size < 0x100 {
        return None;
    }
    // SAFETY: bounds-checked reads inside the mapped PE image `base..base + size`.
    unsafe {
        if (base as *const u16).read_unaligned() != 0x5A4D {
            return None;
        }
        let pe = ((base + 0x3C) as *const u32).read_unaligned() as usize;
        if pe.checked_add(0x90)? > size || ((base + pe) as *const u32).read_unaligned() != 0x0000_4550 {
            return None;
        }
        let magic = ((base + pe + 0x18) as *const u16).read_unaligned();
        let data_dir_off = if magic == 0x20B { 0x88 } else { 0x78 };
        let exp_rva = ((base + pe + data_dir_off) as *const u32).read_unaligned() as usize;
        let exp_size = ((base + pe + data_dir_off + 4) as *const u32).read_unaligned() as usize;
        if exp_rva == 0 || exp_size < 40 || exp_rva.checked_add(40)? > size {
            return None;
        }
        let exp = base + exp_rva;
        let num_names = ((exp + 24) as *const u32).read_unaligned() as usize;
        let funcs_rva = ((exp + 28) as *const u32).read_unaligned() as usize;
        let names_rva = ((exp + 32) as *const u32).read_unaligned() as usize;
        let ords_rva = ((exp + 36) as *const u32).read_unaligned() as usize;
        if names_rva.checked_add(num_names.checked_mul(4)?)? > size
            || ords_rva.checked_add(num_names.checked_mul(2)?)? > size
        {
            return None;
        }
        for i in 0..num_names {
            let name_rva = ((base + names_rva + i * 4) as *const u32).read_unaligned() as usize;
            if name_rva == 0 || name_rva >= size {
                continue;
            }
            let max_len = (size - name_rva).min(256);
            let raw = std::slice::from_raw_parts((base + name_rva) as *const u8, max_len);
            let len = raw.iter().position(|&b| b == 0)?;
            if &raw[..len] == target {
                let ord = ((base + ords_rva + i * 2) as *const u16).read_unaligned() as usize;
                let fn_off = funcs_rva.checked_add(ord.checked_mul(4)?)?;
                if fn_off.checked_add(4)? > size {
                    return None;
                }
                let fn_rva = ((base + fn_off) as *const u32).read_unaligned() as usize;
                if fn_rva == 0 || fn_rva >= size || (fn_rva >= exp_rva && fn_rva < exp_rva + exp_size) {
                    return None;
                }
                return Some(base + fn_rva);
            }
        }
        None
    }
}

/// Aligns `truekeys_dll_main`'s expected `OptionalHeader.SizeOfImage` with
/// `hurricane-native.exe`'s live `SizeOfImage` (which appends `.pcdata` and `.pctext`),
/// preferring the C-ABI export on Hurricane-built `truekeys.dll` and falling back to
/// the in-memory immediate patch for stock upstream DLLs.
fn patch_truekeys_image_size_gate(tk_base: usize, tk_size: usize, live_size_of_image: u32) -> bool {
    const ORIG_SIZE: u32 = 0x0B06_D000;
    if live_size_of_image == ORIG_SIZE || tk_base == 0 || tk_size < 0x1000 {
        return true;
    }
    if let Some(setter_addr) = find_pe_export(tk_base, tk_size, b"hurricane_truekeys_set_expected_image_size") {
        // SAFETY: exported `extern "C" fn(u32)` inside mapped `truekeys.dll` before DllMain runs.
        let setter: unsafe extern "C" fn(u32) = unsafe { std::mem::transmute(setter_addr) };
        unsafe { setter(live_size_of_image) };
        tracing::info!(
            from = format_args!("{ORIG_SIZE:#x}"),
            to = format_args!("{live_size_of_image:#x}"),
            "truekeys: aligned SizeOfImage gate via C-ABI export for Hurricane Native DX12 executable"
        );
        return true;
    }
    // Exact instruction in `truekeys_dll_main`: `cmpl $0x0b06d000, 0x50(%rax,%rcx)`
    const NEEDLE: [u8; 8] = [0x81, 0x7c, 0x08, 0x50, 0x00, 0xd0, 0x06, 0x0b];
    // Scan only the first 512 KiB of `.text` (well within mapped image).
    let scan_len = tk_size.min(0x80000);
    // SAFETY: `tk_base..tk_base + scan_len` is the freshly mapped `truekeys.dll` image.
    let slice = unsafe { std::slice::from_raw_parts(tk_base as *const u8, scan_len) };
    let Some(pos) = slice.windows(NEEDLE.len()).position(|w| w == NEEDLE) else {
        tracing::warn!(
            live_size = format_args!("{live_size_of_image:#x}"),
            "truekeys: SizeOfImage gate signature not found; native controls may not initialize on extended image"
        );
        return false;
    };
    let imm_addr = tk_base + pos + 4;
    let mut old_prot: u32 = 0;
    // SAFETY: valid 4-byte immediate inside mapped `truekeys.dll` code section before DllMain runs.
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        if VirtualProtect(imm_addr as *const _, 4, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            tracing::warn!("truekeys: VirtualProtect failed while patching SizeOfImage gate");
            return false;
        }
        (imm_addr as *mut u32).write_unaligned(live_size_of_image);
        let mut _tmp = 0u32;
        let _ = VirtualProtect(imm_addr as *const _, 4, old_prot, &mut _tmp);
        let _ = FlushInstructionCache(GetCurrentProcess(), imm_addr as *const _, 4);
    }
    tracing::info!(
        rva = format_args!("{:#x}", pos),
        from = format_args!("{ORIG_SIZE:#x}"),
        to = format_args!("{live_size_of_image:#x}"),
        "truekeys: aligned SizeOfImage gate for Hurricane Native DX12 executable"
    );
    true
}

/// Loads `bin\truekeys\truekeys.dll` when `LARP_TRUEKEYS=1` is active, preparing it inside
/// `bin\truekeys\` so `GetModuleFileNameW` natively finds `truekeys.ini` and `input_icons_truekeys.gfx`.
fn load_truekeys(program_dir: &std::path::Path) -> Option<larp_loader::LoadedImage> {
    let wanted = variable("LARP_TRUEKEYS")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"));
    if !wanted {
        return None;
    }
    let tk_dir = program_dir.join("truekeys");
    let tk_path = tk_dir.join("truekeys.dll");
    if !tk_path.is_file() {
        return None;
    }
    struct TkResolver;
    impl larp_loader::ImportResolver for TkResolver {
        fn resolve(&self, dll: &str, symbol: &larp_pe::ImportSymbol) -> larp_loader::Resolution {
            if dll.eq_ignore_ascii_case("amd_fidelityfx_loader_xbox_original.dll")
                && let larp_pe::ImportSymbol::Name { name, .. } = symbol
                && let Some(addr) = dlss::function(name)
            {
                return larp_loader::Resolution::Found {
                    address: addr,
                    provenance: larp_loader::Provenance::Hle,
                };
            }
            if let Some(addr) = system::program::of_windows(dll, symbol) {
                return larp_loader::Resolution::Found {
                    address: addr,
                    provenance: larp_loader::Provenance::Host,
                };
            }
            larp_loader::Resolution::Missing
        }
    }
    let loaded = std::fs::read(&tk_path)
        .map_err(|e| format!("{}: {e}", tk_path.display()))
        .and_then(|bytes| larp_loader::prepare(&bytes).map_err(|e| e.to_string()))
        .and_then(|prep| larp_loader::load(&prep, &tk_dir).map_err(|e| e.to_string()));
    match loaded {
        Ok(img) => match img.bind_imports(&TkResolver, larp_loader::UnimplementedPolicy::ReturnZero) {
            Ok(report) if report.missing.is_empty() => {
                hurricane_input::register_truekeys_image(img.base(), img.info().size_of_image as usize);
                tracing::info!(
                    base = format_args!("{:#x}", img.base()),
                    "truekeys: loaded native PC controls from bin\\truekeys\\truekeys.dll"
                );
                Some(img)
            }
            Ok(report) => {
                tracing::warn!(
                    missing = report.missing.len(),
                    "truekeys: unresolved imports on bin\\truekeys\\truekeys.dll; falling back to built-in KB+M"
                );
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, "truekeys: failed to bind imports; falling back to built-in KB+M");
                None
            }
        },
        Err(why) => {
            tracing::warn!("truekeys: failed to load {}: {why}; falling back to built-in KB+M", tk_path.display());
            None
        }
    }
}

/// What a crash leaves behind for whoever looks for its cause.
fn crashes(at: &Folders, base: usize) {
    larp_loader::report_crashes();
    larp_loader::log_crashes_to(at.data.join("crashes.log"));
    let frame_ctx_on = larp_loader::enable_frame_batch_take(title::BUILD, base).is_some();
    tracing::info!("frame-job context recovery is {}", if frame_ctx_on { "on" } else { "not for this build" });
    if !larp_loader::wait_for_pools(base) {
        tracing::warn!("early frame-pool startup guard is not active for this build");
    }
    if !variable("LARP_SCRIPT_GUARD").is_some_and(|v| v.trim() == "0") {
        let on = larp_loader::enable_script_guard(title::BUILD, base);
        tracing::info!("script null-object and entity-search guard is {}", if on { "on" } else { "not for this build" });
    }
    if variable("LARP_PARACHUTE_GUARD").is_some_and(|on| on.trim() == "1") {
        // (A mission in which the engine reads past the end of what a parachute has.)
        let on = larp_loader::enable_parachute_guard(title::BUILD, base);
        tracing::info!("the parachute mission's guard is {}", if on { "on" } else { "not for this program" });
    }
    // An end the C library brings about (a library's own check that failed, an exception nobody took) passes every handler of crashes by.
    extern "C" fn aborted(_: i32) {
        let mut callers = [std::ptr::null_mut(); 40];
        // SAFETY: room for so many callers.
        let n = unsafe { RtlCaptureStackBackTrace(0, callers.len() as u32, callers.as_mut_ptr(), std::ptr::null_mut()) };
        let callers: Vec<_> = callers[..usize::from(n)].iter().map(|&at| larp_loader::locate(at as usize)).collect();
        larp_loader::log_crash(&format!("the process ends itself (exit code 3), called for by: {}", callers.join(" < ")));
    }
    unsafe extern "C" {
        fn signal(which: i32, handler: extern "C" fn(i32)) -> usize;
    }
    const ABORT: i32 = 22;
    // SAFETY: the C library's own function, with a handler as it wants it.
    unsafe { signal(ABORT, aborted) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_said_with_its_causes() {
        let inner = std::io::Error::other("the disk is full");
        #[derive(Debug)]
        struct Outer(std::io::Error);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("making the folder")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        assert_eq!(said(Outer(inner)), "making the folder: the disk is full");
        assert_eq!(said("plain"), "plain");
    }
}
