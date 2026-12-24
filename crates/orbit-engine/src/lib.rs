//! The unprivileged scan coordinator. One independent producer and one transactional
//! SQLite writer per root. The elevated worker never receives a database path.
use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Cursor, JournalSlot, NtfsEntry, Summary, folder};
use orbit_index::{catalog, storage, writer};
use orbit_reader::{Client, JournalChurn, JournalUnavailable, TreeChanged, require_unprivileged};
use rusqlite::Connection;
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

mod replay;

#[cfg(test)]
mod reuse_tests;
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
    fn changed(
        &mut self,
        from: Cursor,
        to: Cursor,
        cancel: &AtomicBool,
    ) -> Result<Vec<JournalSlot>>;
    fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<NtfsEntry>>;
    fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()>;
}

impl Reader for Client {
    fn capture(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        self.capture_cancellable(cancel)
    }
    fn changed(
        &mut self,
        from: Cursor,
        to: Cursor,
        cancel: &AtomicBool,
    ) -> Result<Vec<JournalSlot>> {
        Client::changed(self, from, to, cancel)
    }
    fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<NtfsEntry>> {
        Client::read_many(self, ids, cancel)
    }
    fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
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
    scan_if_current(volume, fast, force, None, cancel, progress, session)
}

/// An approved rescan request must still match after any UAC delay and
/// acquisition of the cross-process writer lock.
pub fn scan_if_current(
    volume: &str,
    fast: bool,
    force: bool,
    expected_scan: Option<i64>,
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
    if let Some(expected) = expected_scan {
        let saved = catalog::summary(&db).context("The requested scan is unavailable.")?;
        ensure!(
            !saved.estimated
                && saved.volume == volume
                && saved.journal == fast
                && expected > 0
                && saved.scanned == expected,
            "The saved scan changed. Ask for a new rescan request."
        );
    }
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
struct Rebuild(String);

impl std::fmt::Display for Rebuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Rebuild {}

fn journal_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<JournalUnavailable>() || error.is::<JournalChurn>() {
        let reason = error.to_string();
        error.context(Rebuild(reason))
    } else {
        error
    }
}

fn scan_ntfs(
    db: &mut Connection,
    volume: &str,
    reader: &mut impl Reader,
    force: bool,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
) -> Result<()> {
    if !force && let Some(from) = writer::ntfs_checkpoint(db)? {
        progress("Reading change journal", 0);
        check(cancel)?;
        let mut latest = from;
        let changes = replay::collect(
            reader,
            &writer::Prior::saved(db)?,
            from,
            &mut latest,
            cancel,
            progress,
        );
        match changes {
            Ok(replay::Delta {
                changed,
                deleted,
                end,
            }) => {
                check(cancel)?;
                progress("Updating index", (changed.len() + deleted.len()) as u64);
                check(cancel)?;
                match writer::update_ntfs(db, &changed, &deleted, end, cancel) {
                    Ok(()) => return Ok(()),
                    Err(error) if error.is::<rusqlite::Error>() => return Err(error),
                    Err(_) => check(cancel)?,
                }
                progress("Rechecking directory tree", 0);
            }
            Err(error) if error.is::<Rebuild>() || error.is::<TreeChanged>() => {
                check(cancel)?;
                progress(&format!("{error} Rebuilding the index"), 0);
            }
            Err(error) => return Err(error),
        }
    }
    match baseline(db, volume, reader, cancel, progress, false) {
        Err(e) if e.is::<Rebuild>() || e.is::<TreeChanged>() => {
            check(cancel)?;
            progress(&format!("{e} Retrying once"), 0);
            baseline(db, volume, reader, cancel, progress, true)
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
    final_attempt: bool,
) -> Result<()> {
    check(cancel)?;
    let start = reader.capture(cancel).map_err(|error| {
        if error.is::<JournalUnavailable>() {
            let reason = error.to_string();
            error.context(format!("Fast scan needs a readable USN journal. {reason} You can use Standard scan instead."))
        } else {
            error
        }
    })?;
    ensure!(start.next_usn >= 0, "Invalid journal cursor");
    progress("Reading NTFS metadata", 0);
    // The writer invokes these closures sequentially in one transaction.
    let reader = RefCell::new(reader);
    let progress = RefCell::new(progress);
    writer::reconcile_ntfs(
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
                    progress.borrow_mut()("Reading NTFS metadata", count);
                }
                Ok(())
            })?;
            if count == 0 {
                bail!("The metadata reader returned no files");
            }
            progress.borrow_mut()("Reconciling changes", count);
            Ok(0)
        },
        |prior| {
            let mut session = reader.borrow_mut();
            check(cancel)?;
            let mut latest = start;
            let changes = replay::collect(
                *session,
                prior,
                start,
                &mut latest,
                cancel,
                *progress.borrow_mut(),
            );
            match changes {
                Ok(replay::Delta {
                    changed,
                    deleted,
                    end,
                }) => {
                    progress.borrow_mut()("Building index", 0);
                    Ok(writer::NtfsReplay::Complete {
                        changed,
                        deleted,
                        end,
                    })
                }
                Err(error) if final_attempt && error.is::<JournalChurn>() => {
                    // No delta has touched the staged tree. Verify the session
                    // is still live on this same volume and journal before
                    // asking the writer for a first-scan-only local estimate.
                    check(cancel)?;
                    let current = session.capture(cancel)?;
                    ensure!(
                        current.serial == start.serial
                            && current.journal_id == start.journal_id
                            && current.next_usn >= latest.next_usn,
                        "The volume or journal changed. No estimate was saved."
                    );
                    progress.borrow_mut()(&format!("{error} Checking the file table"), 0);
                    Ok(writer::NtfsReplay::Busy)
                }
                Err(error) => Err(error),
            }
        },
    )
}
