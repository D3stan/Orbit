use super::*;
use crate::ROOT;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    os::windows::{
        fs::{OpenOptionsExt, symlink_dir},
        io::AsRawHandle,
    },
    process::Command,
    sync::atomic::Ordering,
    time::{Duration, UNIX_EPOCH},
};
use tempfile::tempdir;
use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
};

fn collect(root: &Path) -> Result<(i64, Vec<Entry>)> {
    let mut rows = Vec::new();
    let skipped = scan(root, &AtomicBool::new(false), &mut |entry| {
        rows.push(entry);
        Ok(())
    })?;
    Ok((skipped, rows))
}

#[test]
fn streams_parent_first_with_metadata_and_one_row_per_hard_link_group() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path().join("root");
    let nested = root.join("文件 📁");
    fs::create_dir_all(&nested)?;
    let file = root.join("original.bin");
    fs::write(&file, [0x55; 8192])?;
    File::options()
        .write(true)
        .open(&file)?
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_001))?;
    fs::hard_link(&file, nested.join("another.bin"))?;
    fs::write(nested.join("small"), b"abc")?;
    let (skipped, rows) = collect(&root)?;
    assert_eq!(skipped, 0);
    assert_eq!(rows.len(), 4, "{rows:?}");
    let first = &rows[0];
    assert_eq!(
        (first.id, first.parent_id, first.name.as_str()),
        (ROOT, 0, "root")
    );
    assert_eq!(
        first.modified_utc,
        fs::metadata(&root)?
            .modified()?
            .duration_since(UNIX_EPOCH)?
            .as_secs() as i64
    );
    let directory = rows.iter().find(|r| r.name == "文件 📁").unwrap();
    assert_eq!(directory.parent_id, ROOT);
    assert!(directory.is_directory && !directory.reparse);
    assert_eq!((directory.size, directory.allocated), (0, 0));
    let original = rows.iter().find(|r| r.name == "original.bin").unwrap();
    assert_eq!(
        (original.size, original.modified_utc),
        (8192, 1_700_000_001)
    );
    assert!(original.allocated > 0 && !original.is_directory);
    let small = rows.iter().find(|r| r.name == "small").unwrap();
    assert_eq!((small.size, small.parent_id), (3, directory.id));
    let mut known = HashSet::from([0]);
    for row in rows {
        assert!(known.contains(&row.parent_id) && known.insert(row.id));
    }
    Ok(())
}

#[test]
fn scans_long_paths_and_multiple_native_batches() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path();
    let deep = root
        .join("a".repeat(120))
        .join("b".repeat(120))
        .join("c".repeat(80));
    fs::create_dir_all(&deep)?;
    for n in 0..360 {
        File::create(deep.join(format!("{n:04}-{}", "x".repeat(90))))?;
    }
    let (skipped, rows) = collect(root)?;
    assert_eq!((skipped, rows.len()), (0, 364));
    let (skipped, rows) = collect(&deep)?;
    assert_eq!((skipped, rows.len()), (0, 361));
    assert_eq!(
        rows.iter().map(|r| &r.name).collect::<HashSet<_>>().len(),
        361
    );
    Ok(())
}

#[test]
fn inaccessible_child_counts_once_and_bad_roots_fail() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path();
    let locked = root.join("locked");
    fs::create_dir(&locked)?;
    fs::write(locked.join("unseen"), b"x")?;
    fs::write(root.join("visible"), b"x")?;
    let _lock = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(0)
        .open(&locked)?;
    for path in [&locked, &root.join("visible"), &root.join("missing")] {
        assert!(collect(path).is_err());
    }
    let (skipped, rows) = collect(root)?;
    assert_eq!((skipped, rows.len()), (1, 3));
    assert!(rows.iter().any(|r| r.name == "visible"));
    Ok(())
}

#[test]
fn counts_a_vanished_child_and_reports_the_root_volume() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path();
    let handle = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the directory handle and writable output remain live during the call.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let child = root.join("gone");
    fs::create_dir(&child)?;
    let result = scan_with_serial(root, &AtomicBool::new(false), &mut |entry| {
        if entry.name == "gone" {
            fs::remove_dir(&child)?;
        }
        Ok(())
    })?;
    assert_eq!(result, (1, info.dwVolumeSerialNumber));
    Ok(())
}

fn make_junction(sandbox: &Path) -> Result<()> {
    let target = sandbox.join("target");
    fs::create_dir(&target)?;
    fs::write(target.join("unseen"), b"x")?;
    let output = Command::new("cmd.exe")
        .current_dir(sandbox)
        .args(["/d", "/c", "mklink", "/J", r"root\link", "target"])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(())
}

