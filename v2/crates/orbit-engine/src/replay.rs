//! Reconcile a live file table or saved checkpoint. Everything here reads
//! pre-mutation state. The writer publishes only the final, verified batch.
use super::{
    JournalChurn, MAX_CHANGES, MAX_SPAN, Progress, Reader, Rebuild, TreeChanged, check,
    journal_error,
};
use anyhow::{Result, ensure};
use orbit_core::{Cursor, JournalSlot, NtfsEntry, ROOT};
use orbit_index::writer::Prior;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::AtomicBool,
};

// Limit work even for pathological chains where each reread reveals one more
// replaced directory. Neither bound increases the whole-drive retry budget.
const CHILD_ROUNDS: usize = 8;
const REPLAY_ATTEMPTS: usize = 3;

pub(super) struct Delta {
    pub changed: Vec<NtfsEntry>,
    pub deleted: Vec<i64>,
    pub end: Cursor,
}

fn interval(
    reader: &mut impl Reader,
    from: Cursor,
    to: Cursor,
    cancel: &AtomicBool,
) -> Result<Vec<JournalSlot>> {
    check(cancel)?;
    ensure!(
        to.serial == from.serial && to.journal_id == from.journal_id,
        Rebuild("The volume or NTFS journal changed. Start a new Fast scan.".into())
    );
    ensure!(
        from.next_usn >= 0 && to.next_usn >= from.next_usn,
        Rebuild("The NTFS journal moved backwards. Start a new Fast scan.".into())
    );
    if to.next_usn - from.next_usn > MAX_SPAN {
        return Err(
            anyhow::Error::new(JournalChurn::TooManyChanges).context(Rebuild(
                "The NTFS journal interval exceeded 256 MiB.".into(),
            )),
        );
    }
    let slots = reader.changed(from, to, cancel).map_err(journal_error)?;
    check(cancel)?;
    ensure!(slots.len() <= MAX_CHANGES, "Oversized reader response");
    ensure!(
        slots.windows(2).all(|p| p[0].id < p[1].id),
        "Reader returned unordered or duplicate journal slots"
    );
    Ok(slots)
}

// Once a replay starts on a live session, later captures must be monotonic.
// A stale saved checkpoint may require a rebuild; a change while reading the
// live interval must never silently restart on a different journal.
fn recapture(reader: &mut impl Reader, end: Cursor, cancel: &AtomicBool) -> Result<Cursor> {
    check(cancel)?;
    let latest = reader.capture(cancel).map_err(journal_error)?;
    ensure!(
        latest.serial == end.serial
            && latest.journal_id == end.journal_id
            && latest.next_usn >= end.next_usn,
        "The volume or journal changed during the targeted read. No changes were saved."
    );
    Ok(latest)
}

// None means a *completed* read omitted the requested record. Never construct
// a batch from a partial response, or infer disappearance from a parent delete.
type Records = BTreeMap<i64, Option<NtfsEntry>>;

fn read_batch(
    reader: &mut impl Reader,
    ids: &[i64],
    cancel: &AtomicBool,
    records: &mut Records,
) -> Result<()> {
    check(cancel)?;
    let entries = reader.read_many(ids, cancel)?;
    check(cancel)?;
    let mut missing: BTreeSet<_> = ids.iter().copied().collect();
    for record in entries {
        let id = record.entry.id;
        ensure!(missing.remove(&id), "Reader returned an unexpected ID");
        records.insert(id, Some(record));
    }
    ensure!(
        !missing.contains(&ROOT),
        "Reader could not confirm the volume root"
    );
    records.extend(missing.into_iter().map(|id| (id, None)));
    Ok(())
}

fn directory(record: &Option<NtfsEntry>) -> Option<u16> {
    record
        .as_ref()
        .filter(|r| r.entry.is_directory)
        .map(|r| r.sequence)
}

fn report_collisions(slots: &[JournalSlot], progress: &mut Progress<'_>) -> u64 {
    let mut conflicts = 0;
    let mut deleted = 0;
    let mut ambiguous = 0;
    for slot in slots.iter().filter(|s| s.reused && s.directory) {
        conflicts += 1;
        deleted += u64::from(slot.deleted);
        ambiguous += u64::from(slot.ambiguous);
    }
    progress("Checking reused directory records", conflicts);
    if deleted != 0 {
        progress("Reused records with a final deletion", deleted);
    }
    if ambiguous != 0 {
        progress("Reused records with uncertain identity", ambiguous);
    }
    conflicts
}

#[derive(Default)]
struct Batch {
    records: Records,
    old_dirs: BTreeMap<i64, u16>,
    reused: BTreeSet<i64>,
    // Every directory at risk, extra child and surviving parent. A later
    // identity or structural change here requires a new journal interval.
    guarded: BTreeSet<i64>,
    replaced: usize,
}

