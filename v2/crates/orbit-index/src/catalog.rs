//! Read committed indexes without consulting the live file system. Each request
//! keeps one SQLite snapshot through the last ancestor lookup.

use crate::storage;
use anyhow::{Context, Result, ensure};
use orbit_core::{Item, ROOT, Summary};
use rusqlite::{Connection, OptionalExtension, Row, Statement};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

const COLUMNS: &str = "id,parent,name,dir,bytes,disk,latest,files,reparse";

pub fn volumes() -> Result<Vec<Summary>> {
    let mut result = Vec::new();
    for volume in storage::roots()? {
        // An unavailable or incomplete index shouldn't hide other volumes.
        if let Ok(summary) = storage::open(&volume, false).and_then(|db| summary(&db)) {
            result.push(summary);
        }
    }
    result.sort_by_cached_key(|s| s.volume.to_uppercase());
    Ok(result)
}

fn summary(db: &Connection) -> Result<Summary> {
    let tx = db.unchecked_transaction()?;
    Ok(tx.query_row(
        "SELECT root,scanned,skipped,journal IS NOT NULL,bytes,disk,files
         FROM meta JOIN nodes ON nodes.id=? LIMIT 1",
        [ROOT],
        |row| {
            Ok(Summary {
                volume: row.get(0)?,
                scanned: row.get(1)?,
                skipped: row.get(2)?,
                journal: row.get(3)?,
                bytes: row.get(4)?,
                allocated: row.get(5)?,
                files: row.get(6)?,
            })
        },
    )?)
}

pub fn get(db: &Connection, id: i64) -> Result<Item> {
    let tx = db.unchecked_transaction()?;
    let mut paths = Paths::new(&tx)?;
    let mut stmt = tx.prepare(&format!("SELECT {COLUMNS} FROM nodes WHERE id=?"))?;
    let mut rows = stmt.query([id])?;
    paths.read(
        rows.next()?
            .with_context(|| format!("Item {id} is not in the current index"))?,
    )
}

struct Paths<'db> {
    folders: HashMap<i64, String>,
    lookup: Statement<'db>,
}

impl<'db> Paths<'db> {
    fn new(db: &'db Connection) -> Result<Self> {
        let mut root: String = db
            .query_row("SELECT root FROM meta LIMIT 1", [], |row| row.get(0))
            .optional()?
            .context("Index has no recorded root")?;
        if root.len() == 2 && root.ends_with(':') {
            root.push('\\');
        }
        Ok(Self {
            folders: HashMap::from([(ROOT, root)]),
            lookup: db.prepare("SELECT parent,name FROM nodes WHERE id=? AND dir=1")?,
        })
    }

    fn read(&mut self, row: &Row<'_>) -> Result<Item> {
        let id: i64 = row.get(0)?;
        let parent: i64 = row.get(1)?;
        let name: String = row.get(2)?;
        let is_directory = row.get(3)?;
        let path = if id == ROOT {
            self.folders[&ROOT].clone()
        } else {
            let mut path = self.directory(parent)?.to_owned();
            append(&mut path, &name);
            if is_directory {
                self.folders.insert(id, path.clone());
            }
            path
        };
        Ok(Item {
            id: id.to_string(),
            parent_id: parent.to_string(),
            name,
            path,
            is_directory,
            bytes: row.get(4)?,
            allocated: row.get(5)?,
            modified_utc: row.get(6)?,
            files: row.get(7)?,
            reparse: row.get(8)?,
        })
    }

    fn directory(&mut self, parent: i64) -> Result<&str> {
        if !self.folders.contains_key(&parent) {
            let mut id = parent;
            let mut seen = HashSet::new();
            let mut names = Vec::new();
            while !self.folders.contains_key(&id) {
                ensure!(
                    seen.insert(id),
                    "Cycle in indexed parent directories at {id}"
                );
                let (next, name) = self
                    .lookup
                    .query_row([id], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))
                    .optional()?
                    .with_context(|| format!("Missing indexed parent directory {id}"))?;
                names.push(name);
                id = next;
            }
            // Only retain requested paths: caching every intermediate prefix of a
            // very deep result would take quadratic space.
            let mut path = self.folders[&id].clone();
            for name in names.iter().rev() {
                append(&mut path, name);
            }
            self.folders.insert(parent, path);
        }
        Ok(&self.folders[&parent])
    }
}

fn append(path: &mut String, name: &str) {
    if !path.ends_with('\\') {
        path.push('\\');
    }
    path.push_str(name);
}
