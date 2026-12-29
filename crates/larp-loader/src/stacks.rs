//! Where every thread is: `LARP_STACKS=<seconds>[,<seconds>...]` prints
//! each thread's unwound stack as `module+rva` that many seconds after
//! [`dump_stacks_on_schedule`], to find what a title waits on.

use std::ffi::c_void;
use std::io::Write;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationThread, ThreadBasicInformation, ThreadQuerySetWin32StartAddress,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree, NTSTATUS, STATUS_NO_MORE_ENTRIES, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, RtlLookupFunctionEntry,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, GetThreadId, OpenThread, ResumeThread,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
    THREAD_SYNCHRONIZE, WaitForSingleObject,
};

use crate::crash::{MAX_FRAMES, diagnostic_bytes, locate, unwind_into};

/// Reads `LARP_STACKS` and, if set, starts a thread that prints every
/// thread's stack at each listed time (seconds from now).
pub fn dump_stacks_on_schedule() {
    let Ok(list) = std::env::var("LARP_STACKS") else {
        return;
    };
    let mut times: Vec<f64> = list
        .split(',')
        .filter_map(|t| t.trim().parse().ok())
        .collect();
    times.sort_by(f64::total_cmp);
    let start = std::time::Instant::now();
    std::thread::spawn(move || {
        for t in times {
            let at = std::time::Duration::from_secs_f64(t.max(0.0));
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            dump_stacks();
        }
    });
}

/// `THREAD_BASIC_INFORMATION` (ntddk).
#[repr(C)]
struct BasicInfo {
    exit_status: i32,
    teb: *const usize,
    client_id: [usize; 2],
    affinity: usize,
    priority: i32,
    base_priority: i32,
}

/// `GetThreadContext` wants a 16-byte aligned context.
#[repr(C, align(16))]
struct Aligned(CONTEXT);

/// A thread of this process, open to be inspected more than once.
pub struct Thread {
    id: u32,
    handle: HANDLE,
    teb: *const usize,
}

impl Thread {
    /// All threads in this process except the calling one.
    pub fn others() -> Vec<Thread> {
        ids_of_others().into_iter().filter_map(Thread::open).collect()
    }

