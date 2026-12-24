//! Read committed indexes without consulting the live file system. Each request
//! keeps one SQLite snapshot through the last ancestor lookup.

use crate::storage;
use anyhow::{Context, Result, ensure};
use orbit_core::{Change, Comparison, Item, ROOT, Search, Summary};
use rusqlite::{Connection, OptionalExtension, Row, Statement, ToSql};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

mod ranked;
pub use ranked::{ranked, resolve_folder};

#[cfg(test)]
mod tests;

const COLUMNS: &str = "id,parent,name,dir,bytes,disk,latest,files,reparse";
// Bound the sequential scan's heap to 128 KiB of (size, id) pairs. For
// deeper pages, stream in index order or let SQLite page ASCII matches.
const MAX_RANK: usize = 8192;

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
        "SELECT root,scanned,skipped,journal IS NOT NULL,bytes,disk,files,
                journal IS NOT NULL AND usn IS NULL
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
                estimated: row.get(7)?,
            })
        },
    )?)
}

pub fn get(db: &Connection, id: i64) -> Result<Item> {
    let tx = db.unchecked_transaction()?;
    lookup(&tx, &mut Paths::new(&tx)?, id)
}

fn lookup(db: &Connection, paths: &mut Paths<'_>, id: i64) -> Result<Item> {
    let mut stmt = db.prepare_cached(&format!("SELECT {COLUMNS} FROM nodes WHERE id=?"))?;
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
    let mut filter = String::from("id<>?");
    let mut args: Vec<&dyn ToSql> = vec![&ROOT];
    let pattern = like_pattern(&query.query);
    let native = query.query.is_empty() || pattern.is_some();
    if let Some(id) = &parent {
        filter.push_str(" AND parent=?");
        args.push(id);
    }
    if query.folders_only {
        filter.push_str(" AND dir=1");
    } else if query.files_only {
        filter.push_str(" AND dir=0");
    }
    if query.before_utc != 0 {
        filter.push_str(" AND latest>0 AND latest<?");
        args.push(&query.before_utc);
    }
    if let Some(pattern) = &pattern {
        filter.push_str(" AND name LIKE ? ESCAPE '!'");
        args.push(pattern);
    }
    let needle = (!native).then(|| fold(&query.query));
    let rank = query.offset.saturating_add(limit);
    let substring = parent.is_none() && !query.query.is_empty();
    let probe = substring && rank <= MAX_RANK;
    // Common terms often fill a page from just the largest few records. Test
    // predicates in the SELECT list so even rejected rows count toward the
    // probe budget. Keep the size cutoff as an index range.
    let mut sql = if probe {
        format!("SELECT {COLUMNS}, {filter} FROM nodes")
    } else if substring && native && query.min_bytes <= 0 {
        format!("SELECT {COLUMNS} FROM nodes NOT INDEXED WHERE {filter}")
    } else {
        format!("SELECT {COLUMNS} FROM nodes WHERE {filter}")
    };
    if query.min_bytes > 0 {
        sql.push_str(if probe {
            " WHERE bytes>=?"
        } else {
            " AND bytes>=?"
        });
        filter.push_str(" AND bytes>=?");
        args.push(&query.min_bytes);
    }
    sql.push_str(" ORDER BY bytes DESC,id ASC");
    if native && !probe {
        sql.push_str(" LIMIT ? OFFSET ?");
        args.push(&limit);
        args.push(&query.offset);
    }
    // Allow larger pages and selective size ranges more index reads before
    // paying for a full scan. A sparse first page needs only a short probe.
    let budget = if query.min_bytes > 0 {
        8192
    } else {
        rank.saturating_mul(16).clamp(2048, 8192)
    };
    let mut stmt = tx.prepare(&sql)?;
    let mut rows = stmt.query(args.as_slice())?;
    let mut skip = if native && !probe { 0 } else { query.offset };
    let mut items = Vec::new();
    let mut visited = 0;
    while let Some(row) = rows.next()? {
        if probe {
            visited += 1;
            if visited > budget {
                // Restart in table order within the same snapshot. The probe
                // already resolved the first part of this page in final order.
                let keys = scan_matches(&tx, &filter, &args, needle.as_deref(), rank)?;
                let mut lookup = tx.prepare(&format!("SELECT {COLUMNS} FROM nodes WHERE id=?"))?;
                for (_, id) in keys.into_iter().skip(query.offset + items.len()) {
                    let mut hit = lookup.query([id])?;
                    items.push(paths.read(hit.next()?.context("Missing search result")?)?);
                }
                break;
            }
            if !row.get::<_, bool>(9)? {
                continue;
            }
        }
        if !matches_name(row, needle.as_deref())? {
            continue;
        }
        if skip > 0 {
            skip -= 1;
            continue;
        }
        items.push(paths.read(row)?);
        if items.len() == limit {
            break;
        }
    }
    Ok(items)
}

// The largest heap key is the worst match so far: smallest size, highest ID.
fn scan_matches(
    db: &Connection,
    filter: &str,
    args: &[&dyn ToSql],
    needle: Option<&str>,
    rank: usize,
) -> Result<Vec<(Reverse<i64>, i64)>> {
    debug_assert!((1..=MAX_RANK).contains(&rank));
    let mut scan = db.prepare(&format!(
        "SELECT id,bytes,name FROM nodes NOT INDEXED WHERE {filter}"
    ))?;
    let mut rows = scan.query(args)?;
    let mut best = BinaryHeap::new();
    while let Some(row) = rows.next()? {
        if matches_name(row, needle)? {
            let key = (Reverse(row.get::<_, i64>(1)?), row.get::<_, i64>(0)?);
            if best.len() < rank {
                best.push(key);
            } else if key < *best.peek().unwrap() {
                *best.peek_mut().unwrap() = key;
            }
        }
    }
    Ok(best.into_sorted_vec())
}

