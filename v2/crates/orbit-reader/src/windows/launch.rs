use super::*;
use std::path::{Component, Path, PathBuf, Prefix};

fn sibling(host: &Path) -> Result<PathBuf> {
    ensure!(
        host.is_absolute()
            && matches!(host.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))),
        "Orbit must run from an absolute local path"
    );
    Ok(host.with_file_name("orbit-reader.exe"))
}

#[cfg(not(test))]
fn runas(path: PathBuf, args: String) -> Result<OwnedHandle> {
    use anyhow::Context;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::{
        Win32::{
            Foundation::ERROR_CANCELLED,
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
        .context("Cannot open orbit-reader.exe beside the Orbit executable")?;
    let metadata = exe.metadata()?;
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
        ensure!(
            CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0,
            "Unable to initialize Windows elevation"
        );
        let result = success(ShellExecuteExW(&mut info));
        CoUninitialize();
        if let Err(error) = result {
            if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                bail!("Administrator approval was cancelled");
            }
            return Err(error.into());
        }
        owned(info.hProcess).context("Windows did not return a reader process handle")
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
    let path = sibling(&std::env::current_exe()?)?;
    let letter = drive.as_bytes()[0];
    ensure!(&volume_guid(letter)? == guid, "The selected volume changed");
    if let Some(Component::Prefix(p)) = path.components().next()
        && let Prefix::Disk(disk) = p.kind()
    {
        volume::local_root(disk)?;
    }
    let nonce = nonce()?;
    let pipe = Pipe::create(&nonce)?;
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
        })?;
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
    pipe.accept(process.as_raw_handle(), cancel, deadline)?;
    ensure!(
        pipe.receive(cancel, deadline)? == Packet::Hello(letter),
        "The reader does not match the selected drive or Orbit version"
    );
    check_cancel(cancel)?;
    Ok(pipe)
}

#[cfg(test)]
mod tests {
    use super::*;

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
