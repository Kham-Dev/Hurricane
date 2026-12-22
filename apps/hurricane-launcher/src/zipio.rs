//! Pure-Rust ZIP archive reader and writer backed by `zlib-rs`.
//!
//! Self-contained in-process ZIP support for save-game export, build `.zip`
//! import, and GitHub release self-updates: zero shell spawning, fast raw
//! Deflate/Store handling, CRC-32 verification, and strict Zip-Slip path
//! sanitization.

use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

const SIG_LOCAL_HEADER: u32 = 0x0403_4b50;
const SIG_CENTRAL_HEADER: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;
const SIG_ZIP64_EOCD: u32 = 0x0606_4b50;

const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const FLAG_UTF8: u16 = 1 << 11;

fn u16_le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_le(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        b[at],
        b[at + 1],
        b[at + 2],
        b[at + 3],
        b[at + 4],
        b[at + 5],
        b[at + 6],
        b[at + 7],
    ])
}

/// Validates a ZIP entry path and joins it safely beneath `dest_dir`.
/// Rejects absolute paths, drive prefixes, parent (`..`) segments, and NUL bytes.
fn safe_extract_path(dest_dir: &Path, raw_name: &str) -> Result<Option<PathBuf>, String> {
    if raw_name.contains('\0') {
        return Err("ZIP entry name contains NUL byte".to_owned());
    }
    let normalized = raw_name.replace('\\', "/");
    if normalized.starts_with('/') || normalized.starts_with("//") {
        return Err(format!("ZIP entry has unsafe absolute path: {raw_name}"));
    }
    let mut rel = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return Err(format!("ZIP entry attempts path traversal: {raw_name}"));
        }
        let p = Path::new(part);
        for comp in p.components() {
            match comp {
                Component::Normal(s) => rel.push(s),
                _ => return Err(format!("ZIP entry has invalid path component: {raw_name}")),
            }
        }
    }
    if rel.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(dest_dir.join(rel)))
}

fn inflate_raw(compressed: &[u8], expected_size: usize) -> Result<Vec<u8>, String> {
    let mut state = zlib_rs::Inflate::new(false, 15);
    let mut out = Vec::with_capacity(expected_size.min(64 << 20));
    let (mut in_pos, mut out_pos) = (0usize, 0usize);
    loop {
        if out_pos == out.len() {
            let next_len = if out.is_empty() {
                if expected_size > 0 {
                    expected_size
                } else {
                    4096
                }
            } else if expected_size > out.len() {
                expected_size
            } else {
                out.len().saturating_mul(2).max(4096)
            };
            out.resize(next_len, 0);
        }
        let status = state
            .decompress(&compressed[in_pos..], &mut out[out_pos..], zlib_rs::InflateFlush::NoFlush)
            .map_err(|e| format!("ZIP deflate error: {e:?}"))?;
        let next_in = state.total_in() as usize;
        let next_out = state.total_out() as usize;
        match status {
            zlib_rs::Status::StreamEnd => {
                out.truncate(next_out);
                return Ok(out);
            }
            zlib_rs::Status::Ok if next_in != in_pos || next_out != out_pos => {
                in_pos = next_in;
                out_pos = next_out;
            }
            zlib_rs::Status::Ok | zlib_rs::Status::BufError => {
                if expected_size > 0 && next_out == expected_size {
                    let mut extra = [0u8; 1];
                    if let Ok(zlib_rs::Status::StreamEnd) =
                        state.decompress(&compressed[next_in..], &mut extra, zlib_rs::InflateFlush::Finish)
                    {
                        out.truncate(next_out);
                        return Ok(out);
                    }
                }
                return Err("Truncated or corrupt deflate stream inside ZIP".to_owned());
            }
        }
    }
}

fn deflate_raw(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.is_empty() {
        return None;
    }
    let bound = zlib_rs::compress_bound(raw.len()).saturating_add(16);
    let mut buf = vec![0u8; bound];
    let cfg = zlib_rs::DeflateConfig { window_bits: -15, ..zlib_rs::DeflateConfig::new(6) };
    let (written, rc) = zlib_rs::compress_slice(&mut buf, raw, cfg);
    if rc != zlib_rs::ReturnCode::Ok {
        return None;
    }
    let len = written.len();
    if len >= raw.len() {
        return None;
    }
    buf.truncate(len);
    Some(buf)
}

