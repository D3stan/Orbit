use super::*;
use orbit_core::{Entry, Item, JournalSlot, NtfsEntry, ROOT, Search};
use std::collections::BTreeMap;

const START: Cursor = Cursor {
    serial: 7,
    journal_id: 9,
    next_usn: 100,
};
const END: Cursor = Cursor {
    next_usn: 200,
    ..START
};
const POST: Cursor = Cursor {
    next_usn: 300,
    ..START
};

type Key = (i64, u16);
const TOP: Key = (ROOT, 5);
const OLD: Key = (20, 7);
const NEW: Key = (20, 8);
const SAFE: Key = (30, 2);
const UNRELATED: Key = (31, 5);

fn dir((id, sequence): Key, (parent_id, parent_sequence): Key, name: &str) -> NtfsEntry {
    NtfsEntry {
        entry: Entry {
            id,
            parent_id,
            name: name.into(),
            is_directory: true,
            size: 0,
            allocated: 0,
            modified_utc: id,
            reparse: false,
        },
        sequence,
        parent_sequence,
    }
}

fn root() -> NtfsEntry {
    dir(TOP, (0, 0), ".")
}

fn file(key: Key, parent: Key, name: &str, mib: i64) -> NtfsEntry {
    let mut row = dir(key, parent, name);
    row.entry.is_directory = false;
    row.entry.size = mib << 20; // Include containing directories in daily history.
    row.entry.allocated = mib * 4096;
    row
}

fn change((id, sequence): Key, directory: bool) -> JournalSlot {
    JournalSlot {
        id,
        first: sequence,
        last: sequence,
        directory,
        structural: true,
        ..Default::default()
    }
}

fn collision() -> JournalSlot {
    JournalSlot {
        last: NEW.1,
        reused: true,
        ..change(OLD, true)
    }
}

fn original() -> [NtfsEntry; 3] {
    [root(), dir(OLD, TOP, "old"), file((21, 1), OLD, "child", 2)]
}

fn replacement() -> [NtfsEntry; 3] {
    [
        root(),
        dir(NEW, TOP, "new"),
        file((21, 2), NEW, "new child", 3),
    ]
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Cancel,
    Disconnect,
    Duplicate,
}

// One fixed interval, with a separate view of activity during targeted reads.
// A retry cannot silently substitute a clean MFT for a successful repair.
#[derive(Debug)]
struct Volume<'a> {
    stream: Option<&'a [NtfsEntry]>,
    current: BTreeMap<i64, NtfsEntry>,
    changes: Vec<JournalSlot>,
    from: Cursor,
    start: Option<Cursor>,
    end: Cursor,
    fence: Cursor,
    fence_after: Option<i64>,
    tail: Vec<JournalSlot>,
    extended: Option<Vec<JournalSlot>>,
    requested: Vec<i64>,
    fault: Option<(i64, Fault)>,
}

impl<'a> Volume<'a> {
    fn new(
        stream: Option<&'a [NtfsEntry]>,
        current: &[NtfsEntry],
        changes: &[JournalSlot],
    ) -> Self {
        assert!(changes.windows(2).all(|p| p[0].id < p[1].id));
        Self {
            stream,
            current: current.iter().map(|r| (r.entry.id, r.clone())).collect(),
            changes: changes.to_vec(),
            from: START,
            start: stream.map(|_| START),
            end: END,
            fence: END,
            fence_after: None,
            tail: vec![],
            extended: None,
            requested: vec![],
            fault: None,
        }
    }

    fn run(&mut self, db: &mut Connection) -> Result<()> {
        let force = self.stream.is_some();
        scan_ntfs(
            db,
            "Q:",
            self,
            force,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
    }
}

impl Reader for Volume<'_> {
    fn capture(&mut self, _: &AtomicBool) -> Result<Cursor> {
        if let Some(start) = self.start.take() {
            return Ok(start);
        }
        if self.requested.is_empty()
            || self
                .fence_after
                .is_some_and(|id| !self.requested.contains(&id))
        {
            return Ok(self.end);
        }
        Ok(self.fence)
    }

