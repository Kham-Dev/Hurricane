//! Replaces the engine's frame-counted buffer request deadlines (such as save
//! buffer allocations) with unpaused-millisecond deadlines at console 30 FPS
//! pacing so high frame rates never trigger premature "Couldn't save" timeouts.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};

use larp_game::buffer_deadline as site;
use larp_game::hooks::{BufferRequest, Hooks};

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

/// # Safety
/// The program of this build is mapped at `base` and none of its threads run yet.
pub(super) unsafe fn install(base: usize, hooks: &Hooks) -> Result<(), String> {
    let Some(BufferRequest { request: writer, expired: reader }) = hooks.buffer_request else {
        return Err("no buffer request entry for this build".into());
    };
    for f in [&writer, &reader] {
        // SAFETY: `base + f.rva` lies inside the mapped title image before title threads start.
        let bytes = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        if bytes != f.entry {
            return Err(format!("buffer request entry mismatch at +{:#x}", f.rva));
        }
    }
    TITLE.store(base, Release);
    // SAFETY: both entries verified above; replacement ABIs match the engine's functions.
    unsafe {
        larp_loader::replace(base + writer.rva, writer.entry, request as *const () as usize)
            .map_err(|e| format!("buffer request at +{:#x}: {e}", writer.rva))?;
        larp_loader::replace(base + reader.rva, reader.entry, expired as *const () as usize)
            .map_err(|e| format!("buffer expired at +{:#x}: {e}", reader.rva))?;
    }
    tracing::info!("the engine: buffer deadlines counted in milliseconds");
    Ok(())
}

fn now() -> u32 {
    // SAFETY: verified global unpaused millisecond clock inside the mapped title image.
    unsafe { (address(site::UNPAUSED_CLOCK_MS) as *const u32).read_volatile() }
}

extern "system" fn request(handle: *mut u32, bytes: u64, kind: u32, category: u32, frames: u32) {
    // SAFETY: verified engine helper RVAs and calling conventions.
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
                "the engine: buffer deadlines active (first request armed with ms deadline)"
            );
        }
    }
}

