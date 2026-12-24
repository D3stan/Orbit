use super::*;
use crate::storage::{Access, connect, default_location};

// The system temp directory itself can be shared. Exercise the entire
// application-owned suffix under an isolated temporary root.
fn in_sandbox(dir: &Path, default: bool) -> Result<()> {
    check_drive(local_path(dir)?)?;
    prepare_directory(dir, default, &security::current_user()?)
}

#[test]
fn rejects_redirect_and_ambiguous_path_syntax() {
    for path in [
        r"C:\",
        r"C:",
        r"C:index",
        r"\index",
        r"\\host\share\index",
        r"\\?\C:\index",
        r"\\.\C:\index",
        r"C:\index:stream",
        r"C:\a\..\index",
        r"C:\a.\index",
        r"C:\a \index",
        r"C:\AUX.txt\index",
        r"C:\CoM¹\index",
        r"C:\a\.\index",
        "C:\\a\0b\\index",
    ] {
        assert!(local_path(Path::new(path)).is_err(), "{path:?}");
    }
    assert!(local_path(Path::new(r"c:\Temp\資料 🚀/Indexes")).is_ok());
}

#[test]
fn creates_only_default_suffix_and_accepts_real_sqlite_sidecars() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = default_location(temp.path())?;
    assert_eq!(dir, temp.path().join("Orbit/Data/Indexes"));
    assert!(in_sandbox(&dir, false).is_err());
    assert!(!temp.path().join("Orbit").exists());
    in_sandbox(&dir, true)?;
    assert_eq!(fs::read_dir(&dir)?.count(), 0);
    let db = dir.join(format!("{}.sqlite", "b".repeat(64)));
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(db.with_extension("lock"))?;
    lock.try_lock()?;
    in_sandbox(&dir, false)?;
    let writer = connect(&db, Access::Private)?;
    writer.execute_batch("CREATE TABLE t(x)")?;
    assert!(db.with_extension("sqlite-wal").exists());
    assert!(db.with_extension("sqlite-shm").exists());
    in_sandbox(&dir, false)?;
    drop(writer);
    in_sandbox(&dir, true)?;
    fs::write(dir.join("unrelated.txt"), b"untouched")?;
    assert!(in_sandbox(&dir, true).is_err());
    assert_eq!(fs::read(dir.join("unrelated.txt"))?, b"untouched");
    Ok(())
}

#[test]
fn rejects_hard_links_and_directories_for_every_index_file_type() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = default_location(temp.path())?;
    in_sandbox(&dir, true)?;
    let outside = temp.path().join("outside");
    for suffix in [
        "sqlite",
        "lock",
        "sqlite-wal",
        "sqlite-shm",
        "sqlite-journal",
    ] {
        let file = dir.join(format!("{}.{suffix}", "a".repeat(64)));
        fs::write(&file, [])?;
        in_sandbox(&dir, false)?;
        fs::hard_link(&file, &outside)?;
        assert!(in_sandbox(&dir, false).is_err(), "{suffix}");
        fs::remove_file(&outside)?;
        fs::remove_file(&file)?;
        fs::create_dir(&file)?;
        assert!(in_sandbox(&dir, false).is_err(), "{suffix}");
        fs::remove_dir(&file)?;
    }
    Ok(())
}

#[test]
fn refuses_junction_before_creating_children() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let target = temp.path().join("target");
    fs::create_dir(&target)?;
    let output = std::process::Command::new("cmd.exe")
        .current_dir(temp.path())
        .args(["/d", "/c", "mklink", "/J", "Orbit", "target"])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(default_location(temp.path()).is_err());
    let dir = temp.path().join("Orbit/Data/Indexes");
    assert!(in_sandbox(&dir, true).is_err());
    assert_eq!(fs::read_dir(target)?.count(), 0);
    fs::remove_dir(temp.path().join("Orbit"))?;
    Ok(())
}
