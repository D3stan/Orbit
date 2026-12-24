//! Read within the caller's authorized snapshot. Keep every `nodes` reference
//! unqualified: this connection may have a view with private subtrees removed.

use super::{MAX_RANK, Paths, fold, like_pattern, lookup, matches_name};
use crate::storage;
use anyhow::{Context, Result, ensure};
use orbit_core::{Item, ROOT, Search};
use rusqlite::{Connection, ToSql};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Resolve an absolute local path under the exact recorded root, or a path
/// relative to it. Only the drive letter and separators are normalized in the
/// root prefix. Inside the index, exact names win over unique folded matches.
/// The caller holds the read snapshot through resolution and subsequent use.
pub fn resolve_folder(db: &Connection, path: &str) -> Result<i64> {
    let root: String = db.query_row(
        "SELECT root FROM meta JOIN nodes ON nodes.id=? AND dir=1 AND reparse=0
         WHERE (SELECT count(*) FROM meta)=1",
        [ROOT],
        |r| r.get(0),
    )?;
    ensure!(storage::normalize(&root)? == root, "Invalid index root");
    ensure!(
        !path.is_empty() && !path.starts_with(['\\', '/']) && path.encode_utf16().count() <= 32767,
        "Invalid folder path"
    );
    // Reject traversal and malformed names before normalization can erase them.
    let mut full = if path.as_bytes().get(1) == Some(&b':') {
        path.replace('/', "\\")
    } else {
        format!("{root}\\{}", path.replace('/', "\\"))
    };
    if full.ends_with('\\') {
        full.pop();
    }
    ensure!(
        full.encode_utf16().count() <= 32767
            && !full.chars().any(char::is_control)
            && full.split('\\').skip(1).all(valid_component),
        "Invalid folder path"
    );
    let normalized = storage::normalize(&full)?;
    if normalized == root {
        return Ok(ROOT);
    }
    let relative = normalized
        .strip_prefix(&root)
        .and_then(|s| s.strip_prefix('\\'))
        .context("Folder is outside the indexed root")?;

    // Include files and reparse points: a colliding name must not silently
    // select another folder. Only fold siblings if no exact name exists.
    let mut exact = db.prepare(
        "SELECT id,dir,reparse FROM nodes WHERE parent=? AND name=? COLLATE BINARY LIMIT 2",
    )?;
    let mut children = db.prepare("SELECT id,dir,reparse,name FROM nodes WHERE parent=?")?;
    let mut parent = ROOT;
    for part in relative.split('\\') {
        let mut rows = exact.query((parent, part))?;
        let (id, dir, reparse) = if let Some(row) = rows.next()? {
            let hit = component(row)?;
            ensure!(rows.next()?.is_none(), "Ambiguous indexed folder");
            hit
        } else {
            let folded = fold(part);
            let mut candidate = None;
            let mut rows = children.query([parent])?;
            while let Some(row) = rows.next()? {
                if fold(row.get_ref(3)?.as_str()?) == folded {
                    ensure!(candidate.is_none(), "Ambiguous indexed folder");
                    candidate = Some(component(row)?);
                }
            }
            candidate.context("Unknown indexed folder")?
        };
        ensure!(dir && !reparse, "Expected a regular indexed directory");
        parent = id;
    }
    Ok(parent)
}

fn component(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, bool, bool)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