    fn changed(&mut self, from: Cursor, to: Cursor, _: &AtomicBool) -> Result<Vec<JournalSlot>> {
        if from == to {
            return Ok(vec![]);
        }
        // Only the explicit extended fixture can justify advancing past END.
        if from == self.from && to == POST && self.end != POST {
            return self
                .extended
                .take()
                .context("Journal disconnected during replay");
        }
        if from == self.from {
            assert_eq!(to, self.end);
            Ok(self.changes.clone())
        } else {
            assert_eq!((from, to), (self.end, self.fence));
            Ok(self.tail.clone())
        }
    }

    fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<NtfsEntry>> {
        self.requested.extend_from_slice(ids);
        let mut rows: Vec<_> = ids
            .iter()
            .filter_map(|id| self.current.get(id).cloned())
            .collect();
        if let Some((id, fault)) = self.fault
            && ids.contains(&id)
        {
            match fault {
                Fault::Cancel => cancel.store(true, Ordering::Release),
                Fault::Disconnect => bail!("Targeted read disconnected"),
                Fault::Duplicate => rows.push(self.current[&id].clone()),
            }
        }
        Ok(rows)
    }

    fn read(
        &mut self,
        _: &AtomicBool,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()> {
        assert!(
            self.stream.is_some() || self.fault.is_none(),
            "retried a failed child read with a traversal"
        );
        for row in self
            .stream
            .take()
            .context("No fallback traversal available")?
        {
            emit(row.clone())?;
        }
        Ok(())
    }
}

fn clean(tree: &[NtfsEntry], checkpoint: Cursor) -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    let mut reader = Volume::new(Some(tree), tree, &[]);
    reader.end = checkpoint;
    reader.fence = checkpoint;
    reader.run(&mut db)?;
    assert_eq!(writer::checkpoint(&db)?, Some(checkpoint));
    Ok(db)
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    checkpoint: Option<Cursor>,
    root: Item,
    items: Vec<Item>,
    history: Vec<(i64, String, i64)>,
}

fn snapshot(db: &Connection) -> Result<Snapshot> {
    let mut history = db.prepare(
        "SELECT id,path,bytes FROM history WHERE day=(SELECT max(day) FROM history) ORDER BY id",
    )?;
    let history = history
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Snapshot {
        checkpoint: writer::checkpoint(db)?,
        root: catalog::get(db, ROOT)?,
        items: catalog::search(
            db,
            &Search {
                limit: 500,
                ..Default::default()
            },
        )?,
        history,
    })
}

fn assert_repairs(
    before: &[NtfsEntry],
    after: &[NtfsEntry],
    changes: &[JournalSlot],
    targets: &[i64],
) -> Result<()> {
    let expected = snapshot(&clean(after, END)?)?;
    assert_eq!(expected.items.len() + 1, after.len());
    assert!(!expected.history.is_empty());
    for baseline in [true, false] {
        let mut db = if baseline {
            Connection::open_in_memory()?
        } else {
            clean(before, START)?
        };
        let mut reader = Volume::new(baseline.then_some(before), after, changes);
        reader.run(&mut db)?;
        assert_eq!(snapshot(&db)?, expected, "baseline={baseline}");
        for id in targets {
            assert!(reader.requested.contains(id), "never checked old slot {id}");
        }
        // Allow different groupings and parent checks; never walk unrelated files.
        assert!(!reader.requested.contains(&UNRELATED.0));
        assert!(reader.requested.len() <= 2 * (before.len() + changes.len()));
    }
    Ok(())
}