impl Batch {
    fn read(
        prior: &Prior<'_>,
        reader: &mut impl Reader,
        slots: &[JournalSlot],
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let mut batch = Self::default();
        let mut ids: Vec<_> = slots.iter().map(|s| s.id).collect();
        let mut examined = 0;
        let mut repaired = BTreeSet::new();
        for round in 0..=CHILD_ROUNDS {
            read_batch(reader, &ids, cancel, &mut batch.records)?;
            let mut expand = BTreeSet::new();
            for (i, &id) in ids.iter().enumerate() {
                check(cancel)?;
                let before = prior.directory(id)?;
                let current = &batch.records[&id];
                let after = directory(current);
                let slot = (round == 0).then(|| slots[i]);
                if let Some(old) = before {
                    batch.old_dirs.insert(id, old);
                }
                if before.is_some() || after.is_some() || slot.is_some_and(|s| s.directory) {
                    batch.guarded.insert(id);
                    if slot.is_some_and(|s| s.reused || before.is_some_and(|old| old < s.last)) {
                        batch.reused.insert(id);
                        repaired.insert(id);
                    }
                }
                if let Some(r) = current
                    && id != ROOT
                {
                    batch.guarded.insert(r.entry.parent_id);
                }
                // The baseline may have seen *any* generation in the interval.
                // Only a surviving directory of the same generation may retain
                // its subtree unexamined. A move alone keeps its descendants.
                if before.is_some() && before != after {
                    ensure!(id != ROOT, "The NTFS root directory changed identity");
                    expand.insert(id);
                    repaired.insert(id);
                }
            }
            if expand.is_empty() {
                break;
            }
            batch.replaced += expand.len();
            let Some(children) = prior.children(&expand, MAX_CHANGES - examined, cancel)? else {
                return Err(journal_error(JournalChurn::TooManyChanges.into()));
            };
            examined += children.len();
            // A child in the journal was read in round zero. It still needs
            // the same race check as one discovered by this lookup.
            batch.guarded.extend(children.iter().copied());
            ids = children
                .into_iter()
                .filter(|id| !batch.records.contains_key(id))
                .collect();
            if ids.is_empty() {
                break;
            }
            ensure!(
                round < CHILD_ROUNDS,
                Rebuild("NTFS directory repair exceeded its depth limit.".into())
            );
            if ids.len() > MAX_CHANGES - batch.records.len() {
                return Err(journal_error(JournalChurn::TooManyChanges.into()));
            }
            ids.sort_unstable();
        }
        // A moved or newly created child may have no old edge to look up.
        for r in batch.records.values().flatten() {
            if repaired.contains(&r.entry.parent_id) {
                batch.guarded.insert(r.entry.id);
            }
        }
        Ok(batch)
    }

    fn interferes(&self, slot: &JournalSlot, prior: &Prior<'_>) -> Result<bool> {
        // Data-only writes can be observed on the next refresh. A file slot
        // acquiring directory evidence is sensitive even if it used to be a file.
        if !(self.guarded.contains(&slot.id)
            || (slot.directory && self.records.contains_key(&slot.id)))
        {
            return Ok(false);
        }
        if slot.structural || slot.reused || slot.ambiguous || slot.deleted {
            return Ok(true);
        }
        let expected = match self.records.get(&slot.id) {
            Some(record) => record.as_ref().map(|r| r.sequence),
            None => prior.directory(slot.id)?,
        };
        let is_dir = self
            .records
            .get(&slot.id)
            .is_none_or(|r| directory(r).is_some());
        Ok(expected != Some(slot.last) || slot.last_directory.is_some_and(|dir| dir != is_dir))
    }

