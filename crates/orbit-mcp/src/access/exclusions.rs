//! Project a filtered view of one authorized snapshot. Every query, including
//! direct ID lookup, counting and aggregation, sees the same visible tree.
use super::within;
use anyhow::{Result, ensure};
use orbit_core::ROOT;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn key(path: &str) -> String {
    // Use both case mappings: e.g. ẞ lowercases to ß, whose uppercase is SS.
    // Overmatching ambiguous spellings is safe for exclusions, never grants.
    path.split('\\')
        .map(|s| s.trim_end_matches([' ', '.']).to_lowercase().to_uppercase())
        .collect::<Vec<_>>()
        .join("\\")
}

// Walk every case variant, including on NTFS volumes with case-sensitive
// subdirectories. A missing component may appear on a later refresh.
fn resolve(
    db: &Connection,
    volume: &str,
    paths: &BTreeSet<String>,
) -> Result<(BTreeSet<i64>, BTreeMap<i64, usize>)> {
    let mut roots = BTreeSet::new();
    let mut ancestors = BTreeMap::new();
    let mut children = db.prepare("SELECT id,name,dir FROM main.nodes WHERE parent=? AND id<>5")?;
    for path in paths.iter().filter(|p| within(volume, p)) {
        let mut ids = vec![ROOT];
        let mut parts = path[volume.len() + 1..].split('\\').enumerate().peekable();
        while let Some((depth, part)) = parts.next() {
            let mut next = vec![];
            for parent in ids {
                if roots.contains(&parent) {
                    continue;
                }
                // Even if the final component is absent, avoid recommending
                // an enclosing folder in a saved (possibly stale) snapshot.
                ancestors.insert(parent, depth);
                let mut rows = children.query([parent])?;
                while let Some(row) = rows.next()? {
                    if (parts.peek().is_none() || row.get::<_, bool>(2)?)
                        && key(row.get_ref(1)?.as_str()?) == part
                    {
                        next.push(row.get(0)?);
                    }
                }
            }
            ids = next;
            if ids.is_empty() {
                break;
            }
        }
        roots.extend(ids);
    }
    Ok((roots, ancestors))
}

