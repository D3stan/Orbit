//! Read committed indexes without consulting the live file system. Each request
//! keeps one SQLite snapshot through the last ancestor lookup.

use crate::storage;
use anyhow::{Context, Result, ensure};
use orbit_core::{Change, Comparison, Item, ROOT, Search, Summary};
use rusqlite::{Connection, OptionalExtension, Row, Statement, ToSql};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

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

pub fn summary(db: &Connection) -> Result<Summary> {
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

/// Return direct children when a parent is provided, or search the entire
/// index. Offsets always count matches in descending size, ascending ID order.
pub fn search(db: &Connection, query: &Search) -> Result<Vec<Item>> {
    let parent = query
        .parent
        .as_deref()
        .map(str::parse::<i64>)
        .transpose()
        .context("Invalid parent ID")?;
    let limit = match query.limit {
        0 => 100,
        n => n.min(500),
    };
    if (query.files_only && query.folders_only) || query.offset > i64::MAX as usize {
        return Ok(Vec::new());
    }

    let tx = db.unchecked_transaction()?;
    let mut paths = Paths::new(&tx)?;
    let mut sql = format!("SELECT {COLUMNS} FROM nodes");
    let mut args: Vec<&dyn ToSql> = vec![&ROOT];
    // SQLite LIKE only folds ASCII and has a pattern size limit. Stream other
    // queries in index order, counting matches in Rust before applying offset.
    let native = query.query.is_ascii() && query.query.len() <= 512 && !query.query.contains('\0');
    if native && !query.query.is_empty() && parent.is_none() && query.min_bytes <= 0 {
        // Full substring scan: avoid a random table lookup for every name.
        sql.push_str(" NOT INDEXED");
    }
    sql.push_str(" WHERE id<>?");
    if let Some(id) = &parent {
        sql.push_str(" AND parent=?");
        args.push(id);
    }
    if query.min_bytes > 0 {
        sql.push_str(" AND bytes>=?");
        args.push(&query.min_bytes);
    }
    if query.folders_only {
        sql.push_str(" AND dir=1");
    } else if query.files_only {
        sql.push_str(" AND dir=0");
    }
    if query.before_utc != 0 {
        sql.push_str(" AND latest>0 AND latest<?");
        args.push(&query.before_utc);
    }
    let pattern;
    if native && !query.query.is_empty() {
        pattern = format!(
            "%{}%",
            query
                .query
                .replace('!', "!!")
                .replace('%', "!%")
                .replace('_', "!_")
        );
        sql.push_str(" AND name LIKE ? ESCAPE '!'");
        args.push(&pattern);
    }
    sql.push_str(" ORDER BY bytes DESC,id ASC");
    if native {
        sql.push_str(" LIMIT ? OFFSET ?");
        args.push(&limit);
        args.push(&query.offset);
    }
    let mut stmt = tx.prepare(&sql)?;
    let mut rows = stmt.query(args.as_slice())?;
    let needle = (!native).then(|| fold(&query.query));
    let mut skip = query.offset;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(needle) = &needle {
            let name = row.get_ref(2)?.as_str()?;
            if (!needle.is_ascii() && name.is_ascii()) || !fold(name).contains(needle) {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
        }
        items.push(paths.read(row)?);
        if items.len() == limit {
            break;
        }
    }
    Ok(items)
}

// Use one character per input character. Expansions such as ß -> SS would
// make a search for the literal character match unrelated ASCII names.
fn fold(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            let mut upper = ch.to_uppercase();
            let first = upper.next().unwrap();
            if upper.next().is_none() { first } else { ch }
        })
        .collect()
}

