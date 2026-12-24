//! Transactional index publication. The producer hands off one record at a time;
//! the writer retains directory accumulators and one bounded batch of bindings.

mod history;
mod ntfs;
mod tree;

pub use ntfs::{Prior, ntfs_checkpoint};

#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use orbit_core::{Cursor, Entry, NtfsEntry, ROOT};
use rusqlite::{Connection, OptionalExtension, Statement, TransactionBehavior, ffi, params};
use std::{
    ffi::{c_int, c_void},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

// Version zero includes both empty databases and the original unversioned
// layout. Version one marked that layout. Version two supports Fast directory
// sequences; older writers must not advance a checkpoint without updating them.
const SCHEMA_VERSION: i64 = 2;

const REPLACE_NODES: &str = "
    DROP TABLE IF EXISTS ntfs_directories;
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

const NODE_VALUES: &str =
    "INTO nodes(id,parent,name,dir,size,allocated,modified,reparse,bytes,disk,latest,files)
     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?5,?6,?7,1-?4)";

const BATCH_ROWS: usize = 32;
const BINDINGS_PER_ROW: usize = 8;

fn prepare_batch(db: &Connection) -> Result<Statement<'_>> {
    let rows = ["(?,?,?,?,?,?,?,?)"; BATCH_ROWS].join(",");
    // SQLite needs no payload bytes to store zero. Reserve four bytes apiece for
    // directory totals so replacing them during rollup rarely splits a page.
    // Every directory gets its actual totals before indexes or history are built.
    const FOUR_BYTE_INT: i64 = 1 << 23;
    Ok(db.prepare(&format!(
        "WITH batch(id,parent,name,dir,size,allocated,modified,reparse) AS (VALUES {rows})
         INSERT INTO nodes(id,parent,name,dir,size,allocated,modified,reparse,bytes,disk,latest,files)
         SELECT *,iif(dir,{FOUR_BYTE_INT},size),iif(dir,{FOUR_BYTE_INT},allocated),modified,1-dir
         FROM batch WHERE id IS NOT NULL"
    ))?)
}

fn build_indexes(db: &Connection) -> Result<()> {
    let pragma = |name| db.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
    // Small builds benefit from keeping the table in the writer's page cache.
    // Exclude pages freed by the previous index when sizing a replacement.
    let pages = pragma("page_count")? - pragma("freelist_count")?;
    let cache = pragma("cache_size")?;
    // A negative cache_size is in KiB. Leave small or page-based settings alone.
    if cache > -96 * 1024 || pages * pragma("page_size")? <= -cache * 1024 {
        db.execute_batch(INDEXES)?;
        return Ok(());
    }
    build_large_indexes(db, cache)
}

fn build_large_indexes(db: &Connection, cache: i64) -> Result<()> {
    // Each SQLite sorter worker can use a cache-sized buffer. Use smaller
    // runs for parallel external sorts and keep temp storage file-backed.
    let threads: i64 = db.pragma_query_value(None, "threads", |r| r.get(0))?;
    db.pragma_update(None, "cache_size", -32 * 1024)?;
    let built = db
        .pragma_update(None, "threads", 2)
        .and_then(|()| db.execute_batch(INDEXES));
    // Neither setting is transactional. Restore both even on interruption.
    let reset_threads = db.pragma_update(None, "threads", threads);
    let reset_cache = db.pragma_update(None, "cache_size", cache);
    built?;
    reset_threads?;
    reset_cache?;
    Ok(())
}

/// Return the journal position of the last committed scan, if available.
pub fn checkpoint(db: &Connection) -> Result<Option<Cursor>> {
    version(db)?;
    // Cancellation of a first scan can leave just an empty SQLite file.
    if !table_exists(db, "meta")? {
        return Ok(None);
    }
    let row = db
        .query_row("SELECT journal,usn,serial FROM meta LIMIT 1", [], |row| {
            let journal: Option<String> = row.get(0)?;
            let usn: Option<i64> = row.get(1)?;
            let serial: Option<String> = row.get(2)?;
            Ok((journal, usn, serial))
        })
        .optional()?;
    Ok(row.and_then(|(journal, usn, serial)| {
        Some(Cursor {
            journal_id: journal?.parse().ok()?,
            next_usn: usn.filter(|&n| n >= 0)?,
            serial: serial?.parse().ok()?,
        })
    }))
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )?)
}

