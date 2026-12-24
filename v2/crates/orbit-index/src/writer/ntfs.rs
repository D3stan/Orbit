use super::{
    Connection, Cursor, NtfsEntry, ROOT, Result, check, checkpoint, table_exists, tree::Tree,
};
use anyhow::{Context, ensure};
use rusqlite::OptionalExtension;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write,
    sync::atomic::AtomicBool,
};

pub(super) fn create(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE ntfs_directories(id INTEGER PRIMARY KEY, sequence INTEGER NOT NULL)",
    )?;
    if !crate::history_has_sequence(db)? {
        // Retain compatible older snapshots, whose identity is just ID + path.
        db.execute_batch("ALTER TABLE history ADD COLUMN sequence INTEGER")?;
    }
    Ok(())
}

/// A legacy Fast scan remains readable but needs a fresh MFT before replay.
pub fn ntfs_checkpoint(db: &Connection) -> Result<Option<Cursor>> {
    let cursor = checkpoint(db)?;
    if cursor.is_none() || !table_exists(db, "ntfs_directories")? {
        return Ok(None);
    }
    Ok(cursor)
}

/// Read-only view of the tree before this replay. Hold the scan lock from
/// `saved` through `update_ntfs`; staged views live only during catch-up.
pub struct Prior<'a> {
    db: &'a Connection,
    staged: Option<&'a Tree>,
}

impl<'a> Prior<'a> {
    pub fn saved(db: &'a Connection) -> Result<Self> {
        ntfs_checkpoint(db)?.context("Missing generation-aware NTFS checkpoint")?;
        Ok(Self { db, staged: None })
    }

    pub(super) fn staged(db: &'a Connection, tree: &'a Tree) -> Self {
        Self {
            db,
            staged: Some(tree),
        }
    }

    /// Some(0) is a directory whose sequence was unavailable. It cannot prove
    /// that this occupant of the slot is the same one seen during replay.
    pub fn directory(&self, id: i64) -> Result<Option<u16>> {
        if let Some(tree) = self.staged {
            return Ok(tree.directory(id));
        }
        Ok(self
            .db
            .prepare_cached(LOOKUP)?
            .query_row([id], |r| r.get(0))
            .optional()?)
    }

    /// Return every old direct child in the round or none of them on overflow.
    pub fn children(
        &self,
        parents: &BTreeSet<i64>,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<i64>>> {
        check(cancel)?;
        let mut children = Vec::new();
        if let Some(tree) = self.staged {
            // No indexes yet. Check exact counts first and do at most one
            // table scan for the entire round, even above SQLite's bind limit.
            let mut count = 0;
            let mut ids = String::new();
            for &id in parents {
                check(cancel)?;
                let n = tree.children(id);
                if n == 0 {
                    continue;
                }
                if n > limit - count {
                    return Ok(None);
                }
                count += n;
                // Only decimal i64 values enter the SQL text.
                write!(ids, "{id},")?;
            }
            if count != 0 {
                ids.pop();
                let mut stmt = self.db.prepare(&format!(
                    "SELECT id FROM nodes WHERE parent IN ({ids}) AND id<>5"
                ))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    check(cancel)?;
                    children.push(row.get(0)?);
                }
                ensure!(children.len() == count, "Incomplete NTFS child lookup");
            }
        } else {
            let mut stmt = self.db.prepare(CHILDREN)?;
            for &id in parents {
                check(cancel)?;
                let mut rows = stmt.query([id])?;
                while let Some(row) = rows.next()? {
                    check(cancel)?;
                    if children.len() == limit {
                        return Ok(None);
                    }
                    children.push(row.get(0)?);
                }
            }
        }
        Ok(Some(children))
    }
}

const LOOKUP: &str = "SELECT sequence FROM ntfs_directories WHERE id=?1";
const CHILDREN: &str = "SELECT id FROM nodes INDEXED BY nodes_parent WHERE parent=?1 AND id<>5";

/// Stage only identities first. The old children are still queryable through
/// nodes_parent, while sequence checks see all final parents in any batch order.
pub(super) fn stage<'a>(
    db: &Connection,
    changed: impl Iterator<Item = &'a NtfsEntry>,
    deleted: &[i64],
    cancel: &AtomicBool,
) -> Result<()> {
    let mut lookup = db.prepare(LOOKUP)?;
    let mut remove = db.prepare("DELETE FROM ntfs_directories WHERE id=?1")?;
    let mut store =
        db.prepare("INSERT OR REPLACE INTO ntfs_directories(id,sequence) VALUES(?1,?2)")?;
    let mut covered = HashSet::new();
    let mut replaced = Vec::new();
    let mut parents = HashMap::new();
    for &id in deleted {
        check(cancel)?;
        ensure!(covered.insert(id), "Duplicate NTFS deletion");
        remove.execute([id])?;
    }
    for current in changed {
        check(cancel)?;
        let id = current.entry.id;
        ensure!(covered.insert(id), "Duplicate NTFS change");
        if current.entry.is_directory {
            let old = lookup.query_row([id], |r| r.get::<_, u16>(0)).optional()?;
            if old != Some(current.sequence) || current.sequence == 0 {
                replaced.push(id);
                store.execute((id, current.sequence))?;
            }
        } else {
            remove.execute([id])?;
        }
        if id != ROOT {
            let expected = current.parent_sequence;
            ensure!(
                expected != 0
                    && *parents.entry(current.entry.parent_id).or_insert(expected) == expected,
                "Unknown or conflicting NTFS parent sequence"
            );
        }
    }
    let mut children = db.prepare(CHILDREN)?;
    for id in replaced {
        check(cancel)?;
        let mut rows = children.query([id])?;
        while let Some(row) = rows.next()? {
            check(cancel)?;
            ensure!(
                covered.contains(&row.get::<_, i64>(0)?),
                "Unverified child of a replaced NTFS directory"
            );
        }
    }
    for (id, expected) in parents {
        check(cancel)?;
        let sequence = lookup.query_row([id], |r| r.get::<_, u16>(0)).optional()?;
        ensure!(sequence == Some(expected), "NTFS parent sequence changed");
    }
    Ok(())
}
