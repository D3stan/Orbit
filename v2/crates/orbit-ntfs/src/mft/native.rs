use std::fs::File;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::ptr;

use anyhow::{Context, Result};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::volume::Device;

pub(super) struct VolumeHandle(File);

impl VolumeHandle {
    pub(super) fn open(drive: &str) -> Result<Self> {
        let file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(format!(r"\\.\{drive}"))
            .with_context(|| format!("Cannot open {drive} for read-only NTFS access"))?;
        Ok(Self(file))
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
