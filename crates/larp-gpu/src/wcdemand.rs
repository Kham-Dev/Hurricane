//! The title's write-combined heap, committed as it is used.
//!
//! The title commits the whole heap at start (`xmem_init_memtype_heaps`,
//! the console's size for it) and its allocator hands out ranges of it;
//! an allocation that finds no room stops the title at a break. The
//! allocator keeps its books beside the heap, not in it, and takes and
//! frees through two entries of its class (`xmem_extheap_alloc_vfn`,
//! `xmem_extheap_free_vfn`).
//! Nothing of the title's needs a byte of the heap
//! outside a live allocation, and none relies on an allocation's memory
//! being cleared.
//!
//! So the heap is only reserved here ([`on_demand`], asked by
//! `XMemVirtualAlloc`), at a size no quality option reaches, and the two
//! entries are detoured: an allocation's pages are committed when the
//! allocator hands it out ([`allocated`]), and when it is freed the pages
//! no neighbour shares are given back ([`freeing`]). The process then
//! holds what the title has allocated, not the console's worst case.
//!
//! The pages are given back before the allocator hears of the free: until
//! then no other allocation can be handed their range, and one handed a
//! neighbouring range meanwhile commits its own pages again before its
//! caller has the address.
//!
//! On the console a freed range stays readable. A read or write of the
//! heap outside a live allocation (the title's after a free, or one of
//! ours of a buffer just released) faults here; the handler commits the
//! page and has the instruction run again, and the count is in the memory
//! line ([`figures`]).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualAlloc, VirtualFree};

/// The host's page.
const PAGE: usize = 4096;

/// The title's allocator object for the heap, 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The heap's reservation and the protection its pages are committed with,
/// zeros until [`reserved`].
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicUsize = AtomicUsize::new(0);

struct Allocation {
    len: usize,
    /// Only successful allocation-time commits contribute to COUNTS[0].
    counted: bool,
}

/// The hook returns the address even when the initial commit fails. The
/// fault handler can commit those pages later, so every live range must
/// protect its shared pages from a neighbour's free.
static LIVE: Mutex<BTreeMap<usize, Allocation>> = Mutex::new(BTreeMap::new());
/// Bytes committed now and at most, pages committed by the handler, and
/// commits the host refused; then, since [`figures`] last took them, the
/// commits of [`allocated`], nanoseconds in them, the decommits of
/// [`freeing`] and nanoseconds in them (each under the live allocations'
/// lock, in every build).
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const COMMITS: usize = 4;
const COMMIT_NS: usize = 5;
const DECOMMITS: usize = 6;
const DECOMMIT_NS: usize = 7;
/// Frames presented when [`figures`] last took the per-frame counts.
static FIGURES_FRAME: AtomicU64 = AtomicU64::new(0);

