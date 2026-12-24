use super::*;
use orbit_core::{Entry, ROOT};
use std::collections::VecDeque;

fn at(next_usn: i64) -> Cursor {
    Cursor {
        journal_id: u64::MAX,
        serial: 7,
        next_usn,
    }
}

fn record(id: i64, size: i64) -> NtfsEntry {
    NtfsEntry {
        sequence: 1,
        parent_sequence: u16::from(id != ROOT),
        entry: Entry {
            id,
            parent_id: if id == ROOT { 0 } else { ROOT },
            name: if id == ROOT {
                ".".into()
            } else {
                format!("{id}.bin")
            },
            is_directory: id == ROOT,
            size,
            allocated: size,
            modified_utc: 123,
            reparse: false,
        },
    }
}

#[derive(Default)]
struct Mock {
    cursors: VecDeque<Cursor>,
    windows: Vec<(i64, i64)>,
    reads: usize,
    expired: usize,
    churn: Option<JournalChurn>,
    tree_races: usize,
    reread_race: bool,
    dirty: Vec<i64>,
    slots: Option<Vec<JournalSlot>>,
    tail: Option<Vec<JournalSlot>>,
    changes: Vec<NtfsEntry>,
    disconnected: bool,
    journal_transport_failed: bool,
}

impl Reader for Mock {
    fn capture(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        check(cancel)?;
        self.cursors.pop_front().context("No journal available")
    }

    fn changed(&mut self, from: Cursor, to: Cursor, _: &AtomicBool) -> Result<Vec<JournalSlot>> {
        self.windows.push((from.next_usn, to.next_usn));
        ensure!(!self.journal_transport_failed, "Reader disconnected");
        if self.expired > 0 {
            self.expired -= 1;
            return Err(JournalUnavailable.into());
        }
        if let Some(reason) = &self.churn {
            return Err((*reason).into());
        }
        if self.windows.len().is_multiple_of(2)
            && let Some(tail) = &self.tail
        {
            return Ok(tail.clone());
        }
        if let Some(slots) = &self.slots {
            return Ok(slots.clone());
        }
        Ok(self
            .dirty
            .iter()
            .map(|&id| JournalSlot {
                id,
                first: 1,
                last: 1,
                ..Default::default()
            })
            .collect())
    }

    fn read_many(&mut self, ids: &[i64], _: &AtomicBool) -> Result<Vec<NtfsEntry>> {
        assert_eq!(ids, self.dirty);
        ensure!(!self.disconnected, "Reader disconnected");
        if std::mem::take(&mut self.reread_race) {
            return Err(TreeChanged.into());
        }
        Ok(self.changes.clone())
    }

    fn read(
        &mut self,
        _: &AtomicBool,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()> {
        self.reads += 1;
        emit(record(ROOT, 0))?;
        emit(record(42, 30))?;
        if self.tree_races > 0 {
            self.tree_races -= 1;
            return Err(TreeChanged.into());
        }
        emit(record(43, 10))
    }
}

fn run(db: &mut Connection, r: &mut Mock, force: bool) -> Result<()> {
    scan_ntfs(db, "Q:", r, force, &AtomicBool::new(false), &mut |_, _| {})
}

fn seeded() -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    let mut r = Mock {
        cursors: [at(0), at(10)].into(),
        ..Mock::default()
    };
    run(&mut db, &mut r, false)?;
    assert_eq!(catalog::summary(&db)?.bytes, 40);
    Ok(db)
}

#[test]
fn fast_scans_require_the_exact_approved_drive() {
    assert!(validate_session("Q:", Some("Q:")).is_ok());
    assert!(validate_session("Q:", None).is_err());
    assert!(validate_session("Q:", Some("D:")).is_err());
    assert!(validate_session(r"Q:\temp", Some("Q:")).is_err());
}