fn find_eocd(file: &mut File, file_len: u64) -> Result<(u64, u64, u64), String> {
    if file_len < 22 {
        return Err("File is too small to be a valid ZIP archive".to_owned());
    }
    let tail_len = file_len.min(22 + 65_535) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|e| format!("ZIP seek failed: {e}"))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)
        .map_err(|e| format!("ZIP tail read failed: {e}"))?;

    let mut eocd_rel = None;
    for i in (0..=tail_len - 22).rev() {
        if u32_le(&tail, i) == SIG_EOCD {
            let comment_len = u16_le(&tail, i + 20) as usize;
            if i + 22 + comment_len == tail_len {
                eocd_rel = Some(i);
                break;
            }
        }
    }
    let rel = eocd_rel.ok_or_else(|| "ZIP End-of-Central-Directory record not found".to_owned())?;
    let eocd_pos = tail_start + rel as u64;
    let mut entries = u64::from(u16_le(&tail, rel + 10));
    let mut cd_size = u64::from(u32_le(&tail, rel + 12));
    let mut cd_offset = u64::from(u32_le(&tail, rel + 16));

    // Handle ZIP64 EOCD if any field is saturated.
    if (entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF) && eocd_pos >= 20 {
        file.seek(SeekFrom::Start(eocd_pos - 20))
            .map_err(|e| format!("ZIP64 locator seek failed: {e}"))?;
        let mut loc = [0u8; 20];
        file.read_exact(&mut loc)
            .map_err(|e| format!("ZIP64 locator read failed: {e}"))?;
        if u32_le(&loc, 0) == SIG_ZIP64_LOCATOR {
            let z64_off = u64_le(&loc, 8);
            file.seek(SeekFrom::Start(z64_off))
                .map_err(|e| format!("ZIP64 EOCD seek failed: {e}"))?;
            let mut z64 = [0u8; 56];
            file.read_exact(&mut z64)
                .map_err(|e| format!("ZIP64 EOCD read failed: {e}"))?;
            if u32_le(&z64, 0) == SIG_ZIP64_EOCD {
                if entries == 0xFFFF {
                    entries = u64_le(&z64, 32);
                }
                if cd_size == 0xFFFF_FFFF {
                    cd_size = u64_le(&z64, 40);
                }
                if cd_offset == 0xFFFF_FFFF {
                    cd_offset = u64_le(&z64, 48);
                }
            }
        }
    }
    Ok((entries, cd_size, cd_offset))
}

fn parse_zip64_extra(extra: &[u8], uncomp: &mut u64, comp: &mut u64, local_off: &mut u64) {
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let id = u16_le(extra, pos);
        let len = u16_le(extra, pos + 2) as usize;
        pos += 4;
        if pos + len > extra.len() {
            break;
        }
        if id == 0x0001 {
            let mut p = pos;
            if *uncomp == 0xFFFF_FFFF && p + 8 <= pos + len {
                *uncomp = u64_le(extra, p);
                p += 8;
            }
            if *comp == 0xFFFF_FFFF && p + 8 <= pos + len {
                *comp = u64_le(extra, p);
                p += 8;
            }
            if *local_off == 0xFFFF_FFFF && p + 8 <= pos + len {
                *local_off = u64_le(extra, p);
            }
            break;
        }
        pos += len;
    }
}

/// Lists all entry names from `zip_path`'s central directory without extracting files.
pub fn list_zip_entries(zip_path: &Path) -> Result<Vec<String>, String> {
    let mut file = File::open(zip_path).map_err(|e| format!("Cannot open {}: {e}", zip_path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Cannot stat {}: {e}", zip_path.display()))?
        .len();
    let (entry_count, cd_size, cd_offset) = find_eocd(&mut file, file_len)?;
    if cd_offset.saturating_add(cd_size) > file_len {
        return Err("ZIP central directory extends past end of file".to_owned());
    }
    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|e| format!("ZIP central directory seek failed: {e}"))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd)
        .map_err(|e| format!("ZIP central directory read failed: {e}"))?;

    let mut names = Vec::with_capacity((entry_count as usize).min(4096));
    let mut pos = 0usize;
    for _ in 0..entry_count {
        if pos + 46 > cd.len() {
            return Err("Truncated ZIP central directory entry".to_owned());
        }
        if u32_le(&cd, pos) != SIG_CENTRAL_HEADER {
            return Err("Invalid ZIP central directory signature".to_owned());
        }
        let name_len = u16_le(&cd, pos + 28) as usize;
        let extra_len = u16_le(&cd, pos + 30) as usize;
        let comment_len = u16_le(&cd, pos + 32) as usize;
        let name_start = pos + 46;
        let extra_start = name_start + name_len;
        let next_pos = extra_start + extra_len + comment_len;
        if next_pos > cd.len() {
            return Err("ZIP central directory entry out of bounds".to_owned());
        }
        names.push(String::from_utf8_lossy(&cd[name_start..extra_start]).into_owned());
        pos = next_pos;
    }
    Ok(names)
}

