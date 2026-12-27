//! Host storage volume detection (physical NVMe vs SATA SSD vs HDD vs virtual/network disk).
//!
//! Resolves `subst` drives, symlinks, and directory junctions via `GetFinalPathNameByHandleW`
//! before querying `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageDeviceProperty` and
//! `StorageDeviceSeekPenaltyProperty`). Logs storage tier once on startup so slow
//! HDD / USB / network / virtual-disk installs are flagged clearly in `play.log`, and
//! provides the exact NVMe confirmation predicate needed for future unbuffered DirectStorage.

use std::path::Path;
use std::sync::OnceLock;

/// Detected backing storage classification for the game data directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Storage {
    /// Fixed internal physical NVMe SSD without a seek penalty or virtual controller ID.
    PhysicalNvme,
    /// Non-NVMe fixed SSD, spinning HDD, USB/removable, network share, or virtual disk.
    SlowOrVirtualStorage(String),
    /// Could not verify backing physical NVMe (falls back conservatively).
    Unverified(&'static str),
}

impl Storage {
    /// Human-readable reason when storage is not confirmed as a physical NVMe drive.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::PhysicalNvme => None,
            Self::SlowOrVirtualStorage(reason) => Some(reason),
            Self::Unverified(reason) => Some(reason),
        }
    }

    /// True when the backing storage is a confirmed fixed physical NVMe drive.
    #[must_use]
    pub fn is_physical_nvme(&self) -> bool {
        matches!(self, Self::PhysicalNvme)
    }

    /// Short label suitable for logs and UI status badges.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::PhysicalNvme => "Physical NVMe SSD".to_owned(),
            Self::SlowOrVirtualStorage(reason) => format!("Non-NVMe / Virtual ({reason})"),
            Self::Unverified(reason) => format!("Unverified ({reason})"),
        }
    }
}

/// Probes the storage tier of `dir` once per process and logs a startup summary
/// (plus a warning when installed on non-NVMe, HDD, network, or virtual storage).
pub fn log_once(dir: &Path) -> &'static Storage {
    static RESULT: OnceLock<Storage> = OnceLock::new();
    RESULT.get_or_init(|| {
        let storage = probe(dir);
        match &storage {
            Storage::PhysicalNvme => {
                tracing::info!(
                    dir = %dir.display(),
                    storage = "physical_nvme",
                    "storage probe: game directory is on a confirmed physical NVMe SSD"
                );
            }
            Storage::SlowOrVirtualStorage(reason) => {
                tracing::warn!(
                    dir = %dir.display(),
                    reason = reason.as_str(),
                    "storage probe: non-NVMe or virtual storage detected ({reason}); \
                     using safe buffered reads — texture streaming may be slower than on an internal NVMe SSD"
                );
            }
            Storage::Unverified(reason) => {
                tracing::info!(
                    dir = %dir.display(),
                    reason,
                    "storage probe: physical NVMe not confirmed ({reason}); keeping safe buffered reads"
                );
            }
        }
        storage
    })
}

