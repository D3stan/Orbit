use std::fs::File;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::ptr;

use anyhow::{Context, Result, ensure};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::volume::Device;

pub struct VolumeHandle(File);

// A volume GUID path is returned with a trailing backslash for the mount point.
// CreateFile must receive the device path without that last backslash.
fn device_path(mount: &str) -> Result<&str> {
    let path = mount.strip_suffix('\\').unwrap_or(mount);
    let guid = path
        .strip_prefix(r"\\?\Volume{")
        .and_then(|s| s.strip_suffix('}'))
        .context("Expected a Windows volume GUID path")?;
    ensure!(
        guid.len() == 36
            && guid.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_hexdigit(),
            }),
        "Invalid volume GUID"
    );
    Ok(path)
}

impl VolumeHandle {
    pub fn open_volume(mount: &str) -> Result<Self> {
        Self::open_device(device_path(mount)?)
    }

    pub(crate) fn open(drive: &str) -> Result<Self> {
        ensure!(
            matches!(drive.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic()),
            "Expected a Windows drive letter such as C:"
        );
        Self::open_device(&format!(r"\\.\{drive}"))
    }

    fn open_device(path: &str) -> Result<Self> {
        let file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(path)
            .context("Cannot open this volume for read-only NTFS access")?;
        Ok(Self(file))
    }
}

#[test]
fn volume_session_accepts_only_a_guid_device() {
    let valid = r"\\?\Volume{01234567-89ab-cdef-0123-456789ABCDEF}";
    assert_eq!(device_path(&format!(r"{valid}\")).unwrap(), valid);
    assert_eq!(device_path(valid).unwrap(), valid);
    for path in [
        r"C:",
        r"\\.\C:",
        r"\\?\GLOBALROOT",
        r"\\?\Volume{a}\",
        r"\\?\Volume{01234567-89ab-cdef-0123-456789ABCDE/}",
        r"\\?\Volume{01234567-89ab-cdef-0123-456789ABCDEF}\folder",
    ] {
        assert!(device_path(path).is_err());
    }
}

impl Device for VolumeHandle {
    fn control(&mut self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize> {
        let input_size = u32::try_from(input.len())?;
        let output_size = u32::try_from(output.len())?;
        let input_ptr = if input.is_empty() {
            ptr::null()
        } else {
            input.as_ptr().cast()
        };
        let mut returned = 0;
        // SAFETY: File owns the synchronous handle. The input and output slices
        // are disjoint and live for this call, with lengths checked above. No
        // OVERLAPPED operation can retain the pointers after return.
        let ok = unsafe {
            DeviceIoControl(
                self.0.as_raw_handle(),
                code,
                input_ptr,
                input_size,
                output.as_mut_ptr().cast(),
                output_size,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("NTFS request {code:#x} failed"));
        }
        Ok(returned as usize)
    }

    fn read_at(&mut self, position: i64, destination: &mut [u8]) -> Result<usize> {
        self.0
            .seek_read(destination, u64::try_from(position)?)
            .with_context(|| format!("Cannot read NTFS volume at byte {position}"))
    }
}
