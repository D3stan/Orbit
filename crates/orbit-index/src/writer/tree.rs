use super::{Connection, NODE_VALUES, ROOT, Record, Result, check, ntfs, put};
use anyhow::{Context, ensure};
use rusqlite::{OptionalExtension, params};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::AtomicBool,
};

#[derive(Clone, Copy)]
struct Totals {
    bytes: i64,
    disk: i64,
    latest: i64,
    files: i64,
}

impl Default for Totals {
    fn default() -> Self {
        Self {
            bytes: 0,
            disk: 0,
            latest: i64::MIN,
            files: 0,
        }
    }
}

impl Totals {
    fn add(&mut self, other: Self) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(other.bytes)
            .context("Logical size overflow")?;
        self.disk = self
            .disk
            .checked_add(other.disk)
            .context("Allocation overflow")?;
        self.files = self
            .files
            .checked_add(other.files)
            .context("File count overflow")?;
        self.latest = self.latest.max(other.latest);
        Ok(())
    }
}

#[derive(Default)]
struct Folder {
    // A child can be emitted before its parent. None denotes a placeholder.
    parent: Option<i64>,
    sequence: u16,
    // First known parent sequence from a child, even if the directory is
    // emitted later or its own header sequence is unavailable.
    referenced: u16,
    pending: usize,
    totals: Totals,
}

#[derive(Default)]
pub(super) struct Tree(HashMap<i64, Folder>);

const STORE: &str = "UPDATE nodes SET bytes=?1,disk=?2,latest=?3,files=?4 WHERE id=?5";

impl Tree {
    pub(super) fn directory(&self, id: i64) -> Option<u16> {
        let folder = self.0.get(&id)?;
        folder.parent.map(|_| folder.sequence)
    }

    // Only valid before bottom_up: pending and files are still direct counts.
    pub(super) fn children(&self, id: i64) -> usize {
        self.0
            .get(&id)
            .map_or(0, |f| f.pending + f.totals.files as usize)
    }

    pub(super) fn record(&mut self, record: &impl Record) -> Result<()> {
        let entry = record.entry();
        let parent = self
            .0
            .entry(if entry.id == ROOT {
                ROOT
            } else {
                entry.parent_id
            })
            .or_default();
        if let Some(ntfs) = record.ntfs()
            && entry.id != ROOT
            && ntfs.parent_sequence != 0
        {
            ensure!(
                parent.referenced == 0 || parent.referenced == ntfs.parent_sequence,
                "Conflicting NTFS parent references"
            );
            parent.referenced = ntfs.parent_sequence;
        }
        let target = if entry.is_directory {
            if entry.id != ROOT {
                parent.pending += 1;
            }
            let folder = self.0.entry(entry.id).or_default();
            folder.parent = Some(if entry.id == ROOT { 0 } else { entry.parent_id });
            if let Some(ntfs) = record.ntfs() {
                folder.sequence = ntfs.sequence;
            }
            folder
        } else {
            parent
        };
        target.totals.add(Totals {
            bytes: entry.size,
            disk: entry.allocated,
            latest: entry.modified_utc,
            files: i64::from(!entry.is_directory),
        })
    }

    // Iterate leaves first, independently of enumeration order and depth. A
    // parent becomes ready once all its affected children have been visited.
    // Full loads can add totals here. Incremental updates need only the order:
    // their SQL aggregation includes unchanged children outside this tree.
    fn bottom_up(&mut self, cancel: &AtomicBool, roll_up: bool) -> Result<Vec<i64>> {
        let mut order = Vec::with_capacity(self.0.len());
        for (&id, folder) in &self.0 {
            check(cancel)?;
            if folder.pending == 0 {
                order.push(id);
            }
        }
        let mut next = 0;
        while next < order.len() {
            check(cancel)?;
            let id = order[next];
            next += 1;
            let child = &self.0[&id];
            if id != ROOT
                && let Some(parent) = child.parent
            {
                let totals = child.totals;
                let folder = self
                    .0
                    .get_mut(&parent)
                    .context("Missing directory accumulator")?;
                if roll_up {
                    folder.totals.add(totals)?;
                }
                folder.pending -= 1;
                if folder.pending == 0 {
                    order.push(parent);
                }
            }
        }
        ensure!(
            order.len() == self.0.len(),
            "Cycle in indexed parent directories"
        );
        Ok(order)
    }

    pub(super) fn roll_up(
        mut self,
        db: &Connection,
        cancel: &AtomicBool,
        ntfs: bool,
    ) -> Result<Vec<i64>> {
        ensure!(
            self.0.get(&ROOT).is_some_and(|f| f.parent == Some(0)),
            "Missing root directory"
        );
        let mut order = self.bottom_up(cancel, true)?;
        let mut incomplete = Vec::new();

        // Leaf order follows the hash table and scatters writes throughout a
        // large database. Reuse the queue to visit SQLite pages in rowid order.
        order.sort_unstable();
        let mut store = db.prepare(STORE)?;
        let mut directories = ntfs
            .then(|| db.prepare("INSERT INTO ntfs_directories(id,sequence) VALUES(?1,?2)"))
            .transpose()?;
        for id in order {
            check(cancel)?;
            let folder = &self.0[&id];
            if folder.parent.is_none() {
                incomplete.push(id);
                continue;
            }
            if let Some(directories) = &mut directories {
                ensure!(
                    folder.sequence == 0
                        || folder.referenced == 0
                        || folder.sequence == folder.referenced,
                    "Conflicting NTFS directory references"
                );
                directories.execute((id, folder.sequence))?;
            }
            let t = folder.totals;
            store.execute(params![t.bytes, t.disk, t.latest, t.files, id])?;
        }
        Ok(incomplete)
    }
}

