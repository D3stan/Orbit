#![cfg(windows)]

use anyhow::{Context, Result};
use orbit_core::{ROOT, Search};
use orbit_index::{catalog, storage};
use std::{env, fs, process::Command, sync::atomic::AtomicBool};

#[test]
fn junction_above_selected_root_preserves_the_last_snapshot() -> Result<()> {
    // Keep both the fixture and SQLite location private to a fresh child process.
    const CHILD: &str = "ORBIT_FOLDER_BOUNDARY_CHILD";
    if env::var_os(CHILD).is_none() {
        let sandbox = tempfile::tempdir()?;
        let index = sandbox.path().join("index");
        let status = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "junction_above_selected_root_preserves_the_last_snapshot",
                "--nocapture",
            ])
            .current_dir(sandbox.path())
            .env(CHILD, "1")
            .env("ORBIT_V2_INDEX_DIR", &index)
            .status()?;
        assert!(status.success() && index.is_dir(), "child status: {status}");
        return Ok(());
    }

    let sandbox = env::current_dir()?;
    assert_eq!(storage::location()?, sandbox.join("index"));
    let ancestor = sandbox.join("ancestor");
    let root = ancestor.join(r"below\selected");
    let outside = sandbox.join(r"target\below\selected");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&outside)?;
    fs::write(root.join("original"), [1; 17])?;
    fs::write(outside.join("excluded"), [2; 29])?;

    let volume = storage::normalize(root.to_str().context("invalid fixture path")?)?;
    let scan = || {
        orbit_engine::scan(
            &volume,
            false,
            false,
            &AtomicBool::new(false),
            &mut |_, _| {},
            None,
        )
    };
    let before = scan()?;
    assert_eq!((before.files, before.bytes, before.skipped), (1, 17, 0));
    let snapshot = || -> Result<_> {
        let db = storage::open(&volume, false)?;
        Ok((
            catalog::summary(&db)?,
            catalog::get(&db, ROOT)?,
            catalog::search(&db, &Search::default())?,
        ))
    };
    let previous = snapshot()?;
    assert_eq!(previous.2[0].name, "original");

    // The selected folder still exists and is ordinary. Only its grandparent
    // is now a junction, on the same volume, leading to different contents.
    let saved = sandbox.join("saved");
    fs::rename(&ancestor, &saved)?;
    let output = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J", "ancestor", "target"])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(root.join("excluded").is_file());
    assert!(scan().is_err(), "scan crossed a junction above its root");
    assert_eq!(snapshot()?, previous);

    fs::remove_dir(&ancestor)?;
    fs::rename(saved, ancestor)?;
    fs::write(root.join("new"), [3; 2])?;
    let after = scan()?;
    assert_eq!((after.files, after.bytes, after.skipped), (2, 19, 0));
    Ok(())
}
