use super::*;
use anyhow::bail;

mod ntfs;

const CURSOR: Cursor = Cursor {
    journal_id: u64::MAX,
    next_usn: 42,
    serial: u64::MAX - 1,
};
const MIB: i64 = 1 << 20;
const NEXT: Cursor = Cursor {
    next_usn: 100,
    ..CURSOR
};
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
fn full_batches_and_a_short_tail_preserve_file_and_directory_fields() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    let count = 2 * BATCH_ROWS as i64;
    replace(&mut db, "Z:", Some(CURSOR), &RUN, |emit| {
        for i in 0..count {
            emit(Entry {
                modified_utc: i,
                reparse: i % 2 == 0,
                ..file(100 + i, 10, i)
            })?;
        }
        emit(Entry {
            size: 1 << 40,
            allocated: 17,
            ..dir(10, ROOT, "nested")
        })?;
        emit(dir(ROOT, ROOT, "."))?;
        Ok(0)
    })?;
    let expected = (
        (1 << 40) + count * (count - 1) / 2,
        17 + 4096 * count,
        count - 1,
        count,
    );
    assert_eq!(totals(&db, ROOT)?, expected);
    assert_eq!(totals(&db, 10)?, expected);
    let mut files = db.prepare(
        "SELECT id,name,reparse,bytes,disk,latest,files FROM nodes WHERE dir=0 ORDER BY id",
    )?;
    let mut rows = files.query([])?;
    for i in 0..count {
        let row = rows.next()?.unwrap();
        assert_eq!(row.get::<_, i64>(0)?, 100 + i);
        assert_eq!(row.get::<_, String>(1)?, format!("file-{}", 100 + i));
        assert_eq!(row.get::<_, bool>(2)?, i % 2 == 0);
        assert_eq!(row.get::<_, i64>(3)?, i);
        assert_eq!(row.get::<_, i64>(4)?, 4096);
        assert_eq!(row.get::<_, i64>(5)?, i);
        assert_eq!(row.get::<_, i64>(6)?, 1);
    }
    assert!(rows.next()?.is_none());
    Ok(())
}

#[test]
fn duplicate_in_full_or_partial_batch_rolls_back_even_if_producer_ignores_errors() -> Result<()> {
    let mut db = seed()?;
    for count in [BATCH_ROWS, BATCH_ROWS + 1, 2 * BATCH_ROWS] {
        let result = replace(&mut db, "Z:", Some(NEXT), &RUN, |emit| {
            emit(dir(ROOT, 0, "."))?;
            for i in 2..count {
                emit(file(100 + i as i64, ROOT, 1))?;
            }
            let _ = emit(dir(ROOT, 0, "duplicate"));
            Ok(0)
        });
        assert!(result.is_err());
        assert_eq!(checkpoint(&db)?, Some(CURSOR));
        assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    }
    Ok(())
}

#[test]
fn large_index_build_restores_connection_settings_even_after_failure() -> Result<()> {
    let mut db = seed()?;
    db.execute_batch("PRAGMA cache_size=-98304; PRAGMA threads=1;")?;
    let settings = |db: &Connection| -> rusqlite::Result<(i64, i64)> {
        Ok((
            db.pragma_query_value(None, "cache_size", |r| r.get(0))?,
            db.pragma_query_value(None, "threads", |r| r.get(0))?,
        ))
    };
    let before = settings(&db)?;
    let cancel = AtomicBool::new(false);
    let result = write(&mut db, &cancel, |tx| {
        load(tx, &cancel, |emit| {
            emit(dir(ROOT, 0, "."))?;
            for i in 0..5000 {
                emit(file(100 + i, ROOT, i))?;
            }
            Ok((0, ()))
        })?;
        cancel.store(true, Ordering::Relaxed);
        let error = build_large_indexes(tx, before.0).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<rusqlite::Error>()
                .unwrap()
                .sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted)
        );
        Ok(())
    });
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(settings(&db)?, before);
    assert_eq!(checkpoint(&db)?, Some(CURSOR));
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    db.execute_batch(REPLACE_NODES)?;
    build_large_indexes(&db, before.0)?;
    assert_eq!(settings(&db)?, before);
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

