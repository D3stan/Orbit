use super::*;

// Core/Schema.cs, with synthetic rollups intentionally distinct from raw fields.
fn fixture(db: &Connection) -> Result<()> {
    db.execute_batch(
        r"CREATE TABLE nodes(
             id INTEGER PRIMARY KEY, parent INTEGER NOT NULL, name TEXT NOT NULL,
             dir INTEGER NOT NULL, size INTEGER NOT NULL, allocated INTEGER NOT NULL,
             modified INTEGER NOT NULL, reparse INTEGER NOT NULL, bytes INTEGER NOT NULL,
             disk INTEGER NOT NULL, latest INTEGER NOT NULL, files INTEGER NOT NULL
         );
         CREATE TABLE meta(root TEXT NOT NULL, scanned INTEGER NOT NULL, skipped INTEGER NOT NULL,
                           journal TEXT, usn INTEGER, serial TEXT);
         CREATE TABLE history(day INTEGER NOT NULL, id INTEGER NOT NULL, path TEXT NOT NULL,
                              bytes INTEGER NOT NULL, PRIMARY KEY(day,id)) WITHOUT ROWID;
         CREATE INDEX nodes_parent ON nodes(parent,bytes DESC,id,disk,latest,files);
         CREATE INDEX nodes_bytes ON nodes(bytes DESC);
         CREATE INDEX nodes_history ON nodes(parent,id,bytes,name) WHERE dir=1 AND bytes>=1048576;
         INSERT INTO meta VALUES('Z:',123,2,'876',345,'654');
         INSERT INTO nodes VALUES
             (5,0,'root',1,0,0,2,0,90,112,51,3),
             (0,5,'$MFT',0,30,32,51,0,30,32,51,1),
             (10,5,'alpha',1,0,0,1,0,60,80,45,2),
             (11,10,'東京',1,0,0,2,0,40,48,45,1),
             (9007199254740993,11,'Été_100%! O''Brien.bin',0,40,48,45,1,40,48,45,1),
             (12,10,'EteX1000.doc',0,20,32,0,0,20,32,0,1);",
    )?;
    Ok(())
}

fn index() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    fixture(&db)?;
    Ok(db)
}

