//! Transactional index publication. The producer hands off one record at a time;
//! only directory accumulators survive the call to `emit`.

mod history;
mod tree;

#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use orbit_core::{Cursor, Entry, ROOT};
use rusqlite::{Connection, OptionalExtension, Statement, TransactionBehavior, ffi, params};
use std::{
    ffi::{c_int, c_void},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

// Version zero includes both empty databases and the original unversioned
// layout. Version one is that same layout, marked on the first successful write.
const SCHEMA_VERSION: i64 = 1;

const REPLACE_NODES: &str = "
    DROP TABLE IF EXISTS nodes;
    CREATE TABLE nodes(
        id INTEGER PRIMARY KEY, parent INTEGER NOT NULL, name TEXT NOT NULL,
        dir INTEGER NOT NULL, size INTEGER NOT NULL, allocated INTEGER NOT NULL,
        modified INTEGER NOT NULL, reparse INTEGER NOT NULL, bytes INTEGER NOT NULL,
        disk INTEGER NOT NULL, latest INTEGER NOT NULL, files INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS meta(
        root TEXT NOT NULL, scanned INTEGER NOT NULL, skipped INTEGER NOT NULL,
        journal TEXT, usn INTEGER, serial TEXT
    );
    CREATE TABLE IF NOT EXISTS history(
        day INTEGER NOT NULL, id INTEGER NOT NULL, path TEXT NOT NULL,
        bytes INTEGER NOT NULL, PRIMARY KEY(day,id)
    ) WITHOUT ROWID;";

const INDEXES: &str = "
    CREATE INDEX nodes_parent ON nodes(parent,bytes DESC,id,disk,latest,files);
    CREATE INDEX nodes_bytes ON nodes(bytes DESC);
    CREATE INDEX nodes_history ON nodes(parent,id,bytes,name) WHERE dir=1 AND bytes>=1048576;";

const INSERT: &str =
    "INSERT INTO nodes(id,parent,name,dir,size,allocated,modified,reparse,bytes,disk,latest,files)
                      VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?5,?6,?7,1-?4)";

/// Return the journal position of the last committed scan, if available.
pub fn checkpoint(db: &Connection) -> Result<Option<Cursor>> {
    version(db)?;
    // Cancellation of a first scan can leave just an empty SQLite file.
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='meta')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let cursor = db
        .query_row("SELECT journal,usn,serial FROM meta LIMIT 1", [], |row| {
            let journal: Option<String> = row.get(0)?;
            let usn: Option<i64> = row.get(1)?;
            let serial: Option<String> = row.get(2)?;
            Ok((|| {
                Some(Cursor {
                    journal_id: journal?.parse().ok()?,
                    next_usn: usn.filter(|&n| n >= 0)?,
                    serial: serial?.parse().ok()?,
                })
            })())
        })
        .optional()?;
    Ok(cursor.flatten())
}

/// Replace the index in one transaction, retaining compatible daily snapshots.
pub fn replace(
    db: &mut Connection,
    volume: &str,
    cursor: Option<Cursor>,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(Entry) -> Result<()>) -> Result<i64>,
) -> Result<()> {
    write(db, cancel, |tx| {
        let (skipped, incomplete) = load(tx, cancel, produce)?;
        ensure!(
            incomplete.is_empty(),
            "Missing parent directory in the index"
        );
        tx.execute_batch(INDEXES)?;
        publish(tx, volume, cursor, skipped)
    })
}

fn load(
    db: &Connection,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(Entry) -> Result<()>) -> Result<i64>,
) -> Result<(i64, Vec<i64>)> {
    db.execute_batch(REPLACE_NODES)?;
    let mut tree = tree::Tree::default();
    let mut insert = db.prepare(INSERT)?;
    // A producer must propagate errors. Poison the stream even if it swallows
    // one, since SQLite can automatically roll back on a write failure.
    let mut failed = false;
    let skipped = produce(&mut |entry| {
        ensure!(!failed, "Index stream already failed");
        failed = true;
        check(cancel)?;
        put(&mut insert, &entry)?;
        tree.record(&entry)?;
        failed = false;
        Ok(())
    })?;
    ensure!(!failed, "Failed to write the complete index stream");
    ensure!(skipped >= 0, "Invalid skipped count");
    check(cancel)?;
    let incomplete = tree.roll_up(db, cancel)?;
    Ok((skipped, incomplete))
}

