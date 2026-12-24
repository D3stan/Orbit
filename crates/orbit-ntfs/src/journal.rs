//! Read an existing NTFS change journal. A gap or reset requires a fresh MFT scan.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, ensure};
use orbit_core::{Cursor, JournalSlot};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
    NTFS_VOLUME_DATA_BUFFER, READ_USN_JOURNAL_DATA_V0, READ_USN_JOURNAL_DATA_V1,
    USN_JOURNAL_DATA_V2,
};

use self::parse::State;
#[cfg(windows)]
use crate::Session as Volume;

mod parse;
#[cfg(test)]
mod tests;

const MAX_INTERVAL: i64 = 256 * 1024 * 1024;
const MAX_IDS: usize = 100_000;
const READ_BUFFER_SIZE: usize = 256 * 1024;

/// Known reasons a valid live traversal can outlast its replay window.
/// An I/O failure, a volume change or a malformed response is never churn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Churn {
    Trimmed,
    TooManyChanges,
    DirectoryReused,
}

impl std::fmt::Display for Churn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Trimmed => "NTFS discarded the start of the requested journal interval",
            Self::TooManyChanges => "More than 100,000 changed NTFS records",
            Self::DirectoryReused => "NTFS directory slot reused",
        })
    }
}

impl std::error::Error for Churn {}

// FSCTL_READ_USN_JOURNAL uses METHOD_NEITHER: the driver sees our actual
// addresses. A Rust byte array alone has no DWORD or USN alignment guarantee.
#[repr(C, align(8))]
struct ReadInput([u8; size_of::<READ_USN_JOURNAL_DATA_V1>()]);

/// Capture the next USN and its volume and journal identities without creating a journal.
pub fn capture(drive: &str) -> Result<Cursor> {
    #[cfg(windows)]
    return Volume::open(drive)?.capture(&AtomicBool::new(false));
    #[cfg(not(windows))]
    anyhow::bail!("Expected a Windows drive letter: {drive}");
}

/// Return sorted, distinct 48-bit MFT slots changed in `[from.next_usn, to.next_usn)`.
/// An unavailable interval, more than 256 MiB of journal, or more than 100,000
/// changed slots fails the entire read so the caller can rebuild the index.
/// This ID-only API also rejects directory slot reuse.
pub fn changed(drive: &str, from: Cursor, to: Cursor, cancel: &AtomicBool) -> Result<Vec<i64>> {
    check_cancel(cancel)?;
    check_interval(from, to)?;
    #[cfg(windows)]
    return collect(&mut Volume::open(drive)?, from, to, cancel);
    #[cfg(not(windows))]
    anyhow::bail!("Expected a Windows drive letter: {drive}");
}

#[cfg(windows)]
impl Volume {
    pub fn capture(&mut self, cancel: &AtomicBool) -> Result<Cursor> {
        Ok(query(self, cancel)?.current)
    }

    pub fn changed(&mut self, from: Cursor, to: Cursor, cancel: &AtomicBool) -> Result<Vec<i64>> {
        collect(self, from, to, cancel)
    }

    /// Return one summary per changed slot, sorted by ID, for `[from, to)`.
    /// Reuse is evidence for the caller to reconcile with current MFT records.
    pub fn journal_slots(
        &mut self,
        from: Cursor,
        to: Cursor,
        cancel: &AtomicBool,
    ) -> Result<Vec<JournalSlot>> {
        collect_slots(self, from, to, cancel)
    }
}

#[cfg(windows)]
impl Device for Volume {
    fn control<'a>(&mut self, code: u32, input: &[u8], output: &'a mut [u8]) -> Result<&'a [u8]> {
        let len = self.ioctl(code, input, output)?;
        output
            .get(..len)
            .ok_or_else(|| anyhow::anyhow!("Invalid NTFS response length"))
    }
}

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

// Keep volume access injectable so reset, trim and cancellation races can be tested offline.
trait Device {
    fn control<'a>(&mut self, code: u32, input: &[u8], output: &'a mut [u8]) -> Result<&'a [u8]>;
}