#[derive(Default)]
pub(super) struct Affected {
    pub order: Vec<i64>,
    pub removed: Vec<i64>,
    pub moved: Vec<i64>,
}

/// Stage all mutations before resolving parents. A child can move out of a
/// deleted directory, or into a new parent later in the same journal batch.
pub(super) fn apply<E: Record>(
    db: &Connection,
    changed: &[E],
    deleted: &[i64],
    incomplete: Vec<i64>,
    cancel: &AtomicBool,
) -> Result<Affected> {
    if changed.is_empty() && deleted.is_empty() && incomplete.is_empty() {
        return Ok(Affected::default());
    }
    if E::NTFS {
        ntfs::stage(db, changed.iter().filter_map(Record::ntfs), deleted, cancel)?;
    }
    let mut seeds: HashSet<i64> = incomplete.into_iter().collect();
    let mut moved = HashSet::new();
    // Repeated journal entries for the same directory temporarily reset its
    // totals. Compare names even when its intermediate size is below 1 MiB.
    let mut old =
        db.prepare("SELECT parent,CASE WHEN dir=1 THEN name END FROM nodes WHERE id=?1")?;
    let mut remove = db.prepare("DELETE FROM nodes WHERE id=?1")?;
    let mut insert = db.prepare(&format!("INSERT OR REPLACE {NODE_VALUES}"))?;
    let deletes = deleted.iter().map(|&id| (id, None));
    let changes = changed.iter().map(Record::entry).map(|e| (e.id, Some(e)));
    for (id, current) in deletes.chain(changes) {
        check(cancel)?;
        ensure!(
            id != ROOT || current.is_some(),
            "Cannot delete the root directory"
        );
        if let Some((parent, name)) = old
            .query_row([id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()?
        {
            if id != ROOT {
                seeds.insert(parent);
            }
            if let Some(name) = name {
                seeds.insert(id);
                if id != ROOT
                    && current
                        .is_none_or(|e| !e.is_directory || e.parent_id != parent || e.name != name)
                {
                    moved.insert(id);
                }
            }
        }
        if let Some(entry) = current {
            put(&mut insert, entry)?;
            if id != ROOT {
                seeds.insert(entry.parent_id);
            }
            if entry.is_directory {
                seeds.insert(id);
            }
        } else {
            remove.execute([id])?;
        }
    }
    recalculate(db, seeds, moved, cancel)
}

fn recalculate(
    db: &Connection,
    seeds: HashSet<i64>,
    mut moved: HashSet<i64>,
    cancel: &AtomicBool,
) -> Result<Affected> {
    let mut tree = Tree::default();
    let mut removed = Vec::new();
    let mut lookup =
        db.prepare("SELECT parent,size,allocated,modified FROM nodes WHERE id=?1 AND dir=1")?;
    let mut children = db.prepare("SELECT 1 FROM nodes WHERE parent=?1 LIMIT 1")?;
    for mut id in seeds {
        loop {
            check(cancel)?;
            if tree.0.get(&id).is_some_and(|f| f.parent.is_some()) {
                break;
            }
            let parent = lookup
                .query_row([id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        Totals {
                            bytes: r.get(1)?,
                            disk: r.get(2)?,
                            latest: r.get(3)?,
                            files: 0,
                        },
                    ))
                })
                .optional()?;
            let Some((parent, own)) = parent else {
                // Deleted or converted to a file is fine only if no child
                // remains. Never infer that an unseen subtree was deleted.
                ensure!(
                    id != ROOT && !children.exists([id])?,
                    "Missing parent directory in the index"
                );
                removed.push(id);
                break;
            };
            ensure!(
                (id == ROOT) == (parent == 0),
                "Invalid parent for an indexed directory"
            );
            let folder = tree.0.entry(id).or_default();
            folder.parent = Some(parent);
            folder.totals = own;
            if id == ROOT {
                break;
            }
            tree.0.entry(parent).or_default().pending += 1;
            id = parent;
        }
    }

    // Only scan children of dirty directories, using the covering index. Keep
    // the final addition in Rust: SQLite's integer '+' can promote to REAL.
    let order = tree.bottom_up(cancel, false)?;
    let mut aggregate = db.prepare(
        "SELECT coalesce(sum(bytes),0),coalesce(sum(disk),0),max(latest),coalesce(sum(files),0)
         FROM nodes INDEXED BY nodes_parent WHERE parent=?1",
    )?;
    let mut store = db.prepare(STORE)?;
    for &id in &order {
        check(cancel)?;
        let mut t = tree.0[&id].totals;
        t.add(aggregate.query_row([id], |r| {
            Ok(Totals {
                bytes: r.get(0)?,
                disk: r.get(1)?,
                latest: r.get::<_, Option<i64>>(2)?.unwrap_or(i64::MIN),
                files: r.get(3)?,
            })
        })?)?;
        store.execute(params![t.bytes, t.disk, t.latest, t.files, id])?;
    }

    // A nested rename only needs one recursive walk, from its outermost move.
    let mut subtrees = Vec::new();
    if !moved.is_empty() {
        for &id in order.iter().rev() {
            check(cancel)?;
            if tree.0[&id]
                .parent
                .is_some_and(|parent| moved.contains(&parent))
            {
                moved.insert(id);
            } else if moved.contains(&id) {
                subtrees.push(id);
            }
        }
    }
    Ok(Affected {
        order,
        removed,
        moved: subtrees,
    })
}
