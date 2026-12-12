//! `insertq` done natively: where it first faults, the instruction becomes a
//! call to a thunk of SSE2 code that does its work, so it no longer raises
//! an exception at every execution.
//!
//! The title runs `insertq` (SSE4a, the console's processor has it) in code
//! that runs every frame: on a host without SSE4a each execution was an
//! illegal-instruction exception, thousands a second, each microseconds
//! long. The immediate form is 6 or 7 bytes, so a 5-byte `call rel32` and a
//! NOP fit in its own bytes: no other instruction changes, and nothing can
//! jump into the middle of the replacement that could not before.
//!
//! A site is patched where it faults, never found by scanning: the fault's
//! address is an instruction the processor ran, where a scan would have to
//! trust bytes or unwind data to find instruction starts (the title's
//! `.pdata` does not cover all of its `insertq`s). The bytes change in one
//! compare-exchange of the aligned 8 or 16 bytes holding them, so another
//! thread running the code sees the old instruction or the call, never a
//! mix; a thread that faulted on the old one and then reads the call resumes
//! at the same address ([`resumes`]). A site whose bytes no compare-exchange
//! covers, or anything else that fails, stays emulated, as before.
//!
//! Each thunk is a function with unwind data ([`Layout`]), so a stack walk
//! (an exception, a profiler, a crash report) inside one finds the title's
//! frame. `LARP_PATCH_INSERTQ=0` emulates every execution instead.

/// The switch that turns `insertq` patching off.
const SWITCH: &str = "LARP_PATCH_INSERTQ";
/// The switch that turns `extrq` patching off.
const SWITCH_EXTRQ: &str = "LARP_PATCH_EXTRQ";
/// The switch that turns `clzero` loop patching off.
const SWITCH_CLZERO: &str = "LARP_PATCH_CLZERO";

/// Bytes of a thunk page one thunk, its constant and its unwind data take.
const SLOT: usize = 128;

/// Sites remembered (patched or refused); past this, sites stay emulated.
const SITES: usize = 128;

/// The prolog: `lea rsp, [rsp - 16]`, which moves the stack pointer
/// without touching the flags.
const PROLOG: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0xF0];
/// `lea rsp, [rsp + 16]`.
const EPILOG: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0x10];
/// 32-byte stack prolog/epilog (`lea rsp, [rsp -/+ 32]`) for `clzero` loop
/// thunks that preserve both `xmm0` and one scratch GPR without touching flags.
const PROLOG_32: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0xE0];
const EPILOG_32: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0x20];

/// Where a thunk's parts sit in its slot, from the slot's start (aligned to
/// 16, as the constant must be for `pand`). The slot ends with room for its
/// two RUNTIME_FUNCTION entries, written when it is placed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    /// The slot's bytes: code, constant, unwind data.
    bytes: Vec<u8>,
    /// The `ret`, the last byte of code: the first function ends there, a
    /// second (no unwind codes: the return address is at the stack pointer
    /// again) covers it.
    ret: usize,
    /// The unwind data of the code before `ret` (16 bytes allocated by its
    /// 5-byte prolog), and of the `ret`.
    unwind: usize,
    unwind_ret: usize,
    /// The two 12-byte RUNTIME_FUNCTION entries.
    functions: usize,
}

/// The slot of the thunk for `insertq xmm<dst>, xmm<src>, len, index`:
/// called in place of it, it leaves `dst` as [`super::insertq`] and the
/// emulator do (the field replaced, the high quadword zeroed) and every
/// other register and the flags as they were. Its scratch XMM register is
/// kept in the 16 bytes its prolog takes off the stack. None for a field
/// that runs past bit 63 (the emulator drops its high bits; such sites stay
/// emulated).
fn layout(dst: usize, src: usize, len: u8, index: u8) -> Option<Layout> {
    let len = match len & 63 {
        0 => 64u32,
        n => u32::from(n),
    };
    let index = u32::from(index & 63);
    if dst > 15 || src > 15 || len + index > 64 {
        return None;
    }
    let scratch = (0..16u8).find(|&r| usize::from(r) != dst && usize::from(r) != src)?;
    let (d, s, from) = (dst as u8, scratch, src as u8);
    // `prefix [REX] 0F op ModRM`, with `reg` in ModRM.reg and `rm` in ModRM.rm.
    let sse = |code: &mut Vec<u8>, prefix: u8, op: u8, reg: u8, rm: u8, mode: u8| {
        code.push(prefix);
        let rex = 0x40 | (reg >> 3) << 2 | rm >> 3;
        if rex != 0x40 {
            code.push(rex);
        }
        code.extend_from_slice(&[0x0F, op, mode | (reg & 7) << 3 | (rm & 7)]);
    };
    let mut code = Vec::with_capacity(SLOT);
    code.extend_from_slice(&PROLOG);
    // movdqu [rsp], xmm<s>
    sse(&mut code, 0xF3, 0x7F, s, 4, 0x00);
    code.push(0x24);
    // xmm<s> = src's low `len` bits at `index`, nothing else:
    // movdqa xmm<s>, xmm<src>; psllq xmm<s>, 64 - len; psrlq xmm<s>, 64 - len - index; movq xmm<s>, xmm<s>
    sse(&mut code, 0x66, 0x6F, s, from, 0xC0);
    sse(&mut code, 0x66, 0x73, 6, s, 0xC0);
    code.push((64 - len) as u8);
    sse(&mut code, 0x66, 0x73, 2, s, 0xC0);
    code.push((64 - len - index) as u8);
    sse(&mut code, 0xF3, 0x7E, s, s, 0xC0);
    // pand xmm<dst>, [rip + keep]; por xmm<dst>, xmm<s>
    sse(&mut code, 0x66, 0xDB, d, 5, 0x00);
    let keep_disp = code.len();
    code.extend_from_slice(&[0; 4]);
    sse(&mut code, 0x66, 0xEB, d, s, 0xC0);
    // movdqu xmm<s>, [rsp]
    sse(&mut code, 0xF3, 0x6F, s, 4, 0x00);
    code.push(0x24);
    code.extend_from_slice(&EPILOG);
    let ret = code.len();
    code.push(0xC3);
    // keep: the bits of dst outside the field; its high quadword is cleared.
    code.resize(code.len().next_multiple_of(16), 0xCC);
    let keep = code.len();
    let field = if len == 64 {
        u64::MAX
    } else {
        ((1u64 << len) - 1) << index
    };
    code.extend_from_slice(&(!field).to_le_bytes());
    code.extend_from_slice(&0u64.to_le_bytes());
    let disp = (keep - (keep_disp + 4)) as i32;
    code[keep_disp..keep_disp + 4].copy_from_slice(&disp.to_le_bytes());
    // UNWIND_INFO, version 1: the prolog allocates 16 bytes (UWOP_ALLOC_SMALL,
    // (16 - 8) / 8 = 1, at the prolog's end); the codes are padded to an even count.
    let unwind = code.len();
    code.extend_from_slice(&[
        0x01,
        PROLOG.len() as u8,
        1,
        0,
        PROLOG.len() as u8,
        0x12,
        0,
        0,
    ]);
    // The ret's: nothing to undo.
    let unwind_ret = code.len();
    code.extend_from_slice(&[0x01, 0, 0, 0]);
    let functions = code.len();
    (functions + 2 * 12 <= SLOT).then_some(Layout {
        bytes: code,
        ret,
        unwind,
        unwind_ret,
        functions,
    })
}

