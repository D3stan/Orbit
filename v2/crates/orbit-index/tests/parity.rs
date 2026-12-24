use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use orbit_core::{Cursor, Entry, ROOT, Search};
use orbit_index::{catalog, writer};
use rusqlite::Connection;

const VOLUME: &str = "Z:";
const OLD: i64 = 1_600_000_000;
const RECENT: i64 = 1_750_000_000;
const LARGE: i64 = 5_000_000_000;
const MIB: i64 = 1 << 20;

fn cursor(next_usn: i64) -> Cursor {
    Cursor {
        journal_id: u64::MAX - 1,
        next_usn,
        serial: u64::MAX - 2,
    }
}

fn file(id: i64, parent_id: i64, name: &str, size: i64, allocated: i64) -> Entry {
    Entry {
        id,
        parent_id,
        name: name.into(),
        is_directory: false,
        size,
        allocated,
        modified_utc: OLD,
        reparse: false,
    }
}

fn folder(id: i64, parent: i64, name: &str) -> Entry {
    Entry {
        is_directory: true,
        ..file(id, parent, name, 0, 0)
    }
}

fn root() -> Entry {
    folder(ROOT, 0, ".")
}

fn seed() -> Vec<Entry> {
    vec![
        root(),
        folder(10, ROOT, "A"),
        folder(11, ROOT, "B"),
        folder(12, 10, "nested"),
        file(20, 12, "payload.bin", LARGE, 4096),
        file(21, 10, "remove.me", 17, 1024),
    ]
}

fn replace(db: &mut Connection, entries: &[Entry], checkpoint: Cursor) -> Result<()> {
    writer::replace(
        db,
        VOLUME,
        Some(checkpoint),
        &AtomicBool::new(false),
        |emit| {
            for entry in entries {
                emit(entry.clone())?;
            }
            Ok(0)
        },
    )
}

fn indexed(entries: &[Entry], checkpoint: Cursor) -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    replace(&mut db, entries, checkpoint)?;
    Ok(db)
}

fn totals(db: &Connection, id: i64) -> Result<(i64, i64, i64)> {
    let item = catalog::get(db, id)?;
    Ok((item.bytes, item.allocated, item.files))
}