fn valid_component(name: &str) -> bool {
    if name.is_empty() || name.ends_with(['.', ' ']) || name.encode_utf16().count() > 255 {
        return false;
    }
    // Win32 treats device names as reserved even with extensions.
    let stem = name
        .split('.')
        .next()
        .unwrap()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|s| {
            matches!(
                s,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

// Only queue directories. Each has one parent, so excluding the seed prevents
// revisiting it even with a corrupt cycle. Drive the join from this small set
// to seek each parent's children; never walk paths to test subtree membership.
const SUBTREE: &str = "FROM (
    WITH RECURSIVE folders(fid) AS (
        VALUES(?1)
        UNION ALL
        SELECT n.id FROM folders CROSS JOIN nodes n ON n.parent=fid
        WHERE n.dir=1 AND n.id NOT IN (?1,?2)
    ) SELECT fid FROM folders
) CROSS JOIN nodes ON parent=fid WHERE id NOT IN (?1,?2)";

/// Rank direct children of `search.parent`, or all descendants of `within`
/// (use [`ROOT`] for the whole index). Return the page and exact match count
/// before pagination. `allocated` selects disk bytes for both order and cutoff.
/// Non-overlapping folder rankings take only direct folders of the scope:
/// each already includes the totals of every folder below it.
/// The caller holds the read snapshot, including any authorization checks.
pub fn ranked(
    db: &Connection,
    search: &Search,
    within: i64,
    allocated: bool,
    non_overlapping: bool,
) -> Result<(Vec<Item>, usize)> {
    ensure!(
        !non_overlapping || search.folders_only,
        "Disjoint ranking requires folders only"
    );
    let parent = search
        .parent
        .as_deref()
        .map(str::parse::<i64>)
        .transpose()
        .context("Invalid parent ID")?;
    if search.files_only && search.folders_only {
        return Ok((vec![], 0));
    }
    let scope = parent.unwrap_or(within);
    let mut args: Vec<&dyn ToSql> = vec![];
    let mut source = if parent.is_some() || non_overlapping {
        args.push(&scope);
        args.push(&ROOT);
        String::from("FROM nodes WHERE parent=? AND id<>?")
    } else if within == ROOT {
        args.push(&ROOT);
        String::from("FROM nodes WHERE id<>?")
    } else {
        args.push(&scope);
        args.push(&ROOT);
        String::from(SUBTREE)
    };
    let metric = if allocated { "disk" } else { "bytes" };
    if search.folders_only {
        source.push_str(" AND dir=1");
    } else if search.files_only {
        source.push_str(" AND dir=0");
    }
    if search.min_bytes > 0 {
        source.push_str(&format!(" AND {metric}>=?"));
        args.push(&search.min_bytes);
    }
    if search.before_utc != 0 {
        source.push_str(" AND latest>0 AND latest<?");
        args.push(&search.before_utc);
    }
    let limit = match search.limit {
        0 => 100,
        n => n.min(500),
    };
    let pattern = like_pattern(&search.query);
    if let Some(pattern) = &pattern {
        source.push_str(" AND name LIKE ? ESCAPE '!'");
        args.push(pattern);
    }
    let needle = (!search.query.is_empty() && pattern.is_none()).then(|| fold(&search.query));
    let (ids, total) = if needle.is_some() || search.offset.saturating_add(limit) > MAX_RANK {
        let name = if needle.is_some() { ",name" } else { "" };
        let mut scan = db.prepare(&format!("SELECT id,{metric}{name} {source}"))?;
        scan_page(&mut scan, &args, needle.as_deref(), search.offset, limit)?
    } else {
        let total = db.query_row(&format!("SELECT count(*) {source}"), args.as_slice(), |r| {
            r.get(0)
        })?;
        if search.offset >= total {
            return Ok((vec![], total));
        }
        args.push(&limit);
        args.push(&search.offset);
        let mut page = db.prepare(&format!(
            "SELECT id {source} ORDER BY {metric} DESC,id LIMIT ? OFFSET ?"
        ))?;
        let ids = page
            .query_map(args.as_slice(), |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        (ids, total)
    };
    let mut paths = Paths::new(db)?;
    let items = ids
        .into_iter()
        .map(|id| lookup(db, &mut paths, id))
        .collect::<Result<_>>()?;
    Ok((items, total))
}

type Key = (Reverse<i64>, i64);

// Unicode folding needs a Rust pass to count matches. Keep the page's keys in
// that same pass. Also use this path for very deep offsets: SQLite can hold
// LIMIT + OFFSET keys in memory when sorting an unindexed metric.
fn scan_page(
    scan: &mut rusqlite::Statement<'_>,
    args: &[&dyn ToSql],
    needle: Option<&str>,
    mut skip: usize,
    limit: usize,
) -> Result<(Vec<i64>, usize)> {
    let first = (Reverse(i64::MAX), i64::MIN);
    let last = (Reverse(i64::MIN), i64::MAX);
    let (mut low, mut high) = (first, last);
    let mut total = None;
    // Radix selection: narrow to the bucket containing the first requested
    // key. At most six passes per i64, even with millions of equal sizes.
    const BITS: u32 = 12;
    const BUCKETS: usize = 1 << BITS;
    while skip.saturating_add(limit) > MAX_RANK {
        let by_size = low.0 != high.0;
        let part = |(Reverse(size), id): Key| {
            let value = if by_size { !size } else { id };
            (value as u64) ^ (1 << 63) // signed order as unsigned bits
        };
        let bits = u64::BITS - (part(low) ^ part(high)).leading_zeros();
        ensure!(bits > 0, "Duplicate indexed IDs");
        let shift = bits.saturating_sub(BITS);
        let mut buckets = vec![(0_usize, last, first); BUCKETS];
        let mut rows = scan.query(args)?;
        while let Some(row) = rows.next()? {
            let key = (Reverse(row.get::<_, i64>(1)?), row.get::<_, i64>(0)?);
            if key < low || key > high || !matches_name(row, needle)? {
                continue;
            }
            let bucket = &mut buckets[(part(key) >> shift) as usize & (BUCKETS - 1)];
            bucket.0 += 1;
            bucket.1 = bucket.1.min(key);
            bucket.2 = bucket.2.max(key);
        }
        let count = buckets.iter().map(|b| b.0).sum();
        total.get_or_insert(count);
        if skip >= count {
            return Ok((vec![], count));
        }
        for (count, min, max) in buckets {
            if skip < count {
                (low, high) = (min, max);
                break;
            }
            skip -= count;
        }
    }
    // The end of the page can cross the bucket boundary, so only apply low.
    let rank = skip + limit;
    let mut best = BinaryHeap::new();
    let mut count = 0;
    let mut rows = scan.query(args)?;
    while let Some(row) = rows.next()? {
        let key = (Reverse(row.get::<_, i64>(1)?), row.get::<_, i64>(0)?);
        if key < low || !matches_name(row, needle)? {
            continue;
        }
        count += 1;
        if best.len() < rank {
            best.push(key);
        } else if key < *best.peek().unwrap() {
            *best.peek_mut().unwrap() = key;
        }
    }
    let ids = best
        .into_sorted_vec()
        .into_iter()
        .skip(skip)
        .map(|(_, id)| id)
        .collect();
    Ok((ids, total.unwrap_or(count)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{growth, growth_page, search};

    // No disk index or sequence column, as in older indexes. Raw sizes are
    // intentionally absent: queries (including thresholds) need the rollups.
    fn index() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            r"CREATE TABLE meta(root TEXT);
             INSERT INTO meta VALUES('Z:\Work');
             CREATE TABLE nodes(id INTEGER PRIMARY KEY,parent INTEGER,name TEXT,dir INTEGER,
                                bytes INTEGER,disk INTEGER,latest INTEGER,files INTEGER,reparse INTEGER);
             CREATE INDEX nodes_parent ON nodes(parent,bytes DESC,id,disk,latest,files);
             CREATE INDEX nodes_bytes ON nodes(bytes DESC);
             INSERT INTO nodes VALUES
                (5,0,'',1,330,135,20,5,0),
                (10,5,'Top',1,230,35,20,4,0),
                (11,10,'Été',1,200,15,20,2,0),
                (12,11,'Über_%!東京',0,120,5,20,1,0),
                (13,11,'ÜberX99!',0,80,10,10,1,0),
                (14,10,'Small',0,20,10,0,1,0),
                (15,10,'Tiny',0,10,10,4,1,0),
                (16,5,'Top2',1,100,100,12,1,0),
                (17,16,'Sibling',0,100,100,12,1,0),
                (18,5,'Link',1,0,0,0,0,1);
             CREATE TABLE history(day INTEGER,id INTEGER,path TEXT,bytes INTEGER,
                                  PRIMARY KEY(day,id)) WITHOUT ROWID;",
        )?;
        Ok(db)
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn resolve_exact_root_and_walk_relative_or_absolute_names() -> Result<()> {
        let db = index()?;
        assert_eq!(resolve_folder(&db, "z:/Work/")?, ROOT);
        assert_eq!(resolve_folder(&db, r"z:\Work\toP\ÉTÉ")?, 11);
        assert_eq!(resolve_folder(&db, "Top/été/")?, 11);
        assert_eq!(resolve_folder(&db, "Top2")?, 16);
        db.execute("UPDATE meta SET root='Z:'", [])?;
        for path in ["z:", "Z:/", r"Z:\"] {
            assert_eq!(resolve_folder(&db, path)?, ROOT);
        }
        assert_eq!(resolve_folder(&db, r"Z:\top\été")?, 11);
        db.execute("UPDATE nodes SET reparse=1 WHERE id=5", [])?;
        assert!(resolve_folder(&db, "Top").is_err());
        Ok(())
    }

    #[test]
    fn refuse_malformed_outside_and_non_directory_paths() -> Result<()> {
        let db = index()?;
        for path in [
            "",
            ".",
            "..",
            " ",
            "Top/../Top",
            "Top/./Été",
            "Top//Été",
            "Top//",
            r"\Top",
            "//host/Top",
            r"\\?\Z:\Work\Top",
            r"\\.\Z:\Work\Top",
            "Z:Work/Top",
            "Z:/Work2/Top",
            "Z:/work/Top",
            "Z:/",
            "X:/Work/Top",
            "Top:stream",
            "Top\0",
            "Unknown",
            "Top/Tiny",
            "Top/Small/child",
            "Link",
            "Link/subdir",
        ] {
            assert!(resolve_folder(&db, path).is_err(), "{path:?}");
        }
        for name in [
            "aux",
            "NUL.txt",
            "lpt¹",
            "bad?",
            "Top.",
            "Top ",
            "bad\tname",
            &"x".repeat(256),
        ] {
            db.execute("UPDATE nodes SET name=? WHERE id=10", [name])?;
            assert!(resolve_folder(&db, name).is_err(), "{name:?}");
        }
        Ok(())
    }

    #[test]
    fn prefer_exact_name_and_reject_duplicates_including_files() -> Result<()> {
        let db = index()?;
        db.execute("INSERT INTO nodes VALUES(19,10,'été',1,0,0,1,0,0)", [])?;
        assert_eq!(resolve_folder(&db, "Top/Été")?, 11);
        assert_eq!(resolve_folder(&db, "Top/été")?, 19);
        assert!(resolve_folder(&db, "Top/ÉTÉ").is_err());
        db.execute("UPDATE nodes SET name='Été',dir=0 WHERE id=19", [])?;
        assert!(resolve_folder(&db, "Top/Été").is_err());
        db.execute("UPDATE nodes SET name='été' WHERE id=19", [])?;
        assert!(resolve_folder(&db, "Top/été").is_err());
        assert!(resolve_folder(&db, "Top/ÉTÉ").is_err());
        Ok(())
    }

    #[test]
    fn metric_scope_and_filters_precede_pagination() -> Result<()> {
        let db = index()?;
        let mut q = Search {
            files_only: true,
            min_bytes: 10,
            ..Search::default()
        };
        let (all, total) = ranked(&db, &q, ROOT, false, false)?;
        assert_eq!(total, 5);
        assert_eq!(ids(&all), ["12", "17", "13", "14", "15"]);
        assert_eq!(all, search(&db, &q)?);
        let (all, total) = ranked(&db, &q, ROOT, true, false)?;
        assert_eq!(total, 4);
        assert_eq!(ids(&all), ["17", "13", "14", "15"]);
        let scope = resolve_folder(&db, "Top")?;
        q.before_utc = 11;
        q.limit = 1;
        q.offset = 1;
        let (page, total) = ranked(&db, &q, scope, true, false)?;
        assert_eq!(total, 2);
        assert_eq!(ids(&page), ["15"]);
        assert_eq!(page[0].path, r"Z:\Work\Top\Tiny");
        q.before_utc = 10;
        assert_eq!(ranked(&db, &q, scope, true, false)?, (vec![], 1));
        q = Search {
            parent: Some("10".into()),
            ..Search::default()
        };
        let (all, total) = ranked(&db, &q, ROOT, true, false)?;
        assert_eq!(total, 3);
        assert_eq!(ids(&all), ["11", "14", "15"]);
        q.parent = Some("10 OR 1".into());
        assert!(ranked(&db, &q, ROOT, true, false).is_err());
        Ok(())
    }

    #[test]
    fn non_overlapping_folders_are_direct_children_of_the_scope() -> Result<()> {
        let db = index()?;
        let q = Search {
            folders_only: true,
            min_bytes: 1,
            ..Search::default()
        };
        let (all, total) = ranked(&db, &q, ROOT, true, false)?;
        assert_eq!(total, 3);
        assert_eq!(ids(&all), ["16", "10", "11"]);
        let (direct, total) = ranked(&db, &q, ROOT, true, true)?;
        assert_eq!(total, 2);
        assert_eq!(ids(&direct), ["16", "10"]);
        let (nested, total) = ranked(&db, &q, 10, false, true)?;
        assert_eq!(total, 1);
        assert_eq!(ids(&nested), ["11"]);
        assert!(ranked(&db, &Search::default(), ROOT, true, true).is_err());
        Ok(())
    }

    #[test]
    fn ranked_substrings_agree_with_search() -> Result<()> {
        let db = index()?;
        for term in [
            "",
            "_%!",
            "éTÉ",
            "über_",
            "!東京",
            "ber",
            "*",
            "'",
            "\0",
            &"a".repeat(513),
        ] {
            let q = Search {
                query: term.into(),
                ..Search::default()
            };
            let want = search(&db, &q)?;
            let (all, total) = ranked(&db, &q, ROOT, false, false)?;
            assert_eq!(total, want.len(), "{term}");
            assert_eq!(all, want, "{term}");
        }
        Ok(())
    }

    #[test]
    fn tied_deep_pages_count_all_filtered_matches() -> Result<()> {
        let db = index()?;
        db.execute_batch(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<17000)
             INSERT INTO nodes SELECT n+100,11,'Zürich',0,n,n%3,1,1,0 FROM seq;",
        )?;
        let mut expected: Vec<_> = (1..=17000).collect();
        expected.sort_by_key(|n| (Reverse(n % 3), *n));
        for term in ["Zü", "rich"] {
            let mut q = Search {
                query: term.into(),
                ..Search::default()
            };
            assert_eq!(ranked(&db, &q, 10, true, false)?.0.len(), 100);
            q.limit = usize::MAX;
            for offset in [0, MAX_RANK - 1, 16999, usize::MAX] {
                q.offset = offset;
                let (page, total) = ranked(&db, &q, 10, true, false)?;
                assert_eq!(total, expected.len());
                let want: Vec<_> = expected
                    .iter()
                    .skip(offset)
                    .take(500)
                    .map(|n| (n + 100).to_string())
                    .collect();
                assert_eq!(ids(&page), want, "{term}, {offset}");
            }
        }
        // Force selection by ID inside one size bucket. Include a page that
        // crosses the end of the tie into the next size bucket.
        db.execute("UPDATE nodes SET disk=(id<16500) WHERE id>100", [])?;
        let q = Search {
            query: "Zürich".into(),
            offset: 16390,
            limit: 20,
            ..Search::default()
        };
        let (page, total) = ranked(&db, &q, 10, true, false)?;
        assert_eq!(total, 17000);
        assert_eq!(page.len(), 20);
        for (i, item) in page.iter().enumerate() {
            assert_eq!(item.id, (16491 + i).to_string());
        }
        Ok(())
    }

    #[test]
    fn authorized_snapshot_sees_only_shadow_view_rows_and_rollups() -> Result<()> {
        let db = index()?;
        // Warm up any cached lookups before masking both a subtree and its totals.
        assert_eq!(ranked(&db, &Search::default(), ROOT, false, false)?.1, 9);
        db.execute_batch(
            "CREATE TEMP VIEW nodes AS SELECT id,parent,name,dir,
                CASE id WHEN 10 THEN 30 ELSE bytes END AS bytes,
                CASE id WHEN 10 THEN 20 ELSE disk END AS disk,
                CASE id WHEN 10 THEN 4 ELSE latest END AS latest,
                CASE id WHEN 10 THEN 2 ELSE files END AS files,reparse
             FROM main.nodes WHERE id NOT IN (11,12,13);
             PRAGMA query_only=ON;",
        )?;
        let tx = db.unchecked_transaction()?;
        assert!(resolve_folder(&tx, "top/Été").is_err());
        let scope = resolve_folder(&tx, "Top")?;
        let q = Search::default();
        let (visible, total) = ranked(&tx, &q, ROOT, true, false)?;
        assert_eq!(total, 6);
        assert_eq!(ids(&visible), ["16", "17", "10", "14", "15", "18"]);
        let top = &visible[2];
        assert_eq!(
            (top.bytes, top.allocated, top.files, top.modified_utc),
            (30, 20, 2, 4)
        );
        let (visible, total) = ranked(&tx, &q, scope, false, false)?;
        assert_eq!(total, 2);
        assert_eq!(ids(&visible), ["14", "15"]);
        let q = Search {
            query: "Über".into(),
            ..Search::default()
        };
        assert_eq!(ranked(&tx, &q, ROOT, false, false)?, (vec![], 0));
        Ok(())
    }

    #[test]
    fn growth_pages_match_legacy_and_sequence_aware_comparisons() -> Result<()> {
        let db = index()?;
        assert_eq!(growth_page(&db, 7, 2, 1)?, (growth(&db, 7, 10)?, 0));
        db.execute_batch(
            "INSERT INTO history VALUES
                (1,5,'root',60),(1,6,'old',10),(1,7,'same',20),(1,8,'slot',30),
                (8,5,'root',70),(8,6,'new',10),(8,7,'same',20),(8,8,'slot',40);",
        )?;
        for expected in [4, 5] {
            if expected == 5 {
                db.execute_batch(
                    "ALTER TABLE history ADD COLUMN sequence INTEGER;
                                  UPDATE history SET sequence=day WHERE id=8;",
                )?;
            }
            let all = growth(&db, 7, 100)?;
            assert_eq!(all.changes.len(), expected);
            let tx = db.unchecked_transaction()?;
            for (limit, offset) in [(2, 0), (2, 2), (2, 4), (2, usize::MAX), (0, 0)] {
                let (page, total) = growth_page(&tx, 7, limit, offset)?;
                assert_eq!(total, expected);
                assert_eq!((page.baseline_day, page.current_day), (1, 8));
                assert!(
                    page.changes
                        .iter()
                        .eq(all.changes.iter().skip(offset).take(limit))
                );
            }
        }
        Ok(())
    }
}
