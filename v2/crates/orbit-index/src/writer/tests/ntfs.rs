use super::*;
use crate::catalog;
use std::collections::BTreeSet;

fn named(entry: Entry, sequence: u16, parent_sequence: u16) -> NtfsEntry {
    NtfsEntry {
        entry,
        sequence,
        parent_sequence,
    }
}

fn baseline(emit: &mut dyn FnMut(NtfsEntry) -> Result<()>) -> Result<i64> {
    emit(named(file(0, ROOT, 9), 1, 3))?;
    emit(named(dir(12, 10, "nested"), 4, 7))?;
    emit(named(dir(11, ROOT, "empty"), 0, 3))?;
    emit(named(dir(10, ROOT, "A"), 7, 3))?;
    emit(named(dir(ROOT, 0, "."), 3, 0))?;
    emit(named(file(20, 12, MIB), 1, 4))?;
    Ok(0)
}

fn complete(_: &Prior<'_>) -> Result<NtfsReplay> {
    Ok(NtfsReplay::Complete {
        changed: vec![],
        deleted: vec![],
        end: CURSOR,
    })
}

fn indexed() -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    reconcile_ntfs(&mut db, "Z:", CURSOR, &RUN, baseline, complete)?;
    Ok(db)
}

fn verify(prior: &Prior<'_>) -> Result<()> {
    assert_eq!(prior.directory(10)?, Some(7));
    assert_eq!(prior.directory(11)?, Some(0));
    assert_eq!(prior.directory(20)?, None);
    assert_eq!(prior.directory(404)?, None);
    let empty = BTreeSet::from([11, 404]);
    assert_eq!(prior.children(&empty, 0, &RUN)?, Some(vec![]));
    assert!(prior.children(&empty, 0, &AtomicBool::new(true)).is_err());
    let parents = BTreeSet::from([10, 11, 12]);
    assert_eq!(prior.children(&parents, 1, &RUN)?, None);
    let mut ids = prior.children(&parents, 2, &RUN)?.unwrap();
    ids.sort_unstable();
    assert_eq!(ids, [12, 20]);
    let mut ids = prior.children(&BTreeSet::from([ROOT]), 3, &RUN)?.unwrap();
    ids.sort_unstable();
    assert_eq!(ids, [0, 10, 11]);
    Ok(())
}

#[test]
fn staged_tail_and_saved_index_expose_the_same_bounded_view() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    reconcile_ntfs(&mut db, "Z:", CURSOR, &RUN, baseline, |prior| {
        verify(prior)?;
        complete(prior)
    })?;
    verify(&Prior::saved(&db)?)?;
    assert_eq!(ntfs_checkpoint(&db)?, Some(CURSOR));
    let writes = db.total_changes();
    update_ntfs(&mut db, &[], &[], CURSOR, &RUN)?;
    assert_eq!(db.total_changes(), writes);
    Ok(())
}

