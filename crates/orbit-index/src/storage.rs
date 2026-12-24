use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(windows)]
mod private;

pub fn normalize(volume: &str) -> Result<String> {
    let path = volume.replace('/', "\\");
    let bytes = path.as_bytes();
    ensure!(
        bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'\\'),
        "Expected a local drive or absolute folder"
    );
    let mut result = path[..2].to_ascii_uppercase();
    for part in path[2..].split('\\') {
        match part {
            "" | "." => (),
            ".." => result.truncate(result.rfind('\\').context("Path escapes drive root")?),
            name => {
                ensure!(
                    !name.contains([':', '\0', '*', '?', '"', '<', '>', '|']),
                    "Invalid local path"
                );
                result.push('\\');
                result.push_str(name);
            }
        }
    }
    Ok(result)
}

/// Return only an explicit override so other processes can inherit the same store.
pub fn index_override() -> Result<Option<PathBuf>> {
    let Some(path) = env::var_os("ORBIT_STORE_DIR").or_else(|| env::var_os("ORBIT_V2_INDEX_DIR"))
    else {
        return Ok(None);
    };
    let dir = PathBuf::from(path);
    ensure!(dir.is_absolute(), "Index directory must be absolute");
    Ok(Some(dir))
}

// Inspect one component at a time. A redirect, file or inaccessible directory
// must not make an existing store look absent and start a second one.
fn existing_directory(path: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    ensure!(metadata.is_dir(), "Expected an index directory");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Index paths cannot include reparse points"
        );
    }
    Ok(true)
}

fn default_location(base: &Path) -> Result<PathBuf> {
    ensure!(base.is_absolute(), "LOCALAPPDATA must be absolute");
    let orbit = base.join("Orbit");
    if existing_directory(&orbit)? {
        // Keep the previous Rust store in place for all roots, even on a new scan.
        for name in ["v2", "Data"] {
            let parent = orbit.join(name);
            let dir = parent.join("Indexes");
            if existing_directory(&parent)? && existing_directory(&dir)? {
                return Ok(dir);
            }
        }
    }
    Ok(orbit.join("Data").join("Indexes"))
}

fn configured_location() -> Result<(PathBuf, bool)> {
    if let Some(dir) = index_override()? {
        return Ok((dir, false));
    }
    let base = env::var_os("LOCALAPPDATA").context("LOCALAPPDATA unavailable")?;
    Ok((default_location(Path::new(&base))?, true))
}

pub fn location() -> Result<PathBuf> {
    Ok(configured_location()?.0)
}

/// A Standard scan can be the first writer in the store later used by Fast.
/// Create the default directory with private inheritance from the outset.
/// Standard-only overrides may use other filesystems and are user-managed.
pub fn prepare_standard_index() -> Result<()> {
    standard_directory().map(drop)
}

