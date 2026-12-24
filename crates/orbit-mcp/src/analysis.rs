//! Read-only analyses of the caller's pinned, access-filtered index snapshot.

mod categories;
mod scope;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, ensure};
use categories::Kind;
use orbit_core::{Item, ROOT, Search};
use rusqlite::Connection;
use scope::Scope;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
};

#[derive(Default)]
struct Total {
    count: usize,
    bytes: i64,
    allocated: i64,
}

impl Total {
    fn add(&mut self, bytes: i64, allocated: i64) -> Result<()> {
        ensure!(bytes >= 0 && allocated >= 0, "Invalid indexed size");
        self.count += 1;
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .context("Logical size overflow")?;
        self.allocated = self
            .allocated
            .checked_add(allocated)
            .context("Allocation overflow")?;
        Ok(())
    }
}

type Groups = HashMap<&'static str, Total>;

fn groups(groups: Groups, allocated: bool, count: &str) -> Vec<Value> {
    let mut rows: Vec<_> = groups.into_iter().collect();
    rows.sort_unstable_by_key(|(category, t)| {
        (
            Reverse(if allocated { t.allocated } else { t.bytes }),
            *category,
        )
    });
    rows.into_iter().map(|(category, t)| {
        json!({"category":category, (count):t.count, "bytes":t.bytes, "allocated":t.allocated})
    }).collect()
}

pub fn file_types(db: &Connection, within: i64, allocated: bool) -> Result<Value> {
    let mut scope = Scope::new(db, within, &[])?;
    let mut totals = Groups::new();
    // Reparse files count once like any other indexed file; never follow links.
    let mut stmt = db.prepare("SELECT parent,name,bytes,disk FROM nodes WHERE dir=0")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if scope.visible(row.get(0)?)? {
            let name = row.get_ref(1)?.as_str()?;
            scope::validate(name)?;
            totals
                .entry(categories::file_type(name))
                .or_default()
                .add(row.get(2)?, row.get(3)?)?;
        }
    }
    let items = groups(totals, allocated, "files");
    Ok(json!({"total":items.len(), "hasMore":false, "items":items}))
}

// SQLite's temp store is in memory for these connections. Keep a bounded heap
// of numeric keys instead of sorting every hit, even for a very large offset.
type Key = (Reverse<i64>, i64);
const MAX_RANK: usize = 65536;
const MAX_DISK_NAMES: usize = 4096;

#[derive(Default)]
struct Matches {
    groups: Groups,
    best: BinaryHeap<Key>,
    disk_names: HashMap<String, usize>,
}

impl Matches {
    fn remember_disk(&mut self, name: &str) {
        let name = name.to_lowercase();
        if let Some(count) = self.disk_names.get_mut(&name) {
            *count += 1;
        } else if self.disk_names.len() < MAX_DISK_NAMES {
            self.disk_names.insert(name, 1);
        }
    }

    fn consider(&mut self, key: Key, rank: usize) {
        if self.best.len() < rank {
            self.best.push(key);
        } else if key < *self.best.peek().unwrap() {
            *self.best.peek_mut().unwrap() = key;
        }
    }
}

struct Query {
    allocated: bool,
    min_bytes: i64,
    now: i64,
}

impl Query {
    fn scan(
        &self,
        db: &Connection,
        scope: &mut Scope,
        after: Option<Key>,
        rank: usize,
        protect: bool,
    ) -> Result<Matches> {
        let mut matches = Matches::default();
        let mut scan = db.prepare(
            "SELECT name,dir,parent,id,bytes,disk,latest,reparse FROM nodes WHERE id<>?",
        )?;
        let mut rows = scan.query([ROOT])?;
        while let Some(row) = rows.next()? {
            let name = row.get_ref(0)?.as_str()?;
            let dir = row.get::<_, bool>(1)?;
            let parent = row.get(2)?;
            if row.get::<_, bool>(7)?
                || scope::ambiguous(name)
                || if dir {
                    categories::protected_dir(&categories::lower(name))
                } else {
                    categories::protected_file(name)
                }
            {
                if protect {
                    scope.protect(parent)?;
                }
                continue;
            }
            let kind = if dir {
                scope.directory(row.get(3)?, parent, name)?
            } else {
                let Some(kind) = categories::file(name, self.now, row.get(6)?) else {
                    continue;
                };
                if protect && kind == Kind::VirtualDisk {
                    scope.protect(parent)?;
                }
                scope.eligible(parent)?.then_some(kind)
            };
            let Some(kind) = kind else { continue };
            scope::validate(name)?;
            if kind == Kind::VirtualDisk {
                matches.remember_disk(name);
            }
            let bytes = row.get(4)?;
            let disk = row.get(5)?;
            let size = if self.allocated { disk } else { bytes };
            if size < self.min_bytes || (bytes == 0 && disk == 0) {
                continue;
            }
            matches
                .groups
                .entry(kind.category())
                .or_default()
                .add(bytes, disk)?;
            let key = (Reverse(size), row.get(3)?);
            if after.is_none_or(|cursor| key > cursor) {
                matches.consider(key, rank);
            }
        }
        Ok(matches)
    }

