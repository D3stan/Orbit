//! Read-only access to the NTFS master file table. IDs are record numbers; the
//! sequence in a file reference is used to detect reuse, never as part of an ID.

#[cfg(windows)]
pub(crate) mod native;
mod record;
mod runs;
#[cfg(test)]
mod tests;
mod volume;

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, ensure};
use orbit_core::Entry;
#[cfg(windows)]
use orbit_core::NtfsEntry;

use volume::{Device, Volume};

/// A referenced parent or extension slot was missing or no longer matched.
/// Live NTFS changes can cause this even when individual records are valid.
/// Discard the entire scan before retrying. I/O and format errors are distinct.
#[derive(Debug)]
pub struct TreeChanged(String);

impl std::fmt::Display for TreeChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TreeChanged {}

#[cfg(windows)]
impl crate::Session {
    pub fn read(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(Entry) -> Result<()>,
    ) -> Result<()> {
        Volume::new(self, cancel)?.read(emit)
    }

    pub fn read_many(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<Entry>> {
        check_ids(ids, cancel)?;
        Volume::new(self, cancel)?.read_many(ids)
    }

    /// Stream base records with their own and the selected name's parent sequences.
    /// Discard all output on error: a later record can invalidate an earlier link.
    pub fn read_ntfs(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()> {
        Volume::new(self, cancel)?.read_ntfs(emit)
    }

    /// Read changed records in request order, checking their direct parents.
    /// Missing records and extension records are omitted.
    pub fn read_many_ntfs(&mut self, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<NtfsEntry>> {
        check_ids(ids, cancel)?;
        Volume::new(self, cancel)?.read_many_ntfs(ids)
    }

    pub(crate) fn ioctl(&mut self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize> {
        Device::control(self, code, input, output)
    }
}

const ID_MASK: i64 = 0x0000_ffff_ffff_ffff;
const STANDARD_INFO: u32 = 0x10;
const ATTRIBUTE_LIST: u32 = 0x20;
const FILE_NAME: u32 = 0x30;
const DATA: u32 = 0x80;
const REPARSE_POINT: u32 = 0xc0;

/// Stream one entry per named, in-use base record in file-number order.
/// A directory may follow its children. Discard all emitted entries on error:
/// conflicting sequences or missing parents can invalidate the scan late.
pub fn read(
    drive: &str,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Entry) -> Result<()>,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut device = open(drive)?;
    Volume::new(&mut *device, cancel)?.read(emit)
}

/// Fetch changed records on one handle, omitting missing and extension records.
pub fn read_many(drive: &str, ids: &[i64], cancel: &AtomicBool) -> Result<Vec<Entry>> {
    check_ids(ids, cancel)?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut device = open(drive)?;
    Volume::new(&mut *device, cancel)?.read_many(ids)
}

fn check_ids(ids: &[i64], cancel: &AtomicBool) -> Result<()> {
    check_cancel(cancel)?;
    ensure!(
        ids.iter().all(|id| (0..=ID_MASK).contains(id)),
        "Invalid NTFS record number"
    );
    Ok(())
}

fn open(drive: &str) -> Result<Box<dyn Device>> {
    ensure!(
        matches!(drive.as_bytes(), [b'A'..=b'Z' | b'a'..=b'z', b':']),
        "Expected a Windows drive letter such as C:"
    );
    #[cfg(windows)]
    {
        Ok(Box::new(native::VolumeHandle::open(drive)?))
    }
    #[cfg(not(windows))]
    anyhow::bail!("NTFS volume access requires Windows")
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "MFT read cancelled");
    Ok(())
}

// All on-disk and FSCTL data is little-endian and potentially unaligned.
fn field<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N]> {
    bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .copied()
        .context("Truncated NTFS metadata field")
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(field(bytes, offset)?))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(field(bytes, offset)?))
}

fn i64_at(bytes: &[u8], offset: usize) -> Result<i64> {
    Ok(i64::from_le_bytes(field(bytes, offset)?))
}

#[derive(Clone, Copy)]
struct Geometry {
    sector_size: usize,
    record_size: usize,
    cluster_size: i64,
    clusters: i64,
    mft_len: i64,
    mft_start: i64,
}

impl Geometry {
    fn parse(data: &[u8]) -> Result<Self> {
        // NTFS_VOLUME_DATA_BUFFER. Prove cluster-to-byte conversions fit in
        // signed file offsets before trusting any mapping pairs from the disk.
        ensure!(data.len() == 96, "Incomplete NTFS volume information");
        let clusters = i64_at(data, 16)?;
        let sector = u32_at(data, 40)?;
        let cluster = u32_at(data, 44)?;
        let record = u32_at(data, 48)?;
        let mft_len = i64_at(data, 56)?;
        let mft_start = i64_at(data, 64)?;
        ensure!(
            sector.is_power_of_two()
                && (512..=65536).contains(&sector)
                && cluster.is_power_of_two()
                && (sector..=2 << 20).contains(&cluster)
                && record.is_power_of_two()
                && (512..=65536).contains(&record),
            "Invalid NTFS sector, cluster or record size"
        );
        let cluster_size = i64::from(cluster);
        let record_size = i64::from(record);
        ensure!(
            (1..clusters).contains(&mft_start)
                && clusters
                    .checked_mul(cluster_size)
                    .is_some_and(|size| mft_len <= size)
                && mft_len >= 6 * record_size
                && mft_len % record_size == 0
                && mft_len / record_size - 1 <= ID_MASK,
            "Invalid NTFS volume geometry"
        );
        Ok(Self {
            sector_size: sector as usize,
            record_size: record as usize,
            cluster_size,
            clusters,
            mft_len,
            mft_start,
        })
    }
}
