use anyhow::Result;

/// Only the standalone NTFS reader may run with an elevated process token.
pub fn require_unprivileged() -> Result<()> {
    #[cfg(windows)]
    anyhow::ensure!(
        !elevated()?,
        "Run Orbit as a standard user. Only the NTFS reader needs elevation."
    );
    Ok(())
}

#[cfg(windows)]
pub fn elevated() -> Result<bool> {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = ptr::null_mut();
    let mut info = TOKEN_ELEVATION::default();
    let mut len = 0;
    // SAFETY: On success we own the token. The output buffer is sized for
    // TokenElevation, remains live for the call and is read only on success.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error().into());
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            &mut len,
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(info.TokenIsElevated != 0)
}
