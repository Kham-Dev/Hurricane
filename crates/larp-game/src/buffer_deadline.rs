//! Build constants and pure millisecond-deadline arithmetic for title buffer
//! requests (prevents premature "Couldn't save" timeouts at high frame rates).

pub const UNPAUSED_CLOCK_MS: usize = 0xA94_3768;
pub const BUFFER_MODULE: usize = 0x764_A92C;
pub const DEADLINE_OFFSET: usize = 4;
pub const CONSOLE_FRAMES_PER_SECOND: u32 = 30;

// Verified helper RVAs called by the title's buffer request / expiry functions.
pub const FN_RELEASE: usize = 0x6B_9940;
pub const FN_CREATE: usize = 0x23D_5CD0;
pub const FN_LOOK: usize = 0x51D_0A60;
pub const FN_REQUEST: usize = 0x4FE_FC40;
pub const FN_RESIDENT: usize = 0x553_47E0;

/// Converts a console frame budget (`frames` at 30 FPS) into an unpaused-clock
/// millisecond deadline. Returns `0` when `frames == 0` (no deadline) and
/// avoids `0` on wraparound since `0` is the sentinel for "no deadline".
pub const fn deadline_after(now_ms: u32, frames: u32) -> u32 {
    if frames == 0 {
        return 0;
    }
    let scaled = (frames as u64) * 1000 / (CONSOLE_FRAMES_PER_SECOND as u64);
    let allowed = if scaled > 0x7FFF_FFFF { 0x7FFF_FFFF } else { scaled as u32 };
    let d = now_ms.wrapping_add(allowed);
    if d == 0 { 1 } else { d }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_matches_30fps_console_budget_and_handles_wraparound() {
        assert_eq!(deadline_after(1000, 0), 0);
        assert_eq!(deadline_after(0, 100), 3333);
        assert_eq!(deadline_after(u32::MAX - 1000, 100), 2332);
        // Wrap landing exactly on sentinel 0 advances to 1.
        assert_eq!(deadline_after(0u32.wrapping_sub(3333), 100), 1);
        // Huge frame counts clamp to signed i32::MAX range.
        assert_eq!(deadline_after(0, u32::MAX), 0x7FFF_FFFF);
    }
}