// SQLite LIKE only folds ASCII and has a pattern size limit.
fn like_pattern(query: &str) -> Option<String> {
    if query.is_empty() || !query.is_ascii() || query.len() > 512 || query.contains('\0') {
        return None;
    }
    Some(format!(
        "%{}%",
        query
            .replace('!', "!!")
            .replace('%', "!%")
            .replace('_', "!_")
    ))
}

fn matches_name(row: &Row<'_>, needle: Option<&str>) -> Result<bool> {
    let Some(needle) = needle else {
        return Ok(true);
    };
    let name = row.get_ref(2)?.as_str()?;
    Ok((needle.is_ascii() || !name.is_ascii()) && fold(name).contains(needle))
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
    let tx = db.unchecked_transaction()?;
    descendants(&tx, parent, depth, budget)
}

/// A map, its focus and breadcrumbs must agree even if a concurrent rescan
/// commits another generation while the user is browsing.
pub fn folder(
    db: &Connection,
    id: i64,
    depth: usize,
    budget: usize,
) -> Result<(Vec<Item>, Vec<Item>)> {
    let tx = db.unchecked_transaction()?;
    let mut paths = Paths::new(&tx)?;
    let mut ancestors = Vec::new();
    let mut next = id;
    loop {
        let item = lookup(&tx, &mut paths, next)?;
        ensure!(item.is_directory, "This folder is no longer available.");
        let last = next == ROOT;
        next = if ancestors.len() >= 31 {
            ROOT
        } else {
            item.parent_id.parse()?
        };
        ancestors.push(item);
        if last {
            break;
        }
    }
    ancestors.reverse();
    Ok((ancestors, descendants(&tx, id, depth, budget)?))
}

fn descendants(tx: &Connection, parent: i64, depth: usize, budget: usize) -> Result<Vec<Item>> {
    if depth == 0 || budget == 0 {
        return Ok(Vec::new());
    }
    let mut paths = Paths::new(tx)?;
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
    Ok(compare_history(&tx, days, limit, None)?.0)
}

/// Return a page and the exact number of changes before pagination. The caller
/// holds the read snapshot through authorization and this entire comparison.
pub fn growth_page(
    db: &Connection,
    days: i64,
    limit: usize,
    offset: usize,
) -> Result<(Comparison, usize)> {
    compare_history(db, days, limit, Some(offset))
}

// Only paged callers need a second pass to count changes.
fn compare_history(
    db: &Connection,
    days: i64,
    limit: usize,
    offset: Option<usize>,
) -> Result<(Comparison, usize)> {
    let mut result = Comparison {
        baseline_day: 0,
        current_day: 0,
        changes: Vec::new(),
    };
    let Some(current) = db.query_row("SELECT max(day) FROM history", [], |row| {
        row.get::<_, Option<i64>>(0)
    })?
    else {
        return Ok((result, 0));
    };
    result.current_day = current;
    // Two seeks in the (day,id) primary key; prefer the older day on a tie.
    let target = current.saturating_sub(days.max(1));
    let candidates = db.query_row(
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
        return Ok((result, 0));
    };
    result.baseline_day = baseline;
    if limit == 0 && offset.is_none() {
        return Ok((result, 0));
    }

    // Match known Fast generations too: a new directory may have exactly the
    // old path and slot. Legacy snapshots have only the ID and path to go by.
    let generation = if crate::history_has_sequence(db)? {
        "AND (ifnull(n.sequence,0)=0 OR ifnull(o.sequence,0)=0 OR n.sequence=o.sequence)"
    } else {
        ""
    };
    let changes = format!(
        "WITH changes(id,path,previous,current) AS (
             SELECT n.id,n.path,coalesce(o.bytes,0),n.bytes FROM history n
             LEFT JOIN history o ON o.day=?1 AND o.id=n.id AND o.path=n.path {generation} WHERE n.day=?2
             UNION ALL
             SELECT o.id,o.path,o.bytes,0 FROM history o WHERE o.day=?1 AND NOT EXISTS (
                 SELECT 1 FROM history n WHERE n.day=?2 AND n.id=o.id AND n.path=o.path {generation}
             )
         )"
    );
    let total = if let Some(offset) = offset {
        let total = db.query_row(
            &format!("{changes} SELECT count(*) FROM changes WHERE previous<>current"),
            (baseline, current),
            |row| row.get(0),
        )?;
        if offset >= total || limit == 0 {
            return Ok((result, total));
        }
        total
    } else {
        0
    };
    let mut stmt = db.prepare(&format!(
        "{changes} SELECT path,previous,current,current-previous AS delta FROM changes
         WHERE previous<>current ORDER BY abs(current-previous) DESC,path,id LIMIT ?3 OFFSET ?4"
    ))?;
    let mut rows = stmt.query((
        baseline,
        current,
        limit.min(i64::MAX as usize),
        offset.unwrap_or(0),
    ))?;
    while let Some(row) = rows.next()? {
        result.changes.push(Change {
            path: row.get(0)?,
            previous: row.get(1)?,
            current: row.get(2)?,
            delta: row.get(3)?,
        });
    }
    Ok((result, total))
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
