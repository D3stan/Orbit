//! Validate from the drive down: opening a leaf with OPEN_REPARSE_POINT alone
//! would still follow directory junctions in its parents.

mod security;

#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::MAX_PATH,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetFileInformationByHandle,
        GetVolumeInformationW, QueryDosDeviceW, READ_CONTROL,
    },
    System::{SystemServices::FILE_PERSISTENT_ACLS, WindowsProgramming::DRIVE_FIXED},
};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Parent,
    Directory,
    File,
}

// Reject ambiguous Win32 spellings before either Rust or SQLite normalizes
// them. Leave room for the longest SQLite journal name and its terminator.
fn local_path(dir: &Path) -> Result<&str> {
    let path = dir.to_str().context("Invalid Unicode in index directory")?;
    let bytes = path.as_bytes();
    ensure!(
        bytes.len() > 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/')
            && path.encode_utf16().count() + 1 + 64 + ".sqlite-journal".len() < MAX_PATH as usize,
        "Expected a dedicated directory on a local drive"
    );
    for part in path[3..].split(['\\', '/']) {
        let stem = part
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        let port = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"));
        ensure!(
            !part.is_empty()
                && !part.ends_with([' ', '.'])
                && !part.contains([':', '*', '?', '"', '<', '>', '|'])
                && !part.chars().any(char::is_control)
                && !matches!(
                    stem.as_str(),
                    "CON" | "CONIN$" | "CONOUT$" | "NUL" | "AUX" | "PRN"
                )
                && !port.is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n)),
            "Ambiguous index directory component"
        );
    }
    Ok(path)
}

fn check_drive(path: &str) -> Result<()> {
    let drive = [path.as_bytes()[0] as u16, b':' as u16, 0];
    let root = [drive[0], drive[1], b'\\' as u16, 0];
    let mut target = [0u16; 512];
    let mut name = [0u16; 32];
    let mut flags = 0;
    // SAFETY: terminated drive/root, writable buffers with lengths in WCHARs.
    unsafe {
        // Even a SUBST pointing at a fixed drive can hide a redirect.
        ensure!(
            QueryDosDeviceW(drive.as_ptr(), target.as_mut_ptr(), target.len() as u32) != 0,
            "Cannot identify index drive"
        );
        let device = String::from_utf16(target.split(|&c| c == 0).next().unwrap())?;
        ensure!(
            device
                .strip_prefix(r"\Device\HarddiskVolume")
                .is_some_and(|n| { !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) })
                && GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED,
            "Expected a fixed local volume"
        );
        ensure!(
            GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                name.as_mut_ptr(),
                name.len() as u32
            ) != 0
                && name.starts_with(&(*b"NTFS\0").map(u16::from))
                && flags & FILE_PERSISTENT_ACLS != 0,
            "Expected NTFS with persistent permissions"
        );
    }
    Ok(())
}

fn check(path: &Path, kind: Kind, user: &str) -> Result<()> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: query the same live, non-following handle used to read the ACL.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Index paths cannot include reparse points"
    );
    ensure!(
        (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) == (kind != Kind::File),
        "Unexpected index entry type"
    );
    ensure!(
        kind != Kind::File || info.nNumberOfLinks == 1,
        "Index files cannot be hard linked"
    );
    security::check(&file, kind, user)
}

fn index_name(name: &str) -> bool {
    name.split_once('.').is_some_and(|(key, suffix)| {
        key.len() == 64
            && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && matches!(
                suffix,
                "lock" | "sqlite" | "sqlite-wal" | "sqlite-shm" | "sqlite-journal"
            )
    })
}

pub(super) fn prepare(dir: &Path, default: bool) -> Result<()> {
    check_drive(local_path(dir)?)?;
    let user = security::current_user()?;
    // Only the three application-owned directories may be missing. Walk the
    // existing path to LOCALAPPDATA or the override's parent first.
    let base = dir
        .ancestors()
        .nth(if default { 3 } else { 1 })
        .context("Missing index parent")?;
    let parents: Vec<_> = base.ancestors().collect();
    for path in parents.into_iter().rev() {
        check(path, Kind::Parent, &user).context("Unsafe index ancestor")?;
    }
    prepare_directory(dir, default, &user)
}

fn prepare_directory(dir: &Path, default: bool, user: &str) -> Result<()> {
    if default {
        let data = dir.parent().context("Missing data directory")?;
        let orbit = data.parent().context("Missing Orbit directory")?;
        for path in [orbit, data] {
            security::create_if_missing(path, user)?;
            check(path, Kind::Parent, user)?;
        }
        security::create_if_missing(dir, user)?;
    }
    check(dir, Kind::Directory, user)?;
    // All roots share the dedicated directory. Include reusable scan locks
    // and crash leftovers, even when the main database doesn't exist yet.
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        ensure!(
            entry.file_name().to_str().is_some_and(index_name),
            "The index directory contains unrelated files"
        );
        check(&entry.path(), Kind::File, user)?;
    }
    Ok(())
}
