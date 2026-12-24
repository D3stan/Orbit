use super::*;

const NOW: i64 = 1_800_000_000;

fn cleanup(
    db: &Connection,
    within: i64,
    allocated: bool,
    min_bytes: i64,
    limit: usize,
    offset: usize,
    now: i64,
) -> Result<Value> {
    let search = Search {
        min_bytes,
        limit,
        offset,
        ..Default::default()
    };
    super::cleanup(db, within, allocated, &search, now, &[])
}

fn fixture() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE meta(root TEXT);
         INSERT INTO meta VALUES('Z:');
         CREATE TABLE nodes(id INTEGER PRIMARY KEY, parent INTEGER, name TEXT, dir INTEGER,
                            bytes INTEGER, disk INTEGER, latest INTEGER, files INTEGER, reparse INTEGER);
         CREATE INDEX nodes_parent ON nodes(parent,bytes DESC,id,disk,latest,files);
         CREATE INDEX nodes_bytes ON nodes(bytes DESC);
         INSERT INTO nodes VALUES (5,0,'',1,0,0,0,0,0);",
    )?;
    Ok(db)
}

#[test]
fn disjoint_ranked_pages_use_rollups_and_scope() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        r"UPDATE meta SET root='Z:\Labs';
        INSERT INTO nodes VALUES
         (10,5,'東京',1,325,130,0,5,0),
         (11,10,'Node_Modules',1,100,60,0,2,0),
         (12,11,'build',1,90,50,1,1,0),
         (13,12,'inner.tmp',0,90,50,1,1,0),
         (14,11,'outer.tmp',0,10,10,1,1,0),
         (15,10,'dist',1,110,10,1,1,0),
         (16,15,'a.txt',0,110,10,1,1,0),
         (17,10,'target',1,110,50,1,1,0),
         (18,17,'b.txt',0,110,50,1,1,0),
         (9223372036854775807,10,'last.tmp',0,5,10,1,1,0),
         (20,5,'outside.tmp',0,800,800,1,1,0);
        PRAGMA query_only=ON;",
    )?;
    let page = cleanup(&db, 10, true, 10, 2, 0, NOW)?;
    assert_eq!(page["total"], 4);
    assert_eq!(page["hasMore"], true);
    assert_eq!(page["items"][0]["path"], r"Z:\Labs\東京\Node_Modules");
    assert_eq!(page["items"][0]["files"], 2);
    assert_eq!(page["items"][0]["ageDays"], Value::Null);
    assert_eq!(page["items"][1]["name"], "target");
    assert_eq!(
        page["groups"],
        json!([
            {"category":"build","count":2,"bytes":220,"allocated":60},
            {"category":"node_modules","count":1,"bytes":100,"allocated":60},
            {"category":"temporary","count":1,"bytes":5,"allocated":10}
        ])
    );
    let next = cleanup(&db, 10, true, 10, 2, 2, NOW)?;
    assert_eq!(next["hasMore"], false);
    assert_eq!(next["groups"], page["groups"]);
    assert_eq!(next["items"][0]["name"], "dist");
    assert_eq!(next["items"][1]["id"], i64::MAX.to_string());
    let logical = cleanup(&db, 10, false, 110, 10, 0, NOW)?;
    assert_eq!(logical["total"], 2);
    assert_eq!(logical["items"][0]["name"], "dist");
    assert_eq!(logical["items"][1]["name"], "target");
    let inside = cleanup(&db, 11, false, 0, 10, 0, NOW)?;
    assert_eq!(inside["total"], 2);
    assert_eq!(inside["items"][0]["name"], "build");
    assert_eq!(inside["items"][1]["name"], "outer.tmp");
    Ok(())
}