fn snapshot(db: &Connection) -> Result<Vec<(i64, String, i64)>> {
    let mut statement = db.prepare(
        "SELECT id, path, bytes FROM history WHERE day = (SELECT max(day) FROM history) ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// These small fixtures fit in one search page. Include the root separately, and
// compare saved folder paths too: an unchanged descendant can move with its parent.
fn assert_matches_rebuild(db: &Connection, entries: &[Entry], checkpoint: Cursor) -> Result<()> {
    let clean = indexed(entries, checkpoint)?;
    assert_eq!(writer::checkpoint(db)?, Some(checkpoint));
    assert_eq!(catalog::get(db, ROOT)?, catalog::get(&clean, ROOT)?);
    let all = Search::default();
    let items = catalog::search(db, &all)?;
    assert_eq!(items.len(), entries.len() - 1);
    assert_eq!(items, catalog::search(&clean, &all)?);
    assert_eq!(snapshot(db)?, snapshot(&clean)?);
    Ok(())
}

#[test]
fn incremental_changes_match_clean_replacements() -> Result<()> {
    let mut entries = seed();
    let mut db = indexed(&entries, cursor(100))?;
    assert_eq!(totals(&db, ROOT)?, (LARGE + 17, 5120, 2));
    assert_eq!(writer::checkpoint(&db)?, Some(cursor(100)));

    let mut apply = |db: &mut Connection, usn, changed: &[Entry], deleted: &[i64]| -> Result<()> {
        writer::update(db, changed, deleted, cursor(usn), &AtomicBool::new(false))?;
        entries.retain(|e| !deleted.contains(&e.id) && !changed.iter().any(|new| new.id == e.id));
        entries.extend_from_slice(changed);
        assert_matches_rebuild(db, &entries, cursor(usn))
    };

    apply(&mut db, 200, &[folder(12, 11, "moved")], &[])?;
    assert_eq!(totals(&db, 10)?, (17, 1024, 1));
    assert_eq!(totals(&db, 11)?, (LARGE, 4096, 1));
    assert_eq!(catalog::get(&db, 20)?.path, r"Z:\B\moved\payload.bin");
    let tree = catalog::tree(&db, 11, 2, 10)?;
    assert_eq!(tree, [catalog::get(&db, 12)?, catalog::get(&db, 20)?]);

    apply(&mut db, 250, &[folder(11, ROOT, "renamed parent")], &[])?;
    assert_eq!(
        catalog::get(&db, 20)?.path,
        r"Z:\renamed parent\moved\payload.bin"
    );

    let renamed = Entry {
        modified_utc: RECENT,
        ..file(20, 12, "renamed.bin", 80, 128)
    };
    apply(
        &mut db,
        300,
        &[renamed, file(22, 10, "added.bin", 30, 64)],
        &[21],
    )?;
    assert_eq!(
        catalog::get(&db, 20)?.path,
        r"Z:\renamed parent\moved\renamed.bin"
    );
    assert_eq!(catalog::get(&db, ROOT)?.modified_utc, RECENT);
    assert_eq!(totals(&db, ROOT)?, (110, 192, 2));
    assert!(catalog::get(&db, 21).is_err());

    // The surviving file leaves its deleted directory in the same batch.
    apply(&mut db, 400, &[file(20, 10, "saved.bin", MIB, 4096)], &[12])?;
    assert_eq!(totals(&db, 11)?, (0, 0, 0));
    assert_eq!(catalog::get(&db, 20)?.path, r"Z:\A\saved.bin");
    assert_eq!(catalog::get(&db, ROOT)?.modified_utc, OLD);

    apply(&mut db, 500, &[], &[20, 22, 10])?;
    assert_eq!(totals(&db, ROOT)?, (0, 0, 0));
    Ok(())
}

#[test]
fn cancelled_writes_preserve_the_previous_index_and_checkpoint() -> Result<()> {
    let original = seed();
    let mut db = indexed(&original, cursor(100))?;
    let cancel = AtomicBool::new(false);
    let result = writer::replace(&mut db, VOLUME, None, &cancel, |emit| {
        emit(root())?;
        emit(folder(99, ROOT, "partial"))?;
        cancel.store(true, Ordering::SeqCst);
        Ok(0)
    });
    assert!(cancel.load(Ordering::SeqCst));
    assert!(result.is_err());
    assert_matches_rebuild(&db, &original, cursor(100))?;

    let changed = [folder(10, ROOT, "changed")];
    assert!(writer::update(&mut db, &changed, &[20], cursor(200), &cancel).is_err());
    assert_matches_rebuild(&db, &original, cursor(100))
}

#[test]
fn cycles_and_missing_ancestors_cannot_replace_a_valid_journal_index() -> Result<()> {
    let original = seed();
    let mut db = indexed(&original, cursor(100))?;
    // Directory 12 is already a child of 10.
    for parent in [12, 10, 404] {
        let invalid = folder(10, parent, "bad");
        let mut replacement = original.clone();
        *replacement.iter_mut().find(|e| e.id == 10).unwrap() = invalid.clone();
        assert!(
            replace(&mut db, &replacement, cursor(200)).is_err(),
            "parent {parent}"
        );
        assert_matches_rebuild(&db, &original, cursor(100))?;
        let result = writer::update(
            &mut db,
            &[invalid],
            &[],
            cursor(200),
            &AtomicBool::new(false),
        );
        assert!(result.is_err(), "parent {parent}");
        assert_matches_rebuild(&db, &original, cursor(100))?;
    }
    Ok(())
}