#[test]
fn legacy_checkpoint_requires_a_baseline_and_standard_discards_sequences() -> Result<()> {
    let mut db = seed()?;
    db.pragma_update(None, "user_version", 1)?;
    assert_eq!(checkpoint(&db)?, Some(CURSOR));
    assert_eq!(ntfs_checkpoint(&db)?, None);
    assert!(Prior::saved(&db).is_err());
    assert!(update_ntfs(&mut db, &[], &[], NEXT, &RUN).is_err());
    assert_eq!(checkpoint(&db)?, Some(CURSOR));
    db.execute("UPDATE history SET day=day-1", [])?;
    reconcile_ntfs(&mut db, "Z:", CURSOR, &RUN, baseline, complete)?;
    let comparison = catalog::growth(&db, 1, 10)?;
    assert!(comparison.baseline_day > 0 && comparison.changes.is_empty());
    assert!(update(&mut db, &[], &[], NEXT, &RUN).is_err());
    assert_eq!(ntfs_checkpoint(&db)?, Some(CURSOR));
    replace_standard(&mut db, "Z:", &RUN, |emit| {
        emit(dir(ROOT, 0, "."))?;
        Ok((0, 2))
    })?;
    assert!(!table_exists(&db, "ntfs_directories")?);
    assert_eq!(ntfs_checkpoint(&db)?, None);
    assert!(!catalog::summary(&db)?.journal);
    assert_eq!(
        db.query_row("SELECT count(sequence) FROM history", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn same_path_replacement_appears_as_removal_and_addition() -> Result<()> {
    let mut db = indexed()?;
    db.execute("UPDATE history SET day=day-1", [])?;
    update_ntfs(&mut db, &[], &[], CURSOR, &RUN)?;
    // Repath untouched descendants twice. Their identities must survive both
    // the recursive refresh and a same-day replacement of their ancestor.
    for name in ["moved", "A"] {
        update_ntfs(
            &mut db,
            &[named(dir(10, ROOT, name), 7, 3)],
            &[],
            NEXT,
            &RUN,
        )?;
    }
    assert!(catalog::growth(&db, 1, 10)?.changes.is_empty());
    update_ntfs(
        &mut db,
        &[
            named(dir(10, ROOT, "A"), 8, 3),
            named(dir(12, 10, "nested"), 4, 8),
        ],
        &[],
        NEXT,
        &RUN,
    )?;
    let changes = catalog::growth(&db, 1, 10)?.changes;
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|change| change.path == r"Z:\A"));
    assert!(changes.iter().any(|c| c.previous == MIB && c.current == 0));
    assert!(changes.iter().any(|c| c.previous == 0 && c.current == MIB));
    Ok(())
}

#[test]
fn generation_changes_require_complete_child_coverage_and_final_sequences() -> Result<()> {
    let mut db = indexed()?;
    let replacement = named(dir(10, ROOT, "A"), 8, 3);
    for changed in [
        vec![replacement.clone()],
        vec![replacement.clone(), named(dir(12, 10, "nested"), 4, 7)],
        vec![replacement.clone(), named(dir(12, 10, "nested"), 5, 8)],
        vec![named(file(20, 12, 100), 2, 3)],
        vec![named(file(20, 12, 100), 2, 0)],
        vec![named(file(10, ROOT, 99), 8, 3)],
    ] {
        assert!(update_ntfs(&mut db, &changed, &[], NEXT, &RUN).is_err());
        assert_eq!(ntfs_checkpoint(&db)?, Some(CURSOR));
        verify(&Prior::saved(&db)?)?;
        assert_eq!(catalog::summary(&db)?.bytes, MIB + 9);
    }
    // Reread just the direct directory: its sequence is unchanged and its
    // untouched child remains valid. List the new parent last.
    update_ntfs(
        &mut db,
        &[named(dir(12, 10, "nested"), 4, 8), replacement],
        &[],
        NEXT,
        &RUN,
    )?;
    assert_eq!(Prior::saved(&db)?.directory(10)?, Some(8));
    assert_eq!(catalog::get(&db, 20)?.path, r"Z:\A\nested\file-20");
    update_ntfs(
        &mut db,
        &[
            named(file(10, ROOT, 100), 9, 3),
            named(file(20, ROOT, MIB), 1, 3),
        ],
        &[12],
        NEXT,
        &RUN,
    )?;
    let prior = Prior::saved(&db)?;
    assert_eq!(prior.directory(10)?, None);
    assert_eq!(prior.directory(12)?, None);
    assert_eq!(catalog::summary(&db)?.bytes, MIB + 109);
    assert_eq!(catalog::get(&db, 20)?.path, r"Z:\file-20");
    Ok(())
}

#[test]
fn replay_failure_or_estimate_preserves_the_previous_generations() -> Result<()> {
    let mut db = indexed()?;
    let staged = |emit: &mut dyn FnMut(NtfsEntry) -> Result<()>| {
        emit(named(dir(ROOT, 0, "."), 3, 0))?;
        emit(named(dir(10, ROOT, "A"), 9, 3))?;
        emit(named(file(19, 10, 1), 1, 9))?;
        Ok(0)
    };
    for busy in [true, false] {
        let result = reconcile_ntfs(&mut db, "Z:", CURSOR, &RUN, staged, |prior| {
            assert_eq!(prior.directory(10)?, Some(9));
            if busy {
                return Ok(NtfsReplay::Busy);
            }
            Ok(NtfsReplay::Complete {
                changed: vec![named(dir(10, ROOT, "A"), 10, 3)],
                deleted: vec![],
                end: NEXT,
            })
        });
        assert!(result.is_err());
        assert_eq!(ntfs_checkpoint(&db)?, Some(CURSOR));
        verify(&Prior::saved(&db)?)?;
    }
    let mut db = Connection::open_in_memory()?;
    reconcile_ntfs(&mut db, "Z:", CURSOR, &RUN, staged, |_| {
        Ok(NtfsReplay::Busy)
    })?;
    assert!(catalog::summary(&db)?.estimated);
    assert_eq!(ntfs_checkpoint(&db)?, None);
    assert!(Prior::saved(&db).is_err());
    Ok(())
}
