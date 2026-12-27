//! Replaces the title's frame-counted buffer request deadlines (such as save
//! buffer allocations) with unpaused-millisecond deadlines at console 30 FPS
//! pacing so high frame rates never trigger premature "Couldn't save" timeouts.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};

use larp_game::buffer_deadline as site;
use larp_game::hooks::BufferRequest;

static TITLE: AtomicUsize = AtomicUsize::new(0);
static FIRST_REQUEST_LOGGED: AtomicBool = AtomicBool::new(false);

fn address(rva: usize) -> usize {
    TITLE.load(Acquire) + rva
}

macro_rules! title {
    ($rva:expr, fn($($argument:ty),*) $(-> $answer:ty)?) => {
        std::mem::transmute::<usize, unsafe extern "system" fn($($argument),*) $(-> $answer)?>(address($rva))
    };
}

pub(crate) fn install(hash: &str, base: usize) -> Result<(), larp_loader::DetourError> {
    let Some(BufferRequest { request: writer, expired: reader }) =
        larp_game::hooks::hooks(hash).and_then(|hooks| hooks.buffer_request)
    else {
        tracing::warn!("title buffer deadlines: no entry for this build; still counted in frames");
        return Ok(());
    };
    for f in [&writer, &reader] {
        // SAFETY: `base + f.rva` lies inside the mapped title image before title threads start.
        let bytes = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        if bytes != f.entry {
            tracing::warn!(
                rva = format_args!("{:#x}", f.rva),
                "title buffer deadlines: entry mismatch; still counted in frames"
            );
            return Ok(());
        }
    }
    TITLE.store(base, Release);
    // SAFETY: both entry signatures verified above; replacement ABIs match original functions.
    unsafe {
        larp_loader::replace(base + writer.rva, writer.entry, request as *const () as usize)?;
        larp_loader::replace(base + reader.rva, reader.entry, expired as *const () as usize)?;
    }
    tracing::info!("title buffer deadlines: counted in milliseconds");
    Ok(())
}

fn now() -> u32 {
    // SAFETY: verified global unpaused millisecond clock inside the mapped title image.
    unsafe { (address(site::UNPAUSED_CLOCK_MS) as *const u32).read_volatile() }
}

extern "system" fn request(handle: *mut u32, bytes: u64, kind: u32, category: u32, frames: u32) {
    // SAFETY: verified title helper RVAs and calling conventions.
    unsafe {
        title!(site::FN_RELEASE, fn(*mut u32))(handle);
        let mut buffer = 0u32;
        title!(site::FN_CREATE, fn(*mut u32, u64, u32))(&mut buffer, bytes, kind);
        let mut object = 0u32;
        let module = (address(site::BUFFER_MODULE) as *const u32).read();
        title!(site::FN_LOOK, fn(*mut u32, u32, u32))(&mut object, buffer, module);
        title!(site::FN_REQUEST, fn(*mut u32, u32, u32))(handle, object, category);
        let deadline = site::deadline_after(now(), frames);
        handle.byte_add(site::DEADLINE_OFFSET).write(deadline);
        if frames > 0 && !FIRST_REQUEST_LOGGED.swap(true, Relaxed) {
            tracing::info!(
                bytes,
                frames,
                deadline_ms = deadline,
                "title buffer deadlines: active (first request armed with ms deadline)"
            );
        }
    }
}

extern "system" fn expired(handle: *mut u32) -> u8 {
    // SAFETY: verified title helper RVAs and calling conventions.
    unsafe {
        let deadline = handle.byte_add(site::DEADLINE_OFFSET).read();
        if deadline == 0 || title!(site::FN_RESIDENT, fn(*mut u32) -> u8)(handle) != 0 {
            return 0;
        }
        let now = now();
        let overdue = now.wrapping_sub(deadline) as i32;
        if overdue <= 0 {
            return 0;
        }
        title!(site::FN_RELEASE, fn(*mut u32))(handle);
        tracing::warn!(
            overdue_ms = overdue as u32,
            "title buffer request: gave up waiting for memory"
        );
        1
    }
}
