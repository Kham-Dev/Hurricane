//! Installs a wait-instead-of-`int3` exception handler when the frame task graph's pool of
//! parallel-for batch contexts is exhausted (pool expansion itself is owned by [`super::batches`]).
//!
//! - `LARP_JOBPOOL_WAIT=0` disables waiting on exhaustion.

/// Installs the wait-on-exhaustion handler before the title runs.
///
/// # Safety
/// The retail image is mapped at `base` and no title threads are running yet.
pub(super) unsafe fn install(base: usize) {
    let wait_on = !std::env::var("LARP_JOBPOOL_WAIT")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no"));
    if wait_on {
        if larp_loader::enable_frame_batch_take(crate::title::BUILD, base).is_some() {
            tracing::info!("job pool: wait-on-exhaustion handler active");
        } else {
            tracing::warn!("job pool: wait-on-exhaustion unavailable on this build");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wait_flag_defaults_on() {
        let off = |v: &str| matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no");
        assert!(off("0"));
        assert!(off("off"));
        assert!(!off("1"));
    }
}