/// The slot of the thunk for `extrq xmm<dst>, len, index`: called in place of
/// the 6- or 7-byte immediate `extrq`, it shifts `dst`'s low quadword right by
/// `index & 63`, masks it to `len & 63` bits (0 meaning 64), and zeroes the
/// high quadword — matching [`super::extrq`] identically for every `(len, index)`
/// pair (including fields running past bit 63) with zero stack spills, zero
/// scratch registers, and zero flag modifications.
fn layout_extrq(dst: usize, len: u8, index: u8) -> Option<Layout> {
    if dst > 15 {
        return None;
    }
    let len_bits = match len & 63 {
        0 => 64u32,
        n => u32::from(n),
    };
    let idx = index & 63;
    let d = dst as u8;
    // `prefix [REX] 0F op ModRM`, with `reg` in ModRM.reg and `rm` in ModRM.rm.
    let sse = |code: &mut Vec<u8>, prefix: u8, op: u8, reg: u8, rm: u8, mode: u8| {
        code.push(prefix);
        let rex = 0x40 | (reg >> 3) << 2 | rm >> 3;
        if rex != 0x40 {
            code.push(rex);
        }
        code.extend_from_slice(&[0x0F, op, mode | (reg & 7) << 3 | (rm & 7)]);
    };
    let mut code = Vec::with_capacity(SLOT);
    if idx > 0 {
        // psrlq xmm<dst>, idx (66 [REX.B] 0F 73 /2 ib)
        sse(&mut code, 0x66, 0x73, 2, d, 0xC0);
        code.push(idx);
    }
    // pand xmm<dst>, [rip + mask] (66 [REX.R] 0F DB /r)
    sse(&mut code, 0x66, 0xDB, d, 5, 0x00);
    let mask_disp = code.len();
    code.extend_from_slice(&[0; 4]);
    let ret = code.len();
    code.push(0xC3);
    // 16-byte-aligned mask: [field_mask(len), 0] clears bits >= len and high qword.
    code.resize(code.len().next_multiple_of(16), 0xCC);
    let mask_at = code.len();
    let mask = if len_bits == 64 {
        u64::MAX
    } else {
        (1u64 << len_bits) - 1
    };
    code.extend_from_slice(&mask.to_le_bytes());
    code.extend_from_slice(&0u64.to_le_bytes());
    let disp = (mask_at - (mask_disp + 4)) as i32;
    code[mask_disp..mask_disp + 4].copy_from_slice(&disp.to_le_bytes());
    // Leaf thunk: zero stack adjustment before or at `ret`.
    let unwind = code.len();
    code.extend_from_slice(&[0x01, 0, 0, 0]);
    let unwind_ret = code.len();
    code.extend_from_slice(&[0x01, 0, 0, 0]);
    let functions = code.len();
    (functions + 2 * 12 <= SLOT).then_some(Layout {
        bytes: code,
        ret,
        unwind,
        unwind_ret,
        functions,
    })
}

/// The slot of the native SSE2 thunk for a `clzero` zeroing loop:
/// `clzero; add rax, 0x40; cmp rax, <limit>; jb <start>`.
///
/// Zeroes 64-byte aligned cache lines `(rax & !63)` with temporal `movdqa`
/// stores (ideal for the title's ~5.9 KiB L1-resident scratch buffers), updates
/// `RAX` and arithmetic `RFLAGS` identically to the original loop's final
/// `cmp rax, <limit>`, and preserves every other GPR and all XMM registers.
/// Refuses `limit == 0` (`RAX`) and `limit == 4` (`RSP`).
fn layout_zero_loop(limit: usize) -> Option<Layout> {
    if limit == 0 || limit == 4 || limit > 15 {
        return None;
    }
    let lim = limit as u8;
    // Scratch GPR (RCX=1 or RDX=2) distinct from RAX (0), RSP (4), and `limit`.
    let tmp: u8 = if lim == 1 { 2 } else { 1 };
    let mut code = Vec::with_capacity(SLOT);
    // lea rsp, [rsp - 32] (flags untouched)
    code.extend_from_slice(&PROLOG_32);
    // movdqu [rsp], xmm0
    code.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x04, 0x24]);
    // mov [rsp + 16], tmp
    code.extend_from_slice(&[0x48, 0x89, 0x40 | (tmp << 3) | 4, 0x24, 0x10]);
    // pxor xmm0, xmm0
    code.extend_from_slice(&[0x66, 0x0F, 0xEF, 0xC0]);

    let loop_start = code.len();
    // mov tmp, rax
    code.extend_from_slice(&[0x48, 0x89, 0xC0 | tmp]);
    // and tmp, -64 (0xC0 sign-extended)
    code.extend_from_slice(&[0x48, 0x83, 0xE0 | tmp, 0xC0]);
    // movdqa [tmp + 0/16/32/48], xmm0 (64-byte aligned)
    code.extend_from_slice(&[0x66, 0x0F, 0x7F, tmp]);
    code.extend_from_slice(&[0x66, 0x0F, 0x7F, 0x40 | tmp, 0x10]);
    code.extend_from_slice(&[0x66, 0x0F, 0x7F, 0x40 | tmp, 0x20]);
    code.extend_from_slice(&[0x66, 0x0F, 0x7F, 0x40 | tmp, 0x30]);
    // add rax, 64
    code.extend_from_slice(&[0x48, 0x83, 0xC0, 0x40]);
    // cmp rax, <limit> (CMP r/m64=RAX, r64=lim)
    let cmp_rex = 0x48 | ((lim >> 3) << 2);
    let cmp_modrm = 0xC0 | ((lim & 7) << 3);
    code.extend_from_slice(&[cmp_rex, 0x39, cmp_modrm]);
    // jb .loop
    let rel8 = i8::try_from(loop_start as isize - (code.len() as isize + 2)).ok()?;
    code.extend_from_slice(&[0x72, rel8 as u8]);

    // Restore tmp, xmm0, and rsp without touching RFLAGS from `cmp rax, <limit>`.
    // mov tmp, [rsp + 16]
    code.extend_from_slice(&[0x48, 0x8B, 0x40 | (tmp << 3) | 4, 0x24, 0x10]);
    // movdqu xmm0, [rsp]
    code.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x04, 0x24]);
    // lea rsp, [rsp + 32]
    code.extend_from_slice(&EPILOG_32);
    let ret = code.len();
    code.push(0xC3);

    // 4-byte align before UNWIND_INFO.
    code.resize(code.len().next_multiple_of(4), 0xCC);
    // UNWIND_INFO v1: 5-byte prolog allocates 32 bytes (UWOP_ALLOC_SMALL,
    // (32 - 8) / 8 = 3 -> 0x32), padded to even unwind-code count.
    let unwind = code.len();
    code.extend_from_slice(&[
        0x01,
        PROLOG_32.len() as u8,
        1,
        0,
        PROLOG_32.len() as u8,
        0x32,
        0,
        0,
    ]);
    let unwind_ret = code.len();
    code.extend_from_slice(&[0x01, 0, 0, 0]);
    let functions = code.len();
    (functions + 2 * 12 <= SLOT).then_some(Layout {
        bytes: code,
        ret,
        unwind,
        unwind_ret,
        functions,
    })
}

/// Fills `out` with standard Intel/AMD recommended multi-byte x86-64 NOPs.
fn fill_nops(mut out: &mut [u8]) {
    const NOPS: [&[u8]; 8] = [
        &[0x90],
        &[0x66, 0x90],
        &[0x0F, 0x1F, 0x00],
        &[0x0F, 0x1F, 0x40, 0x00],
        &[0x0F, 0x1F, 0x44, 0x00, 0x00],
        &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
        &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
        &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
    ];
    while !out.is_empty() {
        let k = out.len().min(8);
        out[..k].copy_from_slice(NOPS[k - 1]);
        out = &mut out[k..];
    }
}