/// Replace the index in one transaction, retaining compatible daily snapshots.
pub fn replace(
    db: &mut Connection,
    volume: &str,
    cursor: Option<Cursor>,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(Entry) -> Result<()>) -> Result<i64>,
) -> Result<()> {
    let scan = cursor.map_or(Scan::Unidentified, Scan::Journal);
    replace_with(db, volume, cancel, |emit| Ok((produce(emit)?, scan)))
}

/// Replace a standard scan. The producer returns (skipped count, Win32 volume serial).
pub fn replace_standard(
    db: &mut Connection,
    volume: &str,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(Entry) -> Result<()>) -> Result<(i64, u32)>,
) -> Result<()> {
    replace_with(db, volume, cancel, |emit| {
        let (skipped, serial) = produce(emit)?;
        Ok((skipped, Scan::Standard(serial)))
    })
}

enum Scan {
    Unidentified,
    Journal(Cursor),
    Standard(u32),
}

fn replace_with(
    db: &mut Connection,
    volume: &str,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(Entry) -> Result<()>) -> Result<(i64, Scan)>,
) -> Result<()> {
    write(db, cancel, |tx| {
        let (skipped, scan, tree) = load(tx, cancel, produce)?;
        let incomplete = tree.roll_up(tx, cancel, false)?;
        ensure!(
            incomplete.is_empty(),
            "Missing parent directory in the index"
        );
        build_indexes(tx)?;
        publish(tx, volume, scan, skipped)
    })
}

/// Publish a live NTFS traversal and one bounded journal replay together.
pub fn reconcile(
    db: &mut Connection,
    volume: &str,
    start: Cursor,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(Entry) -> Result<()>) -> Result<i64>,
    catch_up: impl FnOnce() -> Result<(Vec<Entry>, Vec<i64>, Cursor)>,
) -> Result<()> {
    reconcile_live(db, volume, start, cancel, produce, || {
        let (changed, deleted, end) = catch_up()?;
        Ok(Replay::Complete {
            changed,
            deleted,
            end,
        })
    })
}

/// Only an exhausted, known churn condition may request an estimate. Never
/// translate arbitrary failures, incomplete file reads or cancellation to one.
pub enum Replay {
    Complete {
        changed: Vec<Entry>,
        deleted: Vec<i64>,
        end: Cursor,
    },
    Busy,
}

pub enum NtfsReplay {
    Complete {
        changed: Vec<NtfsEntry>,
        deleted: Vec<i64>,
        end: Cursor,
    },
    Busy,
}

type Batch<E> = (Vec<E>, Vec<i64>, Cursor);

pub fn reconcile_live(
    db: &mut Connection,
    volume: &str,
    start: Cursor,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(Entry) -> Result<()>) -> Result<i64>,
    catch_up: impl FnOnce() -> Result<Replay>,
) -> Result<()> {
    reconcile_with(db, volume, start, cancel, produce, |_| {
        Ok(match catch_up()? {
            Replay::Complete {
                changed,
                deleted,
                end,
            } => Some((changed, deleted, end)),
            Replay::Busy => None,
        })
    })
}

/// Reconcile against the freshly staged MFT, before rollup or index sorting.
pub fn reconcile_ntfs(
    db: &mut Connection,
    volume: &str,
    start: Cursor,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(NtfsEntry) -> Result<()>) -> Result<i64>,
    catch_up: impl FnOnce(&Prior<'_>) -> Result<NtfsReplay>,
) -> Result<()> {
    reconcile_with(db, volume, start, cancel, produce, |prior| {
        Ok(match catch_up(prior)? {
            NtfsReplay::Complete {
                changed,
                deleted,
                end,
            } => Some((changed, deleted, end)),
            NtfsReplay::Busy => None,
        })
    })
}

