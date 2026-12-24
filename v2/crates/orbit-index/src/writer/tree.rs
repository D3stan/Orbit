use super::{Connection, Entry, ROOT, Result, check};
use anyhow::{Context, ensure};
use rusqlite::params;
use std::{collections::HashMap, sync::atomic::AtomicBool};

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
    pending: usize,
    totals: Totals,
}

#[derive(Default)]
pub(super) struct Tree(HashMap<i64, Folder>);

const STORE: &str = "UPDATE nodes SET bytes=?1,disk=?2,latest=?3,files=?4 WHERE id=?5";

impl Tree {
    pub(super) fn record(&mut self, entry: &Entry) -> Result<()> {
        let target = if entry.is_directory {
            if entry.id != ROOT {
                self.0.entry(entry.parent_id).or_default().pending += 1;
            }
            let folder = self.0.entry(entry.id).or_default();
            folder.parent = Some(if entry.id == ROOT { 0 } else { entry.parent_id });
            folder
        } else {
            self.0.entry(entry.parent_id).or_default()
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
    fn bottom_up(&mut self, cancel: &AtomicBool) -> Result<Vec<i64>> {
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
            if id != ROOT
                && let Some(parent) = self.0[&id].parent
            {
                let folder = self
                    .0
                    .get_mut(&parent)
                    .context("Missing directory accumulator")?;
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

    pub(super) fn roll_up(mut self, db: &Connection, cancel: &AtomicBool) -> Result<Vec<i64>> {
        ensure!(
            self.0.get(&ROOT).is_some_and(|f| f.parent == Some(0)),
            "Missing root directory"
        );
        let mut store = db.prepare(STORE)?;
        let mut incomplete = Vec::new();
        for id in self.bottom_up(cancel)? {
            check(cancel)?;
            let folder = &self.0[&id];
            let Some(parent) = folder.parent else {
                incomplete.push(id);
                continue;
            };
            let t = folder.totals;
            if id != ROOT {
                self.0
                    .get_mut(&parent)
                    .context("Missing directory accumulator")?
                    .totals
                    .add(t)?;
            }
            store.execute(params![t.bytes, t.disk, t.latest, t.files, id])?;
        }
        Ok(incomplete)
    }
}