fn assert_rejected(before: &[NtfsEntry], reader: &mut Volume<'_>) -> Result<()> {
    let mut db = clean(before, START)?;
    let saved = snapshot(&db)?;
    let summary = catalog::summary(&db)?;
    assert!(
        reader.run(&mut db).is_err(),
        "published unsafe replay: {reader:?}"
    );
    assert_eq!(snapshot(&db)?, saved);
    assert_eq!(catalog::summary(&db)?, summary);
    Ok(())
}

#[test]
fn empty_and_transient_directory_reuse_need_no_rebuild() -> Result<()> {
    // Slot 21 was occupied twice between the two views, then vacated.
    let transient = JournalSlot {
        id: 21,
        deleted: true,
        ..collision()
    };
    for occupant in [dir(NEW, TOP, "replacement"), file(NEW, TOP, "file", 1)] {
        assert_repairs(
            &[root(), dir(OLD, TOP, "empty")],
            &[root(), occupant],
            &[collision(), transient],
            &[],
        )?;
    }
    Ok(())
}

#[test]
fn reuse_repairs_nested_generations_and_keeps_moved_subtrees() -> Result<()> {
    // Only the collision and the new arrival are journal subjects. Read old
    // children to distinguish disappearance, replacement, and a move intact.
    let before = [
        root(),
        dir(OLD, TOP, "old"),
        dir((21, 3), OLD, "nested"),
        file((22, 6), (21, 3), "obsolete", 6),
        dir((23, 9), OLD, "removed"),
        file((24, 3), (23, 9), "gone", 4),
        dir((25, 4), OLD, "moved"),
        dir((26, 1), (25, 4), "child"),
        file((27, 2), (26, 1), "preserved", 3),
        dir(SAFE, TOP, "safe"),
        file(UNRELATED, SAFE, "unrelated", 2),
    ];
    let after = [
        root(),
        dir(NEW, TOP, "new"),
        dir((21, 4), NEW, "nested"),
        file((22, 7), (21, 4), "replacement", 1),
        dir((25, 4), SAFE, "moved"),
        dir((26, 1), (25, 4), "child"),
        file((27, 2), (26, 1), "preserved", 3),
        file((28, 1), NEW, "arrived", 5),
        dir(SAFE, TOP, "safe"),
        file(UNRELATED, SAFE, "unrelated", 2),
    ];
    assert_repairs(
        &before,
        &after,
        &[collision(), change((28, 1), false)],
        &[21, 22, 23, 24, 25],
    )
}

#[test]
fn deleted_final_generation_does_not_imply_deleted_descendants() -> Result<()> {
    let before = [root(), dir(OLD, TOP, "old"), file((21, 1), OLD, "moved", 3)];
    let after = [root(), file((21, 1), TOP, "moved", 3)];
    let deleted = JournalSlot {
        deleted: true,
        ..collision()
    };
    assert_repairs(&before, &after, &[deleted], &[21])
}

#[test]
fn journal_listed_child_moving_out_still_needs_a_stable_live_read() -> Result<()> {
    let before = original();
    let child = change((21, 1), false);
    let arrival = change((22, 1), false);
    let changes = [collision(), child, arrival];
    let after = [
        root(),
        dir(NEW, TOP, "new"),
        file((22, 1), NEW, "arrived", 3),
        file((21, 1), TOP, "child", 2),
    ];
    assert_repairs(&before, &after, &changes, &[21, 22])?;
    for stream in [None, Some(before.as_slice())] {
        assert_rejected(&before, &mut Volume::new(stream, &after[..3], &changes))?;
        for slot in [child, arrival] {
            let mut reader = Volume::new(stream, &after, &changes);
            reader.fence = POST;
            reader.fence_after = Some(slot.id);
            reader.tail.push(JournalSlot {
                deleted: true,
                ..slot
            });
            assert_rejected(&before, &mut reader)?;
        }
    }
    Ok(())
}

