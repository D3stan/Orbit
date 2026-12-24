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