fn standard_directory() -> Result<PathBuf> {
    let (dir, default) = configured_location()?;
    #[cfg(windows)]
    if default {
        private::prepare(&dir, true).context(
            "Cannot prepare the private Orbit index. Check the folder permissions or set ORBIT_STORE_DIR to a dedicated directory.",
        )?;
        return Ok(dir);
    }
    #[cfg(not(windows))]
    let _ = default;
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Check the destination before opening even the scan lock. Only the default
/// Orbit subdirectories can be created; overrides must already be private.
/// This is a point-in-time check: it trusts the current user, administrators
/// and SYSTEM, including their ability to replace files or change permissions
/// after validation. It cannot establish a file's previous permissions or contents.
pub fn prepare_private_index(volume: &str) -> Result<()> {
    private_path(volume, true).map(drop)
}

fn private_path(volume: &str, create: bool) -> Result<PathBuf> {
    let key = normalize(volume)?;
    ensure!(key.len() == 2, "Fast scans require a drive root");
    #[cfg(windows)]
    {
        let (dir, default) = configured_location()?;
        private::prepare(&dir, default && create).context(
            "Fast scans require a dedicated private index directory on a fixed NTFS drive",
        )?;
        Ok(dir.join(database_name(&key)))
    }
    #[cfg(not(windows))]
    {
        let _ = create;
        anyhow::bail!("Fast scans require Windows")
    }
}

fn database_name(key: &str) -> String {
    format!("{:x}.sqlite", Sha256::digest(key.as_bytes()))
}

/// Derive the SQLite file name without consulting the configured store.
pub fn file_name_for(volume: &str) -> Result<String> {
    Ok(database_name(&normalize(volume)?))
}

pub fn file_for(volume: &str) -> Result<PathBuf> {
    let name = file_name_for(volume)?;
    Ok(location()?.join(name))
}

enum Access {
    Query,
    Standard,
    Private,
}

fn connect(path: &Path, access: Access) -> Result<Connection> {
    let flags = match access {
        Access::Query => OpenFlags::SQLITE_OPEN_READ_ONLY,
        _ => OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    };
    let db = Connection::open_with_flags(
        path,
        flags | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    // Index creation and query sorts may spill metadata to the OS temp
    // directory. Use a connection-local setting; queries can read either kind
    // of index. The ordinary scanner retains its disk-backed sort budget.
    db.execute_batch(match access {
        Access::Standard => "PRAGMA temp_store=FILE;",
        _ => "PRAGMA temp_store=MEMORY;",
    })?;
    db.execute_batch(match access {
        Access::Query => "PRAGMA query_only=ON; PRAGMA cache_size=-16384;",
        _ => "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-98304;",
    })?;
    Ok(db)
}

pub fn open(volume: &str, writable: bool) -> Result<Connection> {
    if writable {
        let name = file_name_for(volume)?;
        connect(&standard_directory()?.join(name), Access::Standard)
    } else {
        connect(&file_for(volume)?, Access::Query)
    }
}

/// Open the fast-scan writer after `prepare_private_index` and lock acquisition.
/// Recheck the store, including the lock, without recreating missing directories.
/// In-memory SQLite sorting can increase peak memory on large volumes.
pub fn open_private(volume: &str) -> Result<Connection> {
    connect(&private_path(volume, false)?, Access::Private)
}

pub fn roots() -> Result<Vec<String>> {
    let mut roots = Vec::new();
    let dir = location()?;
    if !dir.try_exists()? {
        return Ok(roots);
    }
    for entry in fs::read_dir(dir)?.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_file())
            || path.extension().is_none_or(|e| e != "sqlite")
        {
            continue;
        }
        let Ok(db) = connect(&path, Access::Query) else {
            continue;
        };
        if let Ok(root) = db.query_row("SELECT root FROM meta LIMIT 1", [], |r| {
            r.get::<_, String>(0)
        }) && file_name_for(&root).is_ok_and(|name| entry.file_name() == name.as_str())
        {
            roots.push(root);
        }
    }
    roots.sort();
    Ok(roots)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_store_wins_and_invalid_paths_do_not_trigger_a_fallback() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path();
        let fresh = base.join("Orbit/Data/Indexes");
        let prior = base.join("Orbit/v2/Indexes");
        assert!(default_location(Path::new("relative")).is_err());
        assert_eq!(default_location(base)?, fresh);
        assert!(!base.join("Orbit").try_exists()?);
        fs::create_dir_all(base.join("Orbit/Indexes"))?;
        fs::create_dir_all(prior.parent().unwrap())?;
        assert_eq!(default_location(base)?, fresh);
        fs::write(&prior, b"blocked")?;
        assert!(default_location(base).is_err());
        assert!(!base.join("Orbit/Data").try_exists()?);
        fs::remove_file(&prior)?;
        fs::create_dir(&prior)?;
        assert_eq!(default_location(base)?, prior);
        fs::create_dir_all(&fresh)?;
        assert_eq!(default_location(base)?, prior);
        Ok(())
    }

    #[test]
    fn windows_roots_and_case_sensitive_siblings() {
        assert_eq!(normalize("c:/").unwrap(), "C:");
        assert_eq!(
            normalize(r"d:\Projects\.\test\..\Foo\").unwrap(),
            r"D:\Projects\Foo"
        );
        assert_ne!(
            file_name_for(r"C:\Case").unwrap(),
            file_name_for(r"C:\case").unwrap()
        );
        for bad in [
            "",
            "a",
            "net",
            "D:relative",
            r"\\server\share",
            r"\\?\C:\Windows",
            r"C:\..\escape",
            "D:\\file:stream",
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn query_connections_cannot_mutate_or_create() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.sqlite");
        assert!(connect(&path, Access::Query).is_err());
        assert!(!path.exists());
        let write = connect(&path, Access::Standard).unwrap();
        write
            .execute_batch("CREATE TABLE t(id INTEGER); INSERT INTO t VALUES(1);")
            .unwrap();
        let read = connect(&path, Access::Query).unwrap();
        assert!(read.execute_batch("DELETE FROM t").is_err());
        write
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO t VALUES(2);")
            .unwrap();
        let count = || {
            read.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(count(), 1);
        write.execute_batch("COMMIT").unwrap();
        assert_eq!(count(), 2);
    }

    #[test]
    fn private_sorts_stay_in_memory_without_changing_standard_writer() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("synthetic.sqlite");
        for (access, expected) in [
            (Access::Private, 2),
            (Access::Query, 2),
            (Access::Standard, 1),
        ] {
            let db = connect(&path, access)?;
            let mode: i32 = db.pragma_query_value(None, "temp_store", |row| row.get(0))?;
            assert_eq!(mode, expected);
        }
        Ok(())
    }
}
