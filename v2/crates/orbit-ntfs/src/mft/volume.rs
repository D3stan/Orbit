use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, ensure};
use orbit_core::{Entry, NtfsEntry, ROOT};
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_NTFS_FILE_RECORD, FSCTL_GET_NTFS_VOLUME_DATA};

use super::record::{Extensions, Fields, FileRef, ParsedEntry, Record, Value};
use super::runs::{Run, Runs};
use super::{ATTRIBUTE_LIST, Geometry, ID_MASK, TreeChanged, check_cancel, i64_at, u32_at};

const BLOCK_SIZE: usize = 4 * 1024 * 1024;
const MAX_LIST_SIZE: i64 = 64 * 1024 * 1024;

// Bound even a stream of bogus, distinct parent IDs. With 16-byte buckets
// the final table is about 136 MiB on 64-bit Windows (204 MiB during growth).
const MAX_DIRECTORY_IDS: usize = 7_000_000;

#[derive(Default)]
struct Directory {
    sequence: u16,
    present: bool,
}

/// One slot per directory, independent of child count or record order. The
/// first known sequence constrains both the directory and all its children.
#[derive(Default)]
struct Directories(HashMap<i64, Directory>);

impl Directories {
    fn observe(&mut self, reference: FileRef) -> Result<&mut Directory> {
        let id = reference.id();
        let sequence = reference.sequence();
        ensure!(
            self.0.len() < MAX_DIRECTORY_IDS || self.0.contains_key(&id),
            "More than {MAX_DIRECTORY_IDS} NTFS directory references"
        );
        self.0
            .try_reserve(1)
            .context("Cannot track NTFS directories")?;
        let dir = self.0.entry(id).or_default();
        if sequence != 0 {
            ensure!(
                dir.sequence == 0 || dir.sequence == sequence,
                TreeChanged(format!(
                    "Conflicting NTFS sequences for directory {id}: {} and {sequence}. Retry the scan.",
                    dir.sequence
                ))
            );
            dir.sequence = sequence;
        }
        Ok(dir)
    }

    fn check_directory(&mut self, parsed: &ParsedEntry) -> Result<()> {
        if parsed.entry.is_directory {
            self.observe(parsed.reference)?.present = true;
        }
        // The root's public parent is 0. Its on-disk self-reference can still
        // supply a sequence when the header has none.
        if parsed.entry.id == ROOT && parsed.parent.id() != 0 {
            ensure!(parsed.parent.id() == ROOT, "Invalid NTFS root parent");
            self.observe(parsed.parent)?;
        }
        Ok(())
    }

    fn check(&mut self, parsed: &ParsedEntry, record_count: i64) -> Result<()> {
        self.check_directory(parsed)?;
        if parsed.entry.id != ROOT {
            let parent = parsed.parent.id();
            ensure!(
                parent < record_count,
                TreeChanged(format!(
                    "NTFS parent directory {parent} is outside the MFT. Retry the scan."
                ))
            );
            self.observe(parsed.parent)?;
        }
        Ok(())
    }

    fn missing(&self, id: i64) -> bool {
        self.0.get(&id).is_some_and(|dir| !dir.present)
    }

    fn require_if_referenced(&self, id: i64) -> Result<()> {
        ensure!(!self.missing(id), Self::missing_parent(id));
        Ok(())
    }

    fn missing_parent(id: i64) -> TreeChanged {
        TreeChanged(format!(
            "Missing NTFS parent directory {id}. Retry the scan."
        ))
    }

    fn finish(self, cancel: &AtomicBool) -> Result<()> {
        check_cancel(cancel)?;
        ensure!(
            self.0.get(&ROOT).is_some_and(|root| root.present),
            "Missing NTFS root directory"
        );
        for (id, dir) in self.0 {
            check_cancel(cancel)?;
            ensure!(dir.present, Self::missing_parent(id));
        }
        Ok(())
    }
}

