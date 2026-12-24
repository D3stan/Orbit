//! Detect mismatched files in the unsigned preview. A digest in the desktop
//! cannot authenticate a package in which both executables were replaced.

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, Prefix},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_SHARE_READ, GetDriveTypeW,
    GetFileInformationByHandle, GetFinalPathNameByHandleW,
};

/// Hold the returned file through approval and reader startup to prevent writes
/// or deletion of the verified file while Windows requests consent.
pub fn verify_reader() -> Result<File> {
    let expected = option_env!("ORBIT_READER_SHA256").context(
        "This desktop build has no paired NTFS reader. Use a published package or a standard scan.",
    )?;
    verify_sibling(&std::env::current_exe()?, expected)
}

fn verify_sibling(host: &Path, expected: &str) -> Result<File> {
    // Match the reader client's absolute drive-letter sibling lookup.
    let mut parts = host.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        bail!("Run Orbit from a local fixed drive.");
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        bail!("Run Orbit from a local fixed drive.");
    };
    ensure!(
        parts.next() == Some(Component::RootDir)
            && host.file_name().is_some()
            && parts.all(|p| matches!(p, Component::Normal(_))),
        "Run Orbit from an absolute local path."
    );
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a NUL-terminated UTF-16 drive root.
    ensure!(
        unsafe { GetDriveTypeW(root.as_ptr()) } == 3, // DRIVE_FIXED
        "Run Orbit from a local fixed drive."
    );

    let path = host.with_file_name("orbit-reader.exe");
    // Check from the root down before opening anything beneath a junction.
    let parents: Vec<_> = path.ancestors().skip(1).collect();
    for dir in parents.into_iter().rev() {
        let metadata = fs::symlink_metadata(dir).context("Cannot verify the Orbit directory.")?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Run Orbit from a directory without links or junctions."
        );
    }

    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
        .context("Cannot open orbit-reader.exe beside Orbit. Extract the complete package.")?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file stays open and info is a writable output structure.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
            && info.nNumberOfLinks == 1,
        "The NTFS reader must be a regular file without links. Extract the complete package."
    );
    check_final_path(&file, &path)?;

    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).context("Cannot read orbit-reader.exe.")?;
    ensure!(
        format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected),
        "The NTFS reader does not match this desktop. Extract both from the same trusted package."
    );
    Ok(file)
}

fn check_final_path(file: &File, path: &Path) -> Result<()> {
    // Check the opened handle as well as the directory walk: a drive alias or
    // a redirected parent can otherwise lead to a different physical location.
    let expected: Vec<u16> = r"\\?\"
        .encode_utf16()
        .chain(path.as_os_str().encode_wide())
        .collect();
    let mut actual = vec![0; expected.len() + 1];
    // SAFETY: the file stays open and the buffer length counts UTF-16 units.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            actual.as_mut_ptr(),
            actual.len() as u32,
            FILE_NAME_NORMALIZED,
        )
    } as usize;
    ensure!(
        len == expected.len() && actual[..len] == expected,
        "Run Orbit from its original directory without path redirection."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC_HASH: &str = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";

    #[test]
    fn unpaired_build_refuses_reader_lookup() {
        if option_env!("ORBIT_READER_SHA256").is_none() {
            let err = verify_reader().unwrap_err();
            assert!(err.to_string().contains("no paired NTFS reader"));
        }
    }

    #[test]
    fn only_the_matching_sibling_is_held_read_only() -> Result<()> {
        let package = tempfile::tempdir()?;
        let host = package.path().join("orbit-desktop.exe");
        let reader = package.path().join("orbit-reader.exe");
        assert!(verify_sibling(&host, ABC_HASH).is_err());
        fs::write(&reader, b"abc")?;
        let verified = verify_sibling(&host, ABC_HASH)?;
        assert!(File::open(&reader).is_ok());
        assert!(File::options().write(true).open(&reader).is_err());
        assert!(fs::remove_file(&reader).is_err());
        drop(verified);
        fs::write(&reader, b"abd")?;
        assert!(verify_sibling(&host, ABC_HASH).is_err());
        Ok(())
    }

    #[test]
    fn matching_bytes_in_a_hard_link_are_rejected() -> Result<()> {
        let package = tempfile::tempdir()?;
        let original = package.path().join("original");
        fs::write(&original, b"abc")?;
        fs::hard_link(original, package.path().join("orbit-reader.exe"))?;
        assert!(verify_sibling(&package.path().join("orbit-desktop.exe"), ABC_HASH).is_err());
        Ok(())
    }

    #[test]
    fn rejects_nonlocal_and_relative_hosts_before_opening_files() {
        for path in [
            r".\app.exe",
            r"C:app.exe",
            r"C:\folder\..\app.exe",
            r"\\server\share\app.exe",
            r"\\?\C:\app.exe",
            r"\\.\pipe\app.exe",
        ] {
            assert!(verify_sibling(Path::new(path), ABC_HASH).is_err());
        }
    }
}