extern "system" fn expired(handle: *mut u32) -> u8 {
    // SAFETY: verified engine helper RVAs and calling conventions.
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
            "the engine: buffer request gave up waiting for memory"
        );
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    const SAVE_BUFFER_FRAMES: u32 = 100;
    const CONSOLE_WAIT_MS: u32 = 3333;

    #[derive(Debug, PartialEq)]
    enum Call {
        Released,
        Created(u64, u32),
        Looked(u32, u32),
        Requested(u32, u32),
    }

    static CALLS: Mutex<Vec<Call>> = Mutex::new(Vec::new());
    static RESIDENT: AtomicUsize = AtomicUsize::new(0);
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn note(call: Call) {
        CALLS.lock().unwrap().push(call);
    }

    extern "system" fn release(handle: *mut u32) {
        note(Call::Released);
        unsafe { handle.cast::<[u32; 2]>().write([0, 0]) };
    }

    extern "system" fn create(buffer: *mut u32, bytes: u64, kind: u32) {
        note(Call::Created(bytes, kind));
        unsafe { buffer.write(0x51) };
    }

    extern "system" fn look(object: *mut u32, buffer: u32, module: u32) {
        note(Call::Looked(buffer, module));
        unsafe { object.write(0x62) };
    }

    extern "system" fn ask(handle: *mut u32, object: u32, category: u32) {
        note(Call::Requested(object, category));
        unsafe { handle.write(object | 0x1000_0000) };
    }

    extern "system" fn resident(_: *mut u32) -> u8 {
        RESIDENT.load(Relaxed) as u8
    }

    struct Image(usize);

    impl Drop for Image {
        fn drop(&mut self) {
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    impl Image {
        fn new() -> Self {
            const BYTES: usize = 0xABC_0000;
            let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
            assert_ne!(base, 0);
            let image = Image(base);
            for (rva, stand_in) in [
                (site::FN_RELEASE, release as *const () as usize),
                (site::FN_CREATE, create as *const () as usize),
                (site::FN_LOOK, look as *const () as usize),
                (site::FN_REQUEST, ask as *const () as usize),
                (site::FN_RESIDENT, resident as *const () as usize),
            ] {
                let mut jump = vec![0xFF, 0x25, 0, 0, 0, 0];
                jump.extend(stand_in.to_le_bytes());
                image.put(rva, &jump);
            }
            image.put(site::BUFFER_MODULE, &7u32.to_le_bytes());
            image.put(site::UNPAUSED_CLOCK_MS, &0u32.to_le_bytes());
            image
        }

        fn put(&self, rva: usize, bytes: &[u8]) {
            let at = self.0 + rva;
            unsafe {
                assert!(!VirtualAlloc(at as *const _, bytes.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
            }
        }

        fn placed(&self) -> (extern "system" fn(*mut u32, u64, u32, u32, u32), extern "system" fn(*mut u32) -> u8) {
            let hooks = larp_game::hooks::hooks(crate::title::BUILD).unwrap();
            let f = hooks.buffer_request.unwrap();
            self.put(f.request.rva, f.request.entry);
            self.put(f.expired.rva, f.expired.entry);
            unsafe { install(self.0, hooks) }.unwrap();
            unsafe { (std::mem::transmute(self.0 + f.request.rva), std::mem::transmute(self.0 + f.expired.rva)) }
        }

        fn frame(&self, count: u32, fps: u32) -> u32 {
            let elapsed = (u64::from(count) * 1000 / u64::from(fps)) as u32;
            self.put(site::UNPAUSED_CLOCK_MS, &elapsed.to_le_bytes());
            elapsed
        }
    }

    #[test]
    fn save_buffer_waits_full_console_duration_at_any_fps_and_calls_helpers_in_order() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        RESIDENT.store(0, Relaxed);
        let image = Image::new();
        let (req, exp) = image.placed();

        // Helper order verification.
        CALLS.lock().unwrap().clear();
        let mut handle = [9u32, 9];
        image.frame(0, 60);
        req(handle.as_mut_ptr(), 0x1_0000_0010, 3, 0x29, SAVE_BUFFER_FRAMES);
        assert_eq!(
            std::mem::take(&mut *CALLS.lock().unwrap()),
            [
                Call::Released,
                Call::Created(0x1_0000_0010, 3),
                Call::Looked(0x51, 7),
                Call::Requested(0x62, 0x29),
            ]
        );
        assert_eq!(handle, [0x1000_0062, CONSOLE_WAIT_MS]);

        // Every frame rate gets ~3333 ms wait instead of 100 frames.
        for fps in [30, 60, 120, 240] {
            let mut h = [0u32; 2];
            image.frame(0, fps);
            req(h.as_mut_ptr(), 1_546_697, 1, 0x29, SAVE_BUFFER_FRAMES);
            let gave_up = (1..).map(|c| image.frame(c, fps)).find(|_| exp(h.as_mut_ptr()) != 0).unwrap();
            let frame_ms = 1000 / fps + 1;
            assert!((CONSOLE_WAIT_MS..=CONSOLE_WAIT_MS + frame_ms).contains(&gave_up), "{fps} fps expired at {gave_up} ms");
            assert_eq!(h, [0, 0]);
        }

        // Resident buffer or zero-frame request never expires.
        for (frames, resident_flag) in [(0, 0), (SAVE_BUFFER_FRAMES, 1)] {
            let mut h = [0u32; 2];
            RESIDENT.store(resident_flag, Relaxed);
            image.frame(0, 60);
            req(h.as_mut_ptr(), 64, 1, 0x29, frames);
            let held = h;
            image.frame(1_000_000, 60);
            assert_eq!(exp(h.as_mut_ptr()), 0);
            assert_eq!(h, held);
        }
        RESIDENT.store(0, Relaxed);
    }
}