/// The detours on the allocator's entries are in place for the allocator
/// object at `allocator`: from now on the heap's reservation is not
/// committed. Call before the title runs.
pub fn arm(allocator: usize) {
    ALLOCATOR.store(allocator, Relaxed);
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` is the
/// heap's and is to be made without its commit.
pub fn on_demand(kind: u32, flags: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && crate::regions::is_wc_heap(kind, flags, protect)
}

/// The heap was reserved at `[base, base + len)`, its pages to be
/// committed with the host protection `protect`.
pub fn reserved(base: usize, len: usize, protect: u32) {
    PROTECT.store(protect as usize, Relaxed);
    RANGE[1].store(base + len, Relaxed);
    RANGE[0].store(base, std::sync::atomic::Ordering::Release);
    install();
}

fn in_range(at: usize) -> bool {
    let base = RANGE[0].load(std::sync::atomic::Ordering::Acquire);
    base != 0 && base <= at && at < RANGE[1].load(Relaxed)
}

/// Whether `at` falls inside the on-demand write-combined heap reservation
/// whose pages may be dynamically decommitted between allocations.
#[inline]
pub(crate) fn contains(at: usize) -> bool {
    in_range(at)
}

fn live() -> std::sync::MutexGuard<'static, BTreeMap<usize, Allocation>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

fn allocated_with<E>(
    live: &mut BTreeMap<usize, Allocation>,
    counts: &[AtomicU64; 8],
    at: usize,
    len: usize,
    commit: impl FnOnce(usize, usize) -> Result<(), E>,
) -> Result<(), E> {
    let (from, to) = (at & !(PAGE - 1), (at + len).next_multiple_of(PAGE));
    let started = std::time::Instant::now();
    let result = commit(from, to - from);
    counts[COMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    counts[COMMITS].fetch_add(1, Relaxed);
    live.insert(at, Allocation { len, counted: result.is_ok() });
    if let Err(error) = result {
        counts[3].fetch_add(1, Relaxed);
        return Err(error);
    }
    let now = counts[0].fetch_add((to - from) as u64, Relaxed) + (to - from) as u64;
    counts[1].fetch_max(now, Relaxed);
    Ok(())
}

fn freeing_with(
    live: &mut BTreeMap<usize, Allocation>,
    counts: &[AtomicU64; 8],
    at: usize,
    decommit: impl FnOnce(usize, usize),
) {
    let Some(Allocation { len, counted }) = live.remove(&at) else {
        return;
    };
    let below = live.range(..at).next_back().map_or(0, |(&a, entry)| a + entry.len);
    let above = live.range(at..).next().map_or(usize::MAX, |(&a, _)| a);
    let from = (at & !(PAGE - 1)).max(below.next_multiple_of(PAGE));
    let to = (at + len).next_multiple_of(PAGE).min(above & !(PAGE - 1));
    // Each successful commit counts the whole rounded range, including
    // pages shared with neighbours. Faults have their own counter.
    if counted {
        counts[0].fetch_sub(((at + len).next_multiple_of(PAGE) - (at & !(PAGE - 1))) as u64, Relaxed);
    }
    if from < to {
        let started = std::time::Instant::now();
        decommit(from, to - from);
        counts[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        counts[DECOMMITS].fetch_add(1, Relaxed);
    }
}

/// The allocator object `allocator` handed out `[at, at + len)`: its pages
/// are committed before the caller has the address if the host allows it.
pub fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let len = len.max(1);
    let mut live = live();
    let result = allocated_with(&mut live, &COUNTS, at, len, |from, size| {
        // SAFETY: pages of the heap's reservation; committing a committed page
        // leaves it as it is.
        let done = unsafe {
            VirtualAlloc(from as *const _, size, MEM_COMMIT, PROTECT.load(Relaxed) as u32)
        };
        if done.is_null() {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    });
    if let Err(error) = result {
        drop(live);
        tracing::error!(
            at = format_args!("{at:#x}"),
            len,
            %error,
            "write-combined heap: an allocation's pages could not be committed"
        );
    }
}

/// The allocator object `allocator` is about to free the allocation at
/// `at`: the pages no live neighbour shares are given back.
pub fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let mut live = live();
    freeing_with(&mut live, &COUNTS, at, |from, size| {
        // SAFETY: whole pages of the heap's reservation that no live
        // allocation reaches; the allocator has not freed the range yet,
        // so none is handed it meanwhile.
        unsafe { VirtualFree(from as *mut _, size, MEM_DECOMMIT) };
    });
}

/// Bytes committed at allocation time now and at most (a shared page
/// counted for each successful commit), pages the handler committed on
/// demand, and refused commits. The per-frame figures since the last call
/// track commit and decommit counts and elapsed milliseconds. `None`
/// while the title commits the heap itself.
pub(crate) fn figures() -> Option<([u64; 4], [f64; 4])> {
    if RANGE[0].load(Relaxed) == 0 {
        return None;
    }
    let now = crate::queue::presented();
    let frames = now.saturating_sub(FIGURES_FRAME.swap(now, Relaxed)).max(1) as f64;
    let per_frame = [COMMITS, COMMIT_NS, DECOMMITS, DECOMMIT_NS].map(|i| {
        let n = COUNTS[i].swap(0, Relaxed) as f64 / frames;
        if i == COMMIT_NS || i == DECOMMIT_NS { n / 1e6 } else { n }
    });
    Some((std::array::from_fn(|i| COUNTS[i].load(Relaxed)), per_frame))
}

/// Lock-free check (safe inside a VEH handler: never acquires `LdrpLoaderLock`)
/// for whether a faulting instruction pointer lives in a third-party mod plugin
/// (`.asi` or known mod host). Used to keep foreign read scanners from
/// demand-committing unused GPU write-combined or alias-pool memory.
pub fn is_foreign_mod_code(code: usize) -> bool {
    if code == 0 {
        return false;
    }
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let read_bytes = |address: usize, out: &mut [u8]| -> bool {
        let mut got = 0usize;
        // SAFETY: safe self-process read; bad pointers fail cleanly without faulting.
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                address as *const _,
                out.as_mut_ptr().cast(),
                out.len(),
                &mut got,
            )
        };
        ok != 0 && got == out.len()
    };
    let read_usize = |address: usize| -> Option<usize> {
        let mut buf = [0u8; size_of::<usize>()];
        read_bytes(address, &mut buf).then(|| usize::from_ne_bytes(buf))
    };
    // SAFETY: zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: queries address space metadata for `code`.
    let n = unsafe { VirtualQuery(code as *const _, &mut mbi, size_of_val(&mbi)) };
    if n == 0 || mbi.Type != MEM_IMAGE || mbi.AllocationBase.is_null() {
        return false;
    }
    let base = mbi.AllocationBase as usize;
    #[cfg(target_arch = "x86_64")]
    let peb: usize = {
        let p: usize;
        // SAFETY: reads thread's own PEB pointer from GS:[0x60].
        unsafe {
            std::arch::asm!("mov {}, gs:[0x60]", out(reg) p, options(nostack, readonly, preserves_flags));
        }
        p
    };
    #[cfg(not(target_arch = "x86_64"))]
    let peb: usize = 0;
    let Some(ldr) = read_usize(peb.wrapping_add(0x18)) else {
        return false;
    };
    let head = ldr.wrapping_add(0x10);
    let Some(mut entry) = read_usize(head) else {
        return false;
    };
    for _ in 0..4096 {
        if entry == head || entry == 0 {
            return false;
        }
        if read_usize(entry.wrapping_add(0x30)) == Some(base) {
            let mut len_buf = [0u8; 2];
            if !read_bytes(entry.wrapping_add(0x58), &mut len_buf) {
                return false;
            }
            let Some(buf_ptr) = read_usize(entry.wrapping_add(0x60)) else {
                return false;
            };
            let units = (usize::from(u16::from_le_bytes(len_buf)) / 2).min(128);
            let mut name_u16 = [0u16; 128];
            // SAFETY: `units` u16 elements viewed as raw bytes.
            let slice = unsafe {
                std::slice::from_raw_parts_mut(name_u16.as_mut_ptr().cast::<u8>(), units * 2)
            };
            if !read_bytes(buf_ptr, slice) {
                return false;
            }
            return is_foreign_mod_dll_name(&name_u16[..units]);
        }
        let Some(next) = read_usize(entry) else {
            return false;
        };
        entry = next;
    }
    false
}

fn is_foreign_mod_dll_name(name_u16: &[u16]) -> bool {
    let mut ascii = [0u8; 128];
    let n = name_u16.len().min(ascii.len());
    for (dst, &ch) in ascii[..n].iter_mut().zip(&name_u16[..n]) {
        *dst = if ch < 128 { (ch as u8).to_ascii_lowercase() } else { b'?' };
    }
    let name = &ascii[..n];
    name.ends_with(b".asi")
        || matches!(
            name,
            b"vicehook.dll" | b"vise_core.dll" | b"scripthookvi.dll" | b"uikit.dll"
        )
}

/// Installs the handler for an access to an uncommitted heap page, once.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 || !in_range(at) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if what == 0 && is_foreign_mod_code(r.ExceptionAddress as usize) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let page = at & !(PAGE - 1);
        // SAFETY: a page of the heap's reservation. No lock is taken: a
        // free giving the same page back at this moment leaves it to fault
        // once more.
        if unsafe { VirtualAlloc(page as *const _, PAGE, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if COUNTS[2].fetch_add(1, Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                code = format_args!("{:#x}", r.ExceptionAddress as usize),
                write = what == 1,
                "write-combined heap: an uncommitted page was accessed and committed"
            );
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(outside));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zero_counts() -> [AtomicU64; 8] {
        [const { AtomicU64::new(0) }; 8]
    }

    #[test]
    fn failed_commit_protects_shared_page_without_underflow_on_free() {
        let base = 0x10000;
        let half = PAGE / 2;
        for (failed, neighbour) in [(base, base + half), (base + half, base)] {
            let mut live = BTreeMap::new();
            let counts = zero_counts();

            assert!(allocated_with(&mut live, &counts, failed, half, |_, _| Err(())).is_err());
            assert!(!live[&failed].counted);
            assert_eq!(counts[0].load(Relaxed), 0);
            assert_eq!(counts[1].load(Relaxed), 0);
            assert_eq!(counts[3].load(Relaxed), 1);
            assert_eq!(counts[COMMITS].load(Relaxed), 1);

            allocated_with(&mut live, &counts, neighbour, half, |_, _| Ok::<(), ()>(())).unwrap();
            assert_eq!(counts[0].load(Relaxed), PAGE as u64);
            freeing_with(&mut live, &counts, neighbour, |_, _| panic!("shared page still in use"));
            assert_eq!(counts[0].load(Relaxed), 0);
            assert_eq!(counts[DECOMMITS].load(Relaxed), 0);

            let mut decommitted = None;
            freeing_with(&mut live, &counts, failed, |from, size| {
                decommitted = Some((from, size));
            });
            assert_eq!(decommitted, Some((base, PAGE)));
            assert!(live.is_empty());
            assert_eq!(counts[0].load(Relaxed), 0);
            assert_eq!(counts[DECOMMITS].load(Relaxed), 1);
        }
    }

    #[test]
    fn freeing_failed_commit_first_preserves_neighbours_charge_and_page() {
        let mut live = BTreeMap::new();
        let counts = zero_counts();
        let base = 0x10000;
        let other = base + PAGE / 2;
        allocated_with(&mut live, &counts, base, PAGE / 2, |_, _| Ok::<(), ()>(())).unwrap();
        assert!(allocated_with(&mut live, &counts, other, PAGE, |_, _| Err(())).is_err());

        let mut freed = Vec::new();
        freeing_with(&mut live, &counts, other, |from, size| freed.push((from, size)));
        assert_eq!(freed, [(base + PAGE, PAGE)]);
        assert_eq!(counts[0].load(Relaxed), PAGE as u64);
        freeing_with(&mut live, &counts, base, |from, size| freed.push((from, size)));
        assert_eq!(freed, [(base + PAGE, PAGE), (base, PAGE)]);
        assert_eq!(counts[0].load(Relaxed), 0);
    }

    #[test]
    fn live_neighbour_retains_shared_page_until_both_are_freed() {
        let mut live = BTreeMap::new();
        let counts = zero_counts();

        assert!(allocated_with(&mut live, &counts, 0x10000, PAGE / 2, |_, _| Ok::<(), ()>(())).is_ok());
        assert!(allocated_with(
            &mut live,
            &counts,
            0x10000 + PAGE / 2,
            PAGE / 2,
            |_, _| Ok::<(), ()>(()),
        )
        .is_ok());
        assert_eq!(counts[0].load(Relaxed), (PAGE * 2) as u64);
        assert_eq!(counts[1].load(Relaxed), (PAGE * 2) as u64);

        let mut decommitted = None;
        freeing_with(&mut live, &counts, 0x10000, |from, size| {
            decommitted = Some((from, size));
        });
        assert_eq!(decommitted, None);
        assert_eq!(counts[0].load(Relaxed), PAGE as u64);

        freeing_with(&mut live, &counts, 0x10000 + PAGE / 2, |from, size| {
            decommitted = Some((from, size));
        });
        assert_eq!(decommitted, Some((0x10000, PAGE)));
        assert_eq!(counts[0].load(Relaxed), 0);
        assert_eq!(counts[DECOMMITS].load(Relaxed), 1);
    }

    #[test]
    fn foreign_mod_name_filter_catches_asi_and_mod_hosts_only() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert!(is_foreign_mod_dll_name(&wide("trunk_outfits.asi")));
        assert!(is_foreign_mod_dll_name(&wide("CustomMod.ASI")));
        assert!(is_foreign_mod_dll_name(&wide("ViceHook.dll")));
        assert!(is_foreign_mod_dll_name(&wide("vise_core.dll")));
        assert!(!is_foreign_mod_dll_name(&wide("larp-hurricane.exe")));
        assert!(!is_foreign_mod_dll_name(&wide("larp-image-b99f876b.dll")));
        assert!(!is_foreign_mod_dll_name(&wide("ucrtbase.dll")));
        assert!(!is_foreign_mod_dll_name(&wide("ntdll.dll")));
    }
}