#[test]
fn root_and_item_use_recorded_paths_and_rollups() -> Result<()> {
    let db = index()?;
    assert_eq!(
        summary(&db)?,
        Summary {
            volume: "Z:".into(),
            scanned: 123,
            skipped: 2,
            journal: true,
            estimated: false,
            bytes: 90,
            allocated: 112,
            files: 3,
        }
    );
    let root = get(&db, ROOT)?;
    assert_eq!(root.parent_id, "0");
    assert_eq!(root.path, r"Z:\");
    assert_eq!(root.modified_utc, 51);
    assert_eq!(get(&db, 0)?.path, r"Z:\$MFT");
    db.execute(r"UPDATE meta SET root='Z:\Study', journal=NULL", [])?;
    assert!(!summary(&db)?.journal);
    assert_eq!(get(&db, ROOT)?.path, r"Z:\Study");
    let leaf = get(&db, 9007199254740993)?;
    assert_eq!(leaf.id, "9007199254740993");
    assert_eq!(leaf.parent_id, "11");
    assert!(leaf.reparse);
    assert_eq!(leaf.path, r"Z:\Study\alpha\東京\Été_100%! O'Brien.bin");
    assert!(get(&db, 9999).is_err());
    assert!(db.is_autocommit());
    Ok(())
}

#[test]
fn folder_view_preserves_ancestors_and_bounded_map() -> Result<()> {
    let db = index()?;
    let (crumbs, items) = folder(&db, 11, 5, 1500)?;
    assert_eq!(crumbs, [get(&db, ROOT)?, get(&db, 10)?, get(&db, 11)?]);
    assert_eq!(items, [get(&db, 9007199254740993)?]);
    assert!(folder(&db, 12, 5, 1500).is_err());
    assert!(folder(&db, 999, 5, 1500).is_err());
    db.execute_batch(
        "WITH RECURSIVE chain(n) AS (VALUES(100) UNION ALL SELECT n+1 FROM chain WHERE n<200)
        INSERT INTO nodes SELECT n,iif(n=100,5,n-1),'part',1,0,0,1,0,10,10,1,1 FROM chain;",
    )?;
    let (crumbs, items) = folder(&db, 199, 5, 1)?;
    assert_eq!(crumbs.len(), 33);
    assert_eq!(crumbs[0].id, "5");
    assert_eq!(crumbs[31].id, "198");
    assert_eq!(crumbs[32].id, "199");
    assert_eq!(items, [get(&db, 200)?]);
    assert!(db.is_autocommit());
    Ok(())
}

#[test]
fn invalid_ancestry_returns_errors() -> Result<()> {
    let db = index()?;
    for parent in [11, 12, 999] {
        // cycle, file, missing
        db.execute("UPDATE nodes SET parent=? WHERE id=10", [parent])?;
        assert!(get(&db, 9007199254740993).is_err());
    }
    db.execute("DELETE FROM meta", [])?;
    assert!(get(&db, ROOT).is_err());
    Ok(())
}

#[test]
fn literal_names_and_direct_child_filters() -> Result<()> {
    let db = index()?;
    let find = |needle: &str| {
        search(
            &db,
            &Search {
                query: needle.into(),
                ..Search::default()
            },
        )
    };
    for needle in [
        "éTÉ",
        "_",
        "%",
        "!",
        "_100%!",
        "Été_100%!",
        "O'BRIEN",
        "bIn",
    ] {
        let hits = find(needle)?;
        assert_eq!(hits.len(), 1, "{needle}");
        assert_eq!(hits[0].id, "9007199254740993");
    }
    for needle in ["root", "' OR 1=1 --", "O'\0Brien", "*", &"%".repeat(60000)] {
        assert!(find(needle)?.is_empty());
    }
    let mut q = Search {
        parent: Some("10".into()),
        files_only: true,
        ..Search::default()
    };
    let direct_files = search(&db, &q)?;
    assert_eq!(direct_files.len(), 1);
    assert_eq!(direct_files[0].id, "12");
    q.before_utc = 46;
    assert!(search(&db, &q)?.is_empty()); // Unknown time is excluded.
    q.folders_only = true;
    assert!(search(&db, &q)?.is_empty());
    q.files_only = false;
    q.min_bytes = 40;
    assert_eq!(search(&db, &q)?[0].id, "11");
    q.before_utc = 45;
    assert!(search(&db, &q)?.is_empty());
    q.parent = Some("10 OR 1".into());
    assert!(search(&db, &q).is_err());
    Ok(())
}

#[test]
fn tied_pages_filter_before_skipping_and_limiting() -> Result<()> {
    let db = index()?;
    db.execute_batch(
        "WITH RECURSIVE ids(n) AS (VALUES(1017) UNION ALL SELECT n-1 FROM ids WHERE n>1)
        INSERT INTO nodes SELECT n+100,5,'Über_' || (1018-n),0,0,0,1,0,n%3,n%3,1,1 FROM ids;",
    )?;
    let mut expected: Vec<i64> = (1..=1017).collect();
    expected.sort_by_key(|n| (std::cmp::Reverse(n % 3), *n));
    let mut q = Search {
        query: "ber".into(),
        ..Search::default()
    };
    assert_eq!(search(&db, &q)?.len(), 100);
    q.limit = usize::MAX;
    for needle in ["ber", "üBER_"] {
        q.query = needle.into();
        for offset in [0, 500, 1000, 1017, usize::MAX] {
            q.offset = offset;
            let page = search(&db, &q)?;
            assert_eq!(page.len(), 1017usize.saturating_sub(offset).min(500));
            for (i, item) in page.iter().enumerate() {
                assert_eq!(item.id, (expected[offset + i] + 100).to_string());
            }
        }
    }
    Ok(())
}

#[test]
fn sparse_substrings_preserve_filters_ties_and_offsets_after_probe() -> Result<()> {
    let db = index()?;
    // Enough candidates to exhaust the size-ordered probe. Some early matches
    // have already been read when the search switches to a table scan.
    db.execute_batch(
        "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<24000)
         INSERT INTO nodes SELECT n+100,5,
             CASE WHEN n%211=0 THEN 'Été_%!' ELSE 'other' END,
             n%3=0,0,0,1,0,n%8,0,n%5,1 FROM ids;",
    )?;
    let mut expected: Vec<i64> = (1..=24000)
        .filter(|n| n % 211 == 0 && n % 3 != 0 && n % 8 >= 1 && (1..4).contains(&(n % 5)))
        .collect();
    expected.sort_by_key(|n| (Reverse(n % 8), *n));
    assert!(expected.len() > 25);
    for term in ["_%!", "éTÉ_%!"] {
        for offset in [0, 6, expected.len() - 2, expected.len()] {
            let page = search(
                &db,
                &Search {
                    query: term.into(),
                    files_only: true,
                    before_utc: 4,
                    min_bytes: 1,
                    limit: 19,
                    offset,
                    ..Search::default()
                },
            )?;
            let ids: Vec<_> = page.iter().map(|item| item.id.clone()).collect();
            let want: Vec<_> = expected
                .iter()
                .skip(offset)
                .take(19)
                .map(|n| (n + 100).to_string())
                .collect();
            assert_eq!(ids, want, "{term}, offset {offset}");
        }
    }
    Ok(())
}

#[test]
fn deep_substring_pages_and_large_offsets() -> Result<()> {
    let db = index()?;
    db.execute_batch(
        "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<9000)
         INSERT INTO nodes SELECT n+100,5,'Über',0,0,0,1,0,11,0,1,1 FROM ids;",
    )?;
    for term in ["ber", "ÜBER"] {
        let mut q = Search {
            query: term.into(),
            offset: 8999,
            ..Search::default()
        };
        assert_eq!(search(&db, &q)?, [get(&db, 9100)?]);
        q.offset = i64::MAX as usize;
        assert!(search(&db, &q)?.is_empty());
    }
    Ok(())
}

#[test]
fn tree_is_flat_parent_first_and_bounded() -> Result<()> {
    let db = index()?;
    let ids = |p, depth, budget| -> Result<Vec<String>> {
        Ok(tree(&db, p, depth, budget)?
            .into_iter()
            .map(|i| i.id)
            .collect())
    };
    assert!(ids(ROOT, 0, 10)?.is_empty());
    assert!(ids(ROOT, 3, 0)?.is_empty());
    assert!(ids(0, 3, 10)?.is_empty()); // Root's parent is also a valid record ID.
    assert_eq!(ids(ROOT, 1, 10)?, ["10", "0"]);
    assert_eq!(ids(ROOT, 2, 10)?, ["10", "0", "11", "12"]);
    assert_eq!(
        ids(ROOT, 3, 10)?,
        ["10", "0", "11", "12", "9007199254740993"]
    );
    assert_eq!(ids(ROOT, 3, 3)?, ["10", "11", "9007199254740993"]);
    assert_eq!(ids(10, 2, 10)?, ["11", "12", "9007199254740993"]);
    assert_eq!(ids(10, usize::MAX, 1)?, ["11"]);
    Ok(())
}

#[test]
fn sparse_history_brackets_target_and_compares_id_and_path() -> Result<()> {
    let db = index()?;
    let mut empty = Comparison {
        baseline_day: 0,
        current_day: 0,
        changes: Vec::new(),
    };
    assert_eq!(growth(&db, 7, 100)?, empty);
    db.execute_batch(
        "INSERT INTO history VALUES
        (30,5,'root',100), (30,10,'up',55), (30,11,'down',5),
        (30,12,'new',7), (30,14,'replaced',6), (30,16,'added',3);",
    )?;
    empty.current_day = 30;
    assert_eq!(growth(&db, 7, 100)?, empty);
    db.execute_batch(
        "INSERT INTO history VALUES
        (22,5,'root',100), (22,10,'up',47), (22,11,'down',14),
        (22,12,'old',7), (22,13,'replaced',6), (22,15,'removed',4),
        (24,5,'root',90), (10,5,'root',80);",
    )?;
    empty.baseline_day = 22;
    assert_eq!(growth(&db, 7, 0)?, empty);
    let all = growth(&db, 7, usize::MAX)?;
    assert_eq!(all.baseline_day, 22);
    assert_eq!(all.current_day, 30);
    assert_eq!(
        all.changes
            .iter()
            .map(|c| (c.path.as_str(), c.previous, c.current, c.delta))
            .collect::<Vec<_>>(),
        [
            ("down", 14, 5, -9),
            ("up", 47, 55, 8),
            ("new", 0, 7, 7),
            ("old", 7, 0, -7),
            ("replaced", 6, 0, -6),
            ("replaced", 0, 6, 6),
            ("removed", 4, 0, -4),
            ("added", 0, 3, 3),
        ]
    );
    assert_eq!(growth(&db, 8, 2)?.changes, all.changes[..2]);
    assert_eq!(growth(&db, 0, 1)?.baseline_day, 24);
    assert_eq!(growth(&db, i64::MAX, 1)?.baseline_day, 10);
    Ok(())
}

#[test]
fn wal_refresh_does_not_mix_root_and_ancestors() -> Result<()> {
    let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let path = tmp.path().join("fixture.sqlite");
    let writer = Connection::open(&path)?;
    writer.execute_batch("PRAGMA journal_mode=WAL;")?;
    fixture(&writer)?;
    let reader = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    {
        let tx = reader.unchecked_transaction()?;
        let mut paths = Paths::new(&tx)?;
        writer.execute_batch(
            r"BEGIN;
            UPDATE meta SET root='Z:\New';
            UPDATE nodes SET name='beta' WHERE id=10;
            COMMIT;",
        )?;
        assert_eq!(paths.directory(11)?, r"Z:\alpha\東京");
    }
    assert_eq!(get(&reader, 11)?.path, r"Z:\New\beta\東京");
    assert_eq!(search(&reader, &Search::default())?.len(), 5);
    assert_eq!(tree(&reader, ROOT, 3, 30)?.len(), 5);
    assert!(growth(&reader, 7, 30)?.changes.is_empty());
    assert!(reader.is_autocommit());
    Ok(())
}
