//! Replaces console-only AMD CPU instructions (`insertq`, `monitorx`, `mwaitx`) on processors
//! that do not support them (Intel CPUs), avoiding microsecond-scale `#UD` exception traps on
//! hot engine threads.
//!
//! On AMD processors supporting SSE4a + MONITORX, nothing is modified.
//! `LARP_PC_CONSOLE_ONLY=0` disables replacement.

use std::arch::x86_64::__cpuid;

const SWITCH: &str = "LARP_PC_CONSOLE_ONLY";

#[derive(Clone, Copy, Debug, PartialEq)]
struct Insert {
    rva: usize,
    to: u8,
    from: u8,
    bits: u8,
    at: u8,
}

const fn i(rva: usize, to: u8, from: u8, bits: u8, at: u8) -> Insert {
    Insert { rva, to, from, bits, at }
}

const INSERTS: [Insert; 19] = [
    i(0x27_C8F2, 9, 7, 8, 0),
    i(0x27_E9F1, 8, 7, 24, 0),
    i(0x2E_7FF1, 0, 1, 16, 16),
    i(0x7F_1AC9, 11, 12, 16, 16),
    i(0x7F_1B29, 4, 3, 16, 16),
    i(0x7F_1B38, 5, 3, 16, 16),
    i(0x7F_1B44, 6, 3, 16, 16),
    i(0xF7_5FB3, 14, 13, 16, 16),
    i(0xF7_62B7, 14, 13, 16, 16),
    i(0xF7_65B5, 14, 13, 16, 16),
    i(0xF7_68B0, 14, 13, 16, 16),
    i(0x269_DCB2, 4, 5, 16, 48),
    i(0x32B_C150, 0, 2, 16, 16),
    i(0x43D_440E, 0, 0, 8, 8),
    i(0x43D_491B, 0, 0, 8, 8),
    i(0x455_BAC7, 1, 1, 8, 16),
    i(0x508_4782, 0, 0, 8, 24),
    i(0x546_D4A2, 0, 0, 8, 24),
    i(0x55B_1811, 1, 1, 8, 24),
];

const MONITORX: ([usize; 2], [u8; 3], [u8; 3]) = ([0x4FB_0BD7, 0x4FB_0D21], [0x0F, 0x01, 0xFA], [0x0F, 0x1F, 0x00]);
const MWAITX: ([usize; 2], [u8; 3], [u8; 3]) = ([0x4FB_0C00, 0x4FB_0D52], [0x0F, 0x01, 0xFB], [0xF3, 0x90, 0x90]);

impl Insert {
    fn code(self) -> Vec<u8> {
        let rex = 0x40 | (self.to >> 3) << 2 | self.from >> 3;
        let mut code = vec![0xF2];
        code.extend((rex != 0x40).then_some(rex));
        code.extend([0x0F, 0x78, 0xC0 | (self.to & 7) << 3 | self.from & 7, self.bits, self.at]);
        code
    }
}

fn moves(code: &mut Vec<u8>, of: &[u8], x: u8, below: bool, which: u8) {
    code.push(0x66);
    if x >= 8 {
        code.push(if below { 0x41 } else { 0x44 });
    }
    code.push(0x0F);
    code.extend(of);
    code.extend([0xC0 | if below { x & 7 } else { (x & 7) << 3 }, which]);
}

fn insert(of: Insert) -> Vec<u8> {
    let (bytes, at) = (of.bits / 8, of.at / 8);
    let mut code = vec![0x50]; // push rax
    let mut done = 0;
    while done < bytes {
        if bytes - done >= 2 && (at + done) % 2 == 0 {
            moves(&mut code, &[0xC5], of.from, true, done / 2); // pextrw eax, from, done / 2
            moves(&mut code, &[0xC4], of.to, false, (at + done) / 2); // pinsrw to, eax, ..
            done += 2;
        } else {
            moves(&mut code, &[0x3A, 0x14], of.from, false, done); // pextrb eax, from, done
            moves(&mut code, &[0x3A, 0x20], of.to, false, at + done); // pinsrb to, eax, ..
            done += 1;
        }
    }
    code.extend([0x58, 0xC3]); // pop rax; ret
    code
}

/// `[lacks_sse4a, lacks_monitorx]` via CPUID `0x8000_0001` ECX bits 6 and 29.
fn lacks() -> [bool; 2] {
    const MORE: u32 = 0x8000_0001;
    let has = if __cpuid(0x8000_0000).eax >= MORE { __cpuid(MORE).ecx } else { 0 };
    [has >> 6 & 1 == 0, has >> 29 & 1 == 0]
}