#[test]
fn an_older_terminal_delete_cannot_remove_a_newer_staged_directory() -> Result<()> {
    let staged = [root(), dir((20, 9), TOP, "later")];
    let deleted = JournalSlot {
        deleted: true,
        ..change(OLD, true)
    };
    assert_rejected(
        &original(),
        &mut Volume::new(Some(&staged), &[root()], &[deleted]),
    )
}

#[test]
fn staged_directory_children_follow_the_staged_generation() -> Result<()> {
    let staged = replacement();
    let later = (20, 9);
    let after = [
        root(),
        dir(later, TOP, "later"),
        file((21, 2), TOP, "moved", 3),
    ];
    // The live traversal can see D8 partway through the journal interval.
    for (last, current) in [(NEW.1, &staged), (later.1, &after)] {
        let slot = JournalSlot {
            last,
            ..collision()
        };
        let mut reader = Volume::new(Some(&staged), current, &[slot]);
        let mut db = Connection::open_in_memory()?;
        reader.run(&mut db)?;
        assert_eq!(snapshot(&db)?, snapshot(&clean(current, END)?)?);
        if last == later.1 {
            assert!(reader.requested.contains(&21));
        }
    }
    Ok(())
}

#[test]
fn final_occupant_must_match_the_journal_type_when_known() -> Result<()> {
    let before = original();
    let as_file = [root(), file(NEW, TOP, "file", 1)];
    let as_dir = [root(), dir(NEW, TOP, "new")];
    let slot = |directory| JournalSlot {
        last_directory: Some(directory),
        ..collision()
    };
    assert_repairs(&before, &as_file, &[slot(false)], &[21])?;
    for stream in [None, Some(before.as_slice())] {
        assert_rejected(&before, &mut Volume::new(stream, &as_file, &[slot(true)]))?;
        assert_rejected(&before, &mut Volume::new(stream, &as_dir, &[slot(false)]))?;
    }
    Ok(())
}

#[test]
fn data_only_tail_on_another_generation_of_the_move_destination_is_unsafe() -> Result<()> {
    let mut before = original().to_vec();
    before.push(dir(SAFE, TOP, "safe"));
    let after = [
        root(),
        dir(NEW, TOP, "new"),
        file((21, 1), SAFE, "child", 2),
        dir(SAFE, TOP, "safe"),
    ];
    assert_repairs(&before, &after, &[collision()], &[21])?;
    for stream in [None, Some(before.as_slice())] {
        let mut reader = Volume::new(stream, &after, &[collision()]);
        reader.fence = POST;
        reader.fence_after = Some(21);
        reader.tail.push(JournalSlot {
            structural: false,
            ..change((SAFE.0, SAFE.1 + 1), true)
        });
        assert_rejected(&before, &mut reader)?;
    }
    Ok(())
}

#[test]
fn directory_repair_stops_after_eight_extra_rounds_without_a_checkpoint() -> Result<()> {
    let chain = |first: Key| {
        let mut tree = vec![root(), dir(first, TOP, "first")];
        let mut parent = first;
        for id in 40..51 {
            let key = (id, first.1);
            tree.push(dir(key, parent, "nested"));
            parent = key;
        }
        tree
    };
    let before = chain(OLD);
    let after = chain(NEW);
    let mut db = Connection::open_in_memory()?;
    let mut reader = Volume::new(Some(&before), &after, &[collision()]);
    assert!(reader.run(&mut db).is_err());
    // Slot 20 is the initial read; each extra round discovers one child.
    assert!(reader.requested.contains(&47));
    assert!(!reader.requested.contains(&48));
    assert_eq!(writer::checkpoint(&db)?, None);
    assert!(catalog::summary(&db).is_err());
    Ok(())
}