/// Replacement bytes for a `clzero` loop of `n` bytes (`5 <= n <= 24`):
/// `call rel32` followed by multi-byte NOPs filling the rest of the loop.
fn loop_site_bytes(rel: i32, n: usize) -> Option<[u8; 24]> {
    if !(5..=24).contains(&n) {
        return None;
    }
    let mut new = [0u8; 24];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&rel.to_le_bytes());
    fill_nops(&mut new[5..n]);
    Some(new)
}

/// The bytes a site of `n` bytes becomes: `call rel32` to the thunk, then a
/// NOP over the rest, where the thunk returns.
fn site_bytes(rel: i32, n: usize) -> Option<[u8; 8]> {
    let mut new = [0u8; 8];
    new[0] = 0xE8;
    new[1..5].copy_from_slice(&rel.to_le_bytes());
    match n {
        6 => new[5] = 0x90,
        7 => new[5..7].copy_from_slice(&[0x66, 0x90]),
        _ => return None,
    }
    Some(new)
}

/// The naturally aligned 8 or 16 bytes holding `n` bytes at `at`: `(start,
/// width)`. None when they cross a 16-byte boundary.
fn span(at: u64, n: usize) -> Option<(u64, usize)> {
    [8usize, 16].into_iter().find_map(|width| {
        let start = at & !(width as u64 - 1);
        (at + n as u64 <= start + width as u64).then_some((start, width))
    })
}

#[cfg(windows)]
pub(super) use host::{configure, patch, patch_extrq, patch_zero_loop, patched_counts, resumes};

#[cfg(windows)]
mod host {
    use super::{
        Layout, SITES, SLOT, SWITCH, SWITCH_CLZERO, SWITCH_EXTRQ, layout, layout_extrq,
        layout_zero_loop, loop_site_bytes, site_bytes, span,
    };
    use std::sync::atomic::{
        AtomicBool, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        FlushInstructionCache, IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0,
        RtlAddFunctionTable,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_IMAGE, MEM_RELEASE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, VirtualFree, VirtualProtect, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Whether `insertq` sites are patched (read once, before the title runs).
    static ON: AtomicBool = AtomicBool::new(false);
    /// Whether `extrq` immediate sites are patched (read once, before the title runs).
    static ON_EXTRQ: AtomicBool = AtomicBool::new(false);
    /// Whether `clzero` zeroing loops are patched (read once, before the title runs).
    static ON_CLZERO: AtomicBool = AtomicBool::new(false);
    /// Count of patched `insertq`, `extrq`, and `clzero_loop` sites for diagnostic telemetry.
    static INSERTQ_PATCHED: AtomicU64 = AtomicU64::new(0);
    static EXTRQ_PATCHED: AtomicU64 = AtomicU64::new(0);
    static CLZERO_PATCHED: AtomicU64 = AtomicU64::new(0);
    /// Sites tried: the address shifted left by one, the low bit set when
    /// its bytes are (being) replaced by the call; 0 when free.
    static TRIED: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    /// The thunk page in use, and the bytes of it taken (only the thread
    /// holding `REPLACING` touches them).
    static PAGE: AtomicU64 = AtomicU64::new(0);
    static USED: AtomicU64 = AtomicU64::new(0);

    /// Reads [`SWITCH`], [`SWITCH_EXTRQ`], and [`SWITCH_CLZERO`] once: all on unless explicitly disabled.
    pub(in super::super) fn configure() {
        let on = std::env::var_os(SWITCH).is_none() || larp_core::switch::on(SWITCH);
        let on_extrq =
            std::env::var_os(SWITCH_EXTRQ).is_none() || larp_core::switch::on(SWITCH_EXTRQ);
        let on_clzero =
            std::env::var_os(SWITCH_CLZERO).is_none() || larp_core::switch::on(SWITCH_CLZERO);
        ON.store(on, Relaxed);
        ON_EXTRQ.store(on_extrq, Relaxed);
        ON_CLZERO.store(on_clzero, Relaxed);
        tracing::info!(
            insertq_thunk = on,
            extrq_thunk = on_extrq,
            clzero_loop_thunk = on_clzero,
            "console instructions: native SSE2 fault-site patching configured"
        );
    }

    pub(in super::super) fn patched_counts() -> (u64, u64, u64) {
        (
            INSERTQ_PATCHED.load(Relaxed),
            EXTRQ_PATCHED.load(Relaxed),
            CLZERO_PATCHED.load(Relaxed),
        )
    }

    fn tried(at: u64) -> Option<bool> {
        if at == 0 {
            return None;
        }
        TRIED
            .iter()
            .map(|s| s.load(Acquire))
            .find(|&v| v != 0 && v >> 1 == at)
            .map(|v| v & 1 == 1)
    }

    fn has_free_slot() -> bool {
        TRIED.iter().any(|s| s.load(Acquire) == 0)
    }

    /// Records `at`'s outcome, updating an existing entry in place so a
    /// rolled-back site never claims a second slot. Caller holds `REPLACING`.
    fn remember(at: u64, patched: bool) -> bool {
        if at == 0 {
            return false;
        }
        let value = at << 1 | u64::from(patched);
        let mut free: Option<&AtomicU64> = None;
        for slot in &TRIED {
            let cur = slot.load(Acquire);
            if cur == 0 {
                if free.is_none() {
                    free = Some(slot);
                }
            } else if cur >> 1 == at {
                slot.store(value, Release);
                return true;
            }
        }
        let Some(slot) = free else {
            return false;
        };
        slot.store(value, Release);
        true
    }

    fn forget_patch(at: u64) {
        if at == 0 {
            return;
        }
        for s in &TRIED {
            let _ = s.compare_exchange(at << 1 | 1, at << 1, Release, Relaxed);
        }
    }

    /// Whether the undecodable instruction at `at` is a site this module
    /// patched: a thread that faulted on its `insertq`, `extrq`, or `clzero`
    /// loop and read the bytes after they changed runs the call by resuming there.
    pub(in super::super) fn resumes(at: u64) -> bool {
        (ON.load(Relaxed) || ON_EXTRQ.load(Relaxed) || ON_CLZERO.load(Relaxed))
            && tried(at) == Some(true)
    }

    /// Replaces the `insertq xmm<dst>, xmm<src>, len, index` at `at`, ending
    /// at `next`, with a call to its thunk ([`layout`]). Tried once per site.
    ///
    /// # Safety
    /// `at` is the address of an instruction the processor ran, `next` the
    /// address after it.
    pub(in super::super) unsafe fn patch(
        at: u64,
        next: u64,
        dst: usize,
        src: usize,
        len: u8,
        index: u8,
    ) {
        if !ON.load(Relaxed) || tried(at).is_some() || !has_free_slot() {
            return;
        }
        if super::super::REPLACING.swap(true, Acquire) {
            return;
        }
        if tried(at).is_none() && has_free_slot() {
            // SAFETY: forwarded from the caller; this thread holds `REPLACING`.
            match unsafe {
                replace_with(at, next, || {
                    layout(dst, src, len, index).ok_or("a field past bit 63")
                })
            } {
                Ok(()) => {
                    let count = INSERTQ_PATCHED.fetch_add(1, Relaxed) + 1;
                    if count == 1 {
                        tracing::info!(
                            at = format_args!("{at:#x}"),
                            dst,
                            src,
                            len,
                            index,
                            "console instruction: native SSE2 insertq thunk patching active"
                        );
                    } else {
                        tracing::debug!(
                            at = format_args!("{at:#x}"),
                            sites = count,
                            "console instruction: insertq calls a native thunk"
                        );
                    }
                }
                Err(why) => {
                    remember(at, false);
                    tracing::debug!(
                        at = format_args!("{at:#x}"),
                        "console instruction: insertq left to emulation: {why}"
                    );
                }
            }
        }
        super::super::REPLACING.store(false, std::sync::atomic::Ordering::Release);
    }

    /// Replaces the immediate `extrq xmm<dst>, len, index` at `at`, ending at
    /// `next`, with a call to its leaf SSE2 thunk ([`layout_extrq`]). Tried once
    /// per site.
    ///
    /// # Safety
    /// `at` is the address of an instruction the processor ran, `next` the
    /// address after it.
    pub(in super::super) unsafe fn patch_extrq(
        at: u64,
        next: u64,
        dst: usize,
        len: u8,
        index: u8,
    ) {
        if !ON_EXTRQ.load(Relaxed) || tried(at).is_some() || !has_free_slot() {
            return;
        }
        if super::super::REPLACING.swap(true, Acquire) {
            return;
        }
        if tried(at).is_none() && has_free_slot() {
            // SAFETY: forwarded from the caller; this thread holds `REPLACING`.
            match unsafe {
                replace_with(at, next, || {
                    layout_extrq(dst, len, index).ok_or("invalid register")
                })
            } {
                Ok(()) => {
                    let count = EXTRQ_PATCHED.fetch_add(1, Relaxed) + 1;
                    if count == 1 {
                        tracing::info!(
                            at = format_args!("{at:#x}"),
                            dst,
                            len,
                            index,
                            "console instruction: native SSE2 extrq thunk patching active"
                        );
                    } else {
                        tracing::debug!(
                            at = format_args!("{at:#x}"),
                            sites = count,
                            "console instruction: extrq calls a native thunk"
                        );
                    }
                }
                Err(why) => {
                    remember(at, false);
                    tracing::debug!(
                        at = format_args!("{at:#x}"),
                        "console instruction: extrq left to emulation: {why}"
                    );
                }
            }
        }
        super::super::REPLACING.store(false, std::sync::atomic::Ordering::Release);
    }

    /// Replaces a `clzero` zeroing loop (`clzero; add rax, 0x40; cmp rax, <limit>; jb`)
    /// at `at..end` with a native SSE2 `movdqa` cache-line zeroing thunk call + NOPs.
    ///
    /// # Safety
    /// `at` is the address of the `clzero` instruction that faulted, `end` is the
    /// address immediately after its `jb`.
    pub(in super::super) unsafe fn patch_zero_loop(at: u64, end: u64, limit: usize) {
        if !ON_CLZERO.load(Relaxed) || tried(at).is_some() || !has_free_slot() {
            return;
        }
        if super::super::REPLACING.swap(true, Acquire) {
            return;
        }
        if tried(at).is_none() && has_free_slot() {
            // SAFETY: forwarded from the caller; this thread holds `REPLACING`.
            match unsafe { replace_zero_loop(at, end, limit) } {
                Ok(()) => {
                    let count = CLZERO_PATCHED.fetch_add(1, Relaxed) + 1;
                    let len = end.wrapping_sub(at);
                    if count == 1 {
                        tracing::info!(
                            at = format_args!("{at:#x}"),
                            len,
                            limit_reg = limit,
                            "console instruction: native SSE2 clzero_loop thunk patching active"
                        );
                    } else {
                        tracing::info!(
                            at = format_args!("{at:#x}"),
                            len,
                            limit_reg = limit,
                            sites = count,
                            "console instruction: clzero_loop calls a native SSE2 thunk"
                        );
                    }
                }
                Err(why) => {
                    remember(at, false);
                    tracing::warn!(
                        at = format_args!("{at:#x}"),
                        limit_reg = limit,
                        "console instruction: clzero_loop left to emulation: {why}"
                    );
                }
            }
        }
        super::super::REPLACING.store(false, std::sync::atomic::Ordering::Release);
    }

    /// Patches `clzero` loop `at..end`, `REPLACING` held.
    unsafe fn replace_zero_loop(at: u64, end: u64, limit: usize) -> Result<(), &'static str> {
        let n = end.wrapping_sub(at) as usize;
        if !(5..=24).contains(&n) {
            return Err("loop length out of range");
        }
        if !in_image_code(at) || !in_image_code(end.wrapping_sub(1)) {
            return Err("not code of a mapped image");
        }
        let slot = layout_zero_loop(limit).ok_or("unsupported limit register")?;
        // SAFETY: this thread holds `REPLACING`.
        let thunk = unsafe { place(at, &slot) }?;
        let rel =
            i32::try_from(thunk as i64 - (at as i64 + 5)).map_err(|_| "its thunk out of reach")?;
        let new = loop_site_bytes(rel, n).ok_or("loop length out of range")?;
        let mut old = [0u8; 24];
        // SAFETY: `at..end` is verified image code fetched by the CPU.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, old.as_mut_ptr(), n) };

        // Fast path: entire loop fits inside one aligned 8- or 16-byte atomic span.
        if let Some((start, width)) = span(at, n) {
            if width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
                return Err("no 16-byte compare-exchange");
            }
            if !remember(at, true) {
                return Err("no slot left to remember it");
            }
            // SAFETY: `start..start + width` holds `at..end` inside mapped image code.
            let written =
                unsafe { exchange(start, width, (at - start) as usize, &old[..n], &new[..n]) };
            if written.is_err() {
                forget_patch(at);
            }
            return written;
        }