    fn open(id: u32) -> Option<Thread> {
        let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
        // SAFETY: opens a thread of our own process.
        let handle = unsafe { OpenThread(access, 0, id) };
        if handle.is_null() {
            return None;
        }
        let mut thread = Thread {
            id,
            handle,
            teb: std::ptr::null(),
        };
        thread.teb = thread.basic()?.teb;
        (!thread.teb.is_null()).then_some(thread)
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn name(&self) -> String {
        name_of(self.handle)
    }

    pub fn stack(&self, frames: &mut Vec<u64>) {
        frames.clear();
        frames.reserve(MAX_FRAMES);
        // SAFETY: zeroed is a valid CONTEXT.
        let mut context = Aligned(unsafe { std::mem::zeroed() });
        context.0.ContextFlags = CONTEXT_FULL_AMD64;
        // SAFETY: stops, reads, and resumes another thread without allocating while suspended.
        unsafe {
            if SuspendThread(self.handle) == u32::MAX {
                return;
            }
            if GetThreadContext(self.handle, &mut context.0) != 0 {
                let (high, low) = (
                    self.teb.add(1).read_volatile(),
                    self.teb.add(2).read_volatile(),
                );
                unwind_into(context.0, low, high, frames);
            }
            ResumeThread(self.handle);
        }
    }

    pub fn function(address: u64) -> u64 {
        let mut image = 0;
        // SAFETY: looks up the unwind function table entry covering `address`.
        unsafe {
            let entry = RtlLookupFunctionEntry(address, &mut image, std::ptr::null_mut());
            if entry.is_null() {
                address
            } else {
                image + u64::from((*entry).BeginAddress)
            }
        }
    }

    fn basic(&self) -> Option<BasicInfo> {
        let mut info = BasicInfo {
            exit_status: 0,
            teb: std::ptr::null(),
            client_id: [0; 2],
            affinity: 0,
            priority: 0,
            base_priority: 0,
        };
        // SAFETY: writes `info`, whose layout and size match `THREAD_BASIC_INFORMATION`.
        let status = unsafe {
            NtQueryInformationThread(
                self.handle,
                ThreadBasicInformation,
                (&raw mut info).cast(),
                size_of::<BasicInfo>() as u32,
                std::ptr::null_mut(),
            )
        };
        (status == 0).then_some(info)
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: we opened it.
        unsafe { CloseHandle(self.handle) };
    }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// Opens the next thread in `process` after `thread` (null: first thread).
    fn NtGetNextThread(
        process: HANDLE,
        thread: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> NTSTATUS;
}

/// Thread IDs of this process's other threads.
///
/// Queries the process directly via `NtGetNextThread` instead of taking a system-wide
/// `CreateToolhelp32Snapshot` (which enumerates every thread across all Windows processes and can
/// stall for 100-340 ms every few seconds during background driver-thread scans).
/// Set `LARP_THREADS_OF_PROCESS=0` to fall back to Toolhelp snapshots.
fn ids_of_others() -> Vec<u32> {
    const TRIES: usize = 20;
    const NAME: &str = "LARP_THREADS_OF_PROCESS";
    static ASKS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let asks = *ASKS.get_or_init(|| {
        !std::env::var(NAME)
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    });
    let asked = if asks {
        (0..TRIES).find_map(|_| ids_from_process())
    } else {
        None
    };
    asked.unwrap_or_else(ids_from_snapshot)
}

/// Process-local thread enumeration via `NtGetNextThread`. Returns `None` if Windows refuses
/// or the anchor thread exited mid-walk so the caller retries cleanly.
fn ids_from_process() -> Option<Vec<u32>> {
    const ACCESS: u32 = THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE;
    // SAFETY: plain query of current thread ID.
    let me = unsafe { GetCurrentThreadId() };
    let mut ids = Vec::with_capacity(256);
    let mut last: HANDLE = std::ptr::null_mut();
    loop {
        let mut next: HANDLE = std::ptr::null_mut();
        // SAFETY: advances from an open handle (or null) to the next thread handle in our process,
        // closing the previous handle once after checking whether it exited mid-enumeration.
        let (status, ended) = unsafe {
            let status = NtGetNextThread(GetCurrentProcess(), last, ACCESS, 0, 0, &mut next);
            let ended = status != 0 && !last.is_null() && WaitForSingleObject(last, 0) != WAIT_TIMEOUT;
            if !last.is_null() {
                CloseHandle(last);
            }
            (status, ended)
        };
        if status != 0 {
            return (status == STATUS_NO_MORE_ENTRIES && !ended).then_some(ids);
        }
        // SAFETY: `next` is a live handle returned by `NtGetNextThread`.
        let id = unsafe { GetThreadId(next) };
        if id != 0 && id != me {
            ids.push(id);
        }
        last = next;
    }
}

fn ids_from_snapshot() -> Vec<u32> {
    // SAFETY: plain queries and a snapshot of this process's threads.
    let (me, process, snapshot) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    let mut ids = Vec::new();
    if snapshot == INVALID_HANDLE_VALUE {
        return ids;
    }
    // SAFETY: zeroed is a valid THREADENTRY32; its size is set before use.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: `snapshot` is open; `entry` is sized.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: we opened it.
    unsafe { CloseHandle(snapshot) };
    ids
}

/// Prints every other thread's stack to stderr. Each thread is suspended
/// only while its context is read and unwound into a buffer allocated
/// beforehand (it may hold the heap lock).
pub fn dump_stacks() {
    let ids = ids_of_others();
    let mut stderr = std::io::stderr();
    let _ = writeln!(stderr, "larp: stacks of {} threads", ids.len());
    let title = crate::threads::title_bounds();
    for id in ids {
        // SAFETY: opens a thread of our own process.
        let thread = unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            )
        };
        if thread.is_null() {
            continue;
        }
        // SAFETY: zeroed is a valid CONTEXT.
        let mut context = Aligned(unsafe { std::mem::zeroed() });
        let (frames, (priority, base)) = frames_of(thread, &mut context);
        let _ = writeln!(
            stderr,
            "  thread {id} \"{}\" start {} priority {priority} (base {base})",
            name_of(thread),
            locate(start_of(thread))
        );
        if let Some((image, size)) = title
            && let Some(&pc) = frames.first()
            && let Some(rva) = title_frame(pc as usize, image, size)
        {
            let _ = report_title(&mut stderr, &context.0, image, rva);
        }
        for (i, pc) in frames.into_iter().enumerate() {
            let _ = writeln!(stderr, "    #{i:<2} {}", locate(pc as usize));
        }
        // SAFETY: we opened it.
        unsafe { CloseHandle(thread) };
    }
}

