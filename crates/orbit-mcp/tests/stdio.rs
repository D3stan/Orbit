//! Exercise the actual binary against synthetic SQLite indexes. No live scans.
use orbit_index::storage;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::{TempDir, tempdir_in};

const PUBLIC: &str = r"C:\Example";
const PRIVATE: &str = r"C:\Example\Private";
const LARGE_ID: &str = "9223372036854775807";

fn sandbox() -> TempDir {
    tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
}

fn fixture(dir: &Path, volume: &str) -> PathBuf {
    let name = storage::file_for(volume).unwrap();
    let path = dir.join(name.file_name().unwrap());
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
        .env("ORBIT_V2_INDEX_DIR", dir)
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

fn data(result: &Value) -> Value {
    assert_eq!(result["isError"], false, "{result}");
    serde_json::from_str(text(result)).unwrap()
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
    ];
    for flags in [
        &["--share", "Z:"][..],
        &["--share-all", "--include-elevated"],
    ] {
        let results = run(dir.path(), flags, &calls);
        assert_eq!(data(&results[0]), json!([]));
        assert_eq!(results[1]["isError"], true);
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