#[test]
fn stale_parent_ambiguous_reuse_and_wrong_final_occupant_cannot_publish() -> Result<()> {
    let before = original();
    let stale = [root(), dir(NEW, TOP, "new"), file((21, 1), OLD, "child", 2)];
    let wrapped = JournalSlot {
        last: OLD.1,
        ambiguous: true,
        ..collision()
    };
    let later = [root(), dir((20, 9), TOP, "later")];
    for stream in [None, Some(before.as_slice())] {
        for (current, slot) in [
            (stale.as_slice(), collision()),
            (before.as_slice(), wrapped),
            (later.as_slice(), collision()),
        ] {
            assert_rejected(&before, &mut Volume::new(stream, current, &[slot]))?;
        }
    }
    Ok(())
}

#[test]
fn post_read_replacement_or_interference_invalidates_the_repair() -> Result<()> {
    let before = original();
    let after = replacement();
    // The same views must be repairable in the absence of interference.
    assert_repairs(&before, &after, &[collision()], &[21])?;
    for stream in [None, Some(before.as_slice())] {
        for fence in [
            Cursor { serial: 8, ..POST },
            Cursor {
                journal_id: 10,
                ..POST
            },
            START,
        ] {
            let mut reader = Volume::new(stream, &after, &[collision()]);
            reader.fence = fence;
            assert_rejected(&before, &mut reader)?;
        }
        // Interference with an extra repair target matters just as much as
        // interference with the original journal subject.
        for slot in [change(NEW, true), change((21, 2), false)] {
            let mut reader = Volume::new(stream, &after, &[collision()]);
            reader.fence = POST;
            reader.fence_after = Some(slot.id);
            reader.tail.push(JournalSlot {
                deleted: true,
                ..slot
            });
            assert_rejected(&before, &mut reader)?;
        }
    }
    Ok(())
}

#[test]
fn mixed_replacements_match_a_clean_scan_over_many_consecutive_refreshes() -> Result<()> {
    // Several hundred children cross a 32-row insertion boundary. Keep the
    // same index open so the next repair must use the newly saved identities.
    const COUNT: i64 = 24;
    let mut before = vec![root(), dir(SAFE, TOP, "safe")];
    let mut db = clean(&before, START)?;
    for step in 1..=12_u16 {
        let mut after = vec![root(), dir(SAFE, TOP, "safe")];
        let mut changes = Vec::new();
        for i in 0..COUNT {
            let id = 1000 + i * 20;
            let name = format!("folder {i}");
            let parent = (id, step);
            let old = (id, step - 1);
            after.push(dir(parent, TOP, &name));
            changes.push(JournalSlot {
                first: old.1.max(1),
                last_directory: Some(true),
                reused: step > 1,
                ..change(parent, true)
            });
            for child in 1..=16 {
                let key = (id + child, step);
                let state = (child + i + i64::from(step)) % 4;
                if state == 0 {
                    continue;
                }
                let dest = if state == 3 { SAFE } else { parent };
                after.push(file(key, dest, &format!("file {}", key.0), child));
                // Some direct children were absent; new arrivals need journal
                // coverage. The remaining old children need targeted reads.
                if step == 1 || state != 2 {
                    changes.push(change(key, false));
                }
            }
        }
        // Supply explicit deletes for children previously outside the repair.
        for r in before.iter().filter(|r| r.entry.parent_id == SAFE.0) {
            changes.push(JournalSlot {
                deleted: true,
                ..change((r.entry.id, r.sequence), false)
            });
        }
        changes.sort_unstable_by_key(|s| s.id);
        let mut reader = Volume::new(None, &after, &changes);
        reader.from = writer::checkpoint(&db)?.unwrap();
        let end = Cursor {
            next_usn: START.next_usn + 65536 * i64::from(step),
            ..START
        };
        reader.end = end;
        reader.fence = end;
        reader.run(&mut db)?;
        assert_eq!(snapshot(&db)?, snapshot(&clean(&after, end)?)?);
        before = after;
    }
    Ok(())
}