#[test]
fn vm_review_survives_enclosing_temp_and_much_larger_unrelated_files() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        "INSERT INTO nodes VALUES
         (6,5,'VMs',1,30,10,1,2,0),
         (7,6,'Temp',1,20,10,1,1,0),
         (8,7,'ext4.vhdx',0,20,10,1,1,0),
         (9,6,'EXT4.VHDX',0,10,0,1,1,0),
         (10,5,'ext4.vhdx',0,40,30,1,1,0),
         (11,5,'link.vdi',0,50,50,1,1,1),
         (12,5,'machine.vmdk',0,70,20,1,1,0),
         (13,5,'snapshot.avhdx',0,80,30,1,1,0);
         WITH RECURSIVE n(i) AS (VALUES(100) UNION ALL SELECT i+1 FROM n WHERE i<5100)
         INSERT INTO nodes SELECT i,6,i||'.mp4',0,100000,200000,1,1,0 FROM n;",
    )?;
    let page = cleanup(&db, 6, true, 1, 1, 0, NOW)?;
    assert_eq!(page["total"], 1);
    assert_eq!(page["reviewOnly"], true);
    let disk = &page["items"][0];
    assert_eq!(disk["path"], r"Z:\VMs\Temp\ext4.vhdx");
    assert_eq!(disk["confidence"], "low");
    assert_eq!(disk["sameNameCount"], 2);
    assert!(
        disk["reason"]
            .as_str()
            .unwrap()
            .contains("not been compared")
    );
    assert!(disk["review"].as_str().unwrap().contains("Review only"));
    let all = cleanup(&db, ROOT, true, 0, 10, 0, NOW)?;
    assert_eq!(all["total"], 5);
    assert_eq!(
        all["groups"],
        json!([{"category":"virtualDisk", "count":5,"bytes":220,"allocated":90}])
    );
    assert_eq!(all["items"][4]["sameNameCount"], 3);
    Ok(())
}

#[test]
fn vm_name_counts_are_complete_beyond_the_cache_limit() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4096)
         INSERT INTO nodes SELECT 100+i,5,i||'.vhd',0,1,1,1,1,0 FROM n;
         INSERT INTO nodes VALUES(4200,5,'VM',1,1,1,1,1,0),
           (4201,5,'Étude.vhdx',0,100,100,1,1,0),
           (4202,4200,'étude.VHDX',0,1,1,1,1,0);",
    )?;
    let page = cleanup(&db, ROOT, true, 50, 1, 0, NOW)?;
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["sameNameCount"], 2);
    Ok(())
}

#[test]
fn protect_os_installer_cache_reparse_and_ambiguous_names() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        "INSERT INTO nodes VALUES
         (0,5,'$MFT',0,500,500,1,1,0),
         (6,5,'pagefile.sys',0,500,500,1,1,0),
         (7,5,'HIBERFIL.SYS',0,500,500,1,1,0),
         (8,5,'swapfile.sys',0,500,500,1,1,0),
         (9,5,'WiNdOwS',1,500,500,1,2,0),
         (10,9,'Installer',1,500,500,1,2,0),
         (11,10,'system.MSI',0,400,400,1,1,0),
         (12,10,'foo.tmp',0,100,100,1,1,0),
         (13,5,'System Volume Information',1,100,100,1,1,0),
         (14,13,'snapshot.vhd',0,100,100,1,1,0),
         (15,5,'Temp',1,100,100,1,1,1),
         (16,15,'inside.tmp',0,100,100,1,1,0),
         (17,5,'Package Cache',1,100,100,1,1,0),
         (18,17,'setup.exe',0,100,100,1,1,0),
         (19,5,'node_modules_backup',1,10,10,1,1,0),
         (20,5,'build',1,10,10,1,1,0),
         (21,20,'swapfile.sys',0,10,10,1,1,0),
         (22,5,'uninstaller.exe',0,10,10,1,1,0);",
    )?;
    for scope in [ROOT, 10, 15] {
        assert_eq!(cleanup(&db, scope, true, 0, 500, 0, NOW)?["total"], 0);
    }
    db.execute_batch(
        r"UPDATE meta SET root='Z:\Windows\Installer';
                      INSERT INTO nodes VALUES (30,5,'foo.msi',0,50,50,1,1,0);",
    )?;
    assert_eq!(cleanup(&db, ROOT, true, 0, 10, 0, NOW)?["total"], 0);
    Ok(())
}