pub(super) fn install(db: &Connection, volume: &str, paths: &BTreeSet<String>) -> Result<Vec<i64>> {
    // A forged name containing a separator could otherwise impersonate a path
    // whose real parent has been hidden. Do not serve such a filtered store.
    ensure!(db.query_row(
        r"SELECT NOT EXISTS(SELECT 1 FROM main.nodes WHERE id<>5 AND
            (name IN ('','.','..') OR instr(name,'\') OR instr(name,'/') OR instr(name,':') OR instr(name,char(0))))",
        [], |r| r.get::<_,bool>(0))?, "Invalid indexed component");
    let (roots, ancestors) = resolve(db, &key(volume), paths)?;
    let protected = ancestors.keys().copied().collect();
    if roots.is_empty() {
        return Ok(protected);
    }

    // SQLite's query_only also blocks connection-private temporary tables.
    // The main DB is OS-opened read-only throughout. Build the projection in
    // memory only, restoring query_only before running any tool code.
    ensure!(
        db.is_readonly("main")?
            && db.pragma_query_value(None, "temp_store", |r| r.get::<_, i32>(0))? == 2,
        "Expected a read-only index with in-memory temp storage"
    );
    db.execute_batch("PRAGMA query_only=OFF")?;
    let result = project(db, roots, ancestors);
    db.execute_batch("PRAGMA query_only=ON")?;
    result?;
    Ok(protected)
}

fn project(db: &Connection, roots: BTreeSet<i64>, ancestors: BTreeMap<i64, usize>) -> Result<()> {
    db.execute_batch("CREATE TEMP TABLE hidden(id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE adjusted(id INTEGER PRIMARY KEY, bytes INTEGER,disk INTEGER,files INTEGER,latest INTEGER);
        CREATE TEMP VIEW nodes AS SELECT n.id,n.parent,n.name,n.dir,n.size,n.allocated,n.modified,n.reparse,
            coalesce(a.bytes,n.bytes) AS bytes,coalesce(a.disk,n.disk) AS disk,
            coalesce(a.latest,n.latest) AS latest,coalesce(a.files,n.files) AS files
            FROM main.nodes n LEFT JOIN temp.adjusted a ON a.id=n.id
            WHERE n.id NOT IN (SELECT id FROM temp.hidden);")?;
    let mut hide = db.prepare("INSERT INTO temp.hidden VALUES(?)")?;
    for id in roots {
        hide.execute([id])?;
    }
    // UNION bounds traversal even in a damaged index. Skip root: NTFS record
    // zero is a legitimate child of 5, not the parent of the scan root.
    db.execute_batch(
        "WITH RECURSIVE hidden_tree(id) AS (
        SELECT id FROM temp.hidden UNION SELECT n.id FROM main.nodes n
        JOIN hidden_tree t ON n.parent=t.id WHERE n.id<>5
    ) INSERT OR IGNORE INTO temp.hidden SELECT id FROM hidden_tree;",
    )?;
    // Roll up only ancestors of cuts, children first. This also removes the
    // contribution of private files to the latest modification timestamp.
    let mut ordered = ancestors.into_iter().collect::<Vec<_>>();
    ordered.sort_unstable_by_key(|&(_, depth)| std::cmp::Reverse(depth));
    let mut adjust = db.prepare("INSERT INTO temp.adjusted
        SELECT p.id,p.size+c.bytes,p.allocated+c.disk,c.files,max(p.modified,coalesce(c.latest,p.modified))
        FROM main.nodes p CROSS JOIN (
            SELECT coalesce(sum(bytes),0) AS bytes,coalesce(sum(disk),0) AS disk,
                   coalesce(sum(files),0) AS files,max(latest) AS latest
            FROM temp.nodes WHERE parent=?1 AND id<>5
        ) c WHERE p.id=?1")?;
    for (id, _) in ordered {
        adjust.execute([id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Shares;
    use orbit_index::catalog;
    use rusqlite::OpenFlags;

    #[test]
    fn unicode_variants_match_excluded_components_and_other_scan_roots() -> Result<()> {
        let shares = Shares::parse(
            ["--share-all", "--exclude", r"Z:\Straße\Docs"]
                .into_iter()
                .map(Into::into),
        )?
        .unwrap();
        assert!(shares.filtered(r"Z:\STRAẞE"));
        assert!(!shares.allows(r"Z:\STRAẞE\docs\Work"));
        assert!(shares.allows(r"Z:\STRASSE\Docs2"));
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE nodes(id INTEGER PRIMARY KEY, parent INTEGER, name TEXT, dir INTEGER);
            INSERT INTO nodes VALUES(6,5,'STRAẞE',1),(7,6,'DOCS',1),(8,5,'Straße',1),(9,8,'Docs',1);")?;
        let (roots, _) = resolve(&db, "Z:", &shares.excluded)?;
        assert_eq!(roots, BTreeSet::from([7, 9]));
        Ok(())
    }

    #[test]
    fn filtered_snapshot_rebuilds_ancestors_without_mutating_index() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.sqlite");
        let writer = Connection::open(&path)?;
        writer.execute_batch(r"PRAGMA journal_mode=WAL;
            CREATE TABLE meta(root TEXT, scanned INTEGER, skipped INTEGER, journal TEXT, usn INTEGER);
            INSERT INTO meta VALUES('Z:',12,0,NULL,NULL);
            CREATE TABLE nodes(id INTEGER PRIMARY KEY,parent INTEGER,name TEXT,dir INTEGER,size INTEGER,allocated INTEGER,
               modified INTEGER,reparse INTEGER,bytes INTEGER,disk INTEGER,latest INTEGER,files INTEGER);
            INSERT INTO nodes VALUES
               (5,0,'',1,0,0,1,0,612,78,33,4),
               (0,5,'$MFT',0,12,12,1,0,12,12,1,1),
               (6,5,'Public',1,0,0,3,0,600,66,33,3),
               (7,6,'Été',1,0,0,4,0,300,33,33,1),
               (8,7,'secret',0,300,33,33,0,300,33,33,1),
               (9,6,'ÉTÉ',1,0,0,5,0,200,22,22,1),
               (10,9,'hidden',0,200,22,22,0,200,22,22,1),
               (11,6,'Été2',0,100,11,11,0,100,11,11,1);")?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.execute_batch(
            "PRAGMA temp_store=MEMORY; PRAGMA query_only=ON; PRAGMA trusted_schema=OFF",
        )?;
        let shares = Shares::parse(
            [
                "--share-all",
                "--exclude",
                r"Z:\public\été",
                "--exclude",
                r"Z:\Public\Été\hidden",
            ]
            .into_iter()
            .map(Into::into),
        )?
        .unwrap();
        assert!(!shares.allows(r"Z:\PUBLIC\Été\team"));
        assert!(shares.allows(r"Z:\PUBLIC\Été2"));
        shares.read_snapshot(&db, "Z:", |db, protected| {
            assert_eq!(protected, [ROOT, 6]);
            assert_eq!(
                db.pragma_query_value(None, "query_only", |r| r.get::<_, i32>(0))?,
                1
            );
            writer.execute_batch(
                "UPDATE meta SET journal='123', usn=456; UPDATE nodes SET bytes=999;",
            )?;
            let s = catalog::summary(db)?;
            assert!(!s.journal);
            assert_eq!((s.bytes, s.allocated, s.files), (112, 23, 2));
            let item = catalog::get(db, 6)?;
            assert_eq!(
                (item.bytes, item.allocated, item.modified_utc, item.files),
                (100, 11, 11, 1)
            );
            for id in 7..=10 {
                assert!(catalog::get(db, id).is_err());
            }
            assert_eq!(catalog::get(db, 11)?.name, "Été2");
            Ok(())
        })?;
        assert_eq!(
            writer.query_row("SELECT count(*) FROM nodes", [], |row| row.get::<_, i64>(0))?,
            8
        );
        Ok(())
    }
}
