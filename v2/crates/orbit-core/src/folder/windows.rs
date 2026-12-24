use super::batch::{Batch, DirectoryId, Record, unix_seconds};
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
use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FILE_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtOpenFile,
    },
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_DELETE_PENDING, ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND,
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NO_MORE_FILES,
        ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD,
        ERROR_REPARSE_POINT_ENCOUNTERED, ERROR_SHARING_VIOLATION, ERROR_STOPPED_ON_SYMLINK,
        FILETIME, INVALID_HANDLE_VALUE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE,
        RtlNtStatusToDosError, UNICODE_STRING,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FileFullDirectoryInfo, FileIdBothDirectoryInfo, GetDriveTypeW, GetFileInformationByHandle,
        GetFileInformationByHandleEx, GetVolumeInformationByHandleW, OPEN_EXISTING, SYNCHRONIZE,
    },
    System::IO::IO_STATUS_BLOCK,
};

struct RootPath {
    drive: [u16; 4],
    components: Vec<Vec<u16>>,
}

// Normalized drive keys are bare letters plus colon. Never resolve one via
// the process's current directory. Avoid canonicalize(), which follows links.
fn root_path(path: &Path) -> Result<RootPath> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        bail!("Expected a local drive or absolute folder");
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        bail!("Expected a local drive or absolute folder");
    };
    let drive = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
    let mut components = Vec::new();
    if let Some(first) = parts.next() {
        ensure!(first == Component::RootDir, "Expected an absolute folder");
    }
    for part in parts {
        let Component::Normal(component) = part else {
            bail!("Expected a normalized folder path");
        };
        let component: Vec<_> = component.encode_wide().collect();
        ensure!(
            !component.iter().any(|c| matches!(*c, 0 | 47 | 58 | 92)),
            "Invalid directory component"
        );
        components.push(component);
    }
    Ok(RootPath { drive, components })
}

fn ticks(time: FILETIME) -> i64 {
    (i64::from(time.dwHighDateTime) << 32) | i64::from(time.dwLowDateTime)
}

fn metadata(handle: &OwnedHandle) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid live handle and writable output struct.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn access(list: bool) -> u32 {
    FILE_READ_ATTRIBUTES | SYNCHRONIZE | if list { FILE_LIST_DIRECTORY } else { 0 }
}

// Keep active directories open without delete sharing while enumerating their
// descendants. Only the drive root is ever opened by an absolute path.
const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

struct Directory {
    handle: OwnedHandle,
    info: BY_HANDLE_FILE_INFORMATION,
}

