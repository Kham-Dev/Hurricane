//! More room for the engine's list of what a frame may draw.
//!
//! The list (`0x940BFF0`) has 47,500 places of 32 bytes, and what appends to it (`0x25E6310`) looks at no limit. Right behind the last place lies the
//! list's own end (`0x957F170`): one thing too many writes over it, and the compactor (`0xD31110`) then swaps blocks through whatever the engine keeps
//! up to that address. The game ends much later, somewhere that has nothing to do with it. (We have not seen it full: a street
//! in the city takes 47 % of it, also with the draw distance, the people and the cars at 150 %.)
//!
//! So before the engine runs the list goes to a block of ours with room for 22 times as many; its end stays where it is. With fewer than 47,500 things
//! the engine does what it did, at another address. What reaches the list:
//!
//! - 30 instructions by its own address, which the loader finds and counts;
//! - 17 fields that reach it from the pool in front of it (`0x93F6820`), or go back from a place to an index by way of that pool ([`FIELDS`],
//!   [`NEGATED`]), each compared with the value it has;
//! - the start's zeroing of the second halves (`0x1F8CDE4`), left where it is: the block of ours is zeroes.
//!
//! What grows with the list has room: the lists of the passes grow by half when they are full, and the tasks, one for 64 or 128 things, come out of
//! 131,071. The last page of the block may not be touched: were it ever full, the append itself ends the game and nothing is written over.
//!
//! (Native DX12 engine stability guard.) `LARP_SCENE_QUEUE_ROOM=0`: the engine's own. How full it gets is in the log either way.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const SWITCH: &str = "LARP_SCENE_QUEUE_ROOM";

/// The queue, the cursor right behind its last entry, and an entry's size.
const QUEUE: u32 = 0x940_BFF0;
const CURSOR: u32 = 0x957_F170;
const ENTRY: u32 = 0x20;
/// The entries the title has room for.
const STOCK: usize = 47_500;
const _: () = assert!((CURSOR - QUEUE) as usize == STOCK * ENTRY as usize);
/// The pool in front of the queue, and how far behind its start the queue is.
const POOL: u32 = 0x93F_6820;
const GAP: i32 = (QUEUE - POOL) as i32;
/// The instructions that address the queue by its own address.
const SITES: u32 = 30;

/// The entries there is room for: 32 MiB, 22 times the title's.
const ENTRIES: u32 = 1 << 20;
const ROOM: u32 = ENTRIES * ENTRY;
const PAGE: usize = 0x1000;

/// 32-bit fields that reach the queue from the pool, and their values: an
/// entry, its flags at +0Ch, its word at +18h.
const FIELDS: [(u32, i32); 10] = [
    (0x10E_0D36, GAP),
    (0x10E_0D3E, GAP),
    (0x25F_5512, GAP),
    (0x25F_551A, GAP),
    (0x3D7_5901, GAP),
    (0x3D7_7276, GAP),
    (0x547_C0BF, GAP),
    (0x220_117E, GAP + 0x18),
    (0x266_B929, GAP + 0x18),
    (0x547_BFF7, GAP + 0x0C),
];
/// 32-bit fields that take the way back, from an entry to its offset.
const NEGATED: [(u32, i32); 7] = [
    (0x220_0F32, -GAP),
    (0x266_B8B4, -GAP),
    (0x3D7_58C0, -GAP),
    (0x3D7_58ED, -GAP),
    (0x3D7_71DB, -GAP),
    (0x546_C607, -GAP),
    (0x547_BF87, -GAP),
];

/// `push r14; push rsi; push rdi; push rbx`: the compactor, which takes the
/// frame's empty entries out.
const COMPACT: usize = 0xD3_1110;
const COMPACT_ENTRY: [u8; 5] = [0x41, 0x56, 0x56, 0x57, 0x53];
/// `sub rsp, 28h; lea rcx, [the pool]`: the reset at the frame's end.
const RESET: usize = 0xE4_9D00;
const RESET_ENTRY: [u8; 11] = [0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x0D, 0x15, 0xCB, 0x5A, 0x08];