#[test]
fn known_caches_and_installers_respect_age_and_view() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        "INSERT INTO nodes VALUES
         (6,5,'.nuget',1,100,110,1,1,0),
         (7,6,'packages',1,100,110,1,1,0),
         (8,7,'dep.dll',0,100,110,1,1,0),
         (9,5,'npm-cache',1,100,100,1,1,0),
         (10,9,'module.zip',0,100,100,1,1,0),
         (11,5,'packages',1,100,100,1,1,0),
         (12,11,'Setup.EXE',0,100,100,1800000000-90*86400,1,0),
         (13,5,'new.msi',0,80,80,1800000000-90*86400+1,1,0),
         (14,5,'unknown.msi',0,80,80,0,1,0),
         (15,5,'future.msi',0,80,80,1800000001,1,0),
         (16,5,'ordinary.exe',0,80,80,1,1,0),
         (17,5,'secret.tmp',0,1000,1000,1,1,0);
         ALTER TABLE nodes RENAME TO original;
         CREATE TEMP VIEW nodes AS SELECT * FROM original WHERE id<>17;
         PRAGMA query_only=ON;",
    )?;
    let page = cleanup(&db, ROOT, false, 0, 10, 0, NOW)?;
    assert_eq!(page["total"], 3);
    assert_eq!(page["groups"][0]["category"], "packageCache");
    assert_eq!(page["groups"][0]["count"], 2);
    assert_eq!(page["items"][2]["ageDays"], 90);
    assert_eq!(page["items"][2]["category"], "oldInstaller");
    assert!(
        !file_types(&db, ROOT, true)?
            .to_string()
            .contains("temporary")
    );
    Ok(())
}

#[test]
fn file_summaries_count_each_file_once_including_unknowns() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        "INSERT INTO nodes VALUES
         (6,5,'movies.mp4',1,345,90,1,6,0),
         (7,6,'nested',1,115,50,1,3,0),
         (8,6,'sample.MP4',0,100,10,1,1,0),
         (9,6,'EXT4.VHDX',0,120,20,1,1,0),
         (10,6,'README',0,10,10,1,1,0),
         (11,7,'clip.mkv',0,10,10,1,1,1),
         (12,7,'.gitignore',0,5,0,1,1,0),
         (13,7,'a.zip',0,100,40,1,1,0),
         (14,5,'outside.mov',0,400,500,1,1,0);",
    )?;
    let by_disk = file_types(&db, 6, true)?;
    assert_eq!(
        by_disk,
        json!({"total":4,"hasMore":false,"items":[
            {"category":"archives","files":1,"bytes":100,"allocated":40},
            {"category":"video","files":2,"bytes":110,"allocated":20},
            {"category":"virtualDisks","files":1,"bytes":120,"allocated":20},
            {"category":"other","files":2,"bytes":15,"allocated":10}
        ]})
    );
    assert_eq!(
        file_types(&db, 6, false)?["items"][0]["category"],
        "virtualDisks"
    );
    Ok(())
}

#[test]
fn refuse_invalid_paths_and_cycles_even_when_resolving_ancestors() -> Result<()> {
    let db = fixture()?;
    db.execute_batch("INSERT INTO nodes VALUES(6,5,'a',1,1,1,1,1,0),(7,6,'b',1,1,1,1,1,0),(8,7,'x.tmp',0,1,1,1,1,0);")?;
    for invalid in ["", "..", r"..\private", "a/b", "C:", "a\0b"] {
        db.execute("UPDATE nodes SET name=? WHERE id=6", [invalid])?;
        assert!(cleanup(&db, ROOT, true, 0, 10, 0, NOW).is_err());
        assert!(file_types(&db, ROOT, false).is_err());
    }
    db.execute_batch("UPDATE nodes SET name='a',parent=7 WHERE id=6")?;
    assert!(cleanup(&db, ROOT, true, 0, 10, 0, NOW).is_err());
    assert!(file_types(&db, 7, true).is_err());
    db.execute_batch(
        r"UPDATE nodes SET parent=5 WHERE id=6; UPDATE nodes SET name='..\secret.tmp' WHERE id=8;",
    )?;
    assert!(cleanup(&db, ROOT, true, 0, 10, 0, NOW).is_err());
    Ok(())
}

#[test]
fn unusual_ntfs_names_count_without_becoming_cleanup_suggestions() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        "INSERT INTO nodes VALUES
        (6,5,'build',1,30,30,1,3,0),(7,6,'name.',1,10,10,1,1,0),
        (8,7,'hidden.tmp',0,10,10,1,1,0),(9,6,'safe.tmp',0,10,10,1,1,0),
        (10,6,'odd .txt ',0,10,10,1,1,0),(11,5,'other',1,10,10,1,1,0),
        (12,11,'safe.mp4',0,10,10,1,1,0),(13,5,'odd\nname.tmp',0,1,1,1,1,0);",
    )?;
    let page = cleanup(&db, ROOT, true, 0, 10, 0, NOW)?;
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["name"], "safe.tmp");
    assert_eq!(file_types(&db, ROOT, true)?["items"][0]["files"], 3);
    assert_eq!(file_types(&db, 11, true)?["items"][0]["category"], "video");
    assert_eq!(cleanup(&db, 11, true, 0, 10, 0, NOW)?["total"], 0);
    Ok(())
}

