use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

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

pub fn location() -> Result<PathBuf> {
    let dir = if let Some(path) = env::var_os("ORBIT_V2_INDEX_DIR") {
        PathBuf::from(path)
    } else {
        PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA unavailable")?)
            .join("Orbit/v2/Indexes")
    };
    ensure!(dir.is_absolute(), "Index directory must be absolute");
    Ok(dir)
}

pub fn file_for(volume: &str) -> Result<PathBuf> {
    let key = normalize(volume)?;
    let name = format!("{:x}.sqlite", Sha256::digest(key.as_bytes()));
    Ok(location()?.join(name))
}

fn connect(path: &Path, writable: bool) -> Result<Connection> {
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(
        path,
        flags | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    db.execute_batch(if writable {
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=FILE; PRAGMA cache_size=-98304;"
    } else { "PRAGMA query_only=ON; PRAGMA cache_size=-16384;" })?;
    Ok(db)
}

pub fn open(volume: &str, writable: bool) -> Result<Connection> {
    let path = file_for(volume)?;
    if writable {
        fs::create_dir_all(location()?)?;
    }
    connect(&path, writable)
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
        let Ok(db) = connect(&path, false) else {
            continue;
        };
        if let Ok(root) = db.query_row("SELECT root FROM meta LIMIT 1", [], |r| {
            r.get::<_, String>(0)
        }) && file_for(&root).is_ok_and(|p| p == path)
        {
            roots.push(root);
        }
    }
    roots.sort();
    Ok(roots)
}
