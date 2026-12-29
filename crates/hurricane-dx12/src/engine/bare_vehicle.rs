//! Guards script vehicle-selection natives against partially-constructed vehicles/occupants.
//!
//! Prevents three null-deref crashes when a script queries a nearby vehicle whose parts are still
//! streaming in: missing seats (`+0x4AAD563`), missing occupant mind (`+0x4BEBB60`), or missing
//! occupant body (`+0x4D4F66`), including hitched trailers.
//!
//! `LARP_BARE_VEHICLE_GUARD=0` disables the guard.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

const SWITCH: &str = "LARP_BARE_VEHICLE_GUARD";

#[derive(Debug, Clone, Copy)]
struct TitleCode {
    rva: usize,
    code: &'static [u8],
}

#[derive(Debug, Clone, Copy)]
struct VehicleQuestion {
    rva: usize,
    code: [u8; 45],
    call_at: usize,
    will_do: TitleCode,
    seats: TitleCode,
    seat_count: TitleCode,
    occupant: TitleCode,
    body: TitleCode,
    mind: TitleCode,
    hitch: TitleCode,
}

impl VehicleQuestion {
    fn call(&self) -> &[u8] {
        &self.code[self.call_at..self.call_at + 5]
    }

    fn all_code(&self) -> [(usize, &[u8]); 8] {
        let of = |f: &TitleCode| (f.rva, f.code);
        [
            (self.rva, &self.code[..]),
            of(&self.will_do),
            of(&self.seats),
            of(&self.seat_count),
            of(&self.occupant),
            of(&self.body),
            of(&self.mind),
            of(&self.hitch),
        ]
    }
}

#[rustfmt::skip]
const SITE: VehicleQuestion = VehicleQuestion {
    rva: 0x4AA_D4E1,
    code: [
        0x48, 0x89, 0xF9, 0x0F, 0x94, 0x42, 0x02, 0x44, 0x88, 0x42, 0x03, 0x41, 0xB0, 0x01, 0x44, 0x88,
        0x4A, 0x04, 0x44, 0x88, 0x52, 0x05, 0x88, 0x42, 0x06, 0xE8, 0xA1, 0x78, 0xA2, 0xFB, 0x31, 0xDB,
        0xBD, 0x00, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x0F, 0x84, 0xDD, 0x00, 0x00, 0x00,
    ],
    call_at: 25,
    will_do: TitleCode {
        rva: 0x4D_4DA0,
        code: &[
            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x48,
            0x48, 0x89, 0xCF, 0x8B,
        ],
    },
    seats: TitleCode {
        rva: 0x4EB_3780,
        code: &[
            0xB8, 0x11, 0x05, 0x00, 0x00, 0x48, 0x8D, 0x15, 0x24, 0xBC, 0xD0, 0x05, 0xC4, 0xE2, 0x78, 0xF7,
            0xC1, 0x4C, 0x69, 0xC0, 0x38, 0x02, 0x00, 0x00, 0x41, 0x8B, 0x44, 0x10, 0x14, 0x85, 0xC0, 0x74,
            0x41, 0x4C, 0x01, 0xC2, 0x44, 0x0F, 0xB6, 0x42, 0x77,
        ],
    },
    seat_count: TitleCode {
        rva: 0x4DB_6280,
        code: &[
            0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0x00, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x74, 0x0C, 0x0F, 0xB6,
            0x80, 0x3D, 0x08, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x28, 0xC3,
        ],
    },
    occupant: TitleCode {
        rva: 0x4DB_6390,
        code: &[
            0x83, 0xFA, 0x0F, 0x77, 0x5F, 0x89, 0xD0, 0x8B, 0x54, 0x81, 0x44, 0x48, 0x81, 0xFA, 0xFF, 0xFF,
            0x01, 0x00, 0x75, 0x03, 0x31, 0xC0, 0xC3,
        ],
    },
    body: TitleCode {
        rva: 0x4E5_9150,
        code: &[
            0x89, 0xC8, 0x25, 0x00, 0x00, 0x3E, 0x00, 0x3D, 0x00, 0x00, 0x06, 0x00, 0x75, 0x3A, 0x81, 0xE1,
            0xFF, 0xFF, 0x01, 0x00, 0x0F, 0xAF, 0x0D, 0x61, 0x5D, 0xD6, 0x05, 0x48, 0x8B, 0x05, 0x66, 0x5D,
            0xD6, 0x05, 0x83, 0xC1, 0x12, 0x0F, 0xB7, 0x04, 0x48,
        ],
    },
    mind: TitleCode {
        rva: 0x4DA_10F0,
        code: &[
            0x89, 0xC8, 0x25, 0x00, 0x00, 0x3E, 0x00, 0x3D, 0x00, 0x00, 0x06, 0x00, 0x75, 0x3A, 0x81, 0xE1,
            0xFF, 0xFF, 0x01, 0x00, 0x0F, 0xAF, 0x0D, 0xC1, 0xDD, 0xE1, 0x05, 0x48, 0x8B, 0x05, 0xC6, 0xDD,
            0xE1, 0x05, 0x83, 0xC1, 0x46, 0x0F, 0xB7, 0x04, 0x48,
        ],
    },
    hitch: TitleCode {
        rva: 0x50E_D6C0,
        code: &[
            0xB8, 0x11, 0x05, 0x00, 0x00, 0x48, 0x8D, 0x15, 0xE4, 0x1C, 0xAD, 0x05, 0xC4, 0xE2, 0x78, 0xF7,
            0xC1, 0x4C, 0x69, 0xC0, 0x38, 0x02, 0x00, 0x00, 0x41, 0x8B, 0x44, 0x10, 0x14, 0x85, 0xC0, 0x74,
            0x2E, 0x4C, 0x01, 0xC2, 0x44, 0x0F, 0xB6, 0x42, 0x39,
        ],
    },
};

