//! Native Windows Imaging Component (WIC) thumbnail decoder & local disk cache
//! for `Hurricane.exe`'s live Mod Browser image previews.
//!
//! Zero external image crates: decodes WebP, JPEG, and PNG directly via
//! `IWICImagingFactory` into premultiplied 32-bit BGRA bitmaps scaled cleanly
//! to 16:9 card thumbnail dimensions (`320x180`).

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

#[derive(Clone)]
pub struct ThumbImage {
    pub w: u32,
    pub h: u32,
    /// Top-down 32-bit BGRA pixels (`w * h * 4` bytes).
    pub bgra: Vec<u8>,
}

/// Deterministic FNV-1a hex key for caching thumbnail URLs on disk.
fn url_cache_key(url: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in url.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn cache_file_path(root_dir: &Path, url: &str) -> PathBuf {
    root_dir.join("cache").join("mod-thumbs").join(format!("{}.img", url_cache_key(url)))
}

/// Loads a mod thumbnail from disk cache or fetches via HTTPS, then decodes to
/// a crisp 16:9 BGRA bitmap (`max_w x max_h`) via native Windows WIC.
pub fn fetch_and_decode_thumb(root_dir: &Path, url: &str, max_w: u32, max_h: u32) -> Option<ThumbImage> {
    if !url.starts_with("https://") {
        return None;
    }
    let path = cache_file_path(root_dir, url);
    if let Ok(bytes) = fs::read(&path)
        && !bytes.is_empty()
        && let Some(img) = decode_bgra(&bytes, max_w, max_h)
    {
        return Some(img);
    }
    let (status, bytes) = crate::updater::http_get_bytes(
        url,
        "image/webp,image/jpeg,image/png,*/*",
        8_000,
        2 * 1024 * 1024,
    )
    .ok()?;
    if !(200..300).contains(&status) || bytes.is_empty() {
        return None;
    }
    let img = decode_bgra(&bytes, max_w, max_h)?;
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, &bytes);
    Some(img)
}

/// Decodes raw image bytes (WebP, JPEG, PNG, BMP) into a center-cropped or
/// aspect-fit 32-bit BGRA bitmap via Windows Imaging Component (WIC).
pub fn decode_bgra(bytes: &[u8], target_w: u32, target_h: u32) -> Option<ThumbImage> {
    if bytes.is_empty() || target_w == 0 || target_h == 0 {
        return None;
    }
    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let need_uninit = com_hr.is_ok();
        let res = decode_bgra_inner(bytes, target_w, target_h);
        if need_uninit {
            CoUninitialize();
        }
        res
    }
}

unsafe fn decode_bgra_inner(bytes: &[u8], target_w: u32, target_h: u32) -> Option<ThumbImage> {
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()? };
    let stream = unsafe { factory.CreateStream().ok()? };
    unsafe { stream.InitializeFromMemory(bytes).ok()? };
    let decoder = unsafe {
        factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?
    };
    let frame = unsafe { decoder.GetFrame(0).ok()? };
    let mut src_w = 0u32;
    let mut src_h = 0u32;
    unsafe { frame.GetSize(&mut src_w, &mut src_h).ok()? };
    if src_w == 0 || src_h == 0 {
        return None;
    }

    // Scale to cover target_w x target_h while preserving aspect ratio (then center-crop if needed).
    let scale = (target_w as f64 / src_w as f64).max(target_h as f64 / src_h as f64);
    let scaled_w = ((src_w as f64 * scale).round() as u32).max(target_w);
    let scaled_h = ((src_h as f64 * scale).round() as u32).max(target_h);

    let scaler = unsafe { factory.CreateBitmapScaler().ok()? };
    unsafe {
        scaler
            .Initialize(&frame, scaled_w, scaled_h, WICBitmapInterpolationModeFant)
            .ok()?;
    }

    let converter = unsafe { factory.CreateFormatConverter().ok()? };
    unsafe {
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
    }

    let stride = scaled_w.checked_mul(4)?;
    let total = stride.checked_mul(scaled_h)? as usize;
    let mut full = vec![0u8; total];
    unsafe {
        converter.CopyPixels(std::ptr::null(), stride, &mut full).ok()?;
    }

    if scaled_w == target_w && scaled_h == target_h {
        return Some(ThumbImage { w: target_w, h: target_h, bgra: full });
    }

    // Center-crop to exact target_w x target_h.
    let ox = (scaled_w - target_w) / 2;
    let oy = (scaled_h - target_h) / 2;
    let mut out = vec![0u8; (target_w * target_h * 4) as usize];
    let dst_stride = (target_w * 4) as usize;
    let src_stride = stride as usize;
    for y in 0..target_h {
        let s0 = ((oy + y) as usize) * src_stride + (ox as usize) * 4;
        let d0 = (y as usize) * dst_stride;
        out[d0..d0 + dst_stride].copy_from_slice(&full[s0..s0 + dst_stride]);
    }
    Some(ThumbImage { w: target_w, h: target_h, bgra: out })
}