fn query(volume: &mut impl Device, cancel: &AtomicBool) -> Result<State> {
    check_cancel(cancel)?;
    let mut ntfs = [0; size_of::<NTFS_VOLUME_DATA_BUFFER>()];
    let data = volume.control(FSCTL_GET_NTFS_VOLUME_DATA, &[], &mut ntfs)?;
    ensure!(
        data.len() == size_of::<NTFS_VOLUME_DATA_BUFFER>(),
        "Incomplete NTFS volume information"
    );
    let serial = u64::from_le_bytes(data[..8].try_into()?);

    check_cancel(cancel)?;
    let mut journal = [0; size_of::<USN_JOURNAL_DATA_V2>()];
    let data = volume.control(FSCTL_QUERY_USN_JOURNAL, &[], &mut journal)?;
    check_cancel(cancel)?;
    State::parse(data, serial)
}

fn collect(
    volume: &mut impl Device,
    from: Cursor,
    to: Cursor,
    cancel: &AtomicBool,
) -> Result<Vec<i64>> {
    // An ID-only caller cannot distinguish the old and new directory trees.
    // Report reuse only after checking the entire interval and final state.
    let slots = collect_slots(volume, from, to, cancel)?;
    ensure!(
        !slots.iter().any(|slot| slot.directory && slot.reused),
        Churn::DirectoryReused
    );
    let ids = slots.into_iter().map(|slot| slot.id).collect();
    check_cancel(cancel)?;
    Ok(ids)
}

fn collect_slots(
    volume: &mut impl Device,
    from: Cursor,
    to: Cursor,
    cancel: &AtomicBool,
) -> Result<Vec<JournalSlot>> {
    check_cancel(cancel)?;
    check_interval(from, to)?;
    let state = query(volume, cancel)?;
    state.validate(from, to)?;
    if from == to {
        return Ok(Vec::new());
    }

    // READ_USN_JOURNAL_DATA_V0/V1: all reasons, including open files, no wait for new data.
    let mut input = ReadInput([0; size_of::<READ_USN_JOURNAL_DATA_V1>()]);
    let request = &mut input.0;
    request[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    request[32..40].copy_from_slice(&from.journal_id.to_le_bytes());
    let request = if let Some((min, max)) = state.versions {
        request[40..42].copy_from_slice(&min.to_le_bytes());
        request[42..44].copy_from_slice(&max.to_le_bytes());
        &mut request[..]
    } else {
        &mut request[..size_of::<READ_USN_JOURNAL_DATA_V0>()]
    };

    let mut ids = HashMap::new();
    let mut storage = vec![0; READ_BUFFER_SIZE + 7];
    let offset = storage.as_ptr().align_offset(8);
    let buffer = &mut storage[offset..offset + READ_BUFFER_SIZE];
    let mut start = from.next_usn;
    while start < to.next_usn {
        check_cancel(cancel)?;
        request[..8].copy_from_slice(&start.to_le_bytes());
        let page = volume
            .control(FSCTL_READ_USN_JOURNAL, request, buffer)
            .map_err(|error| {
                // A trim can also race the read after the initial retention check.
                if error
                    .downcast_ref::<std::io::Error>()
                    .and_then(std::io::Error::raw_os_error)
                    == Some(windows_sys::Win32::Foundation::ERROR_JOURNAL_ENTRY_DELETED as i32)
                {
                    error.context(Churn::Trimmed)
                } else {
                    error
                }
            })?;
        check_cancel(cancel)?;
        start = state.parse_page(page, start, to.next_usn, &mut ids, cancel)?;
    }

    // StartUsn == 0 means “first available”. A concurrent trim can silently skip records.
    // Also verify the furthest USN we observed. A read can run past `to`
    // during concurrent writes, but the journal cannot then move backwards.
    let observed = Cursor {
        next_usn: state.current.next_usn.max(start),
        ..to
    };
    query(volume, cancel)?.validate(from, observed)?;
    let mut slots: Vec<_> = ids.into_values().map(|evidence| evidence.slot).collect();
    slots.sort_unstable_by_key(|slot| slot.id);
    check_cancel(cancel)?;
    Ok(slots)
}
