//! Exercise the actual binary against synthetic SQLite indexes. No live scans.
use orbit_index::storage;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};
use tempfile::{TempDir, tempdir_in};

const PUBLIC: &str = r"C:\Example";
const PRIVATE: &str = r"C:\Example\Private";
const LARGE_ID: &str = "9223372036854775807";

fn sandbox() -> TempDir {
    tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
}

fn fixture(dir: &Path, volume: &str) -> PathBuf {
    let path = dir.join(storage::file_name_for(volume).unwrap());
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE meta(root TEXT, scanned INTEGER, skipped INTEGER, journal TEXT, usn INTEGER, serial TEXT);
         CREATE TABLE nodes(id INTEGER PRIMARY KEY, parent INTEGER, name TEXT, dir INTEGER, size INTEGER,
            allocated INTEGER, modified INTEGER, reparse INTEGER, bytes INTEGER, disk INTEGER, latest INTEGER, files INTEGER);
         CREATE TABLE history(day INTEGER, id INTEGER, path TEXT, bytes INTEGER, PRIMARY KEY(day,id)) WITHOUT ROWID;
         INSERT INTO nodes VALUES
            (5,0,'',1,0,0,1,0,123,4096,1,2),
            (9223372036854775807,5,'Archive',1,0,0,1,0,100,4096,1,1),
            (7,9223372036854775807,'Report%_東京',0,100,4096,1,0,100,4096,1,1),
            (8,5,'Other',0,23,0,1,0,23,0,1,1);"
    ).unwrap();
    db.execute("INSERT INTO meta VALUES (?,1,0,NULL,NULL,NULL)", [volume])
        .unwrap();
    db.execute(
        "INSERT INTO history VALUES (1,5,?1,20),(8,5,?1,123)",
        [volume],
    )
    .unwrap();
    path
}