/// The thread's frames and its current and base scheduling priority (0-31).
fn frames_of(thread: HANDLE, context: &mut Aligned) -> (Vec<u64>, (i32, i32)) {
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    let mut info: BasicInfo = BasicInfo {
        exit_status: 0,
        teb: std::ptr::null(),
        client_id: [0; 2],
        affinity: 0,
        priority: 0,
        base_priority: 0,
    };
    // SAFETY: writes `info`, whose layout and size are the system's.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadBasicInformation,
            (&raw mut info).cast(),
            size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.teb.is_null() {
        return (frames, (0, 0));
    }
    // SAFETY: the TEB of a live thread of this process: its NT_TIB holds
    // the stack base at +8 and the stack limit at +0x10.
    let (high, low) = unsafe { (info.teb.add(1).read(), info.teb.add(2).read()) };
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    // SAFETY: suspends, reads and resumes a thread that is not this one;
    // nothing between suspend and resume allocates or takes a lock the
    // thread could hold besides the unwinder's own.
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return (frames, (info.priority, info.base_priority));
        }
        if GetThreadContext(thread, &mut context.0) != 0 {
            unwind_into(context.0, low, high, &mut frames);
        }
        ResumeThread(thread);
    }
    (frames, (info.priority, info.base_priority))
}

fn start_of(thread: HANDLE) -> usize {
    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    start
}

fn name_of(thread: HANDLE) -> String {
    let mut name = std::ptr::null_mut();
    // SAFETY: the system allocates the string; we free it with LocalFree.
    unsafe {
        if GetThreadDescription(thread, &mut name) < 0 || name.is_null() {
            return String::new();
        }
        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
        LocalFree(name.cast::<c_void>());
        text
    }
}

fn title_frame(pc: usize, base: usize, size: usize) -> Option<usize> {
    pc.checked_sub(base).filter(|&rva| rva < size)
}

const GROUP_BYTES: usize = 0x510;
const SAMPLE_LIMIT: usize = 256;

#[derive(Default, Debug, PartialEq)]
struct Histogram {
    empty: usize,
    deleted: usize,
    zero: usize,
}

impl Histogram {
    fn add(&mut self, controls: [u8; 16]) {
        for byte in controls {
            match byte {
                0x80 => self.empty += 1,
                0xfe => self.deleted += 1,
                0 => self.zero += 1,
                _ => {}
            }
        }
    }
}

// The group offset register is scratch by the time a stall is observed.
// Recover the stable data register from the loop's load, then recompute
// the offset from the masked index. Never follow an unrecognized operand.
fn data_register(code: &[u8]) -> Option<usize> {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind};
    let mut offset = None;
    for ins in Decoder::new(64, code, DecoderOptions::NONE) {
        if ins.mnemonic() == Mnemonic::Imul
            && ins.op_count() == 3
            && ins.immediate(2) == GROUP_BYTES as u64
        {
            offset = Some(ins.op0_register().full_register());
        }
        if matches!(ins.mnemonic(), Mnemonic::Vmovdqa | Mnemonic::Vmovdqu)
            && ins.op1_kind() == OpKind::Memory
            && ins.memory_index_scale() == 1
            && ins.memory_displacement64() == 0
        {
            let (a, b) = (ins.memory_base(), ins.memory_index());
            let data = if a == offset? {
                b
            } else if b == offset? {
                a
            } else {
                return None;
            };
            return data.is_gpr64().then(|| data.number());
        }
    }
    None
}

fn report_title(out: &mut impl Write, c: &CONTEXT, base: usize, rva: usize) -> std::io::Result<()> {
    // In x86 register encoding order.
    let regs = [
        c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12,
        c.R13, c.R14, c.R15,
    ];
    let names = [
        "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12",
        "r13", "r14", "r15",
    ];
    write!(out, "    title+{rva:#x}")?;
    for (name, value) in names.into_iter().zip(regs) {
        write!(out, " {name}={value:#x}")?;
    }
    writeln!(out)?;
    let (start, index, mask) = match rva {
        0x1c607..=0x1c658 => (0x1c607, c.Rcx as u32, c.Rdx as u32),
        0x73b1..=0x7400 => (0x73b1, c.R10 as u32, c.R8 as u32),
        _ => return Ok(()),
    };
    let Some(reg) = diagnostic_bytes::<32>(base + start).and_then(|code| data_register(&code))
    else {
        return writeln!(out, "    table probe: unrecognized group load");
    };
    report_table(out, regs[reg] as usize, index & mask, mask)
}