/// Probes the physical storage backing `dir`.
#[must_use]
pub fn probe(dir: &Path) -> Storage {
    #[cfg(windows)]
    {
        win::probe(dir)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        Storage::Unverified("non-Windows platform")
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::OsString;
    use std::fs::File;
    use std::mem::offset_of;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Component, Path, Prefix};
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        BusTypeAta, BusTypeAtapi, BusTypeFileBackedVirtual, BusTypeNvme, BusTypeRAID, BusTypeSas,
        BusTypeSata, BusTypeScsi, BusTypeSpaces, BusTypeUnknown, BusTypeUsb, BusTypeVirtual,
        BusTypeiScsi, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GETFINALPATHNAMEBYHANDLE_FLAGS,
        GetDriveTypeW, GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_DOS, VOLUME_NAME_GUID,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_DEVICE_DESCRIPTOR as Descriptor, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
        StorageDeviceSeekPenaltyProperty,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE,
    };

    use super::Storage;

    const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

    fn on_wine() -> bool {
        // SAFETY: queries ntdll.dll handle and wine_get_version export presence only.
        unsafe {
            let ntdll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
            let module = GetModuleHandleW(ntdll.as_ptr());
            !module.is_null() && GetProcAddress(module, c"wine_get_version".as_ptr().cast()).is_some()
        }
    }

    pub(super) fn probe(dir: &Path) -> Storage {
        if on_wine() {
            return Storage::SlowOrVirtualStorage("Wine".into());
        }
        let Ok(file) = File::options()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
        else {
            return Storage::Unverified("game directory could not be opened for storage detection");
        };
        let dos = final_path(&file, VOLUME_NAME_DOS).map(|path| dos_volume(&path));
        let (drive_type, dos_device) = match dos {
            Some(DosVolume::Remote) => (DRIVE_REMOTE, None),
            Some(DosVolume::Drive { root, device }) => {
                // SAFETY: `root` is a NUL-terminated UTF-16 drive root path.
                (unsafe { GetDriveTypeW(root.as_ptr()) }, Some(device))
            }
            _ => {
                let Some(mut root) = final_path(&file, VOLUME_NAME_GUID) else {
                    return Storage::Unverified("backing volume could not be resolved");
                };
                let Some(guid) = backing_volume_path(&root) else {
                    return Storage::Unverified("backing volume has no recognized device path");
                };
                root.truncate(guid.len());
                root.extend([u16::from(b'\\'), 0]);
                // SAFETY: `root` is a NUL-terminated UTF-16 volume GUID root path.
                (unsafe { GetDriveTypeW(root.as_ptr()) }, None)
            }
        };
        if drive_type != DRIVE_FIXED {
            return classify(drive_type, None, None);
        }
        let volume = open_backing_volume(&file).or_else(|| open_volume(&dos_device?));
        let Some(volume) = volume else {
            return Storage::Unverified("backing volume could not be opened for storage detection");
        };
        let mut bytes = [0u8; 4096];
        let descriptor = device_descriptor(&volume, &mut bytes);
        classify(drive_type, descriptor, volume_seek_penalty(&volume))
    }

    #[derive(Debug, PartialEq, Eq)]
    enum DosVolume {
        Drive { root: Vec<u16>, device: Vec<u16> },
        Remote,
        Unknown,
    }

    fn dos_volume(path: &[u16]) -> DosVolume {
        let name = OsString::from_wide(path);
        let Some(Component::Prefix(prefix)) = Path::new(&name).components().next() else {
            return DosVolume::Unknown;
        };
        match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => DosVolume::Remote,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let letter = char::from(letter);
                DosVolume::Drive {
                    root: format!("{letter}:\\\0").encode_utf16().collect(),
                    device: format!("\\\\.\\{letter}:\0").encode_utf16().collect(),
                }
            }
            _ => DosVolume::Unknown,
        }
    }

    fn final_path(file: &File, flags: GETFINALPATHNAMEBYHANDLE_FLAGS) -> Option<Vec<u16>> {
        let mut path = vec![0u16; 512];
        loop {
            // SAFETY: `path` has `path.len()` u16 elements and `file` is a valid handle.
            let size = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    path.as_mut_ptr(),
                    path.len() as u32,
                    flags,
                )
            } as usize;
            match size {
                0 => return None,
                n if n >= path.len() => path.resize(n + 1, 0),
                n => {
                    path.truncate(n);
                    return Some(path);
                }
            }
        }
    }

    fn open_backing_volume(file: &File) -> Option<File> {
        let mut path = final_path(file, VOLUME_NAME_GUID)?;
        path.truncate(backing_volume_path(&path)?.len());
        path.push(0);
        open_volume(&path)
    }

    fn open_volume(path: &[u16]) -> Option<File> {
        // SAFETY: `path` is NUL-terminated UTF-16; zero access queries device metadata only.
        let handle = unsafe {
            CreateFileW(path.as_ptr(), 0, SHARE_ALL, null(), OPEN_EXISTING, 0, null_mut())
        };
        (handle != INVALID_HANDLE_VALUE).then(|| unsafe { File::from_raw_handle(handle) })
    }

    fn backing_volume_path(path: &[u16]) -> Option<&[u16]> {
        const PREFIX: &[u8] = br"\\?\Volume{";
        let (prefix, tail) = path.split_at_checked(PREFIX.len())?;
        if !prefix.iter().copied().eq(PREFIX.iter().copied().map(u16::from)) {
            return None;
        }
        let suffix = tail.iter().position(|&c| c == u16::from(b'\\')).unwrap_or(tail.len());
        let volume = &path[..PREFIX.len() + suffix];
        (volume.last() == Some(&u16::from(b'}'))).then_some(volume)
    }

    fn device_descriptor<'a>(volume: &File, bytes: &'a mut [u8]) -> Option<&'a [u8]> {
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut size = 0u32;
        // SAFETY: synchronous query into valid buffers of the stated lengths.
        let ok = unsafe {
            DeviceIoControl(
                volume.as_raw_handle(),
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const query).cast(),
                size_of_val(&query) as u32,
                bytes.as_mut_ptr().cast(),
                bytes.len() as u32,
                &mut size,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        bytes.get(..size as usize)
    }

    fn volume_seek_penalty(volume: &File) -> Option<bool> {
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut answer = [0u8; size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()];
        let mut size = 0u32;
        // SAFETY: synchronous query into valid buffers of the stated lengths.
        let ok = unsafe {
            DeviceIoControl(
                volume.as_raw_handle(),
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const query).cast(),
                size_of_val(&query) as u32,
                (&raw mut answer).cast(),
                size_of_val(&answer) as u32,
                &mut size,
                null_mut(),
            )
        };
        let at = offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty);
        (ok != 0 && size as usize > at).then_some(answer[at] != 0)
    }

    #[allow(non_upper_case_globals)]
    fn classify(drive_type: u32, descriptor: Option<&[u8]>, seeks: Option<bool>) -> Storage {
        let slow = |reason: &str| Storage::SlowOrVirtualStorage(reason.into());
        match drive_type {
            DRIVE_REMOTE => return slow("network drive"),
            DRIVE_REMOVABLE => return slow("removable drive"),
            DRIVE_FIXED => {}
            _ => return Storage::Unverified("drive type is not fixed"),
        }
        let Some((bus, virtual_id)) = descriptor.and_then(describe) else {
            return Storage::Unverified("storage device descriptor unavailable");
        };
        if let Some(id) = virtual_id {
            return Storage::SlowOrVirtualStorage(format!("{}/{id}", bus_name(bus)));
        }
        if bus == BusTypeUnknown {
            return Storage::Unverified("unknown storage bus");
        }
        if bus != BusTypeNvme {
            let label = match (bus, seeks) {
                (BusTypeSata | BusTypeAta | BusTypeAtapi | BusTypeScsi | BusTypeSas, Some(true)) => {
                    return Storage::SlowOrVirtualStorage(format!("{} HDD", bus_name(bus)));
                }
                (BusTypeSata, Some(false)) => "SATA SSD",
                _ => bus_name(bus),
            };
            return slow(label);
        }
        match seeks {
            Some(false) => Storage::PhysicalNvme,
            Some(true) => slow("NVMe with a seek penalty"),
            None => Storage::Unverified("NVMe seek penalty query unavailable"),
        }
    }

    fn bus_name(bus: i32) -> &'static str {
        #[allow(non_upper_case_globals)]
        match bus {
            BusTypeScsi => "SCSI",
            BusTypeSas => "SAS",
            BusTypeSata => "SATA",
            BusTypeAta | BusTypeAtapi => "ATA",
            BusTypeUsb => "USB",
            BusTypeRAID => "RAID",
            BusTypeSpaces => "Storage Spaces",
            BusTypeiScsi => "iSCSI",
            BusTypeNvme => "NVMe",
            BusTypeVirtual | BusTypeFileBackedVirtual => "virtual disk",
            _ => "other storage bus",
        }
    }

    fn describe(bytes: &[u8]) -> Option<(i32, Option<&'static str>)> {
        let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        let bytes = bytes.get(..word(offset_of!(Descriptor, Size))? as usize)?;
        let header = offset_of!(Descriptor, RawDeviceProperties);
        bytes.get(..header)?;
        let bus = word(offset_of!(Descriptor, BusType))? as i32;
        let field = |at| {
            let offset = word(at)? as usize;
            let tail = bytes.get(offset..).filter(|_| offset >= header)?;
            let end = tail.iter().position(|&v| v == 0)?;
            Some(&tail[..end])
        };
        let virtual_id = [
            offset_of!(Descriptor, VendorIdOffset),
            offset_of!(Descriptor, ProductIdOffset),
        ]
        .into_iter()
        .filter_map(field)
        .find_map(|id| {
            [
                "QEMU",
                "VirtIO",
                "Red Hat",
                "VMware",
                "VBox",
                "MSFT Virtual",
                "virtual",
                "Xen",
            ]
            .into_iter()
            .find(|marker| {
                id.windows(marker.len())
                    .any(|part| part.eq_ignore_ascii_case(marker.as_bytes()))
            })
        });
        Some((bus, virtual_id))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn device(bus: i32, vendor: &[u8], model: &[u8]) -> Vec<u8> {
            let mut bytes = vec![0u8; size_of::<Descriptor>()];
            let mut set =
                |at: usize, value: u32| bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            let start = size_of::<Descriptor>();
            set(offset_of!(Descriptor, Size), (start + vendor.len() + model.len()) as u32);
            set(offset_of!(Descriptor, BusType), bus as u32);
            set(offset_of!(Descriptor, VendorIdOffset), start as u32);
            set(offset_of!(Descriptor, ProductIdOffset), (start + vendor.len()) as u32);
            bytes.extend_from_slice(vendor);
            bytes.extend_from_slice(model);
            bytes
        }

        #[test]
        fn classifies_nvme_sata_hdd_and_virtual_disks() {
            let nvme = device(BusTypeNvme, b"Samsung SSD 990 PRO\0", b"SSD\0");
            assert_eq!(classify(DRIVE_FIXED, Some(&nvme), Some(false)), Storage::PhysicalNvme);
            assert_eq!(
                classify(DRIVE_FIXED, Some(&nvme), Some(true)).reason(),
                Some("NVMe with a seek penalty")
            );
            assert_eq!(
                classify(DRIVE_FIXED, Some(&nvme), None).reason(),
                Some("NVMe seek penalty query unavailable")
            );
            assert_eq!(classify(DRIVE_REMOTE, Some(&nvme), Some(false)).reason(), Some("network drive"));
            assert_eq!(
                classify(DRIVE_REMOVABLE, Some(&nvme), Some(false)).reason(),
                Some("removable drive")
            );

            let sata = device(BusTypeSata, b"Crucial\0", b"MX500\0");
            assert_eq!(classify(DRIVE_FIXED, Some(&sata), Some(false)).reason(), Some("SATA SSD"));
            assert_eq!(classify(DRIVE_FIXED, Some(&sata), Some(true)).reason(), Some("SATA HDD"));

            let qemu = device(BusTypeNvme, b"QEMU\0", b"NVMe Ctrl\0");
            assert_eq!(classify(DRIVE_FIXED, Some(&qemu), Some(false)).reason(), Some("NVMe/QEMU"));

            let vbox = device(BusTypeNvme, b"VBOX\0", b"NVMe\0");
            assert_eq!(classify(DRIVE_FIXED, Some(&vbox), Some(false)).reason(), Some("NVMe/VBox"));

            let vdisk = device(BusTypeFileBackedVirtual, b"Msft\0", b"Disk\0");
            assert_eq!(
                classify(DRIVE_FIXED, Some(&vdisk), Some(false)).reason(),
                Some("virtual disk")
            );

            assert_eq!(
                classify(DRIVE_FIXED, Some(&[0u8; 8]), Some(false)),
                Storage::Unverified("storage device descriptor unavailable")
            );
        }

        #[test]
        fn parses_dos_and_volume_guid_paths() {
            let dos: Vec<u16> = r"\\?\D:\Games\Title".encode_utf16().collect();
            assert!(matches!(dos_volume(&dos), DosVolume::Drive { .. }));

            let unc: Vec<u16> = r"\\?\UNC\server\share\Title".encode_utf16().collect();
            assert_eq!(dos_volume(&unc), DosVolume::Remote);

            let guid: Vec<u16> = r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\Title"
                .encode_utf16()
                .collect();
            let vol = backing_volume_path(&guid).expect("guid prefix");
            assert_eq!(
                OsString::from_wide(vol).to_string_lossy(),
                r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}"
            );
        }
    }
}
