use super::*;
use crate::protocol::Stage;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Foundation::ERROR_CANCELLED;

fn sibling(host: &Path) -> Result<PathBuf> {
    ensure!(
        host.is_absolute()
            && matches!(host.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))),
        "Orbit must run from an absolute local path"
    );
    Ok(host.with_file_name("orbit-reader.exe"))
}

fn launch_error(error: io::Error) -> anyhow::Error {
    if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
        anyhow::anyhow!("Administrator approval was cancelled")
    } else {
        diagnostic::io("Windows could not launch the elevated NTFS reader")(error)
    }
}

#[cfg(not(test))]
fn runas(path: PathBuf, args: String) -> Result<OwnedHandle> {
    use anyhow::Context;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::{
        Win32::{
            Storage::FileSystem::{
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            },
            System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
            UI::{
                Shell::{
                    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
                    SHELLEXECUTEINFOW, ShellExecuteExW,
                },
                WindowsAndMessaging::SW_HIDE,
            },
        },
        core::w,
    };

    // Refuse a link in place of the worker. Keep its file open without write or
    // delete sharing across the prompt. There is no PATH or environment override.
    let exe = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
        .map_err(diagnostic::io(
            "Cannot open the local NTFS reader executable",
        ))?;
    let metadata = exe.metadata().map_err(diagnostic::io(
        "Cannot verify the local NTFS reader executable",
    ))?;
    ensure!(
        metadata.is_file() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Expected a local reader executable"
    );
    let directory = wide(path.parent().context("Missing Orbit directory")?);
    let filename = wide(path);
    let parameters = wide(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: filename.as_ptr(),
        lpDirectory: directory.as_ptr(),
        lpParameters: parameters.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    unsafe {
        let hr = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        ensure!(
            hr >= 0,
            "Unable to initialize Windows elevation (HRESULT {hr:#010x})"
        );
        let result = success(ShellExecuteExW(&mut info));
        CoUninitialize();
        result.map_err(launch_error)?;
        owned(info.hProcess)
            .map_err(|_| anyhow::anyhow!("Windows did not return a reader process handle"))
    }
}

// No test can display a consent prompt, even for a valid drive.
#[cfg(test)]
fn runas(_: PathBuf, _: String) -> Result<OwnedHandle> {
    bail!("Elevation disabled in tests")
}

pub(crate) fn launch(
    drive: &str,
    guid: &VolumeGuid,
    verified: std::fs::File,
    cancel: &AtomicBool,
) -> Result<Pipe> {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};

    crate::require_unprivileged()?;
    let path = sibling(
        &std::env::current_exe().map_err(diagnostic::io("Cannot locate the Orbit executable"))?,
    )?;
    let letter = drive.as_bytes()[0];
    ensure!(&volume_guid(letter)? == guid, "The selected volume changed");
    if let Some(Component::Prefix(p)) = path.components().next()
        && let Prefix::Disk(disk) = p.kind()
    {
        volume::local_root(disk)?;
    }
    let nonce = nonce()?;
    let pipe = Pipe::create(&nonce).map_err(diagnostic::transport(
        "Cannot create the private NTFS reader pipe",
    ))?;
    let args = format!("{nonce} {} {drive} {}", std::process::id(), guid.as_str());
    check_cancel(cancel)?;

    // ShellExecuteExW can block on the secure desktop. The shell thread never
    // owns the pipe: cancellation closes it even if consent is still pending.
    let (tx, rx) = sync_channel(1);
    std::thread::Builder::new()
        .name("orbit-uac".into())
        .spawn(move || {
            let _reader_lock = verified;
            let _ = tx.send(runas(path, args));
        })
        .map_err(diagnostic::io("Cannot start the NTFS reader launch thread"))?;
    let consent = Instant::now() + IO_TIMEOUT;
    let process = loop {
        check_cancel(cancel)?;
        ensure!(
            Instant::now() < consent,
            "Timed out awaiting administrator approval"
        );
        match rx.recv_timeout(POLL) {
            Ok(result) => break result?,
            Err(RecvTimeoutError::Disconnected) => bail!("Could not launch the NTFS reader"),
            Err(RecvTimeoutError::Timeout) => {}
        }
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    pipe.accept(process.as_raw_handle(), cancel, deadline)
        .map_err(diagnostic::transport(
            "Cannot connect to the elevated NTFS reader",
        ))?;
    handshake(&pipe, letter, cancel, deadline)?;
    Ok(pipe)
}

pub(crate) fn handshake(
    pipe: &Pipe,
    letter: u8,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<()> {
    // Neither end proceeds until it has checked its peer. In particular, keep
    // the worker connected while the desktop checks its process ID.
    const STARTUP: &str = "NTFS reader startup handshake failed";
    pipe.send_before(&Packet::Hello(letter), cancel, deadline)
        .map_err(diagnostic::transport(STARTUP))?;
    let response = pipe
        .receive(cancel, deadline)
        .map_err(diagnostic::transport(STARTUP))?;
    check_cancel(cancel)?;
    match response {
        Packet::Hello(reply) if reply == letter => Ok(()),
        Packet::Failure(stage @ (Stage::VerifyVolume | Stage::OpenVolume), code) => {
            Err(diagnostic::failure(stage, code))
        }
        _ => bail!("The reader does not match the selected drive or Orbit version"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_and_launch_failures_are_distinct_and_bounded() {
        let error = launch_error(io::Error::from_raw_os_error(ERROR_CANCELLED as i32));
        assert_eq!(error.to_string(), "Administrator approval was cancelled");
        let message = launch_error(io::Error::from_raw_os_error(5)).to_string();
        assert!(message.contains("launch") && message.contains("Win32 5"));
        let error = launch_error(io::Error::other(r"secret C:\users\private"));
        assert_eq!(
            format!("{error:#}"),
            "Windows could not launch the elevated NTFS reader"
        );
    }

    #[test]
    fn only_a_fixed_local_sibling_can_be_launched() {
        assert_eq!(
            sibling(Path::new(r"C:\Orbit CLI\cli.exe")).unwrap(),
            Path::new(r"C:\Orbit CLI\orbit-reader.exe")
        );
        for bad in [
            r"C:foo.exe",
            r".\foo.exe",
            r"\foo.exe",
            r"\\server\path\app.exe",
            r"\\.\pipe\app.exe",
        ] {
            assert!(sibling(Path::new(bad)).is_err());
        }
        assert!(runas(PathBuf::new(), String::new()).is_err());
    }
}
