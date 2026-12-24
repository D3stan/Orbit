//! Manual, interactive Windows validation only. Never included in the portable package.
//! Build alongside the release reader with its SHA-256 set, then copy the example
//! beside that reader. The parent owns the disposable store until the child exits.
#![cfg(windows)]

#[path = "../src/pairing.rs"]
mod pairing;

use anyhow::{Context, Result, ensure};
use orbit_index::storage;
use orbit_reader::Client;
use std::{env, path::Path, process::Command, sync::atomic::AtomicBool, time::Instant};

fn main() -> Result<()> {
    orbit_reader::require_unprivileged()?;
    let mut args = env::args_os().skip(1);
    match (
        args.next().as_deref().and_then(|a| a.to_str()),
        args.next(),
        args.next(),
    ) {
        (Some("--verify-reader"), None, None) => pairing::verify_reader().map(drop),
        (Some("--test-c-drive"), None, None) => {
            let sandbox = tempfile::Builder::new()
                .prefix("orbit-fast-test-")
                .tempdir_in(env::var_os("LOCALAPPDATA").context("Missing LOCALAPPDATA")?)?;
            let status = Command::new(env::current_exe()?)
                .arg("--private-child")
                .arg(sandbox.path())
                .env_remove("ORBIT_STORE_DIR")
                .env_remove("ORBIT_V2_INDEX_DIR")
                .env("LOCALAPPDATA", sandbox.path())
                .status();
            sandbox
                .close()
                .context("Could not remove the disposable index")?;
            println!("Removed the disposable index.");
            ensure!(status?.success(), "Fast test did not complete");
            Ok(())
        }
        (Some("--private-child"), Some(dir), None) => scan(Path::new(&dir)),
        _ => anyhow::bail!("Manual use: fast_smoke.exe --test-c-drive"),
    }
}

fn scan(dir: &Path) -> Result<()> {
    let volume = "C:";
    ensure!(
        storage::index_override()?.is_none()
            && storage::location()? == dir.join("Orbit/Data/Indexes")
            && !dir.join("Orbit").try_exists()?,
        "Expected a new isolated index"
    );
    let verified = pairing::verify_reader()?;
    let selected = Client::prepare(volume)?;
    storage::prepare_private_index(volume)?;
    let consent = rfd::MessageDialog::new()
        .set_title("Orbit · Diagnostic Fast scan")
        .set_description("Allow one read-only Fast scan of C: for testing?\n\nOrbit will temporarily index names and sizes, including protected folders. It will report only progress, counts and errors, then remove the test index. No monitoring or MCP sharing.\n\nWindows will ask you to approve orbit-reader.exe. This preview is unsigned. Continue only if you trust this build.")
        .set_buttons(rfd::MessageButtons::OkCancel).show();
    ensure!(consent == rfd::MessageDialogResult::Ok, "Test cancelled");
    let cancel = AtomicBool::new(false);
    let mut client = selected.start(verified, &cancel)?;
    let start = Instant::now();
    let mut progress = |stage: &str, count: u64| {
        if stage != "Reading NTFS metadata" || count.is_multiple_of(262_144) {
            println!("{:6.1}s {stage}: {count}", start.elapsed().as_secs_f32());
        }
    };
    let summary = orbit_engine::scan(
        volume,
        true,
        false,
        &cancel,
        &mut progress,
        Some(&mut client),
    )?;
    drop(client);
    println!(
        "{:6.1}s Files: {}, skipped: {}",
        start.elapsed().as_secs_f32(),
        summary.files,
        summary.skipped
    );
    let db = storage::open(volume, false)?;
    ensure!(
        orbit_index::catalog::summary(&db)? == summary,
        "Saved totals do not match"
    );
    ensure!(summary.journal, "Fast scan lost its elevated marker");
    let checkpoint = orbit_index::writer::checkpoint(&db)?;
    let resumable = orbit_index::writer::ntfs_checkpoint(&db)?;
    ensure!(checkpoint == resumable, "Missing directory generations");
    if summary.estimated {
        ensure!(checkpoint.is_none(), "Estimate has a checkpoint");
        let history: i64 = db.query_row("SELECT count(*) FROM history", [], |row| row.get(0))?;
        ensure!(history == 0, "Estimate entered the comparison history");
        println!("Reopened a local estimate only. No journal checkpoint or history was saved.");
        return Ok(());
    }
    ensure!(checkpoint.is_some(), "Missing reconciled checkpoint");
    let generations_ok: bool = db.query_row(
        "SELECT NOT EXISTS(
            SELECT 1 FROM nodes n LEFT JOIN ntfs_directories d ON d.id=n.id
            WHERE n.dir=1 AND d.id IS NULL
         ) AND (SELECT count(*) FROM ntfs_directories)=(SELECT count(*) FROM nodes WHERE dir=1)",
        [],
        |row| row.get(0),
    )?;
    ensure!(generations_ok, "Incomplete directory generation table");
    let history_ok: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM history h JOIN ntfs_directories d USING(id)
         WHERE h.id=5 AND h.bytes=?1 AND h.sequence=d.sequence)",
        [summary.bytes],
        |row| row.get(0),
    )?;
    ensure!(
        history_ok,
        "Root history does not match the reconciled scan"
    );
    println!(
        "Reopened the completed index and verified the resumable checkpoint and root history."
    );
    Ok(())
}