/// # Safety
/// The program of this build is mapped at `base` and no title thread is running yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let [fields, standing] = lacks();
    if !(fields || standing) || super::switch_off(SWITCH) {
        return Ok(());
    }
    let mut patched = 0usize;
    let mut skipped = 0usize;
    // SAFETY: exact original bytes are compared at every site before patching.
    unsafe {
        for one in INSERTS.into_iter().filter(|_| fields) {
            match larp_loader::call_stub(base + one.rva, &one.code(), &insert(one)) {
                Ok(()) => patched += 1,
                Err(_) => skipped += 1,
            }
        }
        for (places, is, to_be) in [MONITORX, MWAITX].into_iter().filter(|_| standing) {
            for at in places {
                match larp_loader::patch(base + at, &is, &to_be) {
                    Ok(()) => patched += 1,
                    Err(_) => skipped += 1,
                }
            }
        }
    }
    tracing::info!(
        patched,
        skipped,
        "console_only: replaced unsupported console instructions without #UD traps ({SWITCH}=0 disables)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::arch::asm;

    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

    use super::*;

    #[test]
    fn encodings_match_expected_instructions() {
        assert_eq!(INSERTS[0].code(), [0xF2, 0x44, 0x0F, 0x78, 0xCF, 0x08, 0x00]);
        assert_eq!(INSERTS[3].code(), [0xF2, 0x45, 0x0F, 0x78, 0xDC, 0x10, 0x10]);
        assert_eq!(INSERTS[4].code(), [0xF2, 0x0F, 0x78, 0xE3, 0x10, 0x10]);
        assert_eq!(INSERTS[11].code(), [0xF2, 0x0F, 0x78, 0xE5, 0x10, 0x30]);
        assert_eq!(INSERTS[18].code(), [0xF2, 0x0F, 0x78, 0xC9, 0x08, 0x18]);
        for one in INSERTS {
            assert!(one.bits % 8 == 0 && one.at % 8 == 0 && one.bits + one.at <= 64 && (one.bits <= 16 || one.from != one.to));
            assert!((5..=19).contains(&one.code().len()) && insert(one).len() <= 48);
        }
    }

    #[test]
    fn stubs_preserve_flags_rax_and_other_xmms() {
        for (n, one) in INSERTS.into_iter().enumerate() {
            let code = insert(one);
            // SAFETY: test-owned RWX page holding generated stub.
            let run = unsafe {
                let page = VirtualAlloc(None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
                assert!(!page.is_null());
                std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
                page as usize
            };
            let mut before = [0u128; 16];
            let mut word = 0x9E37_79B9_7F4A_7C15u64.wrapping_mul(n as u64 + 1);
            before.iter_mut().for_each(|x| {
                for _ in 0..2 {
                    word = word.rotate_left(23).wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ 0x94D0_49BB_1331_11EB;
                    *x = *x << 64 | u128::from(word);
                }
            });
            let mut after = before;
            let (kept, flags_before, flags_after): (u64, u64, u64);
            // SAFETY: invokes stub matching exact register contract.
            unsafe {
                asm!(
                    "movdqu xmm0, [{x}]", "movdqu xmm1, [{x} + 16]", "movdqu xmm2, [{x} + 32]", "movdqu xmm3, [{x} + 48]",
                    "movdqu xmm4, [{x} + 64]", "movdqu xmm5, [{x} + 80]", "movdqu xmm6, [{x} + 96]", "movdqu xmm7, [{x} + 112]",
                    "movdqu xmm8, [{x} + 128]", "movdqu xmm9, [{x} + 144]", "movdqu xmm10, [{x} + 160]", "movdqu xmm11, [{x} + 176]",
                    "movdqu xmm12, [{x} + 192]", "movdqu xmm13, [{x} + 208]", "movdqu xmm14, [{x} + 224]", "movdqu xmm15, [{x} + 240]",
                    "cmp {run}, 1",
                    "pushfq",
                    "pop {f0}",
                    "call {run}",
                    "pushfq",
                    "pop {f1}",
                    "movdqu [{x}], xmm0", "movdqu [{x} + 16], xmm1", "movdqu [{x} + 32], xmm2", "movdqu [{x} + 48], xmm3",
                    "movdqu [{x} + 64], xmm4", "movdqu [{x} + 80], xmm5", "movdqu [{x} + 96], xmm6", "movdqu [{x} + 112], xmm7",
                    "movdqu [{x} + 128], xmm8", "movdqu [{x} + 144], xmm9", "movdqu [{x} + 160], xmm10", "movdqu [{x} + 176], xmm11",
                    "movdqu [{x} + 192], xmm12", "movdqu [{x} + 208], xmm13", "movdqu [{x} + 224], xmm14", "movdqu [{x} + 240], xmm15",
                    x = in(reg) after.as_mut_ptr(),
                    run = in(reg) run,
                    f0 = out(reg) flags_before,
                    f1 = out(reg) flags_after,
                    inout("rax") 0x1234_5678_9ABC_DEF0u64 => kept,
                    out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
                    out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _, out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
                );
            }
            let mask = ((1u128 << one.bits) - 1) << one.at;
            let mut wanted = before;
            wanted[one.to as usize] = before[one.to as usize] & !mask | (before[one.from as usize] << one.at) & mask;
            assert_eq!(after, wanted, "{one:?}");
            assert_eq!((kept, flags_before), (0x1234_5678_9ABC_DEF0, flags_after), "{one:?}");
        }
    }
}