#[test]
fn repository_markers_protect_the_checkout_and_leave_siblings_reviewable() -> Result<()> {
    for is_dir in [false, true] {
        let db = fixture()?;
        db.execute_batch(
            "INSERT INTO nodes VALUES
            (6,5,'build',1,100,100,1,2,0),(7,6,'project',1,80,80,1,1,0),
            (8,7,'source.rs',0,80,80,1,1,0),(9,6,'scratch.tmp',0,20,20,1,1,0),
            (10,5,'InstallerService.exe',0,200,200,1,1,0);",
        )?;
        db.execute(
            "INSERT INTO nodes VALUES(11,7,'.git',?,0,0,1,0,0)",
            [is_dir],
        )?;
        let page = cleanup(&db, ROOT, true, 0, 10, 0, NOW)?;
        assert_eq!(page["total"], 1);
        assert_eq!(page["items"][0]["name"], "scratch.tmp");
    }
    Ok(())
}

#[test]
fn deep_pages_wide_directory_and_late_largest_hit() -> Result<()> {
    let db = fixture()?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<70000)
         INSERT INTO nodes SELECT 100+i,5,i||'.tmp',0,1,1,1,1,0 FROM n;
         INSERT INTO nodes VALUES(70101,5,'last.vhd',0,3,4,1,1,0);
         PRAGMA query_only=ON;",
    )?;
    let page = cleanup(&db, ROOT, true, 0, 3, MAX_RANK - 1, NOW)?;
    assert_eq!(page["total"], 70001);
    assert_eq!(page["groups"][0]["count"], 70000);
    assert_eq!(page["items"][0]["name"], "65535.tmp");
    assert_eq!(page["items"][2]["name"], "65537.tmp");
    assert_eq!(
        cleanup(&db, ROOT, true, 0, 1, 0, NOW)?["items"][0]["name"],
        "last.vhd"
    );
    let end = cleanup(&db, ROOT, true, 0, 10, usize::MAX, NOW)?;
    assert_eq!(end["items"], json!([]));
    assert_eq!(end["hasMore"], false);
    assert_eq!(file_types(&db, ROOT, true)?["items"][0]["files"], 70000);
    Ok(())
}

#[test]
#[ignore = "five million synthetic rows; run in release mode"]
fn five_million_rows() -> Result<()> {
    use std::time::Instant;

    let db = fixture()?;
    db.execute_batch(
        "DROP INDEX nodes_bytes;
         DROP INDEX nodes_parent;
         WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<5000000)
         INSERT INTO nodes SELECT 100+i, CASE WHEN i%10=1 THEN 5 ELSE 101+(i-1)/10*10 END,
             CASE WHEN i%10=1 THEN 'project-'||i WHEN i%1000=0 THEN i||'.tmp' ELSE i||'.mp4' END,
             i%10=1, CASE WHEN i%10=1 THEN 9 ELSE 1 END, CASE WHEN i%10=1 THEN 18 ELSE 2 END,
             1, CASE WHEN i%10=1 THEN 9 ELSE 1 END,0 FROM n;
         INSERT INTO nodes VALUES(5000101,5,'last.vhdx',0,3,4,1,1,0);
         PRAGMA query_only=ON;",
    )?;
    let start = Instant::now();
    let page = cleanup(&db, ROOT, true, 0, 100, 0, NOW)?;
    eprintln!("cleanup: {:?}", start.elapsed());
    assert_eq!(page["total"], 5001);
    assert_eq!(page["items"][0]["name"], "last.vhdx");
    let start = Instant::now();
    let types = file_types(&db, ROOT, true)?;
    eprintln!("file_types: {:?}", start.elapsed());
    assert_eq!(types["items"][0]["files"], 4_495_000);
    assert_eq!(types["items"][0]["allocated"], 8_990_000);
    Ok(())
}