#[test]
fn rejects_junction_root_and_lists_child_junction_as_leaf() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path().join("root");
    fs::create_dir(&root)?;
    make_junction(sandbox.path())?;
    let (skipped, rows) = collect(&root)?;
    assert_eq!((skipped, rows.len()), (0, 2));
    assert!(rows[1].is_directory && rows[1].reparse);
    assert!(collect(&root.join("link")).is_err());
    fs::create_dir_all(sandbox.path().join(r"target\nested\selected"))?;
    let below = root.join(r"link\nested\selected");
    let error = scan(&below, &AtomicBool::new(false), &mut |_| {
        panic!("emitted through a junction")
    })
    .unwrap_err();
    assert!(error.to_string().contains("junction"), "{error:#}");
    fs::remove_dir(root.join("link"))?;
    Ok(())
}

#[test]
fn rejects_root_below_a_directory_symlink_when_creation_is_allowed() -> Result<()> {
    let sandbox = tempdir()?;
    let target = sandbox.path().join("target");
    let link = sandbox.path().join("link");
    fs::create_dir_all(target.join("selected"))?;
    match symlink_dir(&target, &link) {
        // Standard accounts need Developer Mode for unprivileged symlink creation.
        Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) => return Ok(()),
        result => result?,
    }
    let result = scan(&link.join("selected"), &AtomicBool::new(false), &mut |_| {
        panic!("emitted through a symlink")
    });
    assert!(result.is_err());
    fs::remove_dir(link)?;
    Ok(())
}

#[test]
fn returns_to_the_correct_parent_across_sibling_branches() -> Result<()> {
    let sandbox = tempdir()?;
    for branch in ["a", "b", "c"] {
        for child in ["left", "right"] {
            let dir = sandbox.path().join(branch).join(child);
            fs::create_dir_all(&dir)?;
            fs::write(dir.join(format!("{branch}-{child}")), b"x")?;
        }
    }
    let (skipped, rows) = collect(sandbox.path())?;
    assert_eq!((skipped, rows.len()), (0, 16));
    let parent = |row: &Entry| rows.iter().find(|r| r.id == row.parent_id).unwrap();
    for file in rows.iter().filter(|row| !row.is_directory) {
        let dir = parent(file);
        let branch = parent(dir);
        assert_eq!(file.name, format!("{}-{}", branch.name, dir.name));
    }
    Ok(())
}

#[test]
fn skips_a_plain_directory_substituted_before_descent() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path().join("root");
    let child = root.join("child");
    let other = sandbox.path().join("other");
    fs::create_dir_all(&child)?;
    fs::create_dir(&other)?;
    fs::write(other.join("unseen"), b"x")?;
    let skipped = scan(&root, &AtomicBool::new(false), &mut |entry| {
        assert_ne!(entry.name, "unseen");
        if entry.name == "child" {
            fs::rename(&child, sandbox.path().join("old"))?;
            fs::rename(&other, &child)?;
        }
        Ok(())
    })?;
    assert_eq!(skipped, 1);
    Ok(())
}

#[test]
fn pins_the_active_parent_until_its_descendants_are_read() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path().join("root");
    let parent = root.join("parent");
    let moved = sandbox.path().join("moved");
    fs::create_dir_all(parent.join("child"))?;
    fs::write(parent.join(r"child\seen"), b"x")?;
    let mut checked = false;
    let mut seen = false;
    let skipped = scan(&root, &AtomicBool::new(false), &mut |entry| {
        if entry.name == "child" {
            assert!(fs::rename(&parent, &moved).is_err());
            checked = true;
        }
        seen |= entry.name == "seen";
        Ok(())
    })?;
    assert!(checked && seen);
    assert_eq!(skipped, 0);
    fs::rename(parent, moved)?;
    Ok(())
}

#[test]
fn rechecks_directory_replaced_with_a_junction_before_descent() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path().join("root");
    let child = root.join("link");
    fs::create_dir_all(&child)?;
    let mut swapped = false;
    let skipped = scan(&root, &AtomicBool::new(false), &mut |entry| {
        assert_ne!(entry.name, "unseen");
        if entry.name == "link" && !swapped {
            assert!(!entry.reparse);
            fs::remove_dir(&child)?;
            make_junction(sandbox.path())?;
            swapped = true;
        }
        Ok(())
    })?;
    assert!(swapped);
    assert_eq!(skipped, 1);
    fs::remove_dir(child)?;
    Ok(())
}

#[test]
fn cancellation_and_consumer_errors_stop_enumeration() -> Result<()> {
    let sandbox = tempdir()?;
    let root = sandbox.path();
    fs::write(root.join("one"), b"x")?;
    fs::write(root.join("two"), b"x")?;
    let cancel = AtomicBool::new(true);
    assert!(scan(root, &cancel, &mut |_| panic!("unexpected emit")).is_err());
    cancel.store(false, Ordering::Relaxed);
    let mut count = 0;
    let result = scan(root, &cancel, &mut |entry| {
        count += 1;
        if entry.id != ROOT {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(())
    });
    assert_eq!(count, 2);
    assert_eq!(result.unwrap_err().to_string(), "Scan cancelled");
    cancel.store(false, Ordering::Relaxed);
    let failure = scan(root, &cancel, &mut |_| anyhow::bail!("writer stopped"));
    assert_eq!(failure.unwrap_err().to_string(), "writer stopped");
    Ok(())
}