    fn items(
        &self,
        db: &Connection,
        scope: &mut Scope,
        matches: Matches,
        offset: usize,
    ) -> Result<Vec<Value>> {
        let mut stmt = db.prepare(
            "SELECT parent,name,dir,bytes,disk,latest,files FROM nodes WHERE id=? AND reparse=0",
        )?;
        let mut items = Vec::new();
        let mut disks = Vec::new();
        for (_, id) in matches.best.into_sorted_vec().into_iter().skip(offset) {
            let mut rows = stmt.query([id])?;
            let row = rows.next()?.context("Missing cleanup candidate")?;
            let parent = row.get::<_, i64>(0)?;
            let name: String = row.get(1)?;
            let is_directory = row.get(2)?;
            let modified_utc = row.get(5)?;
            let kind = if is_directory {
                scope.directory(id, parent, &name)?
            } else {
                categories::file(&name, self.now, modified_utc)
            }
            .context("Invalid cleanup candidate")?;
            let (reason, confidence, review) = kind.advice();
            let item = Item {
                id: id.to_string(),
                parent_id: parent.to_string(),
                path: scope.path(parent, &name)?,
                name,
                is_directory,
                bytes: row.get(3)?,
                allocated: row.get(4)?,
                modified_utc,
                files: row.get(6)?,
                reparse: false,
            };
            let mut result = serde_json::to_value(&item)?;
            result["category"] = kind.category().into();
            result["reason"] = reason.into();
            result["confidence"] = confidence.into();
            result["review"] = review.into();
            result["ageDays"] = categories::age(self.now, modified_utc).into();
            if kind == Kind::VirtualDisk {
                disks.push((items.len(), item.name.to_lowercase()));
            }
            items.push(result);
        }
        // Only exceptionally large VM inventories need a second name pass.
        // In that case bound the counts by the names on this page.
        let mut counts = matches.disk_names;
        if disks.iter().any(|(_, name)| !counts.contains_key(name)) {
            counts = disks.iter().map(|(_, name)| (name.clone(), 0)).collect();
            let mut stmt = db.prepare("SELECT name,parent FROM nodes WHERE dir=0 AND reparse=0")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let name = row.get_ref(0)?.as_str()?;
                if categories::file(name, self.now, 0) == Some(Kind::VirtualDisk)
                    && let Some(count) = counts.get_mut(&name.to_lowercase())
                    && scope.eligible(row.get(1)?)?
                {
                    *count += 1;
                }
            }
        }
        for (index, name) in disks {
            let count = counts[&name];
            if count > 1 {
                let reason = Kind::VirtualDisk.advice().0;
                items[index]["sameNameCount"] = count.into();
                items[index]["reason"] = format!("{reason}. {count} disks in scope share this filename; contents have not been compared.").into();
            }
        }
        Ok(items)
    }
}

pub fn cleanup(
    db: &Connection,
    within: i64,
    allocated: bool,
    search: &Search,
    now: i64,
    protected: &[i64],
) -> Result<Value> {
    let Search {
        min_bytes,
        limit,
        mut offset,
        ..
    } = *search;
    ensure!((1..=500).contains(&limit), "Invalid page size");
    let mut scope = Scope::new(db, within, protected)?;
    let query = Query {
        allocated,
        min_bytes,
        now,
    };
    let rank = |skip: usize| skip.saturating_add(limit).min(MAX_RANK);
    let mut matches = query.scan(db, &mut scope, None, rank(offset), true)?;
    // An enclosing folder may have been ranked before we saw its first VM,
    // protected entry or reparse point. Reconsider the remaining descendants.
    if scope.finish_protection(protected.len()) {
        matches = query.scan(db, &mut scope, None, rank(offset), false)?;
    }
    let total: usize = matches.groups.values().map(|t| t.count).sum();
    let more = offset.saturating_add(limit) < total;
    // For unusually deep pages advance in bounded runs, retaining only the
    // previous cutoff. Never allocate proportional to a caller-supplied offset.
    while offset < total && offset.saturating_add(limit) > MAX_RANK {
        let step = offset.min(MAX_RANK);
        let cursor = matches.best.into_sorted_vec()[step - 1];
        offset -= step;
        matches = query.scan(db, &mut scope, Some(cursor), rank(offset), false)?;
    }
    let summary = groups(std::mem::take(&mut matches.groups), allocated, "count");
    let items = if offset < total {
        query.items(db, &mut scope, matches, offset)?
    } else {
        Vec::new()
    };
    Ok(
        json!({"items":items, "total":total, "hasMore":more, "groups":summary,
        "reviewOnly":true, "note":"Indexed sizes are not a prediction of freed space. Verify current use and backups before making changes."}),
    )
}