fn put(insert: &mut Statement<'_>, entry: &Entry) -> Result<()> {
    ensure!(
        entry.id != ROOT || entry.is_directory,
        "Root must be a directory"
    );
    // $MFT itself is a file with record number zero.
    ensure!(
        entry.id != 0 || !entry.is_directory,
        "Directory ID zero is reserved"
    );
    ensure!(
        entry.size >= 0 && entry.allocated >= 0,
        "Negative file size"
    );
    insert.execute(params![
        entry.id,
        if entry.id == ROOT { 0 } else { entry.parent_id },
        entry.name,
        entry.is_directory,
        entry.size,
        entry.allocated,
        entry.modified_utc,
        entry.reparse,
    ])?;
    Ok(())
}

fn publish(db: &Connection, volume: &str, cursor: Option<Cursor>, skipped: i64) -> Result<()> {
    ensure!(
        cursor.is_none_or(|c| c.next_usn >= 0),
        "Invalid journal position"
    );
    let scanned = now()?;
    let serial = cursor.map(|c| c.serial.to_string());
    // A reassigned drive letter or a scan-mode change starts new history.
    db.execute(
        "DELETE FROM history WHERE EXISTS (SELECT 1 FROM meta WHERE root<>?1 OR serial IS NOT ?2)",
        params![volume, serial],
    )?;
    db.execute("DELETE FROM meta", [])?;
    db.execute(
        "INSERT INTO meta(root,scanned,skipped,journal,usn,serial) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            volume,
            scanned,
            skipped,
            cursor.map(|c| c.journal_id.to_string()),
            cursor.map(|c| c.next_usn),
            serial
        ],
    )?;
    history::snapshot(db, volume, scanned / 86400)
}

fn now() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .try_into()?)
}

fn version(db: &Connection) -> Result<i64> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        matches!(version, 0 | SCHEMA_VERSION),
        "Unsupported index schema version {version}"
    );
    Ok(version)
}

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "Indexing cancelled");
    Ok(())
}

fn write(
    db: &mut Connection,
    cancel: &AtomicBool,
    action: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    check(cancel)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(cancel)?;
    if version(&tx)? == 0 {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }

    // The safe rusqlite hook requires a 'static closure. Our cancellation flag
    // is borrowed, and must also interrupt long SQL statements (index sorts,
    // aggregate scans and recursive snapshots). Scope the hook to this call.
    struct Hook<'a>(&'a Connection, &'a AtomicBool);
    impl Drop for Hook<'_> {
        fn drop(&mut self) {
            // SAFETY: the transaction still holds the exclusive connection.
            unsafe { ffi::sqlite3_progress_handler(self.0.handle(), 0, None, std::ptr::null_mut()) }
        }
    }
    unsafe extern "C" fn interrupted(arg: *mut c_void) -> c_int {
        // SAFETY: SQLite invokes this synchronously while Hook borrows the flag.
        unsafe { &*arg.cast::<AtomicBool>() }.load(Ordering::Relaxed) as c_int
    }
    let hook = Hook(&tx, cancel);
    // SAFETY: Hook removes the callback before either reference expires, even
    // on unwind. No user code receives access to this connection while active.
    unsafe {
        ffi::sqlite3_progress_handler(
            tx.handle(),
            8192,
            Some(interrupted),
            std::ptr::from_ref(hook.1).cast_mut().cast(),
        );
    }
    let result = action(&tx);
    drop(hook);
    check(cancel)?;
    result?;
    tx.commit().context("Committing index")
}