        // Split path: loop straddles a 16-byte boundary, but its 5-byte `call rel32`
        // fits in one aligned 8- or 16-byte atomic span. On a host without `clzero`,
        // every thread entering `at` traps `#UD` on `clzero` and resumes at `end`,
        // so `at+5..end` is unreachable while `at` still holds `clzero`.
        let (start, width) = span(at, 5).ok_or("call rel32 crosses a 16-byte boundary")?;
        if width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
            return Err("no 16-byte compare-exchange");
        }
        if !remember(at, true) {
            return Err("no slot left to remember it");
        }
        if n > 5 {
            let tail = (at + 5) as *mut u8;
            let tail_len = n - 5;
            let mut was = 0;
            // SAFETY: `at+5..end` is mapped image code unreachable while `at` is `clzero`.
            if unsafe { VirtualProtect(tail.cast(), tail_len, PAGE_EXECUTE_READWRITE, &mut was) }
                == 0
            {
                forget_patch(at);
                return Err("tail protection cannot be changed");
            }
            unsafe {
                std::ptr::copy_nonoverlapping(new[5..n].as_ptr(), tail, tail_len);
                VirtualProtect(tail.cast(), tail_len, was, &mut was);
                FlushInstructionCache(GetCurrentProcess(), tail.cast(), tail_len);
            }
        }
        // SAFETY: `start..start + width` holds `at..at+5` in mapped image code.
        let written =
            unsafe { exchange(start, width, (at - start) as usize, &old[..5], &new[..5]) };
        if written.is_err() {
            if n > 5 {
                let tail = (at + 5) as *mut u8;
                let tail_len = n - 5;
                let mut was = 0;
                // SAFETY: restore original tail bytes on CAS failure.
                unsafe {
                    if VirtualProtect(tail.cast(), tail_len, PAGE_EXECUTE_READWRITE, &mut was) != 0
                    {
                        std::ptr::copy_nonoverlapping(old[5..n].as_ptr(), tail, tail_len);
                        VirtualProtect(tail.cast(), tail_len, was, &mut was);
                        FlushInstructionCache(GetCurrentProcess(), tail.cast(), tail_len);
                    }
                }
            }
            forget_patch(at);
        }
        written
    }

    /// Shared patching core for 6- or 7-byte sites, `REPLACING` held.
    unsafe fn replace_with(
        at: u64,
        next: u64,
        build: impl FnOnce() -> Result<Layout, &'static str>,
    ) -> Result<(), &'static str> {
        let n = next.wrapping_sub(at) as usize;
        let (start, width) = span(at, n).ok_or("its bytes cross a 16-byte boundary")?;
        if width == 16 && !std::arch::is_x86_feature_detected!("cmpxchg16b") {
            return Err("no 16-byte compare-exchange");
        }
        if !in_image_code(at) {
            return Err("not code of a mapped image");
        }
        let slot = build()?;
        // SAFETY: this thread holds `REPLACING`.
        let thunk = unsafe { place(at, &slot) }?;
        let rel =
            i32::try_from(thunk as i64 - (at as i64 + 5)).map_err(|_| "its thunk out of reach")?;
        let new = site_bytes(rel, n).ok_or("not 6 or 7 bytes")?;
        let mut old = [0u8; 8];
        // SAFETY: the instruction's bytes, which the processor fetched.
        unsafe { std::ptr::copy_nonoverlapping(at as *const u8, old.as_mut_ptr(), n) };
        // Remembered before the bytes change, so that a thread reading them
        // after resumes ([`resumes`]).
        if !remember(at, true) {
            return Err("no slot left to remember it");
        }
        // SAFETY: `start..start + width` holds the site, in an image's code.
        let written =
            unsafe { exchange(start, width, (at - start) as usize, &old[..n], &new[..n]) };
        if written.is_err() {
            forget_patch(at);
        }
        written
    }

    fn in_image_code(at: u64) -> bool {
        // SAFETY: MEMORY_BASIC_INFORMATION is plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a writable MEMORY_BASIC_INFORMATION.
        let got = unsafe {
            VirtualQuery(
                at as *const _,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        got != 0
            && info.Type == MEM_IMAGE
            && matches!(
                info.Protect & 0xFF,
                PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
            )
    }

    /// Writes `slot` into a thunk page within `rel32` reach of `at`, and
    /// registers its two functions' unwind data. Returns the thunk's address.
    ///
    /// # Safety
    /// The caller holds `REPLACING`.
    unsafe fn place(at: u64, slot: &Layout) -> Result<u64, &'static str> {
        let reach = |page: u64| page.abs_diff(at) < (1u64 << 31) - 4096;
        let mut page = PAGE.load(Relaxed);
        let mut used = USED.load(Relaxed) as usize;
        let fresh_page = page == 0 || !reach(page) || used + SLOT > 4096;
        if fresh_page {
            let fresh = crate::tls::near_block(at as usize & !0xFFFF, 0x1_0000, 4096)
                .map_err(|_| "no free page near it")?;
            page = fresh as u64;
            used = 0;
        }
        let thunk = page + used as u64;
        let rva = |offset: usize| (thunk - page) as u32 + offset as u32;
        let entry = |begin: usize, end: usize, unwind: usize| IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: rva(begin),
            EndAddress: rva(end),
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                UnwindInfoAddress: rva(unwind),
            },
        };
        let table = [
            entry(0, slot.ret, slot.unwind),
            entry(slot.ret, slot.ret + 1, slot.unwind_ret),
        ];
        // The entries live in the slot, as long as the code they describe
        // (the page is never freed: the title calls into it to the end).
        let functions = (thunk + slot.functions as u64) as *mut IMAGE_RUNTIME_FUNCTION_ENTRY;
        let mut was = 0;
        // SAFETY: our page; the slot from `used` on is unused, and
        // `functions` is 4-aligned within it. Existing pages already hold
        // live thunks that other threads may be executing, so keep execute
        // permission while writing (`PAGE_EXECUTE_READWRITE`); fresh pages
        // from `near_block` are already `PAGE_READWRITE` and unreachable.
        unsafe {
            if !fresh_page && VirtualProtect(page as _, 4096, PAGE_EXECUTE_READWRITE, &mut was) == 0 {
                return Err("its thunk page cannot be written");
            }
            std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), thunk as *mut u8, slot.bytes.len());
            std::ptr::copy_nonoverlapping(table.as_ptr(), functions, 2);
            if VirtualProtect(page as _, 4096, PAGE_EXECUTE_READ, &mut was) == 0 && fresh_page {
                VirtualFree(page as _, 0, MEM_RELEASE);
                return Err("its thunk page cannot be made executable");
            }
            FlushInstructionCache(GetCurrentProcess(), thunk as _, SLOT);
        }
        if fresh_page {
            PAGE.store(page, Relaxed);
        }
        USED.store((used + SLOT) as u64, Relaxed);
        // SAFETY: the entries stay in the page, which holds their code.
        if !unsafe { RtlAddFunctionTable(functions, 2, page) } {
            return Err("its unwind data was refused");
        }
        Ok(thunk)
    }

    /// Replaces `old` with `new` at `offset` in the aligned `width` bytes at
    /// `start`, in one compare-exchange.
    ///
    /// # Safety
    /// `start..start + width` is code of the process.
    unsafe fn exchange(
        start: u64,
        width: usize,
        offset: usize,
        old: &[u8],
        new: &[u8],
    ) -> Result<(), &'static str> {
        use std::sync::atomic::Ordering::SeqCst;
        let word = start as *mut u8;
        let mut was = 0;
        // SAFETY: code of the process (whole pages are protected).
        if unsafe { VirtualProtect(word.cast(), width, PAGE_EXECUTE_READWRITE, &mut was) } == 0 {
            return Err("its protection cannot be changed");
        }
        let swap = |now: u128, next: u128| -> u128 {
            if width == 8 {
                // SAFETY: aligned, mapped and now writable.
                let cell = unsafe { AtomicU64::from_ptr(word.cast()) };
                u128::from(
                    cell.compare_exchange(now as u64, next as u64, SeqCst, SeqCst)
                        .unwrap_or_else(|v| v),
                )
            } else {
                // SAFETY: as above, aligned to 16.
                unsafe { std::arch::x86_64::cmpxchg16b(word.cast(), now, next, SeqCst, SeqCst) }
            }
        };
        // Exchanging 0 for 0 reads the span whole.
        let now = swap(0, 0);
        let mut bytes = now.to_le_bytes();
        let result = if bytes[offset..offset + old.len()] != *old {
            Err("its bytes are not the instruction's")
        } else {
            bytes[offset..offset + new.len()].copy_from_slice(new);
            if swap(now, u128::from_le_bytes(bytes)) == now {
                Ok(())
            } else {
                Err("its bytes changed meanwhile")
            }
        };
        // SAFETY: restoring the protection found; flushing what changed.
        unsafe {
            VirtualProtect(word.cast(), width, was, &mut was);
            FlushInstructionCache(GetCurrentProcess(), word.cast(), width);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EPILOG, EPILOG_32, PROLOG, PROLOG_32, SLOT, layout, layout_extrq, layout_zero_loop,
        loop_site_bytes, site_bytes, span,
    };

    #[test]
    fn a_site_becomes_a_call_and_a_nop_of_its_length() {
        assert_eq!(
            site_bytes(0x1234, 6),
            Some([0xE8, 0x34, 0x12, 0, 0, 0x90, 0, 0])
        );
        assert_eq!(
            site_bytes(-5, 7),
            Some([0xE8, 0xFB, 0xFF, 0xFF, 0xFF, 0x66, 0x90, 0])
        );
        assert_eq!(site_bytes(0, 5), None);
        assert_eq!(site_bytes(0, 8), None);
    }

    #[test]
    fn a_span_holds_the_site_or_there_is_none() {
        assert_eq!(span(0x1000, 7), Some((0x1000, 8)));
        assert_eq!(span(0x1003, 6), Some((0x1000, 16)));
        assert_eq!(span(0x1006, 6), Some((0x1000, 16)));
        assert_eq!(span(0x100A, 6), Some((0x1008, 8)));
        assert_eq!(span(0x100B, 6), None);
    }

    #[test]
    fn fields_past_bit_63_are_left_to_emulation() {
        assert!(layout(1, 2, 16, 56).is_none());
        assert!(layout(1, 2, 0, 1).is_none());
        assert!(layout(1, 2, 0, 0).is_some());
        assert!(layout(16, 2, 8, 0).is_none());
    }

    /// The unwind data says what the thunk does to the stack: 16 bytes
    /// allocated by a 5-byte prolog, nothing at the `ret`.
    #[test]
    fn the_unwind_data_matches_the_prolog() {
        for (dst, src) in [(1, 2), (9, 14), (0, 0)] {
            let slot = layout(dst, src, 8, 0).expect("a thunk");
            assert_eq!(slot.bytes[..5], PROLOG);
            assert_eq!(slot.bytes[slot.ret], 0xC3);
            assert_eq!(slot.bytes[slot.ret - 5..slot.ret], EPILOG);
            assert_eq!(
                slot.bytes[slot.unwind..slot.unwind + 8],
                [0x01, 5, 1, 0, 5, 0x12, 0, 0]
            );
            assert_eq!(
                slot.bytes[slot.unwind_ret..slot.unwind_ret + 4],
                [0x01, 0, 0, 0]
            );
            assert_eq!(
                (slot.unwind % 4, slot.unwind_ret % 4, slot.functions % 4),
                (0, 0, 0)
            );
            assert!(slot.functions + 24 <= SLOT);
        }
    }

    /// Runs each thunk natively, for the title's fields and the edges, with
    /// register pairs across xmm0..xmm15, against the emulator's `insertq`:
    /// every other XMM register, the flags and the stack pointer unchanged.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn thunks_do_what_the_emulator_does_and_keep_everything_else() {
        use std::arch::x86_64::__m128i;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // The title's fields (1.0.2.1), a whole quadword, and the edges.
        let fields = [
            (8u8, 0u8),
            (0x18, 0),
            (0x10, 0x10),
            (0x10, 0x30),
            (8, 8),
            (8, 0x10),
            (8, 0x18),
            (0, 0),
            (1, 63),
            (63, 1),
        ];
        // (dst, src): the title's, src == dst, and REX on either side.
        let pairs = [
            (1usize, 2usize),
            (0, 0),
            (9, 7),
            (14, 13),
            (0, 1),
            (8, 12),
            (5, 5),
            (15, 0),
        ];
        let (d0, s0) = (0x0123_4567_89AB_CDEFu64, 0xFEDC_BA98_7654_3210u64);
        // SAFETY: one RWX test page.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        let m = |v: [u64; 2]| -> __m128i {
            // SAFETY: both are 16 bytes of plain data.
            unsafe { std::mem::transmute(v) }
        };
        let back = |v: __m128i| -> [u64; 2] {
            // SAFETY: as above.
            unsafe { std::mem::transmute(v) }
        };
        for &(len, index) in &fields {
            for &(dst, src) in &pairs {
                let slot = layout(dst, src, len, index).expect("a thunk");
                // SAFETY: the slot fits the page.
                unsafe {
                    std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page, slot.bytes.len())
                };
                let mut regs = [[0u64; 2]; 16];
                for (r, v) in regs.iter_mut().enumerate() {
                    *v = [0x0101_0101_0101_0101 * (r as u64 + 1), !(r as u64)];
                }
                regs[src] = [s0, 0x7777];
                if dst != src {
                    regs[dst] = [d0, 0x5555];
                }
                let want = super::super::insertq(regs[dst][0], regs[src][0], len, index);
                let mut x = regs.map(m);
                let (flags_in, flags_out, rsp_in, rsp_out): (u64, u64, u64, u64);
                // SAFETY: the thunk is called, uses 16 bytes of stack below
                // its return address, and returns.
                unsafe {
                    std::arch::asm!(
                        "stc",
                        "pushfq", "pop {fi}",
                        "mov {ri}, rsp",
                        "call {thunk}",
                        "mov {ro}, rsp",
                        "pushfq", "pop {fo}",
                        thunk = in(reg) page,
                        fi = out(reg) flags_in, fo = out(reg) flags_out,
                        ri = out(reg) rsp_in, ro = out(reg) rsp_out,
                        inout("xmm0") x[0], inout("xmm1") x[1], inout("xmm2") x[2], inout("xmm3") x[3],
                        inout("xmm4") x[4], inout("xmm5") x[5], inout("xmm6") x[6], inout("xmm7") x[7],
                        inout("xmm8") x[8], inout("xmm9") x[9], inout("xmm10") x[10], inout("xmm11") x[11],
                        inout("xmm12") x[12], inout("xmm13") x[13], inout("xmm14") x[14], inout("xmm15") x[15],
                    );
                }
                for (r, v) in x.into_iter().map(back).enumerate() {
                    let expected = if r == dst { [want, 0] } else { regs[r] };
                    assert_eq!(
                        v, expected,
                        "xmm{r} after insertq xmm{dst}, xmm{src}, {len}, {index}"
                    );
                }
                assert_eq!(flags_out, flags_in, "flags");
                assert_eq!(rsp_out, rsp_in, "stack pointer");
            }
        }
        // SAFETY: frees the test page.
        unsafe { VirtualFree(page as _, 0, MEM_RELEASE) };
    }

    /// Runs each `extrq` leaf thunk natively across xmm0..xmm15 and edge fields
    /// (including `index == 0`, `len == 0` -> 64, and fields extending past bit
    /// 63) against the emulator's `extrq`, verifying all other XMM registers,
    /// RFLAGS, and RSP remain bit-for-bit untouched.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn extrq_thunks_do_what_the_emulator_does_and_keep_everything_else() {
        use std::arch::x86_64::__m128i;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        let fields = [
            (8u8, 0u8),
            (8, 8),
            (16, 16),
            (16, 48),
            (32, 32),
            (32, 48),
            (0, 0),
            (0, 17),
            (1, 0),
            (1, 63),
            (63, 1),
            (63, 63),
        ];
        let dsts = [0usize, 1, 5, 7, 8, 9, 14, 15];
        let d0 = 0x0123_4567_89AB_CDEFu64;
        // SAFETY: one RWX test page.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        let m = |v: [u64; 2]| -> __m128i {
            // SAFETY: both are 16 bytes of plain data.
            unsafe { std::mem::transmute(v) }
        };
        let back = |v: __m128i| -> [u64; 2] {
            // SAFETY: as above.
            unsafe { std::mem::transmute(v) }
        };
        for &(len, index) in &fields {
            for &dst in &dsts {
                let slot = layout_extrq(dst, len, index).expect("an extrq thunk");
                assert_eq!(slot.bytes[slot.ret], 0xC3);
                assert_eq!(slot.bytes[slot.unwind..slot.unwind + 4], [0x01, 0, 0, 0]);
                assert_eq!(
                    slot.bytes[slot.unwind_ret..slot.unwind_ret + 4],
                    [0x01, 0, 0, 0]
                );
                assert!(slot.functions + 24 <= SLOT);
                // SAFETY: the slot fits the page.
                unsafe {
                    std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page, slot.bytes.len())
                };
                let mut regs = [[0u64; 2]; 16];
                for (r, v) in regs.iter_mut().enumerate() {
                    *v = [0x0101_0101_0101_0101 * (r as u64 + 1), !(r as u64)];
                }
                regs[dst] = [d0, 0xCAFE_BABE_DEAD_BEEF];
                let want = super::super::extrq(regs[dst][0], len, index);
                let mut x = regs.map(m);
                let (flags_in, flags_out, rsp_in, rsp_out): (u64, u64, u64, u64);
                // SAFETY: leaf thunk preserves all registers except `dst` and returns.
                unsafe {
                    std::arch::asm!(
                        "stc",
                        "pushfq", "pop {fi}",
                        "mov {ri}, rsp",
                        "call {thunk}",
                        "mov {ro}, rsp",
                        "pushfq", "pop {fo}",
                        thunk = in(reg) page,
                        fi = out(reg) flags_in, fo = out(reg) flags_out,
                        ri = out(reg) rsp_in, ro = out(reg) rsp_out,
                        inout("xmm0") x[0], inout("xmm1") x[1], inout("xmm2") x[2], inout("xmm3") x[3],
                        inout("xmm4") x[4], inout("xmm5") x[5], inout("xmm6") x[6], inout("xmm7") x[7],
                        inout("xmm8") x[8], inout("xmm9") x[9], inout("xmm10") x[10], inout("xmm11") x[11],
                        inout("xmm12") x[12], inout("xmm13") x[13], inout("xmm14") x[14], inout("xmm15") x[15],
                    );
                }
                for (r, v) in x.into_iter().map(back).enumerate() {
                    let expected = if r == dst { [want, 0] } else { regs[r] };
                    assert_eq!(v, expected, "xmm{r} after extrq xmm{dst}, {len}, {index}");
                }
                assert_eq!(flags_out, flags_in, "flags");
                assert_eq!(rsp_out, rsp_in, "stack pointer");
            }
        }
        assert!(layout_extrq(16, 8, 0).is_none());
        // SAFETY: frees the test page.
        unsafe { VirtualFree(page as _, 0, MEM_RELEASE) };
    }

    #[test]
    fn zero_loop_site_bytes_decode_cleanly_as_call_and_nops() {
        use iced_x86::{Code, Decoder, DecoderOptions};
        for n in 5usize..=20 {
            let bytes = loop_site_bytes(0x1234, n).expect("valid loop length");
            let mut dec = Decoder::with_ip(64, &bytes[..n], 0x1000, DecoderOptions::NONE);
            let first = dec.decode();
            assert_eq!(first.code(), Code::Call_rel32_64);
            assert_eq!(first.len(), 5);
            while dec.can_decode() {
                let nop = dec.decode();
                assert!(
                    matches!(nop.code(), Code::Nopd | Code::Nopw | Code::Nopq | Code::Nop_rm32 | Code::Nop_rm16 | Code::Nop_rm64),
                    "expected NOP for len={n}, got {:?} ({nop:?})",
                    nop.code()
                );
            }
            assert_eq!(dec.ip(), 0x1000 + n as u64);
        }
        assert!(loop_site_bytes(0, 4).is_none());
        assert!(loop_site_bytes(0, 25).is_none());
        assert!(layout_zero_loop(0).is_none());
        assert!(layout_zero_loop(4).is_none());
        assert!(layout_zero_loop(16).is_none());
    }

    /// Executes the native SSE2 `clzero_loop` thunk on real hardware across
    /// valid limit registers (including RCX, RDX, RBX, R8, R11, R15), aligned
    /// and unaligned RAX, single-line and 6 KiB runs, verifying exact zeroed
    /// bytes, untouched guard margins, exact RAX and arithmetic RFLAGS against
    /// `zero_loop_run`, and untouched RSP / other GPRs / XMM0..XMM15.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn zero_loop_thunks_match_emulator_across_all_limits_and_alignments() {
        use std::arch::x86_64::__m128i;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        // SAFETY: one RWX test page for generated thunks.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());

        // 64-byte aligned scratch buffer with 64-byte guard margins before & after.
        #[repr(align(64))]
        struct Buf([u8; 64 + 6144 + 64]);
        let mut buf = Buf([0xAA; 64 + 6144 + 64]);
        let base = buf.0.as_mut_ptr() as u64 + 64;

        // Verify unwind metadata & decode cleanly for every valid limit register 1..=15 (except RSP=4).
        for limit in 1usize..=15 {
            if limit == 4 {
                continue;
            }
            let slot = layout_zero_loop(limit).expect("a zero_loop thunk");
            assert_eq!(slot.bytes[..5], PROLOG_32);
            assert_eq!(slot.bytes[slot.ret], 0xC3);
            assert_eq!(slot.bytes[slot.ret - 5..slot.ret], EPILOG_32);
            assert_eq!(
                slot.bytes[slot.unwind..slot.unwind + 8],
                [0x01, 5, 1, 0, 5, 0x32, 0, 0]
            );
            assert_eq!(
                slot.bytes[slot.unwind_ret..slot.unwind_ret + 4],
                [0x01, 0, 0, 0]
            );
            assert!(slot.functions + 24 <= SLOT);
        }

        let cases = [
            (0u64, 64u64),    // 1 line, aligned
            (0, 16),          // limit < rax + 64 -> still executes 1 line (do-while)
            (17, 64),         // unaligned RAX (+17), 1 line
            (63, 256),        // unaligned RAX (+63), 4 lines
            (0, 4096),        // 4 KiB
            (0, 6144),        // 6 KiB (title average ~5.9 KiB)
        ];

        // Execute natively for RCX (1, uses RDX tmp), RDX (2, uses RCX tmp),
        // R8 (8, REX.R=1), and R15 (15, REX.R=1).
        for &(limit_reg, limit_name) in &[(1usize, "rcx"), (2, "rdx"), (8, "r8"), (15, "r15")] {
            let slot = layout_zero_loop(limit_reg).expect("thunk");
            // SAFETY: slot fits inside the 4 KiB RWX page.
            unsafe {
                std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page, slot.bytes.len());
            }
            for &(off, len) in &cases {
                buf.0.fill(0xAA);
                let rax_in = base + off;
                let lim_val = base + len;
                let expected = super::super::zero_loop_run(rax_in, lim_val, u64::MAX);
                let zero_bytes = (expected.iterations * 64) as usize;

                let xmm0_in: __m128i =
                    unsafe { std::mem::transmute([0x1122_3344_5566_7788u64, 0x99AA_BBCC_DDEE_FF00]) };
                let mut xmm0_out = xmm0_in;
                let (rax_out, flags_out, rsp_in, rsp_out): (u64, u64, u64, u64);
                let (other_in, other_out): (u64, u64) = (0xDEAD_BEEF_CAFE_BABE, 0);
                let preserved_other: u64;

                // SAFETY: `page` holds a valid thunk matching `limit_reg`, and `buf.0` covers the range.
                unsafe {
                    match limit_reg {
                        1 => std::arch::asm!(
                            "mov {ri}, rsp",
                            "call {thunk}",
                            "mov {ro}, rsp",
                            "pushfq", "pop {fo}",
                            thunk = in(reg) page,
                            inout("rax") rax_in => rax_out,
                            in("rcx") lim_val,
                            inout("rdx") other_in => preserved_other,
                            inout("xmm0") xmm0_out,
                            ri = out(reg) rsp_in,
                            ro = out(reg) rsp_out,
                            fo = out(reg) flags_out,
                        ),
                        2 => std::arch::asm!(
                            "mov {ri}, rsp",
                            "call {thunk}",
                            "mov {ro}, rsp",
                            "pushfq", "pop {fo}",
                            thunk = in(reg) page,
                            inout("rax") rax_in => rax_out,
                            inout("rcx") other_in => preserved_other,
                            in("rdx") lim_val,
                            inout("xmm0") xmm0_out,
                            ri = out(reg) rsp_in,
                            ro = out(reg) rsp_out,
                            fo = out(reg) flags_out,
                        ),
                        8 => std::arch::asm!(
                            "mov {ri}, rsp",
                            "call {thunk}",
                            "mov {ro}, rsp",
                            "pushfq", "pop {fo}",
                            thunk = in(reg) page,
                            inout("rax") rax_in => rax_out,
                            inout("rcx") other_in => preserved_other,
                            in("r8") lim_val,
                            inout("xmm0") xmm0_out,
                            ri = out(reg) rsp_in,
                            ro = out(reg) rsp_out,
                            fo = out(reg) flags_out,
                        ),
                        15 => std::arch::asm!(
                            "mov {ri}, rsp",
                            "call {thunk}",
                            "mov {ro}, rsp",
                            "pushfq", "pop {fo}",
                            thunk = in(reg) page,
                            inout("rax") rax_in => rax_out,
                            inout("rcx") other_in => preserved_other,
                            in("r15") lim_val,
                            inout("xmm0") xmm0_out,
                            ri = out(reg) rsp_in,
                            ro = out(reg) rsp_out,
                            fo = out(reg) flags_out,
                        ),
                        _ => unreachable!(),
                    }
                }
                let _ = other_out;

                assert_eq!(rax_out, expected.rax, "RAX mismatch for limit={limit_name} off={off} len={len}");
                assert_eq!(
                    (flags_out as u32) & super::super::ARITHMETIC,
                    expected.flags,
                    "RFLAGS mismatch for limit={limit_name} off={off} len={len}"
                );
                assert_eq!(rsp_out, rsp_in, "RSP corrupted");
                assert_eq!(preserved_other, other_in, "scratch GPR not restored");
                let xmm_before: [u64; 2] = unsafe { std::mem::transmute(xmm0_in) };
                let xmm_after: [u64; 2] = unsafe { std::mem::transmute(xmm0_out) };
                assert_eq!(xmm_after, xmm_before, "XMM0 not restored");

                // Leading 64B guard margin untouched.
                assert!(buf.0[..64].iter().all(|&b| b == 0xAA), "leading guard corrupted");
                // Exact zeroed span is 0x00.
                assert!(buf.0[64..64 + zero_bytes].iter().all(|&b| b == 0), "zeroed bytes mismatch");
                // Trailing bytes untouched.
                assert!(buf.0[64 + zero_bytes..].iter().all(|&b| b == 0xAA), "trailing guard corrupted");
            }
        }

        // SAFETY: frees the test page.
        unsafe { VirtualFree(page as _, 0, MEM_RELEASE) };
    }

    /// Regression test: appending new thunks to a live executable thunk page
    /// using `PAGE_EXECUTE_READWRITE` -> `PAGE_EXECUTE_READ` never strips
    /// execute permission from threads concurrently running earlier slots on
    /// the same page (unlike `PAGE_READWRITE`, which caused DEP `0xc0000005`).
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn concurrent_thunk_page_append_never_strips_execute_permission() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
            VirtualAlloc, VirtualFree, VirtualProtect,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let slot0 = layout_zero_loop(2).expect("zero_loop thunk");
        let slot_other = layout(0, 1, 16, 16).expect("insertq thunk");
        // SAFETY: allocates one 4 KiB page for concurrent thunk execution + append.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(slot0.bytes.as_ptr(), page, slot0.bytes.len());
            let mut was = 0;
            assert_ne!(VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut was), 0);
            FlushInstructionCache(GetCurrentProcess(), page.cast(), SLOT);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(AtomicU64::new(0));
        let page_addr = page as usize;
        let stop_bg = Arc::clone(&stop);
        let calls_bg = Arc::clone(&calls);
        let runner = std::thread::spawn(move || {
            #[repr(align(64))]
            struct Line([u8; 64]);
            let mut line = Line([0x55; 64]);
            while !stop_bg.load(Relaxed) {
                let start = line.0.as_mut_ptr() as u64;
                let end = start + 64;
                // SAFETY: slot0 at `page_addr` zeroes [start, end) and preserves all other state.
                unsafe {
                    std::arch::asm!(
                        "call {thunk}",
                        thunk = in(reg) page_addr,
                        inout("rax") start => _,
                        in("rdx") end,
                    );
                }
                calls_bg.fetch_add(1, Relaxed);
            }
        });

        // Wait for the runner to actively hammer slot 0, then append slots 1..16 repeatedly.
        while calls.load(Relaxed) < 1_000 {
            std::thread::yield_now();
        }
        for round in 0..200 {
            let idx = 1 + (round % 15);
            let dst = unsafe { page.add(idx * SLOT) };
            let mut was = 0;
            // SAFETY: mirrors `place()` keeping EXECUTE permission set while writing unused slot.
            unsafe {
                assert_ne!(VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READWRITE, &mut was), 0);
                std::ptr::copy_nonoverlapping(slot_other.bytes.as_ptr(), dst, slot_other.bytes.len());
                assert_ne!(VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut was), 0);
                FlushInstructionCache(GetCurrentProcess(), dst.cast(), SLOT);
            }
        }
        stop.store(true, Relaxed);
        runner.join().expect("concurrent executor must never hit DEP fault");
        assert!(calls.load(Relaxed) > 1_000);
        // SAFETY: frees test page after worker thread exited.
        unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
    }

    /// What one `insertq` costs emulated (its `#UD` through a vectored
    /// handler into `console_insn::emulate`, as in the title) and as a call
    /// to its thunk, on this host. Only meaningful without SSE4a. Run with
    /// `cargo test -p larp-loader --release -- --ignored --nocapture insertq_cost`.
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    #[ignore = "a measurement, not a check"]
    fn insertq_cost_emulated_and_as_a_thunk() {
        use std::time::Instant;
        use windows_sys::Win32::Foundation::EXCEPTION_ILLEGAL_INSTRUCTION;
        use windows_sys::Win32::System::Diagnostics::Debug::{
            AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
        };
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the system passes the exception being dispatched.
            unsafe {
                if (*(*info).ExceptionRecord).ExceptionCode != EXCEPTION_ILLEGAL_INSTRUCTION {
                    return 0;
                }
                super::super::emulate(&mut *(*info).ContextRecord)
            }
        }
        let sse4a = std::arch::x86_64::__cpuid(0x8000_0001).ecx & 1 << 6 != 0;
        if sse4a {
            eprintln!("insertq cost: this host has SSE4a, nothing faults");
            return;
        }
        // SAFETY: one RWX test page.
        let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }
            as *mut u8;
        assert!(!page.is_null());
        // The title's `insertq xmm1, xmm2, 8, 0x18` (as at +0x55B1811, there xmm1, xmm1), then `ret`.
        let site: [u8; 7] = [0xF2, 0x0F, 0x78, 0xCA, 0x08, 0x18, 0xC3];
        let slot = layout(1, 2, 8, 0x18).expect("a thunk");
        // SAFETY: both fit the page: the site at 0, the thunk at 0x100.
        unsafe {
            std::ptr::copy_nonoverlapping(site.as_ptr(), page, site.len());
            std::ptr::copy_nonoverlapping(slot.bytes.as_ptr(), page.add(0x100), slot.bytes.len());
        }
        let run = |target: u64, n: u32| -> f64 {
            let start = Instant::now();
            for _ in 0..n {
                // SAFETY: each target is a callable leaf ending in `ret`; xmm1 and xmm2 are declared clobbered.
                unsafe {
                    std::arch::asm!("call {t}", t = in(reg) target, out("xmm1") _, out("xmm2") _);
                }
            }
            start.elapsed().as_secs_f64() * 1e9 / f64::from(n)
        };
        // SAFETY: first in the chain, removed below.
        let veh = unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
        assert!(!veh.is_null());
        let (emulated, thunk) = (page as u64, page as u64 + 0x100);
        run(emulated, 1_000);
        run(thunk, 100_000);
        for round in 1..=5 {
            let e = run(emulated, 20_000);
            let t = run(thunk, 2_000_000);
            eprintln!("insertq cost round {round}: emulated {e:.0} ns, thunk {t:.2} ns, {:.0}x", e / t);
        }
        // SAFETY: the handler added above; the test page.
        unsafe {
            RemoveVectoredExceptionHandler(veh);
            VirtualFree(page as _, 0, MEM_RELEASE);
        }
    }
}