#[test]
fn updates_both_sides_of_moves_and_repaths_unchanged_descendants() -> Result<()> {
    let mut db = seed()?;
    update(&mut db, &[dir(10, 11, "renamed")], &[], NEXT, &RUN)?;
    assert_eq!(checkpoint(&db)?, Some(NEXT));
    assert_eq!(totals(&db, 11)?, (MIB, 4096, 123, 1));
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\B\renamed\nested"));
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));

    // Move a surviving child to a new parent (listed later), deleting its
    // former parent. The unchanged leaf still counts, and its old path goes.
    update(
        &mut db,
        &[dir(12, 13, "nested"), dir(13, ROOT, "destination")],
        &[10],
        NEXT,
        &RUN,
    )?;
    assert_eq!(totals(&db, 11)?, (0, 0, -10, 0));
    assert_eq!(totals(&db, 13)?, (MIB, 4096, 123, 1));
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\destination\nested"));
    assert_eq!(path(&db, 10)?, None);
    assert_eq!(path(&db, 11)?, None);

    // Shrinking a file can both drop folders below the threshold and reduce
    // the newest modification time on each ancestor.
    let small = Entry {
        modified_utc: -5,
        allocated: 7,
        ..file(20, 12, MIB - 1)
    };
    update(&mut db, &[small], &[0], NEXT, &RUN)?;
    assert_eq!(totals(&db, ROOT)?, (MIB - 1, 7, -5, 1));
    assert_eq!(path(&db, 13)?, None);
    assert_eq!(path(&db, 12)?, None);
    assert_eq!(path(&db, ROOT)?.as_deref(), Some(r"Z:\"));
    update(&mut db, &[], &[13, 20, 12], NEXT, &RUN)?;
    assert_eq!(totals(&db, ROOT)?, (0, 0, -10, 0));
    assert_eq!(
        db.query_row("SELECT skipped FROM meta", [], |r| r.get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[test]
fn invalid_updates_leave_old_tree_and_checkpoint_intact() -> Result<()> {
    let mut db = seed()?;
    for (changed, deleted) in [
        (vec![dir(12, 404, "orphan")], vec![]),
        (vec![dir(10, 12, "cycle")], vec![]),
        (vec![file(10, ROOT, 4)], vec![]),
        (vec![file(20, 0, 4)], vec![]),
        (vec![file(20, ROOT, i64::MAX)], vec![]),
        (
            vec![Entry {
                size: i64::MAX,
                ..dir(12, 10, "huge")
            }],
            vec![],
        ),
        (vec![], vec![10]),
        (vec![], vec![ROOT]),
    ] {
        assert!(update(&mut db, &changed, &deleted, NEXT, &RUN).is_err());
        assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
        assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\A\nested"));
        assert_eq!(checkpoint(&db)?, Some(CURSOR));
    }
    for bad in [
        Cursor { serial: 1, ..NEXT },
        Cursor {
            journal_id: 1,
            ..NEXT
        },
        Cursor {
            next_usn: 0,
            ..NEXT
        },
    ] {
        assert!(update(&mut db, &[], &[], bad, &RUN).is_err());
        assert_eq!(checkpoint(&db)?, Some(CURSOR));
    }
    Ok(())
}

#[test]
fn takes_daily_snapshots_expires_old_rows_and_resets_reassigned_drives() -> Result<()> {
    let mut db = seed()?;
    db.execute("UPDATE history SET day=day-1", [])?;
    db.execute(
        "INSERT INTO history SELECT day-34,id,path,bytes FROM history",
        [],
    )?;
    update(&mut db, &[], &[], CURSOR, &RUN)?;
    let days = |db: &Connection| {
        db.query_row(
            "SELECT count(DISTINCT day),max(day)-min(day) FROM history",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
    };
    assert_eq!(days(&db)?, (2, 1));
    let written = db.total_changes();
    update(&mut db, &[], &[], CURSOR, &RUN)?;
    assert_eq!(db.total_changes(), written);

    replace(
        &mut db,
        "Z:",
        Some(Cursor {
            serial: 1,
            ..CURSOR
        }),
        &RUN,
        |emit| {
            emit(dir(ROOT, 0, "."))?;
            Ok(0)
        },
    )?;
    assert_eq!(days(&db)?, (1, 0));
    assert_eq!(path(&db, 12)?, None);
    db.execute("UPDATE history SET day=day-1", [])?;
    replace(&mut db, "Z:", None, &RUN, |emit| {
        emit(dir(ROOT, 0, "."))?;
        Ok(0)
    })?;
    assert_eq!(days(&db)?, (1, 0));
    assert_eq!(checkpoint(&db)?, None);
    Ok(())
}

#[test]
fn standard_history_requires_the_same_root_serial_and_scan_type() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    let standard = |db: &mut Connection, volume: &str, serial| {
        replace_standard(db, volume, &RUN, |emit| {
            emit(dir(ROOT, 0, "."))?;
            Ok((7, serial))
        })
    };
    let days = |db: &Connection| {
        db.query_row("SELECT count(DISTINCT day) FROM history", [], |r| {
            r.get::<_, i64>(0)
        })
    };

    standard(&mut db, "Z:", u32::MAX)?;
    assert_eq!(checkpoint(&db)?, None);
    let summary = crate::catalog::summary(&db)?;
    assert!(!summary.journal);
    assert_eq!(summary.skipped, 7);
    assert_eq!(
        db.query_row(
            "SELECT serial FROM meta WHERE journal IS NULL AND usn IS NULL",
            [],
            |r| r.get::<_, String>(0),
        )?,
        "standard:4294967295"
    );

    db.execute("UPDATE history SET day=day-1", [])?;
    standard(&mut db, "Z:", u32::MAX)?;
    assert_eq!(days(&db)?, 2);
    standard(&mut db, "Z:", 1234)?;
    assert_eq!(days(&db)?, 1);
    db.execute("UPDATE history SET day=day-1", [])?;
    standard(&mut db, "Y:", 1234)?;
    assert_eq!(days(&db)?, 1);

    // A journal serial with matching digits and a legacy NULL serial must
    // both start fresh history when switching to or from a standard scan.
    let same_digits = Cursor {
        serial: 1234,
        ..CURSOR
    };
    for cursor in [Some(same_digits), None] {
        db.execute("UPDATE history SET day=day-1", [])?;
        replace(&mut db, "Y:", cursor, &RUN, |emit| {
            emit(dir(ROOT, 0, "."))?;
            Ok(0)
        })?;
        assert_eq!(days(&db)?, 1);
        assert_eq!(checkpoint(&db)?, cursor);
        db.execute("UPDATE history SET day=day-1", [])?;
        standard(&mut db, "Y:", 1234)?;
        assert_eq!(days(&db)?, 1);
        assert_eq!(checkpoint(&db)?, None);
        assert!(!crate::catalog::summary(&db)?.journal);
    }
    Ok(())
}

#[test]
fn cancelled_standard_scan_preserves_the_previous_index_and_identity() -> Result<()> {
    let mut db = seed()?;
    let cancel = AtomicBool::new(false);
    let result = replace_standard(&mut db, "Z:", &cancel, |emit| {
        emit(dir(ROOT, 0, "."))?;
        cancel.store(true, Ordering::Relaxed);
        Ok((0, 1234))
    });
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(checkpoint(&db)?, Some(CURSOR));
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\A\nested"));
    Ok(())
}

#[test]
fn replay_repairs_missing_parent_and_only_final_tree_is_visible() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("synthetic.sqlite");
    let mut db = Connection::open(&path)?;
    db.execute_batch("PRAGMA journal_mode=WAL;")?;
    replace(&mut db, "Z:", Some(CURSOR), &RUN, |emit| {
        emit(dir(ROOT, 0, "."))?;
        Ok(0)
    })?;
    let reader = Connection::open(&path)?;
    reconcile(
        &mut db,
        "Z:",
        CURSOR,
        &RUN,
        |emit| {
            emit(dir(ROOT, 0, "."))?;
            emit(dir(13, 404, "previously orphaned"))?;
            emit(file(14, 13, MIB))?;
            emit(file(15, 405, 8))?;
            Ok(3)
        },
        || {
            assert_eq!(checkpoint(&reader)?, Some(CURSOR));
            assert_eq!(totals(&reader, ROOT)?, (0, 0, -10, 0));
            Ok((vec![dir(404, ROOT, "found")], vec![15], NEXT))
        },
    )?;
    assert_eq!(totals(&reader, ROOT)?, (MIB, 4096, 123, 1));
    assert_eq!(checkpoint(&reader)?, Some(NEXT));
    assert_eq!(
        reader.query_row("SELECT skipped FROM meta", [], |r| r.get::<_, i64>(0))?,
        3
    );
    assert_eq!(
        reader.query_row("SELECT path FROM history WHERE id=13", [], |r| r
            .get::<_, String>(0))?,
        r"Z:\found\previously orphaned"
    );
    Ok(())
}

#[test]
fn busy_first_scan_requires_a_complete_tree_and_cannot_replace_a_saved_scan() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    let estimate = |db: &mut Connection, parent, skipped| {
        reconcile_live(
            db,
            "Z:",
            CURSOR,
            &RUN,
            |emit| {
                emit(dir(ROOT, 0, "."))?;
                emit(file(8, parent, MIB))?;
                Ok(skipped)
            },
            || Ok(Replay::Busy),
        )
    };
    for (parent, skipped) in [(404, 0), (ROOT, 1)] {
        assert!(estimate(&mut db, parent, skipped).is_err());
        assert!(crate::catalog::summary(&db).is_err());
    }
    estimate(&mut db, ROOT, 0)?;
    let summary = crate::catalog::summary(&db)?;
    assert!(summary.journal && summary.estimated);
    assert_eq!(summary.bytes, MIB);
    assert_eq!(checkpoint(&db)?, None);
    assert!(update(&mut db, &[], &[], NEXT, &RUN).is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM history", [], |r| r.get::<_, i64>(0))?,
        0
    );
    replace_standard(&mut db, "Z:", &RUN, |emit| {
        emit(dir(ROOT, 0, "."))?;
        Ok((0, 100))
    })?;
    let old = crate::catalog::summary(&db)?;
    assert!(estimate(&mut db, ROOT, 0).is_err());
    assert_eq!(crate::catalog::summary(&db)?, old);
    let mut db = seed()?;
    assert!(estimate(&mut db, ROOT, 0).is_err());
    assert_eq!(checkpoint(&db)?, Some(CURSOR));
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\A\nested"));
    Ok(())
}

#[test]
fn failed_replay_never_publishes_an_intermediate_baseline() -> Result<()> {
    let mut db = seed()?;
    for case in 0..5 {
        let cancel = AtomicBool::new(false);
        let result = reconcile(
            &mut db,
            "Z:",
            CURSOR,
            &cancel,
            |emit| {
                emit(dir(ROOT, 0, "."))?;
                emit(file(100, if case == 0 { 404 } else { ROOT }, 5))?;
                Ok(0)
            },
            || match case {
                1 => bail!("journal wrapped"),
                2 => Ok((
                    vec![],
                    vec![],
                    Cursor {
                        journal_id: 0,
                        ..NEXT
                    },
                )),
                3 => {
                    cancel.store(true, Ordering::Relaxed);
                    Ok((vec![], vec![], NEXT))
                }
                4 => Ok((vec![file(101, 404, 3)], vec![], NEXT)),
                _ => Ok((vec![], vec![], NEXT)),
            },
        );
        assert!(result.is_err(), "case {case} unexpectedly published");
        assert_eq!(checkpoint(&db)?, Some(CURSOR));
        assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
        assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\A\nested"));
    }
    Ok(())
}

#[test]
fn interrupts_sqlite_and_detaches_the_hook_before_returning() -> Result<()> {
    const WORK: &str =
        "WITH RECURSIVE ns(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ns WHERE n<5000)
                         SELECT count(*) FROM ns";
    let mut db = seed()?;
    let cancel = AtomicBool::new(false);
    let result = write(&mut db, &cancel, |tx| {
        tx.execute("DELETE FROM nodes", [])?;
        cancel.store(true, Ordering::Relaxed);
        let error = tx.query_row(WORK, [], |r| r.get::<_, i64>(0)).unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted)
        );
        Ok(())
    });
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    assert!(db.is_autocommit());
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    assert_eq!(db.query_row(WORK, [], |r| r.get::<_, i64>(0))?, 5000);
    Ok(())
}