/// Extracts all entries from `zip_path` into `dest_dir`, verifying CRC-32 checksums
/// and rejecting any path traversal entries.
pub fn extract_zip_to_dir(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let mut file = File::open(zip_path).map_err(|e| format!("Cannot open {}: {e}", zip_path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Cannot stat {}: {e}", zip_path.display()))?
        .len();
    let (entry_count, cd_size, cd_offset) = find_eocd(&mut file, file_len)?;
    if cd_offset.saturating_add(cd_size) > file_len {
        return Err("ZIP central directory extends past end of file".to_owned());
    }

    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|e| format!("ZIP central directory seek failed: {e}"))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd)
        .map_err(|e| format!("ZIP central directory read failed: {e}"))?;

    fs::create_dir_all(dest_dir).map_err(|e| format!("Cannot create {}: {e}", dest_dir.display()))?;

    let mut pos = 0usize;
    for _ in 0..entry_count {
        if pos + 46 > cd.len() {
            return Err("Truncated ZIP central directory entry".to_owned());
        }
        if u32_le(&cd, pos) != SIG_CENTRAL_HEADER {
            return Err("Invalid ZIP central directory signature".to_owned());
        }
        let method = u16_le(&cd, pos + 10);
        let expected_crc = u32_le(&cd, pos + 16);
        let mut comp_size = u64::from(u32_le(&cd, pos + 20));
        let mut uncomp_size = u64::from(u32_le(&cd, pos + 24));
        let name_len = u16_le(&cd, pos + 28) as usize;
        let extra_len = u16_le(&cd, pos + 30) as usize;
        let comment_len = u16_le(&cd, pos + 32) as usize;
        let mut local_offset = u64::from(u32_le(&cd, pos + 42));

        let name_start = pos + 46;
        let extra_start = name_start + name_len;
        let next_pos = extra_start + extra_len + comment_len;
        if next_pos > cd.len() {
            return Err("ZIP central directory entry out of bounds".to_owned());
        }
        let name = String::from_utf8_lossy(&cd[name_start..extra_start]).into_owned();
        if extra_len > 0 {
            parse_zip64_extra(
                &cd[extra_start..extra_start + extra_len],
                &mut uncomp_size,
                &mut comp_size,
                &mut local_offset,
            );
        }
        pos = next_pos;

        let is_dir = name.ends_with('/') || name.ends_with('\\');
        let Some(out_path) = safe_extract_path(dest_dir, &name)? else {
            continue;
        };
        if is_dir {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Cannot create dir {}: {e}", out_path.display()))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create parent {}: {e}", parent.display()))?;
        }

        if local_offset + 30 > file_len {
            return Err(format!("ZIP local header out of bounds for {name}"));
        }
        file.seek(SeekFrom::Start(local_offset))
            .map_err(|e| format!("ZIP local header seek failed for {name}: {e}"))?;
        let mut lh = [0u8; 30];
        file.read_exact(&mut lh)
            .map_err(|e| format!("ZIP local header read failed for {name}: {e}"))?;
        if u32_le(&lh, 0) != SIG_LOCAL_HEADER {
            return Err(format!("Invalid ZIP local header signature for {name}"));
        }
        let lh_name_len = u64::from(u16_le(&lh, 26));
        let lh_extra_len = u64::from(u16_le(&lh, 28));
        let data_start = local_offset + 30 + lh_name_len + lh_extra_len;
        if data_start.saturating_add(comp_size) > file_len {
            return Err(format!("ZIP payload out of bounds for {name}"));
        }

        file.seek(SeekFrom::Start(data_start))
            .map_err(|e| format!("ZIP payload seek failed for {name}: {e}"))?;
        let mut payload = vec![0u8; comp_size as usize];
        file.read_exact(&mut payload)
            .map_err(|e| format!("ZIP payload read failed for {name}: {e}"))?;

        let plain = match method {
            METHOD_STORE => payload,
            METHOD_DEFLATE => inflate_raw(&payload, uncomp_size as usize)
                .map_err(|e| format!("{name}: {e}"))?,
            other => return Err(format!("Unsupported ZIP compression method {other} for {name}")),
        };
        if plain.len() as u64 != uncomp_size {
            return Err(format!(
                "ZIP size mismatch for {name}: got {}, expected {uncomp_size}",
                plain.len()
            ));
        }
        let actual_crc = zlib_rs::crc32::crc32(0, &plain);
        if actual_crc != expected_crc {
            return Err(format!(
                "ZIP CRC-32 mismatch for {name}: got {actual_crc:#010x}, expected {expected_crc:#010x}"
            ));
        }
        fs::write(&out_path, &plain)
            .map_err(|e| format!("Failed writing {}: {e}", out_path.display()))?;
    }
    Ok(())
}

