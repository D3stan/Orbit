//! Standard Windows scans use the caller's ordinary directory permissions.

use crate::Entry;
use anyhow::Result;
use std::{path::Path, sync::atomic::AtomicBool};

#[cfg(windows)]
mod batch;
#[cfg(all(windows, test))]
mod tests;
#[cfg(windows)]
mod windows;

/// Emit the root followed by its descendants, counting unlistable subfolders.
/// An unreadable root, cancellation or a consumer error aborts the scan.
pub fn scan(
    path: &Path,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Entry) -> Result<()>,
) -> Result<i64> {
    #[cfg(windows)]
    return windows::scan(path, cancel, emit);

    #[cfg(not(windows))]
    {
        let _ = (path, cancel, emit);
        anyhow::bail!("Folder scans require Windows")
    }
}