/// Where the queue is, in the image or in the block of ours, and its cursor.
static AT: AtomicUsize = AtomicUsize::new(0);
static CURSOR_AT: AtomicUsize = AtomicUsize::new(0);
/// The entries there is room for.
static HOLDS: AtomicUsize = AtomicUsize::new(STOCK);
/// The most entries seen, and the most the log has told of.
static MOST: AtomicU64 = AtomicU64::new(0);
static TOLD: AtomicU64 = AtomicU64::new(0);
/// The two functions as the title has them.
static COMPACTS: AtomicUsize = AtomicUsize::new(0);
static RESETS: AtomicUsize = AtomicUsize::new(0);

fn moved() -> larp_loader::Moved {
    larp_loader::Moved { rva: QUEUE, len: CURSOR - QUEUE, room: ROOM, sites: SITES, extra: &[], fields: &FIELDS, negated: &NEGATED }
}

/// Gives the queue its room. Without it the engine has its own, which is no reason not to start.
///
/// # Safety
/// The program of this build is mapped at `base`; nothing of it runs yet and nothing in it is changed (a detour's copy of an instruction would keep the
/// old address).

/// Current base address of the scene draw queue (relocated block if moved, else ase + QUEUE).
pub(crate) fn addr(base: usize) -> usize {
    let at = AT.load(Ordering::Acquire);
    if at != 0 { at } else { base + QUEUE as usize }
}

/// Current record capacity of the scene draw queue (`1_048_446` if moved, else stock `47_500`).
pub(crate) fn holds() -> usize {
    HOLDS.load(Ordering::Acquire)
}
pub unsafe fn room(base: usize) {
    AT.store(base + QUEUE as usize, Ordering::Release);
    CURSOR_AT.store(base + CURSOR as usize, Ordering::Release);
    if std::env::var(SWITCH).is_ok_and(|v| v.trim() == "0") {
        tracing::info!("the engine: its list of what to draw keeps its room for {STOCK} things ({SWITCH}=0)");
        return;
    }
    // SAFETY: by contract.
    match unsafe { larp_loader::move_data(base, &[moved()]) } {
        Ok(homes) => {
            let home = homes[0];
            fence_off(last_page(home));
            AT.store(home, Ordering::Release);
            HOLDS.store((last_page(home) - home) / ENTRY as usize, Ordering::Release);
            tracing::info!("the engine: its list of what to draw has room for {} things, not {STOCK}", HOLDS.load(Ordering::Relaxed));
        }
        Err(e) => tracing::warn!("the engine: its list of what to draw keeps its room for {STOCK} things: {e}"),
    }
}

/// The last whole page of the room of a queue at `home`.
fn last_page(home: usize) -> usize {
    (home + ROOM as usize) / PAGE * PAGE - PAGE
}

/// Takes all access from the page at `page`.
fn fence_off(page: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, VirtualProtect};
    let mut old = 0;
    // SAFETY: a whole page inside the block of ours, which nothing has been
    // given an address in yet.
    if unsafe { VirtualProtect(page as *const _, PAGE, PAGE_NOACCESS, &mut old) } == 0 {
        tracing::warn!("the engine: the end of its list of what to draw is not fenced off");
    }
}

/// Counts the entries where they are most: ahead of the compactor and of the reset.
///
/// # Safety
/// See [`super::install`]; after [`room`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    for (rva, entry, rip, hook, original) in [
        (COMPACT, &COMPACT_ENTRY[..], &[][..], compacting as *const () as usize, &COMPACTS),
        (RESET, &RESET_ENTRY[..], &[7usize][..], resetting as *const () as usize, &RESETS),
    ] {
        // SAFETY: by contract; functions without arguments, whose first bytes are compared.
        unsafe { larp_loader::detour(base + rva, entry, rip, hook, original) }.map_err(|e| format!("the engine: its list of what to draw at +{rva:#x}: {e}"))?;
    }
    Ok(())
}