/// Both metadata requests and volume reads are simulated in the parser tests.
pub(super) trait Device {
    fn control(&mut self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize>;
    fn read_at(&mut self, position: i64, destination: &mut [u8]) -> Result<usize>;
}

pub(super) struct Volume<'a> {
    device: &'a mut dyn Device,
    geo: Geometry,
    cancel: &'a AtomicBool,
}

impl<'a> Volume<'a> {
    pub(super) fn new(device: &'a mut dyn Device, cancel: &'a AtomicBool) -> Result<Self> {
        check_cancel(cancel)?;
        let mut data = [0; 96];
        let len = device.control(FSCTL_GET_NTFS_VOLUME_DATA, &[], &mut data)?;
        let geo = Geometry::parse(
            data.get(..len)
                .context("Invalid NTFS volume response length")?,
        )?;
        Ok(Self {
            device,
            geo,
            cancel,
        })
    }

    pub(super) fn read(&mut self, emit: &mut dyn FnMut(Entry) -> Result<()>) -> Result<()> {
        self.read_ntfs(&mut |item| emit(item.entry))
    }

    pub(super) fn read_ntfs(
        &mut self,
        emit: &mut dyn FnMut(NtfsEntry) -> Result<()>,
    ) -> Result<()> {
        let geo = self.geo;
        let mut scratch = vec![0; 16 + geo.record_size];
        let base = self
            .get_record(0, &mut scratch)?
            .filter(|r| r.base.is_none())
            .context("Missing $MFT base record")?;
        let mapping = self.mft_runs(&base)?;
        // A raw volume read can still see an older, valid record zero. Use the
        // same NTFS copy for both the mapping and the metadata we publish.
        let mut mft_entry = self.entry(Some(base)).context("Invalid NTFS record 0")?;
        let mut runs = mapping.as_slice();
        let mut storage = Vec::new();
        let block = aligned_buffer(&mut storage, BLOCK_SIZE, geo.sector_size);
        let mut directories = Directories::default();
        let record_count = geo.mft_len / geo.record_size as i64;
        let mut offset = 0;
        while offset < geo.mft_len {
            let count = (geo.mft_len - offset).min(BLOCK_SIZE as i64) as usize;
            let rounded = count.next_multiple_of(geo.sector_size);
            self.read_stream(&mut runs, offset, &mut block[..rounded])?;
            // Both the block and the MFT length are whole numbers of records.
            let first_id = offset / geo.record_size as i64;
            for (index, bytes) in block[..count].chunks_exact_mut(geo.record_size).enumerate() {
                check_cancel(self.cancel)?;
                let id = first_id + index as i64;
                let parsed = if id == 0 {
                    mft_entry.take()
                } else {
                    self.raw_entry(id, bytes, &mut scratch)?
                };
                if let Some(parsed) = parsed {
                    // Check only the final parse, including any FSCTL retry.
                    directories.check(&parsed, record_count)?;
                    emit(parsed.into_ntfs())?;
                }
            }
            offset += count as i64;
        }
        directories.finish(self.cancel)
    }

    pub(super) fn read_many(&mut self, ids: &[i64]) -> Result<Vec<Entry>> {
        let entries = self
            .read_many_ntfs(ids)?
            .into_iter()
            .map(|item| item.entry)
            .collect();
        check_cancel(self.cancel)?;
        Ok(entries)
    }

    pub(super) fn read_many_ntfs(&mut self, ids: &[i64]) -> Result<Vec<NtfsEntry>> {
        let mut scratch = vec![0; 16 + self.geo.record_size];
        let mut entries = Vec::new();
        let mut directories = Directories::default();
        let record_count = self.geo.mft_len / self.geo.record_size as i64;
        for &id in ids {
            if let Some(parsed) = self.read_one(id, &mut scratch)? {
                directories.check(&parsed, record_count)?;
                entries.push(parsed.into_ntfs());
            }
        }
        // A requested slot that was missing or a file cannot also serve as a
        // parent. Rereading it could pick up a different incarnation.
        for &id in ids {
            check_cancel(self.cancel)?;
            directories.require_if_referenced(id)?;
        }
        // Only confirm the direct parent, once per slot. Its own ancestors
        // need not be in this change set, and it isn't part of the output.
        for item in &entries {
            check_cancel(self.cancel)?;
            let id = item.entry.parent_id;
            if directories.missing(id) {
                if let Some(parent) = self.read_one(id, &mut scratch)? {
                    directories.check_directory(&parent)?;
                }
                directories.require_if_referenced(id)?;
            }
        }
        check_cancel(self.cancel)?;
        Ok(entries)
    }