/// Largest children first, with each directory preceding its descendants.
/// Divide each level's width among visible folders in proportion to their size
/// so a single wide directory can't crowd out all the deeper rings of the map.
pub fn tree(db: &Connection, parent: i64, depth: usize, budget: usize) -> Result<Vec<Item>> {
    if depth == 0 || budget == 0 {
        return Ok(Vec::new());
    }
    let tx = db.unchecked_transaction()?;
    let mut paths = Paths::new(&tx)?;
    let mut children = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM nodes WHERE parent=? AND id<>? ORDER BY bytes DESC,id ASC LIMIT ?"
    ))?;
    let width = budget.div_ceil(depth) as f64;
    let mut items = Vec::new();
    let mut pending = BTreeMap::from([((Reverse(0_i64), parent), (1, width))]);
    while let Some(((_, id), (level, share))) = pending.pop_first() {
        let take = (share.ceil() as usize)
            .clamp(1, budget - items.len())
            .min(i64::MAX as usize);
        let mut rows = children.query((id, ROOT, take))?;
        let mut visible = 0.0;
        let mut folders = Vec::new();
        while let Some(row) = rows.next()? {
            let item = paths.read(row)?;
            visible += item.bytes as f64;
            if level < depth && item.is_directory && item.bytes > 0 {
                folders.push((Reverse(item.bytes), row.get::<_, i64>(0)?));
            }
            items.push(item);
        }
        if items.len() == budget {
            break;
        }
        for (Reverse(bytes), child) in folders {
            pending.insert(
                (Reverse(bytes), child),
                (level + 1, share * bytes as f64 / visible),
            );
        }
    }
    Ok(items)
}

/// Compare the latest snapshot to the closest earlier snapshot to the requested
/// date. Absent folders count as zero, including those below the size threshold.
pub fn growth(db: &Connection, days: i64, limit: usize) -> Result<Comparison> {
    let tx = db.unchecked_transaction()?;
    let mut result = Comparison {
        baseline_day: 0,
        current_day: 0,
        changes: Vec::new(),
    };
    let Some(current) = tx.query_row("SELECT max(day) FROM history", [], |row| {
        row.get::<_, Option<i64>>(0)
    })?
    else {
        return Ok(result);
    };
    result.current_day = current;
    // Two seeks in the (day,id) primary key; prefer the older day on a tie.
    let target = current.saturating_sub(days.max(1));
    let candidates = tx.query_row(
        "SELECT (SELECT max(day) FROM history WHERE day<=?1 AND day<?2),
                (SELECT min(day) FROM history WHERE day>?1 AND day<?2)",
        [target, current],
        |row| Ok([row.get::<_, Option<i64>>(0)?, row.get(1)?]),
    )?;
    let Some(baseline) = candidates
        .into_iter()
        .flatten()
        .min_by_key(|day| day.abs_diff(target))
    else {
        return Ok(result);
    };
    result.baseline_day = baseline;
    if limit == 0 {
        return Ok(result);
    }

    // Join on both identity and path. Moves and replacement records appear as
    // separate removals and additions, even if their sizes are unchanged.
    let mut stmt = tx.prepare(
        "WITH changes(id,path,previous,current) AS (
             SELECT n.id,n.path,coalesce(o.bytes,0),n.bytes FROM history n
             LEFT JOIN history o ON o.day=?1 AND o.id=n.id AND o.path=n.path WHERE n.day=?2
             UNION ALL
             SELECT o.id,o.path,o.bytes,0 FROM history o WHERE o.day=?1 AND NOT EXISTS (
                 SELECT 1 FROM history n WHERE n.day=?2 AND n.id=o.id AND n.path=o.path
             )
         )
         SELECT path,previous,current,current-previous AS delta FROM changes
         WHERE previous<>current ORDER BY abs(current-previous) DESC,path,id LIMIT ?3",
    )?;
    let mut rows = stmt.query((baseline, current, limit.min(i64::MAX as usize)))?;
    while let Some(row) = rows.next()? {
        result.changes.push(Change {
            path: row.get(0)?,
            previous: row.get(1)?,
            current: row.get(2)?,
            delta: row.get(3)?,
        });
    }
    Ok(result)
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