#[cfg(windows)]
#[test]
fn standard_first_store_supports_private_replacement() -> Result<()> {
    use std::{env, fs, process::Command};
    const CHILD: &str = "ORBIT_TEST_PRIVATE_STORE";
    const VOLUME: &str = "Q:";
    if env::var_os(CHILD).is_none() {
        // The shared temp directory can have intentionally broad permissions.
        // Test the actual ancestor policy in a disposable sibling of Orbit.
        let sandbox = tempfile::Builder::new()
            .prefix("orbit-storage-test-")
            .tempdir_in(env::var_os("LOCALAPPDATA").context("Missing LOCALAPPDATA")?)?;
        let status = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "tests::standard_first_store_supports_private_replacement",
                "--nocapture",
            ])
            .env_remove("ORBIT_STORE_DIR")
            .env_remove("ORBIT_V2_INDEX_DIR")
            .env("LOCALAPPDATA", sandbox.path())
            .env(CHILD, sandbox.path())
            .current_dir(sandbox.path())
            .status()?;
        assert!(status.success());
        assert!(sandbox.path().join("Orbit/v2/Indexes").is_dir());
        assert!(!sandbox.path().join("Orbit/Data").try_exists()?);
        return Ok(());
    }
    let sandbox = env::current_dir()?;
    assert_eq!(env::var_os(CHILD).as_deref(), Some(sandbox.as_os_str()));
    assert_eq!(storage::index_override()?, None);
    let dir = sandbox.join("Orbit/Data/Indexes");
    assert_eq!(storage::location()?, dir);
    assert!(!dir.exists());
    let (lock, mut db) = open_for_scan(VOLUME, false)?;
    writer::replace_standard(&mut db, VOLUME, &AtomicBool::new(false), |emit| {
        emit(record(ROOT, 0).entry)?;
        Ok((0, 7))
    })?;
    storage::prepare_private_index(VOLUME)?;
    assert!(open_for_scan(VOLUME, true).is_err());
    drop(db);
    drop(lock);
    // Simulate an existing private installation, including its reusable scan lock.
    fs::rename(sandbox.join("Orbit/Data"), sandbox.join("Orbit/v2"))?;
    let dir = sandbox.join("Orbit/v2/Indexes");
    assert_eq!(storage::location()?, dir);
    assert_eq!(
        catalog::summary(&storage::open(VOLUME, false)?)?.volume,
        VOLUME
    );
    let (lock, mut db) = open_for_scan(VOLUME, true)?;
    assert_eq!(
        db.pragma_query_value(None, "temp_store", |r| r.get::<_, i64>(0))?,
        2
    );
    let mut mock = Mock {
        cursors: [at(0), at(10)].into(),
        ..Mock::default()
    };
    run(&mut db, &mut mock, false)?;
    storage::prepare_private_index(VOLUME)?;
    assert_eq!(writer::checkpoint(&db)?, Some(at(10)));
    drop(db);
    drop(lock);
    let marker = storage::file_for(VOLUME)?.with_extension("lock");
    fs::remove_file(&marker)?;
    fs::write(dir.join("unrelated.txt"), b"unrelated")?;
    assert!(open_for_scan(VOLUME, true).is_err());
    assert!(!marker.exists());
    assert_eq!(
        writer::checkpoint(&storage::open(VOLUME, false)?)?,
        Some(at(10))
    );
    Ok(())
}

#[test]
fn journal_transport_failure_never_retries_or_publishes() -> Result<()> {
    for force in [false, true] {
        let mut db = seeded()?;
        let mut reader = Mock {
            cursors: [at(20), at(30), at(40), at(50)].into(),
            journal_transport_failed: true,
            ..Mock::default()
        };
        let err = run(&mut db, &mut reader, force).unwrap_err();
        assert_eq!(err.to_string(), "Reader disconnected");
        assert_eq!(reader.reads, usize::from(force));
        assert_eq!(reader.windows.len(), 1);
        assert_eq!(writer::checkpoint(&db)?, Some(at(10)));
    }
    let mut db = seeded()?;
    let mut reader = Mock::default();
    let mut stages = Vec::new();
    let err = scan_ntfs(
        &mut db,
        "Q:",
        &mut reader,
        false,
        &AtomicBool::new(false),
        &mut |stage, _| stages.push(stage.to_owned()),
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "No journal available");
    assert_eq!(stages, ["Reading change journal"]);
    assert_eq!(writer::checkpoint(&db)?, Some(at(10)));
    Ok(())
}

