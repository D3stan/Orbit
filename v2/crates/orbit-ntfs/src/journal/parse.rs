use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Cursor, InvalidJournal, JournalSlot};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows_sys::Win32::System::Ioctl::{
    USN_PAGE_SIZE, USN_REASON_BASIC_INFO_CHANGE, USN_REASON_CLOSE, USN_REASON_COMPRESSION_CHANGE,
    USN_REASON_DATA_EXTEND, USN_REASON_DATA_OVERWRITE, USN_REASON_DATA_TRUNCATION,
    USN_REASON_DESIRED_STORAGE_CLASS_CHANGE, USN_REASON_EA_CHANGE, USN_REASON_ENCRYPTION_CHANGE,
    USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_INDEXABLE_CHANGE,
    USN_REASON_INTEGRITY_CHANGE, USN_REASON_NAMED_DATA_EXTEND, USN_REASON_NAMED_DATA_OVERWRITE,
    USN_REASON_NAMED_DATA_TRUNCATION, USN_REASON_SECURITY_CHANGE, USN_RECORD_V2, USN_RECORD_V3,
    USN_RECORD_V4,
};

use super::{Churn, MAX_IDS, check_cancel};

const SLOT_MASK: i64 = 0x0000_ffff_ffff_ffff;
// The SDK structs include one trailing array element and may have padding.
// Use the fixed prefix as a minimum; the actual name offset is in each record.
const V2_HEADER: usize = offset_of!(USN_RECORD_V2, FileName);
const V3_HEADER: usize = offset_of!(USN_RECORD_V3, FileName);
const V4_HEADER: usize = offset_of!(USN_RECORD_V4, Extents);

// Treat create/delete, either side of a rename, link, reparse, object ID,
// stream, transacted and unknown changes as potentially structural.
const NON_STRUCTURAL: u32 = USN_REASON_CLOSE
    | USN_REASON_DATA_OVERWRITE
    | USN_REASON_DATA_EXTEND
    | USN_REASON_DATA_TRUNCATION
    | USN_REASON_NAMED_DATA_OVERWRITE
    | USN_REASON_NAMED_DATA_EXTEND
    | USN_REASON_NAMED_DATA_TRUNCATION
    | USN_REASON_BASIC_INFO_CHANGE
    | USN_REASON_EA_CHANGE
    | USN_REASON_SECURITY_CHANGE
    | USN_REASON_COMPRESSION_CHANGE
    | USN_REASON_ENCRYPTION_CHANGE
    | USN_REASON_INDEXABLE_CHANGE
    | USN_REASON_INTEGRITY_CHANGE
    | USN_REASON_DESIRED_STORAGE_CLASS_CHANGE;

pub(super) struct Evidence {
    pub slot: JournalSlot,
    // Only named records supply a type, and only within one generation.
    named_directory: Option<bool>,
}

impl Evidence {
    pub(super) fn new(id: i64, sequence: u16) -> Self {
        Self {
            slot: JournalSlot {
                id,
                first: sequence,
                last: sequence,
                ..JournalSlot::default()
            },
            named_directory: None,
        }
    }

    fn observe(&mut self, sequence: u16, directory: Option<bool>, reason: u32) {
        let slot = &mut self.slot;
        // A return to any earlier generation necessarily includes a decrease.
        // Keep that evidence even if later sequences increase again.
        slot.ambiguous |= sequence == 0 || sequence < slot.last;
        if sequence != slot.last {
            slot.reused = true;
            slot.last = sequence;
            slot.deleted = false;
            self.named_directory = None;
        }
        if let Some(directory) = directory {
            slot.ambiguous |= self.named_directory.is_some_and(|prior| prior != directory);
            self.named_directory = Some(directory);
            slot.directory |= directory;
        }
        // Reasons can accumulate through CLOSE, including CREATE | DELETE for
        // a short-lived file. A fresh create after deletion contradicts the ID.
        let delete = reason & USN_REASON_FILE_DELETE != 0;
        slot.ambiguous |= slot.deleted && !delete && reason & USN_REASON_FILE_CREATE != 0;
        slot.deleted |= delete;
        slot.structural |= reason & !NON_STRUCTURAL != 0;
    }
}

// All offsets are byte offsets. The returned buffers need not be aligned for Rust structs.
fn field<const N: usize>(data: &[u8], offset: usize) -> Result<[u8; N]> {
    data.get(offset..)
        .and_then(<[u8]>::first_chunk)
        .copied()
        .context("Truncated NTFS journal field")
}

pub(super) struct State {
    pub current: Cursor,
    first: i64,
    // USN_JOURNAL_DATA_V0 does not advertise a version range.
    pub versions: Option<(u16, u16)>,
}

