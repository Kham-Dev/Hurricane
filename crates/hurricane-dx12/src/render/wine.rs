//! Wine / vkd3d-proton environment configuration applied before D3D12 device creation.
//!
//! By default vkd3d-proton caps host-visible VRAM (`GPU_UPLOAD` heaps) at 1/16 of dedicated VRAM,
//! forcing dynamic buffers into system RAM. Appending `no_upload_hvv` to `VKD3D_CONFIG` lifts that
//! cap under Wine/Proton without affecting native Windows.

const CONFIG: &str = "VKD3D_CONFIG";
const NO_LIMIT: &str = "no_upload_hvv";

/// Returns true when running under Wine/Proton (`ntdll!wine_get_version` present).
pub(crate) fn on_wine() -> bool {
    static WINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WINE.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: static NUL-terminated ASCII module/export names.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    })
}

fn with_ours(words: &str) -> Option<String> {
    if words.split([',', ';']).any(|word| word.trim() == NO_LIMIT) {
        return None;
    }
    Some(if words.trim().is_empty() {
        NO_LIMIT.to_owned()
    } else {
        format!("{},{NO_LIMIT}", words.trim().trim_end_matches([',', ';']))
    })
}

/// Appends `no_upload_hvv` to `VKD3D_CONFIG` under Wine before the first D3D12 device is created.
/// Set `LARP_PC_RENDER_WINE_LIMIT=1` to keep vkd3d-proton's default cap.
///
/// # Safety
/// Must be called during single-threaded startup before other threads read the environment.
pub(crate) unsafe fn configure_vkd3d() {
    if !on_wine() || std::env::var("LARP_PC_RENDER_WINE_LIMIT").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    if let Some(words) = with_ours(&std::env::var(CONFIG).unwrap_or_default()) {
        tracing::info!("PC renderer: under Wine, lifting host-visible VRAM cap: {CONFIG}={words}");
        // SAFETY: single-threaded startup per caller contract.
        unsafe { std::env::set_var(CONFIG, words) };
    }
}

#[cfg(test)]
mod tests {
    use super::with_ours;

    #[test]
    fn appends_no_upload_hvv_without_duplicating() {
        assert_eq!(with_ours("").as_deref(), Some("no_upload_hvv"));
        assert_eq!(with_ours("log_memory_budget, ").as_deref(), Some("log_memory_budget,no_upload_hvv"));
        assert_eq!(with_ours("fault,no_upload_hvv"), None);
        assert_eq!(with_ours("no_upload_hvv2").as_deref(), Some("no_upload_hvv2,no_upload_hvv"));
    }
}