fn report_table(out: &mut impl Write, data: usize, index: u32, mask: u32) -> std::io::Result<()> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: zero is valid for this plain data record.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the output is sized for one record. The address is only queried.
    let queried = unsafe { VirtualQuery(data as *const _, &mut info, size_of_val(&info)) };
    write!(
        out,
        "    table probe data={data:#x} group={index} mask={mask:#x}"
    )?;
    if queried == 0 {
        write!(out, " VirtualQuery failed")?;
    } else {
        write!(
            out,
            " state={:#x} protection={:#x}",
            info.State, info.Protect
        )?;
    }
    let read = |i: usize| {
        data.checked_add(i.checked_mul(GROUP_BYTES)?)
            .and_then(diagnostic_bytes::<16>)
    };
    match read(index as usize) {
        Some(bytes) => write!(out, " controls={bytes:02x?}")?,
        None => write!(out, " controls=unreadable")?,
    }
    // The mask and pointer may both be corrupt. Stop at the first failed
    // read and always identify partial samples. The thread has resumed.
    let groups = mask as usize + 1;
    let mut sampled = 0;
    let mut counts = Histogram::default();
    for i in 0..groups.min(SAMPLE_LIMIT) {
        let Some(bytes) = read(i) else { break };
        counts.add(bytes);
        sampled += 1;
    }
    writeln!(
        out,
        " sampled={sampled}/{groups} 0x80={} 0xfe={} 0x00={}",
        counts.empty, counts.deleted, counts.zero
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_frame_excludes_other_images_and_the_end() {
        assert_eq!(title_frame(99, 100, 10), None);
        assert_eq!(title_frame(100, 100, 10), Some(0));
        assert_eq!(title_frame(109, 100, 10), Some(9));
        assert_eq!(title_frame(110, 100, 10), None);
    }

    #[test]
    fn histogram_counts_only_exact_markers_across_groups() {
        let mut h = Histogram::default();
        h.add([0; 16]);
        h.add([
            0x80, 0xfe, 0xfe, 0xff, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
        ]);
        assert_eq!(
            h,
            Histogram {
                empty: 1,
                deleted: 2,
                zero: 16
            }
        );
    }

    #[test]
    fn unreadable_control_group_stops_the_sample() {
        assert_eq!(diagnostic_bytes::<16>(1), None);
        let mut log = Vec::new();
        report_table(&mut log, 1, 0, u32::MAX).unwrap();
        assert!(
            String::from_utf8(log)
                .unwrap()
                .contains("controls=unreadable sampled=0/")
        );
    }

    #[test]
    fn group_load_and_current_controls_use_the_masked_index() {
        // and ecx,edx / imul r8,rcx,510h / vmovdqa xmm0,[rax+r8]
        let mut code = [0u8; 32];
        code[..15].copy_from_slice(&[
            0x21, 0xd1, 0x4c, 0x69, 0xc1, 0x10, 5, 0, 0, 0xc4, 0xa1, 0x79, 0x6f, 4, 0,
        ]);
        let mut groups = [0u8; GROUP_BYTES * 2];
        groups[GROUP_BYTES] = 0x80;
        // SAFETY: zeroed is a valid CONTEXT.
        let mut c: CONTEXT = unsafe { std::mem::zeroed() };
        c.Rax = groups.as_ptr() as u64;
        c.Rcx = 3;
        c.Rdx = 1;
        let mut log = Vec::new();
        report_title(&mut log, &c, code.as_ptr() as usize - 0x1c607, 0x1c658).unwrap();
        let log = String::from_utf8(log).unwrap();
        assert!(log.contains("controls=[80, 00"), "{log}");
        assert!(log.contains("sampled=2/2 0x80=1 0xfe=0 0x00=31"));

        // Second register layout with a synthetic [rcx+r11] load.
        code[..16].copy_from_slice(&[
            0x45, 0x21, 0xc2, 0x4d, 0x69, 0xda, 0x10, 5, 0, 0, 0xc4, 0xa1, 0x79, 0x6f, 0x0c, 0x19,
        ]);
        c.Rcx = c.Rax;
        c.R10 = 2;
        c.R8 = 1;
        let mut log = Vec::new();
        report_title(&mut log, &c, code.as_ptr() as usize - 0x73b1, 0x73b1).unwrap();
        let log = String::from_utf8(log).unwrap();
        assert!(log.contains("group=0 mask=0x1"), "{log}");
        assert!(log.contains("controls=[00, 00"));
        assert!(log.contains("sampled=2/2 0x80=1 0xfe=0 0x00=31"));
    }
}
