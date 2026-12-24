use anyhow::{Result, ensure};

use super::Device;

pub(super) struct Volume {
    #[cfg(windows)]
    handle: std::os::windows::io::OwnedHandle,
}

impl Volume {
    pub fn open(drive: &str) -> Result<Self> {
        ensure!(
            matches!(drive.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic()),
            "Expected a Windows drive letter such as C:"
        );
        #[cfg(not(windows))]
        anyhow::bail!("NTFS journals require Windows");
        #[cfg(windows)]
        Self::open_volume(drive)
    }

    #[cfg(windows)]
    fn open_volume(drive: &str) -> Result<Self> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };

        let path: Vec<u16> = format!(r"\\.\{drive}").encode_utf16().chain([0]).collect();
        // SAFETY: path is NUL-terminated and lives through this synchronous open.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let error = std::io::Error::last_os_error();
            anyhow::bail!("Cannot open {drive} to read the NTFS journal: {error}");
        }
        // SAFETY: this successful CreateFileW call transfers sole ownership of the handle.
        Ok(Self {
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
        })
    }
}

impl Device for Volume {
    #[cfg(windows)]
    fn control<'a>(&mut self, code: u32, input: &[u8], output: &'a mut [u8]) -> Result<&'a [u8]> {
        use anyhow::Context;
        use std::os::windows::io::AsRawHandle;
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::System::IO::DeviceIoControl;

        let mut count = 0;
        // SAFETY: the owned handle and disjoint slices live until the synchronous request
        // returns. No OVERLAPPED I/O is enabled and both lengths describe the actual buffers.
        let ok = unsafe {
            DeviceIoControl(
                self.handle.as_raw_handle(),
                code,
                if input.is_empty() {
                    null()
                } else {
                    input.as_ptr().cast()
                },
                input.len().try_into()?,
                output.as_mut_ptr().cast(),
                output.len().try_into()?,
                &mut count,
                null_mut(),
            )
        };
        if ok == 0 {
            let error = std::io::Error::last_os_error();
            anyhow::bail!("NTFS journal request 0x{code:X} failed: {error}");
        }
        output
            .get(..count as usize)
            .context("Invalid NTFS response length")
    }

    #[cfg(not(windows))]
    fn control<'a>(&mut self, _: u32, _: &[u8], _: &'a mut [u8]) -> Result<&'a [u8]> {
        anyhow::bail!("NTFS journals require Windows")
    }
}