#[test]
fn deep_and_wide_streams_use_iterative_rollup_and_targeted_updates() -> Result<()> {
    const LEAF: i64 = 4096;
    const COUNT: i64 = 16_384;
    let mut db = Connection::open_in_memory()?;
    replace(&mut db, r"Z:\Synthetic", Some(CURSOR), &RUN, |emit| {
        for i in 0..COUNT {
            emit(file(10_000 + i, LEAF, 1))?;
        }
        for i in (ROOT + 1..=LEAF).rev() {
            emit(dir(i, i - 1, "d"))?;
        }
        emit(dir(5000, ROOT, "untouched"))?;
        emit(file(5001, 5000, MIB))?;
        emit(dir(ROOT, 0, "Synthetic"))?;
        Ok(0)
    })?;
    assert_eq!(totals(&db, LEAF)?, (COUNT, COUNT * 4096, 123, COUNT));
    assert_eq!(path(&db, 5000)?.as_deref(), Some(r"Z:\Synthetic\untouched"));
    db.execute_batch(
        "CREATE TRIGGER untouched_tree BEFORE UPDATE ON nodes WHEN old.id=5000
                      BEGIN SELECT raise(ABORT,'updated an unrelated directory'); END;
                      CREATE TRIGGER untouched_history BEFORE DELETE ON history WHEN old.id=5000
                      BEGIN SELECT raise(ABORT,'rewrote unrelated history'); END;",
    )?;
    update(&mut db, &[file(10_000, LEAF, 4)], &[], NEXT, &RUN)?;
    assert_eq!(
        totals(&db, ROOT)?,
        (MIB + COUNT + 3, (COUNT + 1) * 4096, 123, COUNT + 1)
    );
    assert_eq!(
        totals(&db, ROOT + 1)?,
        (COUNT + 3, COUNT * 4096, 123, COUNT)
    );
    Ok(())
}

#[test]
fn handles_repeated_renames_and_record_reuse() -> Result<()> {
    let mut db = seed()?;
    update(
        &mut db,
        &[dir(10, ROOT, "A"), dir(10, ROOT, "a")],
        &[],
        NEXT,
        &RUN,
    )?;
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\a\nested"));
    // Convert one directory to a file after removing its last child, then
    // reuse that file's ID as a directory with a different child.
    update(&mut db, &[file(12, 10, 10)], &[20], NEXT, &RUN)?;
    assert_eq!(path(&db, 12)?, None);
    assert_eq!(totals(&db, ROOT)?, (19, 8192, 123, 2));
    update(
        &mut db,
        &[file(21, 12, MIB), dir(12, 10, "again")],
        &[],
        NEXT,
        &RUN,
    )?;
    assert_eq!(path(&db, 12)?.as_deref(), Some(r"Z:\a\again"));
    assert_eq!(totals(&db, ROOT)?, (MIB + 9, 8192, 123, 2));
    Ok(())
}