extern "system" fn compacting() -> usize {
    look();
    // SAFETY: the function as it was: no arguments.
    let original: extern "system" fn() -> usize = unsafe { std::mem::transmute(COMPACTS.load(Ordering::Acquire)) };
    original()
}

extern "system" fn resetting() -> usize {
    look();
    // SAFETY: the function as it was: no arguments.
    let original: extern "system" fn() -> usize = unsafe { std::mem::transmute(RESETS.load(Ordering::Acquire)) };
    original()
}

/// The entries between the queue's start and its cursor; none before the
/// title has set the cursor.
fn entries(at: usize, cursor: usize) -> u64 {
    (cursor.saturating_sub(at) / ENTRY as usize) as u64
}

/// How many more entries than last told make a new line: twenty lines up
/// to the title's room, few past it.
fn worth_telling(most: u64, told: u64) -> bool {
    let step = if most > STOCK as u64 { 10_000 } else { 2_500 };
    most >= told + step || (most > STOCK as u64 && told <= STOCK as u64)
}

fn look() {
    // SAFETY: a word of the title's image, written with locked adds.
    let cursor = unsafe { (*(CURSOR_AT.load(Ordering::Relaxed) as *const AtomicUsize)).load(Ordering::Relaxed) };
    let now = entries(AT.load(Ordering::Relaxed), cursor);
    if now > MOST.fetch_max(now, Ordering::Relaxed) && worth_telling(now, TOLD.load(Ordering::Relaxed)) {
        TOLD.store(now, Ordering::Relaxed);
        tell(now, HOLDS.load(Ordering::Relaxed) as u64);
    }
}

