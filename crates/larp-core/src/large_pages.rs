//! Stack-only mimalloc purge-delay policy evaluated before the global allocator initializes.

pub const PURGE_ENV: &str = "LARP_MIMALLOC_PURGE_MS";
pub const DEFAULT_PURGE_LOW_RAM_MS: std::ffi::c_long = 200;
pub const DEFAULT_PURGE_HIGH_RAM_MS: std::ffi::c_long = 5000;
/// Match > 20 GiB roomy-host threshold so 16 GiB PCs keep the conservative 200 ms purge.
const TWENTY_GIB: u64 = 20 << 30;
const FIRMWARE_ALLOWANCE: u64 = 512 << 20;
const PURGE_ENV_WIDE: [u16; 23] = [
    b'L' as u16, b'A' as u16, b'R' as u16, b'P' as u16, b'_' as u16,
    b'M' as u16, b'I' as u16, b'M' as u16, b'A' as u16, b'L' as u16, b'L' as u16, b'O' as u16, b'C' as u16, b'_' as u16,
    b'P' as u16, b'U' as u16, b'R' as u16, b'G' as u16, b'E' as u16, b'_' as u16,
    b'M' as u16, b'S' as u16, 0,
];

#[cfg(windows)]
#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}
#[cfg(windows)]
const _: () = assert!(std::mem::size_of::<MemoryStatusEx>() == 64);

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetEnvironmentVariableW(name: *const u16, buffer: *mut u16, size: u32) -> u32;
    fn GetPhysicallyInstalledSystemMemory(total_memory_in_kilobytes: *mut u64) -> i32;
    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
}

/// Chooses mimalloc's `MI_OPTION_PURGE_DELAY` in milliseconds from `LARP_MIMALLOC_PURGE_MS` and physical RAM.
/// Hosts with > 20 GiB default to 5000 ms to eliminate 200 ms `mi_os_decommit_ex` + re-zeroing churn during play;
/// <= 20 GiB hosts keep 200 ms so shared-VRAM spills never compete with retained arenas.
pub fn purge_delay_for(said: Option<&str>, phys_bytes: u64) -> std::ffi::c_long {
    let default = if phys_bytes > TWENTY_GIB { DEFAULT_PURGE_HIGH_RAM_MS } else { DEFAULT_PURGE_LOW_RAM_MS };
    let Some(v) = said.map(str::trim).filter(|v| !v.is_empty()) else {
        return default;
    };
    if v.eq_ignore_ascii_case("auto") {
        return default;
    }
    if ["off", "false", "no"].iter().any(|w| v.eq_ignore_ascii_case(w)) {
        return DEFAULT_PURGE_LOW_RAM_MS;
    }
    match v.parse::<i64>() {
        Ok(ms) => ms.clamp(-1, 3_600_000) as std::ffi::c_long,
        Err(_) => default,
    }
}

/// Queries physical RAM without touching the global allocator.
fn physical_ram_bytes() -> u64 {
    #[cfg(windows)]
    {
        let mut kb = 0u64;
        // SAFETY: stack out-parameter for SMBIOS installed physical memory in KiB.
        if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) } != 0 && kb != 0 {
            return kb.saturating_mul(1024);
        }
        let mut status = MemoryStatusEx {
            length: std::mem::size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: `length` is initialized to `sizeof(MEMORYSTATUSEX)`.
        if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 && status.total_phys != 0 {
            return status.total_phys.saturating_add(FIRMWARE_ALLOWANCE);
        }
    }
    0
}

/// Stack-only query for `mi_option_set_default(MI_OPTION_PURGE_DELAY, ...)` before the global allocator is first used.
pub fn mimalloc_purge_delay_ms() -> std::ffi::c_long {
    let phys = physical_ram_bytes();
    #[cfg(windows)]
    {
        let mut wide = [0u16; 64];
        // SAFETY: NUL-terminated UTF-16 name and stack destination buffer.
        let len = unsafe { GetEnvironmentVariableW(PURGE_ENV_WIDE.as_ptr(), wide.as_mut_ptr(), wide.len() as u32) } as usize;
        if len == 0 || len >= wide.len() {
            return purge_delay_for(None, phys);
        }
        let mut ascii = [0u8; 64];
        for (dst, &ch) in ascii[..len].iter_mut().zip(&wide[..len]) {
            *dst = if ch <= 0x7f { ch as u8 } else { b'?' };
        }
        purge_delay_for(std::str::from_utf8(&ascii[..len]).ok(), phys)
    }
    #[cfg(not(windows))]
    {
        purge_delay_for(None, phys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purge_delay_scales_with_physical_ram_above_20_gib_and_honors_overrides() {
        let low = 8u64 << 30;
        let sixteen = 16u64 << 30;
        let twenty = TWENTY_GIB;
        let twenty_four = 24u64 << 30;
        let high = 32u64 << 30;

        assert_eq!(purge_delay_for(None, low), 200);
        assert_eq!(purge_delay_for(None, sixteen), 200);
        assert_eq!(purge_delay_for(None, twenty), 200);
        assert_eq!(purge_delay_for(None, twenty + 1), 5000);
        assert_eq!(purge_delay_for(None, twenty_four), 5000);
        assert_eq!(purge_delay_for(None, high), 5000);

        for auto in ["", "  ", "auto", " AUTO "] {
            assert_eq!(purge_delay_for(Some(auto), sixteen), 200);
            assert_eq!(purge_delay_for(Some(auto), twenty_four), 5000);
        }
        for off in ["off", " OFF ", "false", "no"] {
            assert_eq!(purge_delay_for(Some(off), high), 200);
            assert_eq!(purge_delay_for(Some(off), low), 200);
        }
        assert_eq!(purge_delay_for(Some("0"), high), 0);
        assert_eq!(purge_delay_for(Some("200"), high), 200);
        assert_eq!(purge_delay_for(Some(" 2500 "), low), 2500);
        assert_eq!(purge_delay_for(Some("-1"), low), -1);
        assert_eq!(purge_delay_for(Some("-99"), high), -1);
        assert_eq!(purge_delay_for(Some("99999999"), low), 3_600_000);
        assert_eq!(purge_delay_for(Some("invalid"), sixteen), 200);
        assert_eq!(purge_delay_for(Some("invalid"), high), 5000);
    }
}
