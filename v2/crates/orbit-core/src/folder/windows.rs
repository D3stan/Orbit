use super::batch::{Batch, RECORD_MASK, Record, unix_seconds};
use crate::{Entry, ROOT};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_DELETE_PENDING, ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND,
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NO_MORE_FILES,
        ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD,
        ERROR_SHARING_VIOLATION, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileFullDirectoryInfo, FileIdBothDirectoryInfo, GetDriveTypeW,
        GetFileInformationByHandle, GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
        OPEN_EXISTING,
    },
};

const BACKSLASH: u16 = b'\\' as u16;

// Normalized drive keys are bare letters plus colon. Never resolve one via
// the process's current directory. Avoid canonicalize(), which follows links.
fn root_path(path: &Path) -> Result<(Vec<u16>, String)> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        bail!("Expected a local drive or absolute folder");
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        bail!("Expected a local drive or absolute folder");
    };
    let mut name = format!("{}:\\", letter as char);
    let mut wide: Vec<u16> = r"\\?\".encode_utf16().chain(name.encode_utf16()).collect();
    if let Some(first) = parts.next() {
        ensure!(first == Component::RootDir, "Expected an absolute folder");
    }
    for part in parts {
        let Component::Normal(component) = part else {
            bail!("Expected a normalized folder path");
        };
        if wide.last() != Some(&BACKSLASH) {
            wide.push(BACKSLASH);
        }
        wide.extend(component.encode_wide());
        name = component.to_string_lossy().into_owned();
    }
    ensure!(!wide.contains(&0), "Null in folder path");
    wide.push(0);
    Ok((wide, name))
}

fn child_path(parent: &[u16], name: &[u16]) -> Vec<u16> {
    let mut path = Vec::with_capacity(parent.len() + name.len() + 1);
    path.extend_from_slice(&parent[..parent.len() - 1]);
    if path.last() != Some(&BACKSLASH) {
        path.push(BACKSLASH);
    }
    path.extend_from_slice(name);
    path.push(0);
    path
}

struct Directory {
    handle: OwnedHandle,
    info: BY_HANDLE_FILE_INFORMATION,
}

impl Directory {
    fn open(path: &[u16]) -> io::Result<Self> {
        assert_eq!(path.last(), Some(&0));
        // SAFETY: path is NUL terminated and alive for the synchronous call.
        // No write access, no privilege adjustment, never open a link target.
        let raw = unsafe {
            CreateFileW(
                path.as_ptr(),
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: we own this fresh, successful CreateFileW result exactly once.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: valid live handle and writable output struct.
        if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { handle, info })
    }

    fn plain_directory(&self) -> bool {
        self.info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
            == FILE_ATTRIBUTE_DIRECTORY
    }

    fn ntfs(&self) -> io::Result<bool> {
        let mut fs = [0; 64];
        // SAFETY: fs has the stated capacity in UTF-16 units; unused outputs are optional.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                self.handle.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if !unsupported(&error) {
                return Err(error);
            }
            return Ok(false);
        }
        Ok(String::from_utf16_lossy(&fs[..5]).eq_ignore_ascii_case("NTFS\0"))
    }

    fn id(&self) -> i64 {
        ((i64::from(self.info.nFileIndexHigh) << 32) | i64::from(self.info.nFileIndexLow))
            & RECORD_MASK
    }

    fn read(&self, buffer: &mut Batch, with_ids: bool) -> io::Result<bool> {
        let class = if with_ids {
            FileIdBothDirectoryInfo
        } else {
            FileFullDirectoryInfo
        };
        // SAFETY: the live directory handle is synchronous. Batch provides an
        // aligned, initialized, exclusively borrowed buffer of the given size.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                self.handle.as_raw_handle(),
                class,
                buffer.0.as_mut_ptr().cast(),
                size_of_val(&buffer.0) as u32,
            )
        };
        if ok != 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
            Ok(false)
        } else {
            Err(err)
        }
    }
}

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "Scan cancelled");
    Ok(())
}

fn unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|n| n as u32),
        Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER)
    )
}

// Only a local denial or a disappearing child is a partial success. In
// particular, never let a device failure turn a refresh into mass deletions.
fn skippable(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|n| n as u32),
        Some(
            ERROR_ACCESS_DENIED
                | ERROR_PRIVILEGE_NOT_HELD
                | ERROR_SHARING_VIOLATION
                | ERROR_LOCK_VIOLATION
                | ERROR_FILE_NOT_FOUND
                | ERROR_PATH_NOT_FOUND
                | ERROR_DELETE_PENDING
                | ERROR_DIRECTORY
        )
    )
}