#[cold]
fn tell(most: u64, holds: u64) {
    let of = most * 100 / STOCK as u64;
    if most > holds {
        tracing::error!("the engine: {most} things on its list of what to draw, which has room for {holds}: they lie over other things of the engine's, and it will likely end (without {SWITCH}=0 there is more room)");
    } else if most > STOCK as u64 {
        tracing::warn!("the engine: {most} things to draw in a frame, more than the {STOCK} it has room for by itself ({of} %)");
    } else {
        tracing::info!("the engine: up to {most} things to draw in a frame, {of} % of the {STOCK} it has room for by itself");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_is_the_titles_and_more_and_its_end_is_a_page_of_its_own() {
        assert_eq!(GAP, 0x1_57D0);
        // The loader keeps the address modulo 64.
        assert_eq!(QUEUE % 64, 0x30);
        let home = 0x1_5000_0030;
        let end = last_page(home);
        assert!(end.is_multiple_of(PAGE));
        assert!(end + PAGE <= home + ROOM as usize);
        assert!((end - home) / ENTRY as usize > 20 * STOCK);
        // One task for 64 entries and one for 128, of 131,071.
        const { assert!(ENTRIES / 64 + ENTRIES / 128 < 131_071 / 4) };
    }

    #[test]
    fn entries_are_counted_from_the_queues_start() {
        assert_eq!(entries(0x1000, 0), 0);
        assert_eq!(entries(0x1000, 0x1000), 0);
        assert_eq!(entries(0x1000, 0x1000 + 47_500 * 0x20), 47_500);
    }

    #[test]
    fn the_log_tells_of_steps_and_of_the_titles_room_passed() {
        assert!(!worth_telling(2_499, 0));
        assert!(worth_telling(2_500, 0));
        assert!(!worth_telling(47_500, 46_000));
        assert!(worth_telling(47_501, 46_000));
        assert!(!worth_telling(50_100, 47_501));
        assert!(worth_telling(57_501, 47_501));
    }
    #[test]
    #[ignore = "needs the game's executable (HURRICANE_TEST_PROGRAM)"]
    fn the_queue_moves_in_the_titles_executable() {
        let base = super::super::mapped::mapped();
        let read = |field: u32| {
            // SAFETY: four bytes of the copy above.
            unsafe { ((base + field as usize) as *const i32).read_unaligned() }
        };
        const LEAS: [u32; 29] = [
            0x80_D5D1, 0xD3_1124, 0xD3_11BF, 0xD3_11CE, 0xD3_1220, 0xE4_9D18, 0x25F_54CA, 0x25F_79E3, 0x25F_AE6F, 0x25F_C412, 0x25F_D432,
            0x25F_DC55, 0x25F_EA4C, 0x260_0186, 0x260_098F, 0x260_15F3, 0x260_1863, 0x260_1B7E, 0x260_263C, 0x260_2B1D, 0x267_86E7, 0x32A_EE16,
            0x32A_EE47, 0x3D7_5839, 0x3D7_7249, 0x544_CB67, 0x546_C69D, 0x547_BEA4, 0x547_BEB7,
        ];
        for at in LEAS {
            assert_eq!(at as i64 + 7 + read(at + 3) as i64, QUEUE as i64, "{at:#x}");
        }
        // SAFETY: the copy above; nothing runs in it yet.
        unsafe { room(base) };
        let home = AT.load(Ordering::Acquire);
        assert_ne!(home, base + QUEUE as usize, "the queue did not move");
        assert_eq!(home % 64, 0x30);
        for at in LEAS {
            assert_eq!((base + at as usize + 7) as i64 + read(at + 3) as i64, home as i64, "{at:#x}");
        }
        // `mov r11d, [the first entry's flags]`.
        assert_eq!((base + 0x547_BF6C + 7) as i64 + read(0x547_BF6F) as i64, home as i64 + 12);
        let pool = (base + POOL as usize) as i64;
        for (field, old) in FIELDS {
            assert_eq!(pool + read(field) as i64, home as i64 + (old - GAP) as i64, "{field:#x}");
        }
        for (field, _) in NEGATED {
            assert_eq!(home as i64 + read(field) as i64, pool, "{field:#x}");
        }
        // The recording threads' arrays move after it, with every count
        // their table gives.
        let threads = larp_game::hooks::hooks(crate::title::BUILD).and_then(|h| h.subrender).expect("the build's table");
        let arrays: Vec<larp_loader::Moved> = threads
            .tables
            .iter()
            .map(|t| larp_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: 2 * t.len as u32, sites: t.sites, extra: t.extra, fields: t.fields, negated: &[] })
            .collect();
        // SAFETY: the copy above; nothing runs in it yet.
        unsafe { larp_loader::move_data(base, &arrays) }.expect("the recording threads' arrays move");
        for (field, _) in NEGATED {
            assert_eq!(home as i64 + read(field) as i64, pool, "{field:#x}");
        }
        // SAFETY: as above.
        unsafe { install(base) }.unwrap();
        assert_ne!(COMPACTS.load(Ordering::Acquire), 0);
        assert_ne!(RESETS.load(Ordering::Acquire), 0);

        // The title's compactor itself, on more entries than the title has
        // room for, each third one empty: it takes those out, sets the
        // cursor behind the rest and writes nothing past the last entry.
        const MANY: usize = 60_000;
        // SAFETY: the room of ours, and words of the copy; the compactor
        // reads and writes those and globals of the copy, and calls nothing.
        unsafe {
            let queue = home as *mut [u64; 4];
            for i in 0..MANY {
                *queue.add(i) = [if i % 3 == 0 { 0 } else { i as u64 }, 1 << 32, 0, 0];
            }
            *queue.add(MANY) = [u64::MAX; 4];
            let cursor = (base + CURSOR as usize) as *mut usize;
            *cursor = home + MANY * ENTRY as usize;
            let compact: extern "system" fn() = std::mem::transmute(base + COMPACT);
            compact();
            let left = MANY - MANY / 3;
            assert_eq!(*cursor, home + left * ENTRY as usize);
            assert!((0..left).all(|i| (*queue.add(i))[0] != 0));
            assert_eq!(*queue.add(MANY), [u64::MAX; 4]);
        }
        assert_eq!(MOST.load(Ordering::Relaxed), MANY as u64);
    }
}
