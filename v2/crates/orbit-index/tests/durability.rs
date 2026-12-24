use std::{
    env,
    path::Path,
    process::{self, Command},
    sync::atomic::AtomicBool,
};

use anyhow::Result;
use orbit_core::{Cursor, Entry, Item, ROOT, Search, Summary};
use orbit_index::{catalog, writer};
use rusqlite::{Connection, ErrorCode, OpenFlags};

const VOLUME: &str = "Z:";
const OLD: Cursor = Cursor {
    journal_id: 11,
    next_usn: 100,
    serial: 22,
};
const NEW: Cursor = Cursor {
    next_usn: 200,
    ..OLD
};
const DEPTH: i64 = 64;
const MIB: i64 = 1 << 20;

#[derive(Debug, PartialEq)]
struct Snapshot {
    summary: Summary,
    root: Item,
    items: Vec<Item>,
    history: Vec<(i64, i64, String, i64)>,
    checkpoint: Option<Cursor>,
}

fn snapshot(db: &Connection) -> Result<Snapshot> {
    let mut history = db.prepare("SELECT day,id,path,bytes FROM history ORDER BY day,id")?;
    let rows = history.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    Ok(Snapshot {
        history: rows.collect::<rusqlite::Result<_>>()?,
        summary: catalog::summary(db)?,
        root: catalog::get(db, ROOT)?,
        items: catalog::search(db, &Search::default())?,
        checkpoint: writer::checkpoint(db)?,
    })
}

fn reader(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

// Synthetic entries only. The nested names occupy little space in nodes, but
// history stores every full path, so snapshotting needs many more pages.
fn publish(
    db: &mut Connection,
    depth: i64,
    cursor: Cursor,
    after_indexing: impl FnOnce() -> Result<()>,
) -> Result<()> {
    writer::reconcile(
        db,
        VOLUME,
        cursor,
        &AtomicBool::new(false),
        |emit| {
            let root = Entry {
                id: ROOT,
                parent_id: 0,
                name: ".".into(),
                is_directory: true,
                size: 0,
                allocated: 0,
                modified_utc: 1_700_000_000,
                reparse: false,
            };
            emit(root.clone())?;
            for level in 1..=depth {
                emit(Entry {
                    id: ROOT + level,
                    parent_id: ROOT + level - 1,
                    name: format!("{level:0160}"),
                    ..root.clone()
                })?;
            }
            emit(Entry {
                id: ROOT + depth + 1,
                parent_id: ROOT + depth,
                name: "payload.bin".into(),
                is_directory: false,
                size: depth * MIB,
                allocated: depth * MIB,
                ..root
            })?;
            Ok(0)
        },
        || {
            after_indexing()?;
            Ok((vec![], vec![], cursor))
        },
    )
}

fn seed(path: &Path) -> Result<Snapshot> {
    let mut db = Connection::open(path)?;
    db.execute_batch("PRAGMA page_size=4096; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    publish(&mut db, 1, OLD, || Ok(()))?;
    // Keep a distinct baseline even if the retry happens on the same UTC day.
    assert_eq!(db.execute("UPDATE history SET day=day-1", [])?, 2);
    let old = snapshot(&db)?;
    assert_eq!(old.checkpoint, Some(OLD));
    assert_eq!(old.items.len(), 2);
    assert_eq!(old.root.bytes, MIB);
    Ok(old)
}

fn verify_recovery(path: &Path, old: &Snapshot) -> Result<()> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let read = reader(path)?;
    let integrity: String = read.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    assert_eq!(integrity, "ok");
    assert_eq!(&snapshot(&read)?, old);
    publish(&mut db, DEPTH, NEW, || {
        assert_eq!(&snapshot(&read)?, old);
        Ok(())
    })?;
    let new = snapshot(&read)?;
    assert_eq!(new.checkpoint, Some(NEW));
    assert_eq!(new.root.bytes, DEPTH * MIB);
    assert_eq!(new.items.len(), DEPTH as usize + 1);
    assert_eq!(new.items.last().unwrap().name, "payload.bin");
    assert!(new.history.starts_with(&old.history));
    assert_eq!(new.history.len(), old.history.len() + DEPTH as usize + 1);
    assert_eq!(new.history.last().unwrap().3, DEPTH * MIB);
    Ok(())
}

#[test]
fn sqlite_full_rolls_back_publication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("index.sqlite");
    let old = seed(&path)?;
    {
        let mut db = Connection::open(&path)?;
        let read = reader(&path)?;
        // Cap only this connection, allowing space for the tree and indexes
        // but not all the history paths. The input is fixed even without a cap.
        let pages: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let cap = pages + 24;
        let limit: i64 = db.query_row(&format!("PRAGMA max_page_count={cap}"), [], |r| r.get(0))?;
        assert_eq!(limit, cap);
        let mut indexed = false;
        let error = publish(&mut db, DEPTH, NEW, || {
            indexed = true;
            assert_eq!(snapshot(&read)?, old);
            Ok(())
        })
        .unwrap_err();
        assert!(indexed, "failed before publication: {error:#}");
        assert_eq!(
            error
                .downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code()),
            Some(ErrorCode::DiskFull),
            "{error:#}"
        );
        assert!(db.is_autocommit());
        assert_eq!(snapshot(&read)?, old);
    }
    verify_recovery(&path, &old)
}

#[test]
fn interrupted_wal_writer_preserves_last_commit() -> Result<()> {
    const CHILD: &str = "ORBIT_DURABILITY_WAL_CHILD_DIR";
    const INTERRUPTED: i32 = 73;
    if let Some(dir) = env::var_os(CHILD) {
        let cwd = env::current_dir()?;
        assert_eq!(cwd, Path::new(&dir));
        let path = cwd.join("index.sqlite");
        let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        assert_eq!(mode, "wal");
        // Start with an empty WAL, then force dirty pages out of SQLite's
        // cache while the replacement transaction is still in progress.
        db.execute_batch(
            "PRAGMA synchronous=NORMAL; PRAGMA wal_checkpoint(TRUNCATE);
             PRAGMA cache_size=2; PRAGMA cache_spill=ON;",
        )?;
        let wal = cwd.join("index.sqlite-wal");
        assert_eq!(wal.metadata()?.len(), 0);
        let read = reader(&path)?;
        let old = snapshot(&read)?;
        return publish(&mut db, DEPTH, NEW, || {
            // WAL header + frame header + one complete database page.
            assert!(wal.metadata()?.len() >= 32 + 24 + 4096, "no WAL frame");
            assert_eq!(snapshot(&read)?, old);
            // Bypass transaction and connection destructors, including rollback.
            process::exit(INTERRUPTED);
        });
    }

    // Only the child holds database handles at exit. The parent owns cleanup
    // and reopens the abandoned WAL after Windows releases the child's locks.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("index.sqlite");
    let old = seed(&path)?;
    let child = Command::new(env::current_exe()?)
        .args([
            "--exact",
            "interrupted_wal_writer_preserves_last_commit",
            "--nocapture",
        ])
        .current_dir(dir.path())
        .env(CHILD, dir.path())
        .output()?;
    assert_eq!(child.status.code(), Some(INTERRUPTED), "{child:?}");
    verify_recovery(&path, &old)
}