fn collect_files_recursive(base: &Path, cur: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let entries = fs::read_dir(cur).map_err(|e| format!("Cannot read {}: {e}", cur.display()))?;
    let mut items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    items.sort();
    for p in items {
        if p.is_dir() {
            collect_files_recursive(base, &p, out)?;
        } else if p.is_file() {
            let rel = p
                .strip_prefix(base)
                .map_err(|e| format!("Cannot relativize {}: {e}", p.display()))?;
            let zip_name = rel.to_string_lossy().replace('\\', "/");
            out.push((zip_name, p));
        }
    }
    Ok(())
}

struct CdEntry {
    name: Vec<u8>,
    method: u16,
    crc: u32,
    comp_size: u32,
    uncomp_size: u32,
    local_offset: u32,
}

/// Compresses all files under `src_dir` recursively into a standard `.zip` at `dest_zip`.
pub fn create_zip_from_dir(src_dir: &Path, dest_zip: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_files_recursive(src_dir, src_dir, &mut files)?;

    if let Some(parent) = dest_zip.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    let file = File::create(dest_zip).map_err(|e| format!("Cannot create {}: {e}", dest_zip.display()))?;
    let mut w = BufWriter::new(file);
    let mut offset: u64 = 0;
    let mut central = Vec::with_capacity(files.len());

    for (zip_name, path) in files {
        let raw = fs::read(&path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let crc = zlib_rs::crc32::crc32(0, &raw);
        let (method, data_owned): (u16, Option<Vec<u8>>) = match deflate_raw(&raw) {
            Some(packed) => (METHOD_DEFLATE, Some(packed)),
            None => (METHOD_STORE, None),
        };
        let payload: &[u8] = data_owned.as_deref().unwrap_or(&raw);
        let name_bytes = zip_name.into_bytes();
        if name_bytes.len() > u16::MAX as usize {
            return Err("ZIP entry path exceeds 65535 bytes".to_owned());
        }
        let comp_size = u32::try_from(payload.len()).map_err(|_| "ZIP entry exceeds 4 GiB".to_owned())?;
        let uncomp_size = u32::try_from(raw.len()).map_err(|_| "ZIP entry exceeds 4 GiB".to_owned())?;
        let local_offset = u32::try_from(offset).map_err(|_| "ZIP archive exceeds 4 GiB".to_owned())?;

        let mut lh = [0u8; 30];
        lh[0..4].copy_from_slice(&SIG_LOCAL_HEADER.to_le_bytes());
        lh[4..6].copy_from_slice(&20u16.to_le_bytes());
        lh[6..8].copy_from_slice(&FLAG_UTF8.to_le_bytes());
        lh[8..10].copy_from_slice(&method.to_le_bytes());
        lh[14..18].copy_from_slice(&crc.to_le_bytes());
        lh[18..22].copy_from_slice(&comp_size.to_le_bytes());
        lh[22..26].copy_from_slice(&uncomp_size.to_le_bytes());
        lh[26..28].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());

        w.write_all(&lh).map_err(|e| format!("ZIP write failed: {e}"))?;
        w.write_all(&name_bytes).map_err(|e| format!("ZIP write failed: {e}"))?;
        w.write_all(payload).map_err(|e| format!("ZIP write failed: {e}"))?;
        offset += 30 + name_bytes.len() as u64 + payload.len() as u64;

        central.push(CdEntry {
            name: name_bytes,
            method,
            crc,
            comp_size,
            uncomp_size,
            local_offset,
        });
    }

    let cd_offset = u32::try_from(offset).map_err(|_| "ZIP archive exceeds 4 GiB".to_owned())?;
    let mut cd_size: u64 = 0;
    for e in &central {
        let mut ch = [0u8; 46];
        ch[0..4].copy_from_slice(&SIG_CENTRAL_HEADER.to_le_bytes());
        ch[4..6].copy_from_slice(&20u16.to_le_bytes());
        ch[6..8].copy_from_slice(&20u16.to_le_bytes());
        ch[8..10].copy_from_slice(&FLAG_UTF8.to_le_bytes());
        ch[10..12].copy_from_slice(&e.method.to_le_bytes());
        ch[16..20].copy_from_slice(&e.crc.to_le_bytes());
        ch[20..24].copy_from_slice(&e.comp_size.to_le_bytes());
        ch[24..28].copy_from_slice(&e.uncomp_size.to_le_bytes());
        ch[28..30].copy_from_slice(&(e.name.len() as u16).to_le_bytes());
        ch[42..46].copy_from_slice(&e.local_offset.to_le_bytes());

        w.write_all(&ch).map_err(|e| format!("ZIP central dir write failed: {e}"))?;
        w.write_all(&e.name)
            .map_err(|e| format!("ZIP central dir write failed: {e}"))?;
        cd_size += 46 + e.name.len() as u64;
    }

    let count = u16::try_from(central.len()).map_err(|_| "ZIP archive has more than 65535 files".to_owned())?;
    let cd_size_u32 = u32::try_from(cd_size).map_err(|_| "ZIP central directory exceeds 4 GiB".to_owned())?;
    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&SIG_EOCD.to_le_bytes());
    eocd[8..10].copy_from_slice(&count.to_le_bytes());
    eocd[10..12].copy_from_slice(&count.to_le_bytes());
    eocd[12..16].copy_from_slice(&cd_size_u32.to_le_bytes());
    eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
    w.write_all(&eocd).map_err(|e| format!("ZIP EOCD write failed: {e}"))?;
    w.flush().map_err(|e| format!("ZIP flush failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_directory_pack_and_extract_preserves_deflated_and_stored_entries() {
        let base = std::env::temp_dir().join(format!("hurricane-zipio-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("bin\\shader-replace")).unwrap();
        let compressible = "Hurricane-v88.4 repetitive text payload\n".repeat(400);
        let tiny = b"MZ\x90\x00";
        fs::write(src.join("README.md"), compressible.as_bytes()).unwrap();
        fs::write(src.join("bin\\shader-replace\\tiny.bin"), tiny).unwrap();
        fs::write(src.join("empty.txt"), b"").unwrap();

        let zip_path = base.join("bundle.zip");
        create_zip_from_dir(&src, &zip_path).expect("pack zip");
        // Verify deflate actually compressed the repetitive README.
        assert!(fs::metadata(&zip_path).unwrap().len() < compressible.len() as u64 / 4);

        extract_zip_to_dir(&zip_path, &dst).expect("extract zip");
        assert_eq!(fs::read_to_string(dst.join("README.md")).unwrap(), compressible);
        assert_eq!(fs::read(dst.join("bin\\shader-replace\\tiny.bin")).unwrap(), tiny);
        assert_eq!(fs::read(dst.join("empty.txt")).unwrap(), b"");

        // Corrupt the stored payload of tiny.bin and verify CRC-32 catches it.
        let mut bad = fs::read(&zip_path).unwrap();
        let needle_pos = bad
            .windows(tiny.len())
            .position(|w| w == tiny)
            .expect("locate stored tiny.bin payload");
        bad[needle_pos] ^= 0xFF;
        let bad_zip = base.join("corrupt.zip");
        fs::write(&bad_zip, &bad).unwrap();
        let err = extract_zip_to_dir(&bad_zip, &base.join("bad_dst")).unwrap_err();
        assert!(err.contains("CRC-32 mismatch"), "unexpected error: {err}");

        // Also corrupt the deflated payload of the first entry (README.md).
        let mut bad_deflate = fs::read(&zip_path).unwrap();
        let first_payload = 30 + "README.md".len() + 2;
        bad_deflate[first_payload] ^= 0xFF;
        let bad_deflate_zip = base.join("corrupt-deflate.zip");
        fs::write(&bad_deflate_zip, &bad_deflate).unwrap();
        assert!(extract_zip_to_dir(&bad_deflate_zip, &base.join("bad_dst2")).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn safe_extract_path_blocks_traversal_and_absolute_paths() {
        let root = Path::new(r"C:\Temp\stage");
        assert!(safe_extract_path(root, "../evil.exe").is_err());
        assert!(safe_extract_path(root, r"bin\..\..\evil.exe").is_err());
        assert!(safe_extract_path(root, "/etc/passwd").is_err());
        assert!(safe_extract_path(root, r"C:\Windows\evil.dll").is_err());
        assert!(safe_extract_path(root, "bad\0name.txt").is_err());
        assert_eq!(
            safe_extract_path(root, "bin/larp-hurricane.exe").unwrap().unwrap(),
            root.join("bin").join("larp-hurricane.exe")
        );
    }
}