fn reconcile_with<E: Record>(
    db: &mut Connection,
    volume: &str,
    start: Cursor,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(E) -> Result<()>) -> Result<i64>,
    catch_up: impl FnOnce(&Prior<'_>) -> Result<Option<Batch<E>>>,
) -> Result<()> {
    write(db, cancel, |tx| {
        ensure!(start.next_usn >= 0, "Invalid journal position");
        // Close the interval as soon as the final MFT batch arrives. Rollups
        // and index sorts can take seconds and generate further drive activity.
        let (skipped, (), tree) = load(tx, cancel, |emit| Ok((produce(emit)?, ())))?;
        check(cancel)?;
        let replay = catch_up(&Prior::staged(tx, &tree))?;
        check(cancel)?;
        let incomplete = tree.roll_up(tx, cancel, E::NTFS)?;
        let Some((changed, deleted, end)) = replay else {
            ensure!(
                skipped == 0 && incomplete.is_empty(),
                "Cannot estimate an incomplete NTFS tree"
            );
            // The old meta row is still present inside this transaction. Never
            // displace a completed scan (including Standard) with an estimate.
            let previous: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM meta)", [], |r| r.get(0))?;
            ensure!(
                !previous,
                "The drive stayed busy. Your saved scan is unchanged. Try another Fast scan later."
            );
            build_indexes(tx)?;
            // Preserve the non-NULL elevated marker for older clients. A NULL
            // USN prevents resume. Estimates never contribute to daily history.
            tx.execute("INSERT INTO meta(root,scanned,skipped,journal,usn,serial) VALUES(?1,?2,0,?3,NULL,?4)",
                params![volume, now()?, start.journal_id.to_string(), start.serial.to_string()])?;
            return Ok(());
        };
        validate_interval(start, end)?;
        build_indexes(tx)?;
        check(cancel)?;
        // A parent missing during enumeration may arrive in this batch. Every
        // surviving edge must be valid before publishing the final checkpoint.
        tree::apply(tx, &changed, &deleted, incomplete, cancel)?;
        publish(tx, volume, Scan::Journal(end), skipped)
    })
}

/// Apply one journal batch against the previous NTFS checkpoint. Even an
/// unchanged journal gets a fresh snapshot on the first scan of a UTC day.
pub fn update(
    db: &mut Connection,
    changed: &[Entry],
    deleted: &[i64],
    cursor: Cursor,
    cancel: &AtomicBool,
) -> Result<()> {
    update_with(db, changed, deleted, cursor, cancel)
}

/// Apply one verified journal batch to a generation-aware Fast index.
pub fn update_ntfs(
    db: &mut Connection,
    changed: &[NtfsEntry],
    deleted: &[i64],
    cursor: Cursor,
    cancel: &AtomicBool,
) -> Result<()> {
    update_with(db, changed, deleted, cursor, cancel)
}

fn update_with<E: Record>(
    db: &mut Connection,
    changed: &[E],
    deleted: &[i64],
    cursor: Cursor,
    cancel: &AtomicBool,
) -> Result<()> {
    write(db, cancel, |tx| {
        ensure!(
            table_exists(tx, "ntfs_directories")? == E::NTFS,
            "A new baseline is required"
        );
        let before = checkpoint(tx)?.context("Missing NTFS checkpoint")?;
        validate_interval(before, cursor)?;
        let volume: String = tx
            .query_row(
                "SELECT root FROM meta WHERE EXISTS(
                SELECT 1 FROM nodes WHERE id=5 AND dir=1 AND parent=0
            )",
                [],
                |r| r.get(0),
            )
            .context("Missing root directory")?;
        let affected = tree::apply(tx, changed, deleted, Vec::new(), cancel)?;
        let scanned = now()?;
        let day = scanned / 86400;
        let today: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM history WHERE day=?1 AND id=5)",
            [day],
            |r| r.get(0),
        )?;
        // Avoid creating USN activity on the indexed drive if nothing changed.
        if today && before == cursor && changed.is_empty() && deleted.is_empty() {
            return Ok(());
        }
        ensure!(
            tx.execute(
                "UPDATE meta SET scanned=?1,usn=?2",
                [scanned, cursor.next_usn]
            )? == 1,
            "Invalid index metadata"
        );
        if today {
            history::refresh(tx, &volume, day, affected, cancel)
        } else {
            history::snapshot(tx, &volume, day)
        }
    })
}

