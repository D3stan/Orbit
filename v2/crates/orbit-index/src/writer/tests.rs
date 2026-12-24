use super::*;
use anyhow::bail;

const CURSOR: Cursor = Cursor {
    journal_id: u64::MAX,
    next_usn: 42,
    serial: u64::MAX - 1,
};
const MIB: i64 = 1 << 20;
static RUN: AtomicBool = AtomicBool::new(false);

fn file(id: i64, parent_id: i64, size: i64) -> Entry {
    Entry {
        id,
        parent_id,
        name: format!("file-{id}"),
        is_directory: false,
        size,
        allocated: 4096,
        modified_utc: 123,
        reparse: false,
    }
}

fn dir(id: i64, parent_id: i64, name: &str) -> Entry {
    Entry {
        name: name.into(),
        is_directory: true,
        modified_utc: -10,
        allocated: 0,
        ..file(id, parent_id, 0)
    }
}

fn seed() -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    replace(&mut db, "Z:", Some(CURSOR), &RUN, |emit| {
        emit(file(20, 12, MIB))?;
        emit(dir(12, 10, "nested"))?;
        emit(dir(10, ROOT, "A"))?;
        emit(dir(11, ROOT, "B"))?;
        emit(file(0, ROOT, 9))?;
        emit(dir(ROOT, 0, "."))?;
        Ok(2)
    })?;
    Ok(db)
}

fn totals(db: &Connection, id: i64) -> Result<(i64, i64, i64, i64)> {
    Ok(db.query_row(
        "SELECT bytes,disk,latest,files FROM nodes WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?)
}

fn path(db: &Connection, id: i64) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT path FROM history WHERE id=?1 ORDER BY day DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

#[test]
fn streams_unsorted_entries_and_stores_full_width_checkpoint() -> Result<()> {
    let db = seed()?;
    assert_eq!(checkpoint(&db)?, Some(CURSOR));
    assert_eq!(version(&db)?, SCHEMA_VERSION);
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    assert_eq!(totals(&db, 10)?, (MIB, 4096, 123, 1));
    assert_eq!(totals(&db, 11)?, (0, 0, -10, 0));
    assert_eq!(path(&db, ROOT)?.as_deref(), Some(r"Z:\"));
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\A\nested"));
    assert_eq!(path(&db, 11)?, None);
    assert_eq!(
        db.query_row("SELECT skipped FROM meta", [], |r| r.get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn producer_errors_and_cancellation_preserve_previous_commit() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    assert_eq!(checkpoint(&db)?, None);
    assert!(
        replace(&mut db, "Z:", Some(CURSOR), &RUN, |emit| {
            emit(dir(ROOT, 0, "."))?;
            bail!("lost reader")
        })
        .is_err()
    );
    assert_eq!(version(&db)?, 0);
    assert_eq!(checkpoint(&db)?, None);

    let mut db = seed()?;
    let cancel = AtomicBool::new(false);
    let result = replace(&mut db, "Z:", None, &cancel, |emit| {
        emit(dir(ROOT, 0, "."))?;
        cancel.store(true, Ordering::Relaxed);
        Ok(0)
    });
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(checkpoint(&db)?, Some(CURSOR));
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\A\nested"));
    Ok(())
}

#[test]
fn rejects_malformed_streams_and_unknown_schema() -> Result<()> {
    let mut db = seed()?;
    for entries in [
        vec![],
        vec![file(7, ROOT, 4)],
        vec![file(ROOT, 0, 0)],
        vec![dir(ROOT, 0, "."), dir(0, ROOT, "bad")],
        vec![dir(ROOT, 0, "."), file(7, ROOT, -1)],
        vec![dir(ROOT, 0, "."), file(8, 404, 1)],
        vec![dir(ROOT, 0, "."), dir(8, 9, "a"), dir(9, 8, "b")],
        vec![
            dir(ROOT, 0, "."),
            file(8, ROOT, 4),
            dir(9, 8, "child of file"),
        ],
        vec![dir(ROOT, 0, "."), file(7, ROOT, i64::MAX), file(8, ROOT, 1)],
        vec![dir(ROOT, 0, "."), file(7, ROOT, 1), file(7, ROOT, 2)],
    ] {
        assert!(
            replace(&mut db, "Z:", Some(CURSOR), &RUN, |emit| {
                for entry in entries {
                    emit(entry)?;
                }
                Ok(0)
            })
            .is_err()
        );
        assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    }
    db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)?;
    assert!(replace(&mut db, "Z:", None, &RUN, |_| panic!("should not run")).is_err());
    assert!(checkpoint(&db).is_err());
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    Ok(())
}
