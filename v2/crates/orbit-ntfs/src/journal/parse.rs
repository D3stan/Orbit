use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail, ensure};
use orbit_core::Cursor;
use windows_sys::Win32::System::Ioctl::{
    USN_PAGE_SIZE, USN_RECORD_V2, USN_RECORD_V3, USN_RECORD_V4,
};

use super::{Churn, MAX_IDS, check_cancel};

const SLOT_MASK: i64 = 0x0000_ffff_ffff_ffff;
// The SDK structs include one trailing array element and may have padding.
// Use the fixed prefix as a minimum; the actual name offset is in each record.
const V2_HEADER: usize = offset_of!(USN_RECORD_V2, FileName);
const V3_HEADER: usize = offset_of!(USN_RECORD_V3, FileName);
const V4_HEADER: usize = offset_of!(USN_RECORD_V4, Extents);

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
            "The volume or NTFS journal was replaced"
        );
        ensure!(
            to.next_usn <= self.current.next_usn,
            "The NTFS journal moved backwards"
        );
        ensure!(from.next_usn >= self.first, Churn::Trimmed);
        Ok(())
    }

    pub fn parse_page(
        &self,
        page: &[u8],
        start: i64,
        end: i64,
        ids: &mut HashMap<i64, (u16, bool)>,
        cancel: &AtomicBool,
    ) -> Result<i64> {
        // Use NTFS's continuation USN because padding may separate journal records.
        let next = i64::from_le_bytes(field(page, 0)?);
        ensure!(start >= 0 && next > start, "USN journal did not advance");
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
                "Unexplained gap in NTFS journal"
            );
        }
        // Legacy READ_USN_JOURNAL_DATA_V0 requests can only return V2 records.
        let (min, max) = self.versions.unwrap_or((2, 2));
        while !rest.is_empty() {
            check_cancel(cancel)?;
            ensure!(rest.len() >= 8, "Truncated USN record header");
            let length = u32::from_le_bytes(field(rest, 0)?) as usize;
            let major = u16::from_le_bytes(field(rest, 4)?);
            ensure!(
                (min..=max).contains(&major),
                "Unexpected USN record version {major}"
            );
            let header = match major {
                2 => V2_HEADER,
                3 => V3_HEADER,
                4 => V4_HEADER,
                _ => bail!("Unsupported USN record version {major}"),
            };
            ensure!(
                length >= header && length <= rest.len() && length % 8 == 0,
                "Invalid USN record length"
            );
            let (record, tail) = rest.split_at(length);
            let usn = i64::from_le_bytes(field(record, if major == 2 { 24 } else { 40 })?);
            ensure!(
                (floor..next).contains(&usn),
                "USN record out of order or outside its page"
            );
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
                    "A 128-bit file ID cannot be mapped to an NTFS record"
                );
            }
            if major == 4 {
                let count = usize::from(u16::from_le_bytes(field(record, 60)?));
                let size = usize::from(u16::from_le_bytes(field(record, 62)?));
                ensure!(
                    size >= 16 && count <= (length - header) / size,
                    "Invalid USN extent array"
                );
            } else {
                let bytes = usize::from(u16::from_le_bytes(field(record, header - 4)?));
                let offset = usize::from(u16::from_le_bytes(field(record, header - 2)?));
                ensure!(
                    (offset | bytes) & 1 == 0 && offset >= header && offset + bytes <= length,
                    "Invalid USN file name bounds"
                );
            }

            // Slots are sufficient for looking up the current record. A different
            // directory in the same slot, however, must never inherit an earlier
            // directory's subtree. Ask the engine to rebuild in this rare case.
            let reference = u64::from_le_bytes(field(record, 8)?);
            let slot = reference as i64 & SLOT_MASK;
            let sequence = (reference >> 48) as u16;
            let directory =
                major != 4 && u32::from_le_bytes(field(record, header - 8)?) & 0x10 != 0;
            ensure!(
                ids.len() < MAX_IDS || ids.contains_key(&slot),
                Churn::TooManyChanges
            );
            let prior = ids.entry(slot).or_insert((sequence, directory));
            ensure!(
                prior.0 == sequence || !(directory || prior.1),
                Churn::DirectoryReused
            );
            *prior = (sequence, directory || prior.1);
        }
        Ok(next)
    }
}
