//! Ensures sun-shadow recording jobs read the live shadow-shader set pointer rather than a stale
//! per-job snapshot.
//!
//! When a graphics quality setting triggers a live renderer resource rebuild (shadows, GI, etc.),
//! the draw thread frees and recreates the sun-shadow shader set while the next frame's recording
//! jobs are already queued with a copy of the old pointer. Reading the live global at record time
//! prevents the multi-threaded access violation when those queued jobs execute.

/// Recording site: `mov rcx, [rsi+0x49e0]` (stale per-job pointer snapshot).
const READS: usize = 0x0053_748C;
const NOTE: [u8; 7] = [0x48, 0x8B, 0x8E, 0xE0, 0x49, 0x00, 0x00];
/// Global pointer holding the currently active sun-shadow shader set (read when preparing jobs at `+0x7b50d3`).
const SHADERS: usize = 0x084D_CA20;

/// Same-length `mov rcx, [rip + disp32]` loading the live global directly.
const fn reads_the_variable() -> [u8; 7] {
    let [a, b, c, d] = ((SHADERS - (READS + NOTE.len())) as u32).to_le_bytes();
    [0x48, 0x8B, 0x0D, a, b, c, d]
}

/// # Safety
/// The retail image is mapped at `base` and none of its threads run yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: by contract nothing of the program runs yet; replaces one 7-byte register load with another.
    unsafe { larp_loader::patch(base + READS, &NOTE, &reads_the_variable()) }
        .map_err(|e| format!("sun shadow shaders: {e}"))?;
    tracing::info!("the engine: sun shadow jobs read live shader set at +{SHADERS:#x}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_the_variable_the_jobs_are_filled_from() {
        let new = reads_the_variable();
        assert_eq!(new[..3], [0x48, 0x8B, 0x0D]);
        let far = i32::from_le_bytes(new[3..].try_into().unwrap());
        assert_eq!(READS + 7 + far as usize, SHADERS);
        // The engine's own job-fill instruction targets the exact same global.
        assert_eq!(0x007B_50DA + 0x07D2_7946, SHADERS);
    }
}