const NUMBER: usize = 0x9C;
const KIND: usize = 0x30;
const VEHICLE: u8 = 2;
const OWNER: usize = 0x8;
const OCCUPANTS: usize = 0x40;
const MOST_SEATS: u32 = 16;
const TASKS: usize = 0x650;
const FIRST: usize = 0x18;
const NEXT: usize = 0x20;
const MOST_HITCHED: u32 = 32;

type OfNumber = extern "system" fn(u32) -> usize;

struct Parts {
    will_do: extern "system" fn(usize, usize, u32) -> u32,
    seats: OfNumber,
    seat_count: extern "system" fn(usize) -> u32,
    occupant: extern "system" fn(usize, u32) -> usize,
    body: OfNumber,
    mind: OfNumber,
    hitch: OfNumber,
}

static PARTS: OnceLock<Parts> = OnceLock::new();
static PASSED_OVER: AtomicU32 = AtomicU32::new(0);

unsafe fn read<T: Copy>(at: usize) -> T {
    // SAFETY: caller guarantees readable entity field.
    unsafe { (at as *const T).read_unaligned() }
}

impl Parts {
    unsafe fn lacks(&self, vehicle: usize) -> Option<&'static str> {
        // SAFETY: live vehicle pointer on the script thread.
        unsafe {
            let number = read(vehicle + NUMBER);
            let seats = (self.seats)(number);
            if seats == 0 || read::<usize>(seats + OWNER) == 0 {
                return Some("missing seats");
            }
            self.crew_lacks(seats, true)
                .or_else(|| self.hitched_lack(number, &mut 0))
        }
    }

    unsafe fn crew_lacks(&self, seats: usize, minds: bool) -> Option<&'static str> {
        // SAFETY: verified seats component with valid owner.
        unsafe {
            let count = (self.seat_count)(read(seats + OWNER)).min(MOST_SEATS);
            for i in 0..count {
                let ped = (self.occupant)(seats + OCCUPANTS, i);
                if ped == 0 {
                    continue;
                }
                let number = read(ped + NUMBER);
                let body = (self.body)(number);
                if body == 0 || read::<usize>(body + OWNER) == 0 {
                    return Some("occupant missing body");
                }
                if minds {
                    let mind = (self.mind)(number);
                    if mind == 0 || read::<usize>(mind + TASKS) == 0 {
                        return Some("occupant missing mind");
                    }
                }
            }
            None
        }
    }

    unsafe fn hitched_lack(&self, number: u32, seen: &mut u32) -> Option<&'static str> {
        // SAFETY: entity hitch linked list bounded by `MOST_HITCHED`.
        unsafe {
            let hitch = (self.hitch)(number);
            let mut hung = if hitch == 0 { 0 } else { read(hitch + FIRST) };
            while hung != 0 && *seen < MOST_HITCHED {
                *seen += 1;
                let number = read(hung + NUMBER);
                if read::<u8>(hung + KIND) == VEHICLE {
                    let seats = (self.seats)(number);
                    let lack = if seats == 0 {
                        None
                    } else if read::<usize>(seats + OWNER) == 0 {
                        Some("trailer missing seats")
                    } else {
                        self.crew_lacks(seats, false)
                    };
                    if let Some(lack) = lack.or_else(|| self.hitched_lack(number, seen)) {
                        return Some(lack);
                    }
                }
                let beside = (self.hitch)(number);
                hung = if beside == 0 { 0 } else { read(beside + NEXT) };
            }
            None
        }
    }
}