#[test]
fn publishes_baseline_plus_changed_and_missing_records() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    let mut reader = Mock {
        cursors: [at(10), at(20), at(20), at(20), at(30), at(30)].into(),
        dirty: vec![42, 43, 44],
        changes: vec![record(44, 2), record(42, 5)],
        ..Mock::default()
    };
    run(&mut db, &mut reader, false)?;
    assert_eq!(catalog::summary(&db)?.bytes, 7);
    assert!(catalog::get(&db, 43).is_err());
    assert_eq!(writer::checkpoint(&db)?, Some(at(20)));
    reader.dirty.clear();
    reader.changes.clear();
    run(&mut db, &mut reader, false)?;
    reader.dirty.push(44);
    run(&mut db, &mut reader, false)?;
    assert_eq!(catalog::summary(&db)?.bytes, 5);
    assert_eq!(reader.reads, 1);
    assert_eq!(reader.windows, [(10, 20), (20, 20), (20, 30)]);
    assert_eq!(writer::checkpoint(&db)?, Some(at(30)));
    Ok(())
}

#[test]
fn journal_reset_or_large_interval_recovers_before_slot_reads() -> Result<()> {
    for bad in [
        at(1),
        at(11 + MAX_SPAN),
        Cursor {
            journal_id: 6,
            ..at(25)
        },
        Cursor {
            serial: 5,
            ..at(25)
        },
    ] {
        let mut db = seeded()?;
        let mut r = Mock {
            cursors: [bad, at(100), at(150)].into(),
            ..Mock::default()
        };
        run(&mut db, &mut r, false)?;
        assert_eq!(r.windows, [(100, 150)]);
        assert_eq!(r.reads, 1);
        assert_eq!(writer::checkpoint(&db)?, Some(at(150)));
    }
    Ok(())
}

#[test]
fn failed_reconciliation_rolls_back_and_retry_is_bounded() -> Result<()> {
    let mut db = seeded()?;
    let mut r = Mock {
        cursors: [at(20), at(30), at(40), at(50)].into(),
        expired: 2,
        ..Mock::default()
    };
    assert!(run(&mut db, &mut r, true).is_err());
    assert_eq!(r.reads, 2);
    assert_eq!(writer::checkpoint(&db)?, Some(at(10)));
    assert_eq!(catalog::summary(&db)?.bytes, 40);
    r.expired = 1;
    r.cursors = [at(60), at(70), at(80), at(90)].into();
    run(&mut db, &mut r, true)?;
    assert_eq!(r.reads, 4);
    assert_eq!(writer::checkpoint(&db)?, Some(at(90)));
    Ok(())
}

#[test]
fn repeated_churn_saves_only_a_first_validated_tree_then_forces_a_clean_refresh() -> Result<()> {
    for reason in [
        JournalChurn::Trimmed,
        JournalChurn::TooManyChanges,
        JournalChurn::DirectoryReused,
    ] {
        let mut db = Connection::open_in_memory()?;
        let mut reader = Mock {
            cursors: [at(10), at(20), at(30), at(40), at(50)].into(),
            churn: Some(reason),
            ..Mock::default()
        };
        run(&mut db, &mut reader, false)?;
        assert_eq!(reader.reads, 2);
        assert_eq!(reader.windows, [(10, 20), (30, 40)]);
        assert_eq!(writer::checkpoint(&db)?, None);
        let summary = catalog::summary(&db)?;
        assert!(summary.estimated && summary.journal);
        assert_eq!((summary.bytes, summary.files, summary.skipped), (40, 2, 0));
        reader.churn = None;
        reader.cursors = [at(60), at(70)].into();
        run(&mut db, &mut reader, false)?;
        assert_eq!(reader.reads, 3);
        assert_eq!(writer::checkpoint(&db)?, Some(at(70)));
        assert!(!catalog::summary(&db)?.estimated);
    }
    Ok(())
}

