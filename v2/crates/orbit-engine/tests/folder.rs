#![cfg(windows)]

use anyhow::{Context, Result};
use orbit_core::{Item, ROOT, Search, Summary};
use orbit_index::{catalog, storage};
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

#[test]
fn standard_folder_scan() -> Result<()> {
    // The override belongs only to this child, even when libtest runs in parallel.
    const CHILD: &str = "ORBIT_ENGINE_FOLDER_TEST_CHILD";
    if env::var_os(CHILD).is_none() {
        let sandbox = tempfile::tempdir()?;
        let index = sandbox.path().join("index");
        let status = Command::new(env::current_exe()?)
            .args(["--exact", "standard_folder_scan", "--nocapture"])
            .current_dir(sandbox.path())
            .env(CHILD, "1")
            .env("ORBIT_V2_INDEX_DIR", &index)
            .status()?;
        assert!(status.success(), "folder scan child exited with {status}");
        assert!(index.is_dir(), "child did not run the scan");
        return Ok(());
    }

    let sandbox = env::current_dir()?;
    assert_eq!(storage::location()?, sandbox.join("index"));
    let root = sandbox.join("資料 🚀");
    fs::create_dir(&root)?;
    let volume = storage::normalize(root.to_str().context("invalid test path")?)?;
    refresh(&root, &volume)?;
    failed_scans_preserve_index(&root, &volume)?;
    Ok(())
}

fn scan(volume: &str) -> Result<Summary> {
    let summary = orbit_engine::scan(
        volume,
        false,
        false,
        &AtomicBool::new(false),
        &mut |_, _| {},
        None,
    )?;
    assert_eq!(summary.volume, volume);
    assert!(!summary.journal);
    assert_eq!(summary.skipped, 0);
    Ok(summary)
}

fn items(volume: &str) -> Result<Vec<Item>> {
    catalog::search(&storage::open(volume, false)?, &Search::default())
}

fn refresh(root: &Path, volume: &str) -> Result<()> {
    let nested = root.join("café");
    fs::create_dir(&nested)?;
    fs::write(nested.join("音楽 🎵.bin"), [1; 4097])?;
    fs::write(root.join("obsolete"), [2; 10])?;
    let first = scan(volume)?;
    assert_eq!((first.files, first.bytes), (2, 4107));
    let before = items(volume)?;
    assert_eq!(before.len(), 3);
    let file = before.iter().find(|i| i.name == "音楽 🎵.bin").unwrap();
    assert_eq!(file.path, format!(r"{volume}\café\音楽 🎵.bin"));
    let folder = before.iter().find(|i| i.id == file.parent_id).unwrap();
    assert!(folder.is_directory);
    assert_eq!((folder.files, folder.bytes), (1, 4097));

    fs::rename(&nested, root.join("moved"))?;
    fs::write(root.join(r"moved\音楽 🎵.bin"), [3; 27])?;
    fs::remove_file(root.join("obsolete"))?;
    fs::write(root.join("added"), [4; 3])?;
    let second = scan(volume)?;
    assert_eq!((second.files, second.bytes), (2, 30));
    assert_eq!(catalog::volumes()?, [second]);
    let after = items(volume)?;
    assert_eq!(after.len(), 3);
    for (path, bytes) in [("moved", 27), (r"moved\音楽 🎵.bin", 27), ("added", 3)] {
        let expected = format!(r"{volume}\{path}");
        assert!(
            after.iter().any(|i| i.path == expected && i.bytes == bytes),
            "{expected}: {after:?}"
        );
    }
    Ok(())
}

fn failed_scans_preserve_index(root: &Path, volume: &str) -> Result<()> {
    let summaries = catalog::volumes()?;
    let previous = items(volume)?;
    let saved_root = catalog::get(&storage::open(volume, false)?, ROOT)?;
    let assert_preserved = || -> Result<()> {
        assert_eq!(catalog::volumes()?, summaries);
        assert_eq!(
            catalog::get(&storage::open(volume, false)?, ROOT)?,
            saved_root
        );
        assert_eq!(items(volume)?, previous);
        Ok(())
    };

    fs::write(root.join("uncommitted"), [5; 12])?;
    let cancel = AtomicBool::new(false);
    let result = orbit_engine::scan(
        volume,
        false,
        false,
        &cancel,
        &mut |stage, count| {
            // Cancel after emitting the replacement rows, before the transaction commits.
            if stage == "Building index" && count > 0 {
                cancel.store(true, Ordering::Release);
            }
        },
        None,
    );
    assert!(cancel.load(Ordering::Acquire));
    assert!(result.is_err());
    assert_preserved()?;

    let away = root.with_file_name("away");
    fs::rename(root, &away)?;
    assert!(scan(volume).is_err());
    assert_preserved()?;
    fs::rename(away, root)?;
    let retry = scan(volume)?;
    assert_eq!((retry.files, retry.bytes), (3, 42));
    Ok(())
}
