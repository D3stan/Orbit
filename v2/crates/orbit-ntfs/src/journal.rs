//! Read an existing NTFS change journal. A gap or reset requires a fresh MFT scan.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};
use orbit_core::Cursor;

mod parse;
#[cfg(test)]
mod tests;

const MAX_INTERVAL: i64 = 256 * 1024 * 1024;
const MAX_IDS: usize = 100_000;

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "Journal read cancelled");
    Ok(())
}

fn check_interval(from: Cursor, to: Cursor) -> Result<()> {
    ensure!(
        from.serial == to.serial && from.journal_id == to.journal_id,
        "The volume or NTFS journal changed"
    );
    ensure!(
        from.next_usn >= 0 && from.next_usn <= to.next_usn,
        "Invalid USN interval"
    );
    ensure!(
        to.next_usn - from.next_usn <= MAX_INTERVAL,
        "USN interval exceeds 256 MiB"
    );
    Ok(())
}