#[test]
fn unresolved_reuse_estimates_only_the_original_tree_and_never_replaces_a_scan() -> Result<()> {
    let reused = JournalSlot {
        id: 42,
        first: 1,
        last: 2,
        directory: true,
        last_directory: Some(true),
        reused: true,
        structural: true,
        ..Default::default()
    };
    // Complete read finds no occupant at 42, despite the latest journal event.
    // No speculative part of the change to 43 can enter the estimate either.
    for existing in [false, true] {
        for ambiguous in [false, true] {
            let mut db = if existing {
                seeded()?
            } else {
                Connection::open_in_memory()?
            };
            let mut reader = Mock {
                cursors: [10, 20, 20, 20, 20, 30, 40, 40, 40, 40, 50].map(at).into(),
                dirty: vec![42, 43],
                slots: Some(vec![
                    JournalSlot {
                        ambiguous,
                        ..reused
                    },
                    JournalSlot {
                        id: 43,
                        first: 1,
                        last: 1,
                        ..Default::default()
                    },
                ]),
                changes: vec![record(43, 900)],
                ..Default::default()
            };
            let result = run(&mut db, &mut reader, true);
            assert_eq!(reader.reads, 2);
            assert_eq!(writer::checkpoint(&db)?, existing.then_some(at(10)));
            if existing || ambiguous {
                assert!(result.is_err());
                if !existing {
                    assert!(catalog::summary(&db).is_err());
                    continue;
                }
            } else {
                result?;
                assert_eq!(reader.windows.len(), 6);
            }
            let summary = catalog::summary(&db)?;
            assert_eq!(summary.estimated, !existing);
            assert_eq!(summary.bytes, 40);
            assert_eq!(catalog::get(&db, 43)?.bytes, 10);
        }
    }
    Ok(())
}

#[test]
fn interference_on_an_unrelated_directory_cannot_become_reuse_churn() -> Result<()> {
    // The reused slot is consistently absent. Only the unrelated directory
    // changes during every individual reread, including on the second pass.
    let transient = JournalSlot {
        id: 45,
        first: 1,
        last: 2,
        directory: true,
        last_directory: Some(true),
        reused: true,
        deleted: true,
        structural: true,
        ..Default::default()
    };
    let other = JournalSlot {
        id: 46,
        first: 1,
        last: 1,
        directory: true,
        last_directory: Some(true),
        structural: true,
        ..Default::default()
    };
    let mut folder = record(46, 0);
    folder.entry.is_directory = true;
    let mut db = Connection::open_in_memory()?;
    let mut reader = Mock {
        cursors: (10..=20).map(at).collect(),
        dirty: vec![45, 46],
        slots: Some(vec![transient, other]),
        tail: Some(vec![other]),
        changes: vec![folder],
        ..Mock::default()
    };
    assert!(
        run(&mut db, &mut reader, false)
            .unwrap_err()
            .is::<TreeChanged>()
    );
    assert_eq!(reader.reads, 2);
    assert_eq!(reader.windows.len(), 12);
    assert!(catalog::summary(&db).is_err());
    Ok(())
}

#[test]
fn oversized_replay_can_estimate_but_cancellation_before_rollup_wins() -> Result<()> {
    for stop in [true, false] {
        let mut db = Connection::open_in_memory()?;
        let end = 10 + MAX_SPAN + 1;
        let mut reader = Mock {
            cursors: [at(10), at(end), at(end), at(2 * end), at(2 * end)].into(),
            ..Mock::default()
        };
        let cancel = AtomicBool::new(false);
        let mut checked = false;
        let result = scan_ntfs(
            &mut db,
            "Q:",
            &mut reader,
            false,
            &cancel,
            &mut |stage, _| {
                if stage.ends_with("Checking the file table") {
                    checked = true;
                    cancel.store(stop, Ordering::Release);
                }
            },
        );
        assert!(checked && reader.windows.is_empty());
        assert_eq!(reader.reads, 2);
        assert_eq!(writer::checkpoint(&db)?, None);
        if stop {
            assert!(result.is_err() && catalog::summary(&db).is_err());
        } else {
            result?;
            assert!(catalog::summary(&db)?.estimated);
        }
    }
    Ok(())
}

