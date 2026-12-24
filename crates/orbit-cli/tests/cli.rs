#![cfg(windows)]

use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

fn run(dir: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_orbit-cli"))
        .args(args)
        .env("ORBIT_STORE_DIR", dir.path().join("indexes"))
        .output()
        .unwrap()
}

fn result(dir: &TempDir, args: &[&str]) -> Value {
    let output = run(dir, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn help_and_validation_work_without_an_index() {
    let dir = tempfile::tempdir().unwrap();
    let help = run(&dir, &["help"]);
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    for name in ["scan", "volumes", "browse", "find", "growth", "tree", "get"] {
        assert!(text.contains(name));
    }

    let path = dir.path().to_str().unwrap();
    for args in [
        &["scan"][..],
        &["scan", path, "--fast"],
        &["scan", path, "--force"],
        &["browse", "relative"],
        &["browse", path, "--limit", "501"],
        &["find", path, "--files-only", "--folders-only"],
        &["find", path, "--min-bytes=-1"],
        &["growth", path, "--days", "0"],
        &["tree", path, "--depth", "0"],
        &["tree", path, "--budget", "0"],
        &["get", path, "9223372036854775808"],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    let missing = run(&dir, &["get", path, "5"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains(path));
    assert!(!dir.path().join("indexes").exists());
}

#[test]
fn store_overrides_are_absolute_and_take_precedence_over_defaults() -> anyhow::Result<()> {
    let sandbox = tempfile::tempdir()?;
    let base = sandbox.path();
    let old = base.join("Orbit/Indexes");
    std::fs::create_dir_all(&old)?;
    let name = orbit_index::storage::file_name_for("Q:")?;
    let db = rusqlite::Connection::open(old.join(&name))?;
    db.execute_batch(
        "CREATE TABLE meta AS SELECT 'Q:' root, 1 scanned, 0 skipped, NULL journal, NULL usn;
         CREATE TABLE nodes AS SELECT 5 id, 11 bytes, 12 disk, 1 files;",
    )?;
    drop(db);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_orbit-cli"));
    cmd.arg("volumes")
        .env("LOCALAPPDATA", base)
        .env("ORBIT_INDEX_DIR", &old)
        .env_remove("ORBIT_STORE_DIR")
        .env_remove("ORBIT_V2_INDEX_DIR");
    let volumes = |cmd: &mut Command| -> anyhow::Result<Value> {
        let output = cmd.output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    assert_eq!(volumes(&mut cmd)?, json!([]));
    assert!(!base.join("Orbit/Data").try_exists()?);
    let previous = base.join("Orbit/v2/Indexes");
    std::fs::create_dir_all(&previous)?;
    std::fs::copy(old.join(&name), previous.join(&name))?;
    assert_eq!(volumes(&mut cmd)?[0]["volume"], "Q:");
    assert_eq!(std::fs::read_dir(&previous)?.count(), 1);
    assert!(!base.join("Orbit/Data").try_exists()?);

    let empty = base.join("empty");
    cmd.env("ORBIT_V2_INDEX_DIR", &empty);
    assert_eq!(volumes(&mut cmd)?, json!([]));
    cmd.env("ORBIT_STORE_DIR", &previous);
    assert_eq!(volumes(&mut cmd)?[0]["volume"], "Q:");
    for invalid in ["", "relative"] {
        cmd.env("ORBIT_STORE_DIR", invalid)
            .env("ORBIT_V2_INDEX_DIR", &empty);
        assert!(!cmd.output()?.status.success());
        cmd.env_remove("ORBIT_STORE_DIR")
            .env("ORBIT_V2_INDEX_DIR", invalid);
        assert!(!cmd.output()?.status.success());
    }
    assert!(!empty.try_exists()?);
    Ok(())
}

#[test]
fn scan_and_query_a_private_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("my files");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("sample.txt"), b"abc").unwrap();
    let path = root.to_str().unwrap();
    assert_eq!(result(&dir, &["volumes"]), json!([]));
    let summary = result(&dir, &["scan", path]);
    assert_eq!(summary["bytes"], 3);
    assert_eq!(summary["journal"], false);
    assert_eq!(result(&dir, &["volumes"]), json!([summary]));

    let children = result(&dir, &["browse", path]);
    assert_eq!(children.as_array().unwrap().len(), 1);
    let file = &children[0];
    assert_eq!(file["name"], "sample.txt");
    assert_eq!(file["parentId"], "5");
    let id = file["id"].as_str().unwrap();
    assert_eq!(&result(&dir, &["get", path, id]), file);
    assert_eq!(result(&dir, &["tree", path, "--depth", "1"]), children);
    assert_eq!(result(&dir, &["browse", path, "--offset", "1"]), json!([]));
    assert_eq!(
        result(&dir, &["find", path, "sample", "--files-only"]),
        children
    );
    assert_eq!(result(&dir, &["find", path, "--min-bytes", "4"]), json!([]));
}
