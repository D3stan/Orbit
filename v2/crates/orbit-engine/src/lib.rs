//! The unprivileged scan coordinator. One independent producer and one transactional
//! SQLite writer per root. The elevated worker never receives a database path.
use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Cursor, Entry, Summary, folder};
use orbit_index::{storage, writer};
use orbit_reader::Client;
use rusqlite::Connection;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs::{self, OpenOptions},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_CHANGES: usize = 100_000;
const MAX_SPAN: i64 = 256 * 1024 * 1024;
type Progress<'a> = dyn FnMut(&str, u64) + 'a;

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "Scan cancelled");
    Ok(())
}

trait Reader {
    fn capture(&mut self) -> Result<Cursor>;
    fn changed(&mut self, from: Cursor, to: Cursor, cancel: &AtomicBool) -> Result<Vec<i64>>;
    fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<Entry>>;
    fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(Entry) -> Result<()>,
    ) -> Result<()>;
}

impl Reader for Client {
    fn capture(&mut self) -> Result<Cursor> {
        Client::capture(self)
    }
    fn changed(&mut self, from: Cursor, to: Cursor, cancel: &AtomicBool) -> Result<Vec<i64>> {
        Client::changed(self, from, to, cancel)
    }
    fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<Entry>> {
        Client::read_many(self, ids, cancel)
    }
    fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(Entry) -> Result<()>,
    ) -> Result<()> {
        Client::read(self, cancel, emit)
    }
}

fn summary(db: &Connection) -> Result<Summary> {
    Ok(db.query_row(
        "SELECT root,scanned,skipped,journal IS NOT NULL,bytes,disk,files FROM meta JOIN nodes ON nodes.id=5 LIMIT 1",
        [], |r| Ok(Summary {volume:r.get(0)?, scanned:r.get(1)?, skipped:r.get(2)?, journal:r.get(3)?, bytes:r.get(4)?, allocated:r.get(5)?, files:r.get(6)?})
    )?)
}

pub fn scan(
    volume: &str,
    fast: bool,
    force: bool,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
    session: Option<&mut Client>,
) -> Result<Summary> {
    check(cancel)?;
    let volume = storage::normalize(volume)?;
    ensure!(
        !fast || volume.len() == 2,
        "Fast scans require a drive root"
    );
    let path = if volume.len() == 2 {
        format!("{volume}\\")
    } else {
        volume.clone()
    };
    fs::create_dir_all(storage::location()?)?;
    // Serialize scan discovery as well as writes across CLI and desktop processes.
    // OS locks are released even after an abnormal exit; the empty marker is reusable.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(storage::file_for(&volume)?.with_extension("lock"))?;
    lock.try_lock()
        .context("Another scan of this location is already running")?;
    let mut db = storage::open(&volume, true)?;
    if fast {
        let mut owned;
        let reader = if let Some(client) = session {
            client
        } else {
            owned = Client::start(&volume, cancel)?;
            &mut owned
        };
        scan_ntfs(&mut db, &volume, reader, force, cancel, progress)?;
    } else {
        progress("Scanning folders", 0);
        writer::replace(&mut db, &volume, None, cancel, |emit| {
            let mut count = 0;
            let skipped = folder::scan(Path::new(&path), cancel, &mut |entry| {
                emit(entry)?;
                count += 1;
                if count % 16_384 == 0 {
                    progress("Scanning folders", count);
                }
                Ok(())
            })?;
            progress("Building index", count);
            Ok(skipped)
        })?;
    }
    summary(&db)
}

fn delta(
    reader: &mut impl Reader,
    from: Cursor,
    cancel: &AtomicBool,
) -> Result<(Vec<Entry>, Vec<i64>, Cursor)> {
    check(cancel)?;
    let to = reader.capture()?;
    ensure!(
        to.serial == from.serial && to.journal_id == from.journal_id,
        "Volume or journal has changed"
    );
    ensure!(
        from.next_usn >= 0
            && to.next_usn >= from.next_usn
            && to.next_usn - from.next_usn <= MAX_SPAN,
        "Journal interval requires a rebuild"
    );
    let ids = reader.changed(from, to, cancel)?;
    ensure!(ids.len() <= MAX_CHANGES, "Too many changed files");
    check(cancel)?;
    let entries = if ids.is_empty() {
        vec![]
    } else {
        reader.read_many(&ids, cancel)?
    };
    check(cancel)?;
    // Only a complete, successful read can establish that a record is now absent.
    let mut missing: BTreeSet<_> = ids.into_iter().collect();
    for entry in &entries {
        ensure!(
            missing.remove(&entry.id),
            "Reader returned an unexpected ID"
        );
    }
    ensure!(
        !missing.contains(&orbit_core::ROOT),
        "Reader could not confirm the volume root"
    );
    Ok((entries, missing.into_iter().collect(), to))
}

fn scan_ntfs(
    db: &mut Connection,
    volume: &str,
    reader: &mut impl Reader,
    force: bool,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let initialized: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='meta' AND type='table')",
        [],
        |row| row.get(0),
    )?;
    if !force
        && initialized
        && let Some(from) = writer::checkpoint(db)?
    {
        progress("Reading change journal", 0);
        match delta(reader, from, cancel) {
            Ok((entries, deleted, to)) => {
                check(cancel)?;
                progress("Updating index", (entries.len() + deleted.len()) as u64);
                if writer::update(db, &entries, &deleted, to, cancel).is_ok() {
                    return Ok(());
                }
                check(cancel)?;
                progress("Rechecking directory tree", 0);
            }
            Err(_) => {
                check(cancel)?;
                progress("Journal unavailable or reset. Rebuilding", 0);
            }
        }
    }
    check(cancel)?;
    let start = reader.capture().context(
        "A readable USN journal is required for safe fast scans. Use a standard scan instead.",
    )?;
    ensure!(start.next_usn >= 0, "Invalid journal cursor");
    let reader = RefCell::new(reader);
    progress("Reading NTFS metadata", 0);
    // The second closure executes after the first within the same transaction.
    // A wrapped journal, cancellation, or partial read rolls back the full generation.
    writer::reconcile(
        db,
        volume,
        start,
        cancel,
        |emit| {
            let mut count = 0;
            reader.borrow_mut().read(cancel, &mut |entry| {
                emit(entry)?;
                count += 1;
                if count % 16_384 == 0 {
                    progress("Reading NTFS metadata", count);
                }
                Ok(())
            })?;
            if count == 0 {
                bail!("The metadata reader returned no files");
            }
            progress("Reconciling changes", count);
            Ok(0)
        },
        || delta(*reader.borrow_mut(), start, cancel),
    )
}