#[test]
fn only_confirmed_churn_on_the_same_volume_permits_an_estimate() -> Result<()> {
    for last in [
        at(1),
        at(39), // Ahead of the baseline start, but behind the captured end.
        Cursor {
            serial: 8,
            ..at(50)
        },
        Cursor {
            journal_id: 9,
            ..at(50)
        },
    ] {
        let mut db = Connection::open_in_memory()?;
        let mut reader = Mock {
            cursors: [at(10), at(20), at(30), at(40), last].into(),
            churn: Some(JournalChurn::DirectoryReused),
            ..Mock::default()
        };
        assert!(run(&mut db, &mut reader, false).is_err());
        assert!(catalog::summary(&db).is_err());
    }
    let mut db = Connection::open_in_memory()?;
    let mut reader = Mock {
        cursors: [at(10), at(20), at(30), at(40), at(50)].into(),
        expired: 2,
        ..Mock::default()
    };
    assert!(run(&mut db, &mut reader, false).is_err());
    assert!(catalog::summary(&db).is_err());
    Ok(())
}

#[test]
fn verified_tree_races_can_restart_once_but_partial_reads_never_become_estimates() -> Result<()> {
    for races in [1, 2] {
        let mut db = Connection::open_in_memory()?;
        let mut reader = Mock {
            cursors: [at(10), at(20), at(30)].into(),
            tree_races: races,
            ..Mock::default()
        };
        let result = run(&mut db, &mut reader, false);
        assert_eq!(reader.reads, 2);
        if races == 1 {
            result?;
            assert_eq!(writer::checkpoint(&db)?, Some(at(30)));
            assert_eq!(catalog::summary(&db)?.bytes, 40);
        } else {
            assert!(result.unwrap_err().is::<TreeChanged>());
            assert!(catalog::summary(&db).is_err());
        }
    }
    let mut db = seeded()?;
    let mut reader = Mock {
        cursors: [at(20), at(30), at(40)].into(),
        dirty: vec![42],
        reread_race: true,
        changes: vec![record(42, 100)],
        ..Mock::default()
    };
    run(&mut db, &mut reader, false)?;
    assert_eq!(reader.reads, 0);
    assert_eq!(reader.windows, [(10, 20), (10, 30), (30, 40)]);
    assert_eq!(writer::checkpoint(&db)?, Some(at(30)));
    assert_eq!(catalog::summary(&db)?.bytes, 110);
    Ok(())
}

#[test]
fn incomplete_and_unexpected_responses_never_delete_records() -> Result<()> {
    let mut db = seeded()?;
    for (dirty, changes, disconnected) in [
        (vec![42, 43], vec![], true),
        (vec![42], vec![record(99, 1)], false),
        (vec![42], vec![record(42, 1), record(42, 2)], false),
        (vec![42, 42], vec![], false),
        (vec![43, 42], vec![], false),
        (vec![ROOT], vec![], false),
    ] {
        let mut r = Mock {
            cursors: [at(20), at(30), at(40)].into(),
            dirty,
            changes,
            disconnected,
            ..Mock::default()
        };
        assert!(run(&mut db, &mut r, false).is_err());
        assert_eq!(r.reads, 0);
        assert_eq!(writer::checkpoint(&db)?, Some(at(10)));
        assert_eq!(catalog::summary(&db)?.bytes, 40);
    }
    Ok(())
}

#[test]
fn cancellation_between_read_and_commit_keeps_old_snapshot() -> Result<()> {
    let mut db = seeded()?;
    let mut r = Mock {
        cursors: [at(20), at(20)].into(),
        dirty: vec![42],
        ..Mock::default()
    };
    let cancel = AtomicBool::new(false);
    let result = scan_ntfs(&mut db, "Q:", &mut r, false, &cancel, &mut |phase, _| {
        if phase == "Updating index" {
            cancel.store(true, Ordering::Release);
        }
    });
    assert!(result.is_err());
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!(writer::checkpoint(&db)?, Some(at(10)));
    assert_eq!(catalog::summary(&db)?.bytes, 40);
    Ok(())
}