pub(super) fn scan(
    path: &Path,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Entry) -> Result<()>,
) -> Result<(i64, u32)> {
    check(cancel)?;
    let (mut path, name) = root_path(path)?;
    // A mapped network drive also has a drive letter. Check the volume type
    // before opening any directories, even for a scan requested from the CLI.
    let drive = [path[4], 58, BACKSLASH, 0];
    // SAFETY: root_path returned an absolute verbatim disk path, and drive is
    // a NUL-terminated UTF-16 drive root kept live for this synchronous call.
    ensure!(
        matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6),
        "Choose a local drive or folder"
    );
    let mut dir = Directory::open(&path)?;
    ensure!(
        dir.plain_directory(),
        "Choose a directory directly. Orbit cannot scan through a junction or folder link."
    );
    let ntfs = dir.ntfs()?;
    let serial = dir.info.dwVolumeSerialNumber;
    let last_write = dir.info.ftLastWriteTime;
    let ticks = (i64::from(last_write.dwHighDateTime) << 32) | i64::from(last_write.dwLowDateTime);
    check(cancel)?;
    emit(Entry {
        id: ROOT,
        parent_id: 0,
        name,
        is_directory: true,
        size: 0,
        allocated: 0,
        modified_utc: unix_seconds(ticks),
        reparse: false,
    })?;

    let mut seen = HashSet::from([ROOT]);
    let mut buffer = Batch([0; 32 * 1024]);
    let mut pending = Vec::new();
    let mut skipped = 0;
    let mut parent = ROOT;
    loop {
        let mut first = true;
        let mut with_ids = ntfs;
        loop {
            check(cancel)?;
            match dir.read(&mut buffer, with_ids) {
                Ok(false) => break,
                Ok(true) => first = false,
                Err(e) if first && with_ids && unsupported(&e) => {
                    with_ids = false;
                    continue;
                }
                Err(e) if parent == ROOT => return Err(e).context("Cannot list the root folder"),
                Err(e) if skippable(&e) => {
                    skipped += 1;
                    break;
                }
                Err(e) => return Err(e).context("Cannot list a subfolder"),
            }
            let mut remaining = buffer.0.as_slice();
            while !remaining.is_empty() {
                check(cancel)?;
                let record = Record::take(&mut remaining, with_ids)?;
                let Some(entry) = record.entry(parent, &mut seen) else {
                    continue;
                };
                if entry.is_directory && !entry.reparse {
                    pending.push((entry.id, child_path(&path, record.name)));
                }
                emit(entry)?;
            }
        }
        drop(dir);
        loop {
            check(cancel)?;
            let Some((id, next)) = pending.pop() else {
                return Ok((skipped, serial));
            };
            let child = match Directory::open(&next) {
                Ok(child) => child,
                Err(e) if skippable(&e) => {
                    skipped += 1;
                    continue;
                }
                Err(e) => return Err(e).context("Cannot open a subfolder"),
            };
            ensure!(
                child.info.dwVolumeSerialNumber == serial,
                "The scan volume changed"
            );
            if child.plain_directory() && (id > RECORD_MASK || child.id() == id) {
                path = next;
                parent = id;
                dir = child;
                break;
            }
            skipped += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{
        ERROR_CRC, ERROR_DEVICE_NOT_CONNECTED, ERROR_DISK_CORRUPT, ERROR_INVALID_HANDLE,
        ERROR_IO_DEVICE, ERROR_MEDIA_CHANGED, ERROR_NO_MEDIA_IN_DRIVE, ERROR_NOT_READY,
    };

    #[test]
    fn skips_only_local_child_failures() {
        for code in [
            ERROR_FILE_NOT_FOUND,
            ERROR_PATH_NOT_FOUND,
            ERROR_ACCESS_DENIED,
            ERROR_SHARING_VIOLATION,
            ERROR_LOCK_VIOLATION,
            ERROR_DIRECTORY,
            ERROR_DELETE_PENDING,
        ] {
            assert!(
                skippable(&io::Error::from_raw_os_error(code as i32)),
                "{code}"
            );
        }
        for code in [
            ERROR_DEVICE_NOT_CONNECTED,
            ERROR_NOT_READY,
            ERROR_IO_DEVICE,
            ERROR_NO_MEDIA_IN_DRIVE,
            ERROR_MEDIA_CHANGED,
            ERROR_CRC,
            ERROR_DISK_CORRUPT,
            ERROR_INVALID_HANDLE,
            ERROR_NOT_SUPPORTED,
        ] {
            assert!(
                !skippable(&io::Error::from_raw_os_error(code as i32)),
                "{code}"
            );
        }
        assert!(!skippable(&io::Error::other("unclassified failure")));
    }

    #[test]
    fn builds_absolute_verbatim_paths_without_following_links() -> Result<()> {
        for path in ["C:", r"C:\", r"\\?\C:\"] {
            let (wide, name) = root_path(Path::new(path))?;
            assert_eq!(name, r"C:\");
            assert_eq!(String::from_utf16(&wide)?, "\\\\?\\C:\\\0");
        }
        let (wide, name) = root_path(Path::new("C:/a/📁/"))?;
        assert_eq!(name, "📁");
        assert_eq!(String::from_utf16(&wide)?, "\\\\?\\C:\\a\\📁\0");
        for path in ["", "relative", "C:relative", "C:/a/../b", "C:/foo\0bar"] {
            assert!(root_path(Path::new(path)).is_err());
        }
        Ok(())
    }
}