fn run(dir: &Path, flags: &[&str], calls: &[(&str, Value)]) -> Vec<Value> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_orbit-mcp"))
        .args(flags)
        .env("ORBIT_STORE_DIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25"}})).unwrap();
    for (i, (name, args)) in calls.iter().enumerate() {
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":i+1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let output = String::from_utf8(out.stdout).unwrap();
    let results: Vec<_> = output
        .lines()
        .enumerate()
        .map(|(i, line)| {
            assert!(line.len() <= 1024 * 1024);
            let response: Value = serde_json::from_str(line).unwrap();
            assert_eq!(response["id"], i);
            assert!(response["result"].is_object(), "{response}");
            response["result"].clone()
        })
        .skip(1)
        .collect();
    assert_eq!(results.len(), calls.len());
    results
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

fn payload(result: &Value) -> Value {
    assert_eq!(result["isError"], false, "{result}");
    serde_json::from_str(text(result)).unwrap()
}

fn data(result: &Value) -> Value {
    let mut page = payload(result);
    assert!(page["total"].is_u64() && page["hasMore"].is_boolean());
    if page.get("changes").is_some() {
        return page;
    }
    assert!(page["items"].is_array());
    page["items"].take()
}

#[test]
fn all_tools_read_existing_data_and_preserve_ids() {
    let dir = sandbox();
    let file = fixture(dir.path(), PUBLIC);
    let before = fs::read(&file).unwrap();
    let results = run(
        dir.path(),
        &["--share", "c:/Example/"],
        &[
            ("orbit_volumes", json!({})),
            ("orbit_browse", json!({"volume":PUBLIC})),
            (
                "orbit_browse",
                json!({"volume":PUBLIC,"parent":5,"limit":1,"offset":1}),
            ),
            ("orbit_browse", json!({"volume":PUBLIC,"parent":LARGE_ID})),
            (
                "orbit_find",
                json!({"volume":PUBLIC,"query":"%_東京","minBytes":50,"beforeUtc":2}),
            ),
            (
                "orbit_largest",
                json!({"volume":PUBLIC,"limit":1,"filesOnly":true}),
            ),
            ("orbit_stale_folders", json!({"volume":PUBLIC,"days":1})),
            ("orbit_growth", json!({"volume":PUBLIC})),
            ("orbit_request_rescan", json!({"volume":PUBLIC})),
        ],
    );
    assert_eq!(data(&results[0])[0]["volume"], PUBLIC);
    assert_eq!(data(&results[1])[0]["id"], LARGE_ID);
    assert_eq!(data(&results[2])[0]["name"], "Other");
    assert_eq!(data(&results[3])[0]["parentId"], LARGE_ID);
    assert_eq!(
        data(&results[3])[0]["path"],
        r"C:\Example\Archive\Report%_東京"
    );
    assert_eq!(data(&results[3]), data(&results[4]));
    assert_eq!(data(&results[3]), data(&results[5]));
    assert_eq!(data(&results[6])[0]["name"], "Archive");
    assert_eq!(data(&results[7])["changes"][0]["delta"], 103);
    assert_eq!(data(&results[7])["baselineDate"], "1970-01-02");
    assert_eq!(data(&results[7])["currentDate"], "1970-01-09");
    assert_eq!(data(&results[0])[0]["scannedAt"], "1970-01-01T00:00:01Z");
    assert_eq!(data(&results[5])[0]["modifiedAt"], "1970-01-01T00:00:01Z");
    assert!(payload(&results[5])["scanAgeSeconds"].as_i64().unwrap() > 0);
    assert_eq!(payload(&results[5])["hasMore"], true);
    assert_eq!(payload(&results[5])["total"], 2);
    assert_eq!(payload(&results[2])["hasMore"], false);
    assert_eq!(
        payload(&results[8])["request"],
        r#"{"orbitRequest":"rescan","volume":"C:\\Example","scanned":1,"journal":false}"#
    );
    let request: Value =
        serde_json::from_str(payload(&results[8])["request"].as_str().unwrap()).unwrap();
    assert_eq!(
        request,
        json!({"orbitRequest":"rescan", "volume":PUBLIC,"journal":false,"scanned":1})
    );
    assert_eq!(fs::read(file).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn exact_shares_hide_other_roots_and_denials_match_missing_indexes() {
    let dir = sandbox();
    fixture(dir.path(), PUBLIC);
    fixture(dir.path(), PRIVATE);
    let calls = [
        ("orbit_volumes", json!({})),
        ("orbit_browse", json!({"volume":PRIVATE})),
        ("orbit_growth", json!({"volume":"D:"})),
    ];
    let none = run(dir.path(), &[], &calls);
    assert_eq!(data(&none[0]), json!([]));
    let selected = run(dir.path(), &["--share", PUBLIC, "--share", "D:"], &calls);
    assert_eq!(data(&selected[0]).as_array().unwrap().len(), 1);
    assert_eq!(data(&selected[0])[0]["volume"], PUBLIC);
    assert_eq!(selected[1]["isError"], true);
    assert_eq!(selected[1], selected[2]);
    assert_eq!(none[1], selected[1]);
    assert!(!format!("{selected:?}").contains("Private"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    for flags in [
        &["--share-all"][..],
        &["--share", PUBLIC, "--share", PRIVATE],
    ] {
        let both = run(dir.path(), flags, &calls);
        assert_eq!(data(&both[0]).as_array().unwrap().len(), 2);
        assert_eq!(data(&both[1])[0]["name"], "Archive");
    }
}

#[test]
fn journal_indexes_require_both_grants_for_every_tool() {
    let dir = sandbox();
    fixture(dir.path(), PUBLIC);
    let elevated = fixture(dir.path(), "Z:");
    // Even an empty, non-NULL journal value marks an elevated index.
    Connection::open(&elevated)
        .unwrap()
        .execute("UPDATE meta SET journal='',usn=0", [])
        .unwrap();
    let before = fs::read(&elevated).unwrap();
    let calls = [
        ("orbit_volumes", json!({})),
        ("orbit_browse", json!({"volume":"Z:"})),
        ("orbit_find", json!({"volume":"Z:","query":"Archive"})),
        ("orbit_largest", json!({"volume":"Z:", "foldersOnly":true})),
        ("orbit_stale_folders", json!({"volume":"Z:"})),
        ("orbit_growth", json!({"volume":"Z:"})),
        ("orbit_cleanup_candidates", json!({"volume":"Z:"})),
        ("orbit_file_types", json!({"volume":"Z:"})),
        ("orbit_request_rescan", json!({"volume":"Z:"})),
        ("orbit_browse", json!({"volume":"D:"})),
    ];
    for flags in [
        &["--share-all"][..],
        &["--share", PUBLIC, "--share", "Z:"],
        &["--include-elevated", "--share", PUBLIC],
    ] {
        let results = run(dir.path(), flags, &calls);
        let volumes = data(&results[0]);
        assert_eq!(volumes.as_array().unwrap().len(), 1);
        assert_eq!(volumes[0]["volume"], PUBLIC);
        let missing = results.last().unwrap();
        assert_eq!(missing["isError"], true);
        assert!(results[1..].iter().all(|r| r == missing));
    }
    for flags in [
        &["--share-all", "--include-elevated"][..],
        &["--include-elevated", "--share", "Z:"],
    ] {
        let results = run(dir.path(), flags, &calls);
        let volumes = data(&results[0]);
        let volumes = volumes.as_array().unwrap();
        assert_eq!(
            volumes.len(),
            if flags.contains(&"--share-all") { 2 } else { 1 }
        );
        let z = volumes.last().unwrap();
        assert_eq!(z["volume"], "Z:");
        assert_eq!(z["journal"], true);
        for result in &results[1..5] {
            assert_eq!(data(result)[0]["name"], "Archive");
        }
        assert_eq!(data(&results[5])["changes"][0]["delta"], 103);
        assert_eq!(data(&results[6]), json!([]));
        assert!(data(&results[7]).is_array());
        let request: Value =
            serde_json::from_str(payload(&results[8])["request"].as_str().unwrap()).unwrap();
        assert_eq!(request["journal"], true);
    }
    assert_eq!(fs::read(elevated).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn unconfirmed_fast_estimates_stay_local_even_with_elevated_grants() {
    let dir = sandbox();
    let db = Connection::open(fixture(dir.path(), "Z:")).unwrap();
    db.execute("UPDATE meta SET journal='123',usn=NULL,serial='45'", [])
        .unwrap();
    let calls = [
        ("orbit_volumes", json!({})),
        ("orbit_browse", json!({"volume":"Z:"})),
        ("orbit_largest", json!({"volume":"Z:"})),
        ("orbit_find", json!({"volume":"Z:","query":"Archive"})),
        ("orbit_stale_folders", json!({"volume":"Z:"})),
        ("orbit_growth", json!({"volume":"Z:"})),
        ("orbit_cleanup_candidates", json!({"volume":"Z:"})),
        ("orbit_file_types", json!({"volume":"Z:"})),
        ("orbit_request_rescan", json!({"volume":"Z:"})),
    ];
    for flags in [
        &["--share", "Z:"][..],
        &["--share-all", "--include-elevated"],
    ] {
        let results = run(dir.path(), flags, &calls);
        assert_eq!(data(&results[0]), json!([]));
        assert!(results[1..].iter().all(|result| result["isError"] == true));
    }
}

#[test]
fn ambiguous_or_mismatched_metadata_cannot_authorize_history() {
    let dir = sandbox();
    let db = Connection::open(fixture(dir.path(), PUBLIC)).unwrap();
    let calls = [
        ("orbit_volumes", json!({})),
        ("orbit_growth", json!({"volume":PUBLIC})),
    ];
    for sql in [
        "INSERT INTO meta SELECT root,scanned,skipped,'123',0,'456' FROM meta",
        "DELETE FROM meta WHERE journal IS NOT NULL; UPDATE meta SET root='D:'",
        "DELETE FROM meta",
    ] {
        db.execute_batch(sql).unwrap();
        let results = run(dir.path(), &["--share", PUBLIC], &calls);
        assert_eq!(data(&results[0]), json!([]));
        assert_eq!(results[1]["isError"], true);
    }
}

#[test]
fn discard_mismatched_paths_and_oversized_output_without_losing_sync() {
    let dir = sandbox();
    let db = Connection::open(fixture(dir.path(), PUBLIC)).unwrap();
    db.execute("UPDATE history SET path='D:\\Private'", [])
        .unwrap();
    db.execute("UPDATE nodes SET name='..' WHERE id=8", [])
        .unwrap();
    db.execute("UPDATE nodes SET name=? WHERE id=7", ["x".repeat(600_000)])
        .unwrap();
    drop(db);
    let r = run(
        dir.path(),
        &["--share", PUBLIC],
        &[
            ("orbit_growth", json!({"volume":PUBLIC})),
            ("orbit_browse", json!({"volume":PUBLIC})),
            ("orbit_browse", json!({"volume":PUBLIC,"parent":LARGE_ID})),
            ("orbit_volumes", json!({})),
        ],
    );
    assert_eq!(r[0]["isError"], true);
    assert_eq!(r[0], r[1]);
    assert!(!text(&r[0]).contains("Private"));
    assert_eq!(r[2]["isError"], true);
    assert!(text(&r[2]).contains("1 MiB"));
    assert_eq!(data(&r[3])[0]["volume"], PUBLIC);
}

#[test]
fn rank_on_disk_then_scope_and_page_a_subtree_by_path() {
    let dir = sandbox();
    let file = fixture(dir.path(), "Z:");
    Connection::open(&file)
        .unwrap()
        .execute_batch(
            "UPDATE nodes SET bytes=610,disk=469,files=3 WHERE id=5;
         UPDATE nodes SET name='ProgramData',bytes=310,disk=171 WHERE name='Archive';
         UPDATE nodes SET size=310,allocated=171,bytes=310,disk=171 WHERE id=7;
         UPDATE nodes SET name='Users',dir=1,size=0,bytes=300,disk=298,files=2 WHERE id=8;
         INSERT INTO nodes VALUES (10,8,'Example',1,0,0,1,0,300,298,1,2),
         (11,10,'AppData',1,0,0,1,0,300,298,1,2),
         (12,11,'Report.mov',0,200,98,1,0,200,98,1,1),
         (13,11,'Report2.mov',0,100,200,1,0,100,200,1,1);",
        )
        .unwrap();
    let r = run(
        dir.path(),
        &["--share", "Z:"],
        &[
            ("orbit_browse", json!({"volume":"Z:"})),
            ("orbit_browse", json!({"volume":"Z:","sortBy":"logical"})),
            (
                "orbit_browse",
                json!({"volume":"Z:","path":r"Users\Example\AppData","limit":1}),
            ),
            (
                "orbit_find",
                json!({"volume":"Z:","path":r"Z:\Users","query":"report","minBytes":110}),
            ),
            (
                "orbit_largest",
                json!({"volume":"Z:","path":"Users","filesOnly":true,"sortBy":"logical"}),
            ),
            ("orbit_stale_folders", json!({"volume":"Z:","path":"Users"})),
            (
                "orbit_largest",
                json!({"volume":"Z:","nonOverlapping":true}),
            ),
            (
                "orbit_find",
                json!({"volume":"Z:","path":"Users","query":"report","offset":99}),
            ),
            ("orbit_file_types", json!({"volume":"Z:","path":"Users"})),
            (
                "orbit_largest",
                json!({"volume":"Z:","path":r"Users\..\ProgramData"}),
            ),
            ("orbit_browse", json!({"volume":"Z:","path":r"C:\Example"})),
        ],
    );
    assert_eq!(data(&r[0])[0]["name"], "Users");
    assert_eq!(payload(&r[0])["sortBy"], "allocated");
    assert_eq!(payload(&r[1])["sortBy"], "logical");
    assert_eq!(data(&r[1])[0]["name"], "ProgramData");
    assert_eq!(data(&r[2])[0]["name"], "Report2.mov");
    assert_eq!(payload(&r[2])["hasMore"], true);
    assert_eq!(data(&r[3]), data(&r[2]));
    assert_eq!(data(&r[4])[0]["name"], "Report.mov");
    assert_eq!(payload(&r[5])["total"], 2);
    assert_eq!(data(&r[6]), data(&r[0]));
    assert_eq!(payload(&r[7])["total"], 2);
    assert_eq!(payload(&r[7])["hasMore"], false);
    assert_eq!(data(&r[8])[0]["files"], 2);
    assert_eq!(data(&r[8])[0]["allocated"], 298);
    assert_eq!(r[9]["isError"], true);
    assert_eq!(r[10]["isError"], true);
}

#[test]
fn excluded_subtrees_never_reach_ids_totals_history_or_suggestions() {
    let dir = sandbox();
    let path = fixture(dir.path(), PUBLIC);
    fixture(dir.path(), PRIVATE);
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            r"INSERT INTO nodes VALUES
           (10,5,'Private',1,0,0,3,0,5000000000,5000000000,9,1),
           (11,10,'VMs',1,0,0,3,0,5000000000,5000000000,9,1),
           (12,11,'Secret.vhdx',0,5000000000,5000000000,9,0,5000000000,5000000000,9,1),
           (13,5,'Private2',1,0,0,3,0,2000000000,2000000000,4,1),
           (14,13,'Visible.vhdx',0,2000000000,2000000000,4,0,2000000000,2000000000,4,1);
          UPDATE meta SET skipped=987654;
          UPDATE nodes SET bytes=7000000123,disk=7000004096,files=4 WHERE id=5;
          INSERT INTO history VALUES (8,10,'C:\Example\Private',5000000000);",
        )
        .unwrap();
    let before = fs::read(&path).unwrap();
    let results = run(
        dir.path(),
        &["--share-all", "--exclude", r"C:\EXAMPLE\private"],
        &[
            ("orbit_volumes", json!({})),
            ("orbit_browse", json!({"volume":PUBLIC})),
            ("orbit_largest", json!({"volume":PUBLIC,"filesOnly":true})),
            ("orbit_find", json!({"volume":PUBLIC,"query":"Secret"})),
            ("orbit_stale_folders", json!({"volume":PUBLIC})),
            ("orbit_cleanup_candidates", json!({"volume":PUBLIC})),
            ("orbit_file_types", json!({"volume":PUBLIC})),
            ("orbit_browse", json!({"volume":PUBLIC,"parent":"11"})),
            ("orbit_browse", json!({"volume":PUBLIC,"path":"Private"})),
            ("orbit_growth", json!({"volume":PUBLIC})),
            ("orbit_request_rescan", json!({"volume":PRIVATE})),
            (
                "orbit_cleanup_candidates",
                json!({"volume":PUBLIC,"path":r"Private\VMs"}),
            ),
            (
                "orbit_file_types",
                json!({"volume":PUBLIC,"path":"Private"}),
            ),
        ],
    );
    let volumes = data(&results[0]);
    assert_eq!(volumes.as_array().unwrap().len(), 1);
    assert_eq!(volumes[0]["filtered"], true);
    assert!(volumes[0]["skipped"].is_null());
    assert_eq!(volumes[0]["files"], 3);
    assert_eq!(volumes[0]["allocated"], 2_000_004_096_i64);
    assert_eq!(payload(&results[1])["total"], 3);
    assert_eq!(data(&results[2])[0]["name"], "Visible.vhdx");
    assert_eq!(payload(&results[3])["total"], 0);
    assert_eq!(payload(&results[4])["total"], 2);
    assert_eq!(data(&results[5])[0]["name"], "Visible.vhdx");
    assert_eq!(data(&results[6])[0]["allocated"], 2_000_000_000_i64);
    assert!(results[7]["isError"] == true || data(&results[7]) == json!([]));
    assert!(results[8..].iter().all(|r| r["isError"] == true));
    for result in &results {
        let output = text(result).replace("Private2", "");
        assert!(
            !output.contains("Private")
                && !output.contains("Secret")
                && !output.contains("\"skipped\":987654")
                && !output.contains("5000000000")
        );
    }
    assert_eq!(fs::read(path).unwrap(), before);
}

#[test]
fn cleanup_never_suggests_a_folder_containing_an_excluded_path() {
    let dir = sandbox();
    let db = Connection::open(fixture(dir.path(), PUBLIC)).unwrap();
    db.execute_batch(
        "UPDATE nodes SET name='build' WHERE name='Archive';
        UPDATE nodes SET name='scratch.tmp' WHERE id=7;
        INSERT INTO nodes VALUES(9,9223372036854775807,'Private',1,0,0,1,0,0,0,1,0);",
    )
    .unwrap();
    for excluded in [r"C:\Example\build\Private", r"C:\Example\build\Pending"] {
        let results = run(
            dir.path(),
            &["--share", PUBLIC, "--exclude", excluded],
            &[
                ("orbit_cleanup_candidates", json!({"volume":PUBLIC})),
                (
                    "orbit_cleanup_candidates",
                    json!({"volume":PUBLIC,"path":"build"}),
                ),
            ],
        );
        for result in results {
            assert_eq!(payload(&result)["total"], 1);
            assert_eq!(data(&result)[0]["name"], "scratch.tmp");
        }
    }
}

#[test]
fn filtered_roots_reject_malformed_names_and_keep_missing_cuts_private() {
    let dir = sandbox();
    let db = Connection::open(fixture(dir.path(), PUBLIC)).unwrap();
    let flags = ["--share", PUBLIC, "--exclude", PRIVATE];
    let calls = [
        ("orbit_volumes", json!({})),
        ("orbit_growth", json!({"volume":PUBLIC})),
        ("orbit_file_types", json!({"volume":PUBLIC})),
    ];
    // A missing folder may still appear in an earlier snapshot.
    let before = run(dir.path(), &flags, &calls);
    assert_eq!(data(&before[0])[0]["files"], 2);
    assert_eq!(before[1]["isError"], true);
    assert_eq!(before[2]["isError"], false);
    db.execute(
        r"UPDATE nodes SET name='Private\Secret.vhdx' WHERE id=8",
        [],
    )
    .unwrap();
    let after = run(dir.path(), &flags, &calls);
    assert_eq!(data(&after[0]), json!([]));
    assert_eq!(after[1], before[1]);
    assert_eq!(after[2], after[1]);
}

#[test]
fn volume_and_history_counts_apply_before_paging() {
    let dir = sandbox();
    let db = Connection::open(fixture(dir.path(), PUBLIC)).unwrap();
    fixture(dir.path(), PRIVATE);
    db.execute_batch(
        r"INSERT INTO history VALUES (8,8,'C:\Example\New',20),(1,9,'C:\Example\Old',60);",
    )
    .unwrap();
    let results = run(
        dir.path(),
        &["--share-all"],
        &[
            ("orbit_volumes", json!({"limit":1})),
            ("orbit_volumes", json!({"limit":1,"offset":1})),
            (
                "orbit_growth",
                json!({"volume":PUBLIC,"limit":1,"offset":1}),
            ),
            (
                "orbit_growth",
                json!({"volume":PUBLIC,"limit":1,"offset":100}),
            ),
        ],
    );
    assert_eq!(payload(&results[0])["total"], 2);
    assert_eq!(payload(&results[0])["hasMore"], true);
    assert_eq!(data(&results[0])[0]["volume"], PUBLIC);
    assert_eq!(payload(&results[1])["hasMore"], false);
    assert_eq!(data(&results[1])[0]["volume"], PRIVATE);
    assert_eq!(data(&results[2])["total"], 3);
    assert_eq!(data(&results[2])["hasMore"], true);
    assert_eq!(data(&results[2])["changes"][0]["delta"], -60);
    assert_eq!(data(&results[3])["total"], 3);
    assert_eq!(data(&results[3])["hasMore"], false);
    assert_eq!(data(&results[3])["changes"], json!([]));
}

#[test]
fn shared_folder_paths_respect_scope_and_exclusions_across_refreshes() {
    let dir = sandbox();
    let path = fixture(dir.path(), PUBLIC);
    let db = Connection::open(&path).unwrap();
    let flags = [
        "--share",
        PUBLIC,
        "--exclude",
        r"C:\Example\Archive\Private",
    ];
    let calls = [
        (
            "orbit_find",
            json!({"volume":PUBLIC,"path":r"C:\Example\Archive","query":"report"}),
        ),
        (
            "orbit_browse",
            json!({"volume":PUBLIC,"path":r"C:\Example2\Archive"}),
        ),
        (
            "orbit_browse",
            json!({"volume":PUBLIC,"path":r"C:\Example\Archive\Private"}),
        ),
        ("orbit_browse", json!({"volume":PUBLIC,"path":"Archive"})),
        ("orbit_browse", json!({"volume":PUBLIC,"parent":LARGE_ID})),
    ];
    let initial = run(dir.path(), &flags, &calls);
    db.execute_batch("INSERT INTO nodes VALUES
            (10,9223372036854775807,'Private',1,0,0,5,0,1000,4096,9,1),
            (11,10,'Report-secret',0,1000,4096,9,0,1000,4096,9,1);
        UPDATE nodes SET bytes=bytes+1000,disk=disk+4096,latest=9,files=files+1 WHERE dir=1 AND id<>10;
        UPDATE meta SET scanned=2;").unwrap();
    let refreshed = run(dir.path(), &flags, &calls);
    for r in [&initial, &refreshed] {
        assert_eq!(payload(&r[0])["total"], 1);
        assert_eq!(r[1]["isError"], true);
        assert_eq!(r[2], r[1]);
        assert_eq!(data(&r[0]), data(&r[3]));
        assert_eq!(data(&r[3]), data(&r[4]));
        assert!(!format!("{r:?}").contains("secret"));
    }
    assert_eq!(data(&initial[3]), data(&refreshed[3]));
    assert_eq!(payload(&initial[3])["scanned"], 1);
    assert_eq!(payload(&refreshed[3])["scanned"], 2);
}

#[test]
#[ignore = "one million synthetic files; run in release mode"]
fn million_file_filtered_snapshot() {
    let dir = sandbox();
    let db = Connection::open(fixture(dir.path(), PUBLIC)).unwrap();
    db.execute_batch(
        "DELETE FROM nodes WHERE id<>5;
         UPDATE nodes SET bytes=1000000000,disk=4096000000,files=1000000;
         WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<999)
         INSERT INTO nodes SELECT 10+i,5,'Project-'||i,1,0,0,1,0,1000000,4096000,1,1000 FROM n;
         WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<999999)
         INSERT INTO nodes SELECT 1010+i,10+i/1000,i||CASE WHEN i%1000=0 THEN '.tmp' ELSE '.mp4' END,
          0,1000,4096,1,0,1000,4096,1,1 FROM n;
         CREATE INDEX nodes_parent ON nodes(parent,bytes DESC,id,disk,latest,files);
         CREATE INDEX nodes_bytes ON nodes(bytes DESC);",
    ).unwrap();
    drop(db);
    let flags = ["--share", PUBLIC, "--exclude", r"C:\Example\Project-0"];
    for (name, args, count) in [
        ("orbit_volumes", json!({}), 1),
        (
            "orbit_browse",
            json!({"volume":PUBLIC,"path":"Project-1","limit":5}),
            1000,
        ),
        (
            "orbit_largest",
            json!({"volume":PUBLIC,"filesOnly":true,"limit":5}),
            999000,
        ),
        (
            "orbit_find",
            json!({"volume":PUBLIC,"query":".tmp","limit":5}),
            999,
        ),
        (
            "orbit_cleanup_candidates",
            json!({"volume":PUBLIC,"limit":5}),
            999,
        ),
        ("orbit_file_types", json!({"volume":PUBLIC}), 2),
    ] {
        let start = Instant::now();
        let result = run(dir.path(), &flags, &[(name, args)]);
        eprintln!("{name}: {:?}", start.elapsed());
        let page = payload(&result[0]);
        assert_eq!(page["total"], count);
        let first = &page["items"][0];
        match name {
            "orbit_volumes" => assert_eq!(first["files"], 999000),
            "orbit_file_types" => assert_eq!(first["files"], 998001),
            _ => assert_eq!(first["path"], r"C:\Example\Project-1\1000.tmp"),
        }
    }
}