fn validate_interval(start: Cursor, end: Cursor) -> Result<()> {
    ensure!(
        start.serial == end.serial && start.journal_id == end.journal_id,
        "Volume or journal changed; a new baseline is required"
    );
    ensure!(
        start.next_usn >= 0 && start.next_usn <= end.next_usn,
        "Invalid journal interval"
    );
    Ok(())
}

trait Record {
    const NTFS: bool;
    fn entry(&self) -> &Entry;
    fn ntfs(&self) -> Option<&NtfsEntry>;
}

impl Record for Entry {
    const NTFS: bool = false;
    fn entry(&self) -> &Entry {
        self
    }
    fn ntfs(&self) -> Option<&NtfsEntry> {
        None
    }
}

impl Record for NtfsEntry {
    const NTFS: bool = true;
    fn entry(&self) -> &Entry {
        &self.entry
    }
    fn ntfs(&self) -> Option<&NtfsEntry> {
        Some(self)
    }
}

fn load<E: Record, T>(
    db: &Connection,
    cancel: &AtomicBool,
    produce: impl FnOnce(&mut dyn FnMut(E) -> Result<()>) -> Result<(i64, T)>,
) -> Result<(i64, T, tree::Tree)> {
    db.execute_batch(REPLACE_NODES)?;
    if E::NTFS {
        ntfs::create(db)?;
    }
    let mut tree = tree::Tree::default();
    let mut insert = prepare_batch(db)?;
    let mut count = 0;
    // A producer must propagate errors. Poison the stream even if it swallows
    // one, since SQLite can automatically roll back on a write failure.
    let mut failed = false;
    let (skipped, metadata) = produce(&mut |entry| {
        ensure!(!failed, "Index stream already failed");
        failed = true;
        check(cancel)?;
        bind(&mut insert, entry.entry(), count * BINDINGS_PER_ROW)?;
        count += 1;
        if count == BATCH_ROWS {
            insert.raw_execute()?;
            // Unused slots in a final partial batch must have NULL IDs.
            insert.clear_bindings();
            count = 0;
        }
        tree.record(&entry)?;
        failed = false;
        Ok(())
    })?;
    ensure!(!failed, "Failed to write the complete index stream");
    ensure!(skipped >= 0, "Invalid skipped count");
    check(cancel)?;
    if count != 0 {
        insert.raw_execute()?;
    }
    Ok((skipped, metadata, tree))
}

fn put(insert: &mut Statement<'_>, entry: &Entry) -> Result<()> {
    bind(insert, entry, 0)?;
    insert.raw_execute()?;
    Ok(())
}

fn bind(insert: &mut Statement<'_>, entry: &Entry, offset: usize) -> Result<()> {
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
    insert.raw_bind_parameter(offset + 1, entry.id)?;
    insert.raw_bind_parameter(
        offset + 2,
        if entry.id == ROOT { 0 } else { entry.parent_id },
    )?;
    insert.raw_bind_parameter(offset + 3, &entry.name)?;
    insert.raw_bind_parameter(offset + 4, entry.is_directory)?;
    insert.raw_bind_parameter(offset + 5, entry.size)?;
    insert.raw_bind_parameter(offset + 6, entry.allocated)?;
    insert.raw_bind_parameter(offset + 7, entry.modified_utc)?;
    insert.raw_bind_parameter(offset + 8, entry.reparse)?;
    Ok(())
}

fn publish(db: &Connection, volume: &str, scan: Scan, skipped: i64) -> Result<()> {
    let (cursor, serial) = match scan {
        Scan::Unidentified => (None, None),
        Scan::Journal(c) => {
            ensure!(c.next_usn >= 0, "Invalid journal position");
            (Some(c), Some(c.serial.to_string()))
        }
        // Win32 and NTFS serials can have the same decimal representation.
        Scan::Standard(serial) => (None, Some(format!("standard:{serial}"))),
    };
    let scanned = now()?;
    // A reassigned drive letter or a scan-mode change starts new history.
    let incompatible: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE root<>?1 OR serial IS NOT ?2)",
        params![volume, serial],
        |r| r.get(0),
    )?;
    if incompatible {
        db.execute("DELETE FROM history", [])?;
    }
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
        matches!(version, 0..=SCHEMA_VERSION),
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
    if version(&tx)? != SCHEMA_VERSION {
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
