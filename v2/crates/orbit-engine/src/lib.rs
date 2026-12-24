//! The unprivileged scan coordinator. One independent producer and one transactional
//! SQLite writer per root. The elevated worker never receives a database path.
use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Cursor, Entry, Summary, folder};
use orbit_index::{catalog, storage, writer};
use orbit_reader::{Client, JournalUnavailable, require_unprivileged};
use rusqlite::Connection;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs::{File, OpenOptions},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(test)]
mod tests;

const MAX_CHANGES: usize = 100_000;
const MAX_SPAN: i64 = 256 * 1024 * 1024;
type Progress<'a> = dyn FnMut(&str, u64) + 'a;

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "Scan cancelled");
    Ok(())
}

trait Reader {
    fn capture(&mut self, cancel: &AtomicBool) -> Result<Cursor>;
    fn changed(&mut self, from: Cursor, to: Cursor, cancel: &AtomicBool) -> Result<Vec<i64>>;
    fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<Entry>>;
    fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(Entry) -> Result<()>,
    ) -> Result<()>;
}

impl Reader for Client {
    fn capture(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        self.capture_cancellable(cancel)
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

fn validate_session(volume: &str, approved: Option<&str>) -> Result<()> {
    ensure!(volume.len() == 2, "Fast scans require a drive root");
    ensure!(
        approved == Some(volume),
        "Approve a reader session for this drive before starting a fast scan"
    );
    Ok(())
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
    // Standard indexes can be shared without elevated-index consent. Refuse
    // inherited administrator privileges before any lock or index is created.
    require_unprivileged()?;
    let volume = storage::normalize(volume)?;
    if fast {
        validate_session(&volume, session.as_deref().map(Client::drive))?;
    }
    let path = if volume.len() == 2 {
        format!("{volume}\\")
    } else {
        volume.clone()
    };
    let (_lock, mut db) = open_for_scan(&volume, fast)?;
    check(cancel)?;
    if fast {
        let reader = session.context("Missing approved reader session")?;
        scan_ntfs(&mut db, &volume, reader, force, cancel, progress)?;
    } else {
        progress("Scanning folders", 0);
        writer::replace_standard(&mut db, &volume, cancel, |emit| {
            let mut count = 0;
            let scan = folder::scan_with_serial(Path::new(&path), cancel, &mut |entry| {
                emit(entry)?;
                count += 1;
                if count % 16_384 == 0 {
                    progress("Scanning folders", count);
                }
                Ok(())
            })?;
            progress("Building index", count);
            Ok(scan)
        })?;
    }
    catalog::summary(&db)
}

fn open_for_scan(volume: &str, fast: bool) -> Result<(File, Connection)> {
    if fast {
        storage::prepare_private_index(volume)?;
    } else {
        storage::prepare_standard_index()?;
    }
    // Serialize scan discovery as well as writes across CLI and desktop processes.
    // OS locks are released even after an abnormal exit; the empty marker is reusable.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(storage::file_for(volume)?.with_extension("lock"))?;
    lock.try_lock()
        .context("Another scan of this location is already running")?;
    let db = if fast {
        storage::open_private(volume)?
    } else {
        storage::open(volume, true)?
    };
    Ok((lock, db))
}

// An expired journal can be recovered with one new baseline. A failed file
// read must instead bubble up so that no partial result can become a deletion.
#[derive(Debug)]
struct Rebuild;

impl std::fmt::Display for Rebuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The journal changed during the scan. Retry when disk activity slows.")
    }
}
impl std::error::Error for Rebuild {}

fn journal_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<JournalUnavailable>() {
        error.context(Rebuild)
    } else {
        error
    }
}

fn delta(
    reader: &mut impl Reader,
    from: Cursor,
    cancel: &AtomicBool,
) -> Result<(Vec<Entry>, Vec<i64>, Cursor)> {
    check(cancel)?;
    let to = reader.capture(cancel).map_err(journal_error)?;
    ensure!(
        to.serial == from.serial && to.journal_id == from.journal_id,
        Rebuild
    );
    ensure!(
        from.next_usn >= 0
            && to.next_usn >= from.next_usn
            && to.next_usn - from.next_usn <= MAX_SPAN,
        Rebuild
    );
    let ids = reader.changed(from, to, cancel).map_err(journal_error)?;
    ensure!(ids.len() <= MAX_CHANGES, Rebuild);
    ensure!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "Reader returned unordered or duplicate journal slots"
    );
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
    if !force && let Some(from) = writer::checkpoint(db)? {
        progress("Reading change journal", 0);
        match delta(reader, from, cancel) {
            Ok((entries, deleted, to)) => {
                check(cancel)?;
                progress("Updating index", (entries.len() + deleted.len()) as u64);
                check(cancel)?;
                match writer::update(db, &entries, &deleted, to, cancel) {
                    Ok(()) => return Ok(()),
                    Err(error) if error.is::<rusqlite::Error>() => return Err(error),
                    Err(_) => check(cancel)?,
                }
                progress("Rechecking directory tree", 0);
            }
            Err(error) if error.is::<Rebuild>() => {
                check(cancel)?;
                progress("Journal unavailable or reset. Rebuilding", 0);
            }
            Err(error) => return Err(error),
        }
    }
    match baseline(db, volume, reader, cancel, progress) {
        Err(e) if e.is::<Rebuild>() => {
            check(cancel)?;
            progress("Journal changed during scan. Retrying once", 0);
            baseline(db, volume, reader, cancel, progress)
        }
        result => result,
    }
}

fn baseline(
    db: &mut Connection,
    volume: &str,
    reader: &mut impl Reader,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
) -> Result<()> {
    check(cancel)?;
    let start = reader.capture(cancel).map_err(|error| {
        if error.is::<JournalUnavailable>() {
            error.context("A readable USN journal is required for safe fast scans. Use a standard scan instead.")
        } else {
            error
        }
    })?;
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