    fn validate(
        &self,
        prior: &Prior<'_>,
        slots: &[JournalSlot],
        cancel: &AtomicBool,
    ) -> Result<()> {
        let mut mismatch = None;
        for s in slots {
            check(cancel)?;
            let record = &self.records[&s.id];
            if !self.guarded.contains(&s.id) {
                continue;
            }
            // The journal can report a slot occupied by an entirely transient
            // directory. Require a definite endpoint even when no row remains.
            ensure!(
                !s.ambiguous
                    && s.first != 0
                    && s.last != 0
                    && (!s.reused || s.first < s.last)
                    && self.old_dirs.get(&s.id).is_none_or(|&old| {
                        old != 0
                            && old <= s.last
                            && !(old == s.last && s.last_directory == Some(false))
                    }),
                Rebuild("The NTFS journal could not establish a directory's identity.".into())
            );
            ensure!(
                s.id != ROOT || (!s.reused && !s.deleted),
                "Invalid NTFS root lifecycle"
            );
            let agrees = match record {
                Some(r) => {
                    if r.sequence == s.last {
                        ensure!(
                            s.last_directory
                                .is_none_or(|dir| dir == r.entry.is_directory)
                                && (!s.directory || s.reused || r.entry.is_directory),
                            Rebuild("NTFS type evidence changed within one generation.".into())
                        );
                    }
                    !s.deleted && r.sequence == s.last
                }
                None => s.deleted,
            };
            if !agrees {
                // A separate, successfully resolved collision cannot turn an
                // unrelated tree race into permission to save an estimate.
                mismatch = Some(mismatch.unwrap_or(true) && self.reused.contains(&s.id));
            }
        }
        for (&id, current) in &self.records {
            check(cancel)?;
            if let Some(&old) = self.old_dirs.get(&id) {
                // A different type in the same generation, an unknown sequence,
                // or a backwards transition cannot prove continuity.
                ensure!(
                    old != 0
                        && current.as_ref().is_none_or(|r| {
                            r.sequence > old || (r.sequence == old && r.entry.is_directory)
                        }),
                    Rebuild("Cannot confirm a changed NTFS directory generation.".into())
                );
            }
            let Some(r) = current else { continue };
            ensure!(r.sequence != 0, TreeChanged);
            if id == ROOT {
                ensure!(
                    r.entry.is_directory && r.entry.parent_id == 0,
                    "Invalid NTFS root"
                );
                continue;
            }
            let parent = r.entry.parent_id;
            let sequence = match self.records.get(&parent) {
                Some(record) => directory(record),
                None => prior.directory(parent)?,
            };
            ensure!(
                r.parent_sequence != 0 && sequence == Some(r.parent_sequence),
                TreeChanged
            );
        }
        match mismatch {
            Some(true) => Err(journal_error(JournalChurn::DirectoryReused.into())),
            Some(false) => Err(TreeChanged.into()),
            None => Ok(()),
        }
    }

    fn finish(self, end: Cursor) -> Delta {
        let mut changed = Vec::new();
        let mut deleted = Vec::new();
        for (id, record) in self.records {
            match record {
                Some(r) => changed.push(r),
                None => deleted.push(id),
            }
        }
        Delta {
            changed,
            deleted,
            end,
        }
    }
}

/// `latest` also protects a final estimate against a regression behind any
/// observed post-read cursor. It is never used to advance a saved checkpoint.
pub(super) fn collect(
    reader: &mut impl Reader,
    prior: &Prior<'_>,
    start: Cursor,
    latest: &mut Cursor,
    cancel: &AtomicBool,
    progress: &mut Progress<'_>,
) -> Result<Delta> {
    check(cancel)?;
    *latest = reader.capture(cancel).map_err(journal_error)?;
    for attempt in 1..=REPLAY_ATTEMPTS {
        let end = *latest;
        let slots = interval(reader, start, end, cancel)?;
        if slots.is_empty() {
            return Ok(Batch::default().finish(end));
        }
        progress("Checking changed records", slots.len() as u64);
        let conflicts = report_collisions(&slots, progress);
        let batch = match Batch::read(prior, reader, &slots, cancel) {
            Ok(batch) => batch,
            Err(error) if error.is::<TreeChanged>() && attempt < REPLAY_ATTEMPTS => {
                // The helper returned a complete typed race reply. A partial
                // stream or I/O failure is terminal, never evidence of churn.
                *latest = recapture(reader, end, cancel)?;
                progress("Rechecking changed directories", 0);
                continue;
            }
            Err(error) => return Err(error),
        };
        progress(
            "Rechecked additional children",
            (batch.records.len() - slots.len()) as u64,
        );
        *latest = recapture(reader, end, cancel)?;
        if *latest != end {
            let tail = interval(reader, end, *latest, cancel)?;
            let mut interference = 0;
            let mut only_reuse = true;
            for slot in &tail {
                check(cancel)?;
                if batch.interferes(slot, prior)? {
                    interference += 1;
                    only_reuse &= batch.reused.contains(&slot.id) && !slot.ambiguous;
                }
            }
            if interference != 0 {
                progress("Records changed during repair", interference);
                if attempt == REPLAY_ATTEMPTS {
                    if !only_reuse {
                        return Err(TreeChanged.into());
                    }
                    batch.validate(prior, &slots, cancel)?;
                    return Err(journal_error(JournalChurn::DirectoryReused.into()));
                }
                // Replay the entire extended interval from the original cursor.
                // No need to reread the full MFT or request elevation again.
                progress("Rechecking changes during repair", 0);
                continue;
            }
        }
        if let Err(error) = batch.validate(prior, &slots, cancel) {
            if attempt < REPLAY_ATTEMPTS
                && (error.is::<TreeChanged>() || error.is::<JournalChurn>())
            {
                progress("Rechecking changed directories", 0);
                continue;
            }
            return Err(error);
        }
        progress("Checked replaced or removed folders", batch.replaced as u64);
        progress("Reconciled reused directory records", conflicts);
        check(cancel)?;
        return Ok(batch.finish(end));
    }
    unreachable!("at least one replay attempt")
}