    fn read_one(&mut self, id: i64, scratch: &mut [u8]) -> Result<Option<ParsedEntry>> {
        let record = self.get_record(id, scratch)?;
        self.entry(record)
            .with_context(|| format!("Invalid NTFS record {id}"))
    }

    fn raw_entry(
        &mut self,
        id: i64,
        bytes: &mut [u8],
        scratch: &mut [u8],
    ) -> Result<Option<ParsedEntry>> {
        // Only the raw base and its references can be stale. Never turn a
        // failed metadata read or a malformed FSCTL reply into a deletion.
        let base = match Record::parse(bytes, id, self.geo.sector_size, None) {
            Ok(Some(base)) if base.base.is_none() => base,
            Ok(_) => return Ok(None),
            Err(_) => return self.read_one(id, scratch),
        };
        let mut fields = Fields::default();
        if fields.collect(&base, self.geo).is_err() {
            return self.read_one(id, scratch);
        }
        let expects_data = match self.extend_fields(&base, &mut fields) {
            Err(err) if err.is::<TreeChanged>() => return self.read_one(id, scratch),
            result => result?,
        };
        fields
            .finish(&base, expects_data)
            .or_else(|_| self.read_one(id, scratch))
    }

    fn get_record<'b>(&mut self, id: i64, scratch: &'b mut [u8]) -> Result<Option<Record<'b>>> {
        check_cancel(self.cancel)?;
        ensure!((0..=ID_MASK).contains(&id), "Invalid NTFS record number");
        let size = self.geo.record_size;
        if id >= self.geo.mft_len / size as i64 {
            return Ok(None);
        }
        let n = self
            .device
            .control(FSCTL_GET_NTFS_FILE_RECORD, &id.to_le_bytes(), scratch)?;
        check_cancel(self.cancel)?;
        // NTFS_FILE_RECORD_OUTPUT_BUFFER uses a 12-byte header, even though
        // the struct's trailing array and alignment occupy 16 bytes in C.
        ensure!(
            n >= 12 + size && n <= scratch.len() && u32_at(scratch, 8)? as usize == size,
            "Invalid NTFS response length for record {id}"
        );
        let returned = FileRef::read(scratch, 0)?;
        // NTFS returns the nearest in-use record at or below the request.
        if returned.id() < id {
            return Ok(None);
        }
        ensure!(
            returned.id() == id,
            "Unexpected NTFS record number for {id}"
        );
        Record::parse(
            &mut scratch[12..12 + size],
            id,
            self.geo.sector_size,
            Some(returned),
        )
        .with_context(|| format!("Invalid NTFS file record {id}"))
    }

    fn entry(&mut self, record: Option<Record<'_>>) -> Result<Option<ParsedEntry>> {
        let Some(base) = record.filter(|r| r.base.is_none()) else {
            return Ok(None);
        };
        let mut fields = Fields::default();
        fields.collect(&base, self.geo)?;
        let expects_data = self.extend_fields(&base, &mut fields)?;
        fields.finish(&base, expects_data)
    }

    fn extend_fields(&mut self, base: &Record<'_>, fields: &mut Fields) -> Result<bool> {
        let geo = self.geo;
        Ok(fields.needs_list(base)
            && self.extensions(base, false, |part| fields.collect(part, geo))?)
    }

    fn mft_runs(&mut self, base: &Record<'_>) -> Result<Vec<Run>> {
        let geo = self.geo;
        let mut runs = Runs::default();
        runs.add_mft_record(base, geo)?;
        self.extensions(base, true, |part| runs.add_mft_record(part, geo))?;
        let runs = runs.finish(geo.mft_len)?;
        ensure!(
            runs.first()
                .is_some_and(|run| run.physical == geo.mft_start * geo.cluster_size),
            "$MFT run list disagrees with the NTFS volume header"
        );
        Ok(runs)
    }

    /// Resolve each referenced FILE once, in list order, while keeping the
    /// base record alive in a separate buffer. Check both ends of every link.
    fn extensions(
        &mut self,
        base: &Record<'_>,
        mft: bool,
        mut visit: impl FnMut(&Record<'_>) -> Result<()>,
    ) -> Result<bool> {
        let mut extensions = Extensions::default();
        let mut attrs = base.attributes();
        while let Some((kind, value)) = attrs.next()? {
            if kind != ATTRIBUTE_LIST {
                continue;
            }
            let mut storage = Vec::new();
            let list = match value {
                Value::Resident(list) => list,
                Value::Nonresident(a) => self.read_list(a, &mut storage)?,
            };
            extensions.add_list(list, base.reference, mft, self.cancel)?;
        }
        if !extensions.parts.is_empty() {
            let mut scratch = vec![0; 16 + self.geo.record_size];
            for reference in extensions.parts {
                let part = self
                    .get_record(reference.id(), &mut scratch)?
                    .filter(|r| r.reference == reference && r.base == Some(base.reference))
                    .ok_or_else(|| {
                        TreeChanged(format!(
                            "Stale NTFS extension {} for record {}",
                            reference.id(),
                            base.reference.id()
                        ))
                    })?;
                visit(&part)?;
            }
        }
        Ok(extensions.expects_data)
    }

    fn read_list<'b>(&mut self, a: &[u8], storage: &'b mut Vec<u8>) -> Result<&'b [u8]> {
        // The list must describe its own complete mapping in the base segment.
        let length = i64_at(a, 48)?;
        ensure!(
            (1..=MAX_LIST_SIZE).contains(&length) && i64_at(a, 56)? >= length,
            "Invalid or unsupported NTFS attribute list length"
        );
        let mut runs = Runs::default();
        runs.add_extent(a, self.geo)?;
        let runs = runs.finish(length)?;
        let length = length as usize;
        let sector = self.geo.sector_size;
        let data = aligned_buffer(storage, length.next_multiple_of(sector), sector);
        self.read_stream(&mut runs.as_slice(), 0, data)?;
        Ok(&data[..length])
    }

    fn read_stream(
        &mut self,
        runs: &mut &[Run],
        mut offset: i64,
        mut dst: &mut [u8],
    ) -> Result<()> {
        while !dst.is_empty() {
            check_cancel(self.cancel)?;
            while runs.first().is_some_and(|r| r.end <= offset) {
                *runs = &runs[1..];
            }
            let run = runs
                .first()
                .filter(|r| r.start <= offset)
                .with_context(|| format!("Missing NTFS run at stream offset {offset}"))?;
            let count = (run.end - offset).min(dst.len() as i64) as usize;
            let position = run.physical + (offset - run.start);
            let n = self.device.read_at(position, &mut dst[..count])?;
            ensure!(
                n > 0 && n <= count && n.is_multiple_of(self.geo.sector_size),
                "Incomplete NTFS volume read at stream offset {offset}"
            );
            offset += n as i64;
            dst = &mut dst[n..];
        }
        Ok(())
    }
}

// A volume handle can be non-buffered. Choose a sector-aligned subslice of
// an ordinary allocation and keep the allocation borrowed for the entire I/O.
fn aligned_buffer(storage: &mut Vec<u8>, length: usize, sector: usize) -> &mut [u8] {
    let alignment = sector.max(4096);
    storage.resize(length + alignment - 1, 0);
    let start = storage.as_ptr().align_offset(alignment);
    &mut storage[start..start + length]
}