#[test]
fn progress_counts_only_collision_subjects_in_the_completed_interval() -> Result<()> {
    let before = original();
    let after = replacement();
    let transient = JournalSlot {
        id: 50,
        deleted: true,
        ..collision()
    };
    let file_only = JournalSlot {
        id: 51,
        directory: false,
        ..transient
    };
    let mut reader = Volume::new(Some(&before), &after, &[collision(), transient, file_only]);
    let mut db = Connection::open_in_memory()?;
    let mut events = BTreeMap::new();
    scan_ntfs(
        &mut db,
        "Q:",
        &mut reader,
        false,
        &AtomicBool::new(false),
        &mut |stage, count| {
            events.insert(stage.to_owned(), count);
        },
    )?;
    assert_eq!(events["Checking changed records"], 3);
    assert_eq!(events["Checking reused directory records"], 2);
    assert_eq!(events["Reused records with a final deletion"], 1);
    assert_eq!(events["Rechecked additional children"], 1);
    assert_eq!(events["Reconciled reused directory records"], 2);
    assert_eq!(snapshot(&db)?, snapshot(&clean(&after, END)?)?);
    Ok(())
}

#[test]
fn extending_replay_covers_new_arrivals_before_advancing_the_checkpoint() -> Result<()> {
    let before = original();
    let after = [
        root(),
        dir(NEW, TOP, "moved again"),
        file((21, 2), NEW, "new child", 3),
        file((22, 4), NEW, "created after original end", 1),
    ];
    let expected = snapshot(&clean(&after, POST)?)?;
    let arrival = change((22, 4), false);
    for stream in [None, Some(before.as_slice())] {
        let mut db = clean(&before, START)?;
        let mut reader = Volume::new(stream, &after, &[collision()]);
        reader.fence = POST;
        reader.tail = vec![change(NEW, true), arrival];
        reader.extended = Some(vec![collision(), arrival]);
        reader.run(&mut db)?;
        assert_eq!(snapshot(&db)?, expected);
        assert!(reader.extended.is_none());
        assert_eq!(reader.requested.iter().filter(|&&id| id == 20).count(), 2);
    }
    Ok(())
}

#[test]
fn unrelated_post_read_activity_is_left_for_the_next_refresh() -> Result<()> {
    let before = [
        root(),
        dir(OLD, TOP, "old"),
        file(UNRELATED, TOP, "unrelated", 1),
    ];
    let after = [
        root(),
        dir(NEW, TOP, "new"),
        file(UNRELATED, TOP, "unrelated", 1),
    ];
    let expected = snapshot(&clean(&after, END)?)?;
    for stream in [None, Some(before.as_slice())] {
        for structural in [false, true] {
            let mut db = clean(&before, START)?;
            let mut reader = Volume::new(stream, &after, &[collision()]);
            reader.fence = POST;
            reader.tail.push(JournalSlot {
                structural,
                ..change(UNRELATED, false)
            });
            reader.run(&mut db)?;
            assert_eq!(snapshot(&db)?, expected);
        }
    }
    Ok(())
}

#[test]
fn cancelled_failed_or_duplicate_child_reads_cannot_delete_or_publish() -> Result<()> {
    let mut before = original().to_vec();
    before.push(file((22, 1), OLD, "missing", 1));
    let after = replacement();
    for fault in [Fault::Cancel, Fault::Disconnect, Fault::Duplicate] {
        for stream in [None, Some(before.as_slice())] {
            let mut reader = Volume::new(stream, &after, &[collision()]);
            reader.fault = Some((21, fault));
            assert_rejected(&before, &mut reader)?;
            assert!(reader.requested.contains(&21), "fault was never reached");
        }
        // Without a saved generation, even a local estimate would publish.
        let mut db = Connection::open_in_memory()?;
        let mut reader = Volume::new(Some(&before), &after, &[collision()]);
        reader.fault = Some((21, fault));
        assert!(reader.run(&mut db).is_err());
        assert!(catalog::summary(&db).is_err());
        assert_eq!(writer::checkpoint(&db)?, None);
    }
    Ok(())
}