impl State {
    pub fn parse(data: &[u8], serial: u64) -> Result<Self> {
        let versions = match data.len() {
            56 => None,
            60.. => {
                let min = u16::from_le_bytes(field(data, 56)?);
                let max = u16::from_le_bytes(field(data, 58)?);
                // V4 describes modified ranges only. We need a named record
                // version for ordinary changes, including directory operations.
                ensure!(
                    (2..=3).contains(&min) && min <= max && max <= 4,
                    "Unsupported NTFS journal versions {min}–{max}"
                );
                Some((min, max))
            }
            _ => bail!("Incomplete NTFS journal information"),
        };
        let first = i64::from_le_bytes(field(data, 8)?);
        let next_usn = i64::from_le_bytes(field(data, 16)?);
        let lowest = i64::from_le_bytes(field(data, 24)?);
        ensure!(
            first >= 0 && lowest >= 0 && next_usn >= first.max(lowest),
            "Invalid NTFS journal bounds"
        );
        Ok(Self {
            current: Cursor {
                journal_id: u64::from_le_bytes(field(data, 0)?),
                next_usn,
                serial,
            },
            // FirstUsn excludes trimmed records; LowestValidUsn excludes older journals.
            first: first.max(lowest),
            versions,
        })
    }

    pub fn validate(&self, from: Cursor, to: Cursor) -> Result<()> {
        ensure!(
            self.current.serial == from.serial && self.current.journal_id == from.journal_id,
            InvalidJournal::Replaced
        );
        ensure!(
            to.next_usn <= self.current.next_usn,
            InvalidJournal::Regressed
        );
        ensure!(from.next_usn >= self.first, Churn::Trimmed);
        Ok(())
    }

    pub fn parse_page(
        &self,
        page: &[u8],
        start: i64,
        end: i64,
        ids: &mut HashMap<i64, Evidence>,
        cancel: &AtomicBool,
    ) -> Result<i64> {
        // Use NTFS's continuation USN because padding may separate journal records.
        let next = i64::from_le_bytes(field(page, 0).context(InvalidJournal::Length)?);
        ensure!(start >= 0 && next > start, InvalidJournal::Stalled);
        let mut floor = start;
        let mut rest = &page[8..];
        if rest.is_empty() {
            // A variable-length record need not fit in the remaining page
            // tail, even when its header would. Follow Windows' continuation
            // only to the next boundary, never across a whole empty page.
            ensure!(
                start % 8 == 0
                    && next % i64::from(USN_PAGE_SIZE) == 0
                    && next - start < i64::from(USN_PAGE_SIZE),
                InvalidJournal::Gap
            );
        }
        // Legacy READ_USN_JOURNAL_DATA_V0 requests can only return V2 records.
        let (min, max) = self.versions.unwrap_or((2, 2));
        while !rest.is_empty() {
            check_cancel(cancel)?;
            ensure!(rest.len() >= 8, InvalidJournal::Length);
            let length = u32::from_le_bytes(field(rest, 0)?) as usize;
            let major = u16::from_le_bytes(field(rest, 4)?);
            ensure!((min..=max).contains(&major), InvalidJournal::Version);
            let (header, reason_offset) = match major {
                2 => (V2_HEADER, offset_of!(USN_RECORD_V2, Reason)),
                3 => (V3_HEADER, offset_of!(USN_RECORD_V3, Reason)),
                4 => (V4_HEADER, offset_of!(USN_RECORD_V4, Reason)),
                _ => bail!(InvalidJournal::Version),
            };
            ensure!(
                length >= header && length <= rest.len() && length % 8 == 0,
                InvalidJournal::Length
            );
            let (record, tail) = rest.split_at(length);
            let usn = i64::from_le_bytes(field(record, if major == 2 { 24 } else { 40 })?);
            ensure!((floor..next).contains(&usn), InvalidJournal::Order);
            floor = usn + 1;
            rest = tail;
            if usn >= end {
                // Ignore later writes, but still check the rest of this page
                // for records that jump back into the requested interval.
                continue;
            }

            if major >= 3 {
                ensure!(
                    u64::from_le_bytes(field(record, 16)?) == 0,
                    InvalidJournal::FileId
                );
            }
            let directory = if major == 4 {
                let count = usize::from(u16::from_le_bytes(field(record, 60)?));
                let size = usize::from(u16::from_le_bytes(field(record, 62)?));
                ensure!(
                    size >= 16 && count <= (length - header) / size,
                    InvalidJournal::Extents
                );
                None
            } else {
                let bytes = usize::from(u16::from_le_bytes(field(record, header - 4)?));
                let offset = usize::from(u16::from_le_bytes(field(record, header - 2)?));
                ensure!(
                    (offset | bytes) & 1 == 0 && offset >= header && offset + bytes <= length,
                    InvalidJournal::Name
                );
                let attributes = u32::from_le_bytes(field(record, header - 8)?);
                Some(attributes & FILE_ATTRIBUTE_DIRECTORY != 0)
            };

            let reason = u32::from_le_bytes(field(record, reason_offset)?);
            let reference = u64::from_le_bytes(field(record, 8)?);
            let slot = reference as i64 & SLOT_MASK;
            let sequence = (reference >> 48) as u16;
            ensure!(
                ids.len() < MAX_IDS || ids.contains_key(&slot),
                Churn::TooManyChanges
            );
            ids.entry(slot)
                .or_insert_with(|| Evidence::new(slot, sequence))
                .observe(sequence, directory, reason);
        }
        Ok(next)
    }
}