extern "system" fn will_do(vehicle: usize, counts: usize, train: u32) -> u32 {
    let Some(parts) = PARTS.get() else {
        return 0;
    };
    // SAFETY: live vehicle passed to script query.
    if let Some(lack) = unsafe { parts.lacks(vehicle) } {
        if PASSED_OVER.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!("bare vehicle: skipped unfinished vehicle ({lack}); suppressing further logs ({SWITCH}=0 disables)");
        }
        return 0;
    }
    (parts.will_do)(vehicle, counts, train)
}

/// # Safety
/// The program of this build is mapped at `base`, stays mapped, and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if super::switch_off(SWITCH) {
        tracing::info!("bare vehicle: disabled ({SWITCH}=0)");
        return Ok(());
    }
    for (rva, code) in SITE.all_code() {
        // SAFETY: mapped code of the image.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            return Err(format!("code at +{rva:#x} does not match expected bytes"));
        }
    }
    // SAFETY: verified engine helper functions.
    let parts = unsafe {
        Parts {
            will_do: std::mem::transmute::<usize, extern "system" fn(usize, usize, u32) -> u32>(base + SITE.will_do.rva),
            seats: std::mem::transmute::<usize, OfNumber>(base + SITE.seats.rva),
            seat_count: std::mem::transmute::<usize, extern "system" fn(usize) -> u32>(base + SITE.seat_count.rva),
            occupant: std::mem::transmute::<usize, extern "system" fn(usize, u32) -> usize>(base + SITE.occupant.rva),
            body: std::mem::transmute::<usize, OfNumber>(base + SITE.body.rva),
            mind: std::mem::transmute::<usize, OfNumber>(base + SITE.mind.rva),
            hitch: std::mem::transmute::<usize, OfNumber>(base + SITE.hitch.rva),
        }
    };
    if PARTS.set(parts).is_err() {
        return Ok(());
    }
    let at = SITE.rva + SITE.call_at;
    let call = SITE.call().try_into().expect("five bytes");
    // SAFETY: verified direct call site.
    unsafe { larp_loader::call_site(base + at, call, will_do as *const () as usize) }
        .map_err(|e| format!("title+{at:#x}: {e}"))?;
    tracing::info!("bare vehicle: unfinished vehicle script guard installed ({SWITCH}=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_call_and_jump_targets_match() {
        let s = SITE;
        let to = |end: usize| {
            let by = i32::from_le_bytes(s.code[end - 4..end].try_into().unwrap());
            (s.rva + end).wrapping_add_signed(by as isize)
        };
        assert_eq!((s.call()[0], s.rva + s.call_at), (0xE8, 0x4AA_D4FA));
        assert_eq!(to(s.call_at + 5), s.will_do.rva);
        assert_eq!(to(s.code.len()), 0x4AA_D5EB);
        assert!(s.rva + s.code.len() < 0x4AA_D563);
    }
}