impl Directory {
    fn open_root(path: &RootPath, cancel: &AtomicBool) -> Result<Self> {
        let RootPath { drive, components } = path;
        // Check for a mapped network drive before opening any directories.
        // SAFETY: drive is a live, NUL-terminated UTF-16 drive root.
        ensure!(
            matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6),
            "Choose a local drive or folder"
        );
        // SAFETY: the same drive root is alive for this synchronous call. We
        // only need attributes on ancestors, never their directory listings.
        let raw = unsafe {
            CreateFileW(
                drive.as_ptr(),
                access(components.is_empty()),
                SHARE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: we own this fresh, successful CreateFileW result exactly once.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut dir = Self::from_handle(handle)?;
        dir.check_root_component()?;
        let serial = dir.info.dwVolumeSerialNumber;
        for (i, name) in components.iter().enumerate() {
            check(cancel)?;
            dir = dir.open_child(name, i + 1 == components.len())?;
            dir.check_root_component()?;
            ensure!(
                dir.info.dwVolumeSerialNumber == serial,
                "The scan volume changed"
            );
        }
        Ok(dir)
    }

    fn from_handle(handle: OwnedHandle) -> io::Result<Self> {
        let info = metadata(&handle)?;
        Ok(Self { handle, info })
    }

    // A path-based reopen could follow a swapped ancestor. NtOpenFile resolves
    // just one validated component against the actual, already checked parent.
    fn open_child(&self, name: &[u16], list: bool) -> io::Result<Self> {
        let length = u16::try_from(size_of_val(name))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Folder name too long"))?;
        let name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: name.as_ptr().cast_mut(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.handle.as_raw_handle(),
            ObjectName: &name,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let mut status_block = IO_STATUS_BLOCK::default();
        let mut raw = null_mut();
        // SAFETY: the parent handle, counted UTF-16 input (read-only despite
        // PWSTR), attributes and both outputs live through the synchronous call.
        let status = unsafe {
            NtOpenFile(
                &mut raw,
                access(list),
                &attributes,
                &mut status_block,
                SHARE,
                FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            )
        };
        if status < 0 {
            // SAFETY: this routine translates a scalar NTSTATUS with no pointers.
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        // SAFETY: NtOpenFile returned a new handle owned solely by this call.
        Self::from_handle(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    fn check_root_component(&self) -> Result<()> {
        ensure!(
            self.plain_directory(),
            "Choose a directory directly. Orbit cannot scan through a junction or folder link."
        );
        Ok(())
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

impl DirectoryId {
    fn matches(&self, info: &BY_HANDLE_FILE_INFORMATION) -> bool {
        match self {
            Self::FileReference(reference) => {
                *reference == (i64::from(info.nFileIndexHigh) << 32) | i64::from(info.nFileIndexLow)
            }
            // Providers without file IDs offer only a best-effort replacement
            // check. Reparse and volume checks still apply on every handle.
            Self::Created(time) => *time == ticks(info.ftCreationTime),
        }
    }
}

struct Pending {
    depth: usize,
    id: i64,
    identity: DirectoryId,
    name: Box<[u16]>,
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
                | ERROR_REPARSE_POINT_ENCOUNTERED
                | ERROR_STOPPED_ON_SYMLINK
        )
    )
}

pub(super) fn scan(
    path: &Path,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Entry) -> Result<()>,
) -> Result<(i64, u32)> {
    check(cancel)?;
    let path = root_path(path)?;
    let root = Directory::open_root(&path, cancel)?;
    let name = path
        .components
        .last()
        .map_or(&path.drive[..3], Vec::as_slice);
    let ntfs = root.ntfs()?;
    let serial = root.info.dwVolumeSerialNumber;
    check(cancel)?;
    emit(Entry {
        id: ROOT,
        parent_id: 0,
        name: String::from_utf16_lossy(name),
        is_directory: true,
        size: 0,
        allocated: 0,
        modified_utc: unix_seconds(ticks(root.info.ftLastWriteTime)),
        reparse: false,
    })?;

    let mut seen = HashSet::from([ROOT]);
    let mut buffer = Batch([0; 32 * 1024]);
    // Depth-first order keeps one open handle per level, regardless of width.
    let mut active = vec![root];
    let mut pending = Vec::new();
    let mut skipped = 0;
    let mut parent = ROOT;
    loop {
        let depth = active.len() - 1;
        let dir = &active[depth];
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
                    pending.push(Pending {
                        depth,
                        id: entry.id,
                        identity: record.directory_id(),
                        name: record.name.into(),
                    });
                }
                emit(entry)?;
            }
        }
        loop {
            check(cancel)?;
            let Some(next) = pending.pop() else {
                // A lost or remapped drive can report "path not found" for
                // children. Verify the original selection again before success.
                let current =
                    Directory::open_root(&path, cancel).context("Cannot verify the scan root")?;
                let before = &active[0].info;
                let after = &current.info;
                ensure!(
                    after.dwVolumeSerialNumber == serial
                        && before.nFileIndexHigh == after.nFileIndexHigh
                        && before.nFileIndexLow == after.nFileIndexLow,
                    "The scan root or volume changed"
                );
                return Ok((skipped, serial));
            };
            active.truncate(next.depth + 1);
            let child = match active[next.depth].open_child(&next.name, true) {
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
            if child.plain_directory() && next.identity.matches(&child.info) {
                parent = next.id;
                active.push(child);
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
    fn splits_only_absolute_local_paths_into_single_components() -> Result<()> {
        for path in ["C:", r"C:\", r"\\?\C:\"] {
            let parsed = root_path(Path::new(path))?;
            assert_eq!(String::from_utf16(&parsed.drive)?, "C:\\\0");
            assert!(parsed.components.is_empty());
        }
        let parsed = root_path(Path::new("C:/a/📁/"))?;
        assert_eq!(parsed.components.len(), 2);
        assert_eq!(String::from_utf16(&parsed.components[0])?, "a");
        assert_eq!(String::from_utf16(&parsed.components[1])?, "📁");
        for path in [
            "",
            "relative",
            "C:relative",
            "C:/a/../b",
            "C:/foo\0bar",
            "C:/a:stream",
            r"\\?\C:\a/b",
            r"\\server\share",
        ] {
            assert!(root_path(Path::new(path)).is_err());
        }
        Ok(())
    }

    #[test]
    fn detects_record_reuse_and_checks_fallback_creation_time() {
        let info = BY_HANDLE_FILE_INFORMATION {
            nFileIndexHigh: 0x0001_0000,
            nFileIndexLow: 77,
            ftCreationTime: FILETIME {
                dwHighDateTime: 0,
                dwLowDateTime: 101,
            },
            ..Default::default()
        };
        assert!(DirectoryId::FileReference((1 << 48) | 77).matches(&info));
        assert!(!DirectoryId::FileReference((2 << 48) | 77).matches(&info));
        assert!(DirectoryId::Created(101).matches(&info));
        assert!(!DirectoryId::Created(100).matches(&info));
    }
}
