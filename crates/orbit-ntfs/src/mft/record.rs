use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Entry, NtfsEntry, ROOT};

use super::{
    ATTRIBUTE_LIST, DATA, FILE_NAME, Geometry, ID_MASK, REPARSE_POINT, STANDARD_INFO, TreeChanged,
    check_cancel, i64_at, u16_at, u32_at,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub(super) struct FileRef(u64);

impl FileRef {
    pub(super) fn read(bytes: &[u8], offset: usize) -> Result<Self> {
        Ok(Self(u64::from_le_bytes(super::field(bytes, offset)?)))
    }

    pub(super) fn id(self) -> i64 {
        self.0 as i64 & ID_MASK
    }

    pub(super) fn sequence(self) -> u16 {
        (self.0 >> 48) as u16
    }
}

pub(super) struct Record<'a> {
    pub reference: FileRef,
    pub base: Option<FileRef>,
    directory: bool,
    links: u16,
    attributes: &'a [u8],
}

impl<'a> Record<'a> {
    /// FSCTL may supply a sequence number and may have already restored the
    /// sector trailers. Raw disk data must always have the complete USA marker.
    pub(super) fn parse(
        bytes: &'a mut [u8],
        id: i64,
        sector_size: usize,
        control: Option<FileRef>,
    ) -> Result<Option<Self>> {
        ensure!(
            bytes.len() >= 512 && bytes.starts_with(b"FILE"),
            "Invalid FILE signature"
        );
        let flags = u16_at(bytes, 22)?;
        if control.is_some() && flags & 1 == 0 {
            return Ok(None);
        }
        let first = u16_at(bytes, 20)? as usize;
        let used = u32_at(bytes, 24)? as usize;
        ensure!(
            first >= 42 && first.is_multiple_of(8) && used >= first + 4 && used <= bytes.len(),
            "Invalid FILE attribute bounds"
        );
        restore_trailers(bytes, first, sector_size, control.is_some())?;
        // Only NTFS 3.1+ has a redundant low DWORD; older versions place the
        // update sequence array here. Never derive the 48-bit ID from it.
        ensure!(
            u16_at(bytes, 4)? < 48 || u32_at(bytes, 44)? == id as u32,
            "Wrong FILE number"
        );
        if flags & 1 == 0 {
            return Ok(None);
        }
        let sequence = u16_at(bytes, 16)?;
        if let Some(returned) = control {
            ensure!(
                returned.id() == id
                    && (returned.sequence() == 0 || returned.sequence() == sequence),
                "Stale NTFS file reference for record {id}"
            );
        }
        let base = FileRef::read(bytes, 32)?;
        Ok(Some(Self {
            reference: FileRef(id as u64 | (u64::from(sequence) << 48)),
            base: (base.0 != 0).then_some(base),
            directory: flags & 2 != 0,
            links: u16_at(bytes, 18)?,
            attributes: &bytes[first..used],
        }))
    }

    pub(super) fn attributes(&self) -> Attributes<'a> {
        Attributes(self.attributes)
    }
}

fn restore_trailers(bytes: &mut [u8], first: usize, sector: usize, control: bool) -> Result<()> {
    let usa = u16_at(bytes, 4)? as usize;
    let words = u16_at(bytes, 6)? as usize;
    let end = usa + 2 * words;
    ensure!(
        words >= 2 && usa >= 42 && usa.is_multiple_of(2) && end <= first,
        "Invalid NTFS update sequence array"
    );
    // Even a 4Kn volume commonly uses 512-byte multi-sector transfer strides.
    let count = words - 1;
    let stride = bytes.len() / count;
    ensure!(
        (stride == 512 || stride == sector) && stride * count == bytes.len() && end + 2 <= stride,
        "Invalid NTFS update sequence stride"
    );
    let marker = u16_at(bytes, usa)?;
    let mut restored = false;
    let mut protected = false;
    for n in 1..=count {
        let trailer = u16_at(bytes, n * stride - 2)?;
        if trailer != marker {
            ensure!(control, "Torn FILE record");
            restored = true;
        } else if control && trailer != u16_at(bytes, usa + 2 * n)? {
            protected = true;
        }
    }
    // Verify the entire record before modifying it. An original trailer may
    // coincidentally equal the marker even in an already restored record.
    ensure!(!(restored && protected), "Partially restored NTFS record");
    if !restored {
        for n in 1..=count {
            let pos = usa + 2 * n;
            bytes.copy_within(pos..pos + 2, n * stride - 2);
        }
    }
    Ok(())
}

pub(super) enum Value<'a> {
    Resident(&'a [u8]),
    /// The complete attribute, including the header and mapping pairs.
    Nonresident(&'a [u8]),
}

pub(super) struct Attributes<'a>(&'a [u8]);

impl<'a> Attributes<'a> {
    /// Only unnamed attributes contribute to Orbit's entry and metadata streams.
    pub(super) fn next(&mut self) -> Result<Option<(u32, Value<'a>)>> {
        loop {
            let kind = u32_at(self.0, 0)?;
            if kind == u32::MAX {
                return Ok(None);
            }
            let len = u32_at(self.0, 4)? as usize;
            let (a, rest) = self
                .0
                .split_at_checked(len)
                .context("Truncated NTFS attribute")?;
            ensure!(
                len >= 16 && len.is_multiple_of(8),
                "Invalid NTFS attribute length"
            );
            self.0 = rest;
            let header = match a[8] {
                0 => 24,
                1 => 64,
                _ => bail!("Invalid NTFS attribute form"),
            };
            ensure!(len >= header, "Short NTFS attribute header");
            if a[9] != 0 {
                let offset = u16_at(a, 10)? as usize;
                ensure!(
                    offset >= header && offset + 2 * a[9] as usize <= len,
                    "Invalid NTFS stream name"
                );
                continue;
            }
            let value = if a[8] == 0 {
                let offset = u16_at(a, 20)? as usize;
                let size = u32_at(a, 16)? as usize;
                ensure!(offset >= header, "Invalid resident NTFS value offset");
                Value::Resident(
                    a.get(offset..)
                        .and_then(|v| v.get(..size))
                        .context("Truncated resident NTFS value")?,
                )
            } else {
                Value::Nonresident(a)
            };
            return Ok(Some((kind, value)));
        }
    }
}

/// Keep both on-disk references until the full scan has checked the link.
pub(super) struct ParsedEntry {
    pub entry: Entry,
    pub reference: FileRef,
    pub parent: FileRef,
}

impl ParsedEntry {
    pub(super) fn into_ntfs(self) -> NtfsEntry {
        NtfsEntry {
            sequence: self.reference.sequence(),
            // The root's self-reference is checked but isn't a parent link.
            parent_sequence: if self.entry.id == ROOT {
                0
            } else {
                self.parent.sequence()
            },
            entry: self.entry,
        }
    }
}

#[derive(Default)]
pub(super) struct Fields {
    name: Option<String>,
    rank: u8,
    parent: FileRef,
    modified: i64,
    has_info: bool,
    has_list: bool,
    continuation: bool,
    data: Option<(i64, i64)>,
    reparse: bool,
}

impl Fields {
    pub(super) fn collect(&mut self, record: &Record<'_>, geo: Geometry) -> Result<()> {
        let owner = record.base.unwrap_or(record.reference);
        let mut attrs = record.attributes();
        while let Some((kind, value)) = attrs.next()? {
            match (kind, value) {
                (ATTRIBUTE_LIST, _) => self.has_list = true,
                (REPARSE_POINT, _) => self.reparse = true,
                (STANDARD_INFO, Value::Resident(v)) => {
                    self.modified = i64_at(v, 8)?;
                    self.reparse |= u32_at(v, 32)? & 0x400 != 0;
                    self.has_info = true;
                }
                (FILE_NAME, Value::Resident(v)) => self.file_name(v, owner)?,
                (STANDARD_INFO | FILE_NAME, _) => {
                    bail!("Nonresident NTFS name or standard information")
                }
                (DATA, Value::Resident(v)) if self.data.is_none() => {
                    // Resident data already occupies space inside the MFT.
                    self.data = Some((v.len() as i64, 0));
                }
                (DATA, Value::Nonresident(a)) if self.data.is_none() => match i64_at(a, 16)? {
                    0 => self.data = Some(data_sizes(a, geo)?),
                    1.. => self.continuation = true,
                    _ => bail!("Negative NTFS data VCN"),
                },
                _ => {}
            }
        }
        Ok(())
    }

    fn file_name(&mut self, value: &[u8], owner: FileRef) -> Result<()> {
        ensure!(value.len() >= 66, "Truncated NTFS file name");
        // Count a hard-linked file once. First name wins among equally ranked
        // links; prefer Win32 over POSIX over a short DOS alias.
        let rank = match value[65] {
            1 | 3 => 3,
            0 => 2,
            2 => 1,
            _ => bail!("Invalid NTFS name namespace"),
        };
        let len = 2 * value[64] as usize;
        let id = owner.id();
        let parent = FileRef::read(value, 0)?;
        ensure!(
            len != 0
                && len <= value.len() - 66
                && (id == ROOT || (parent.id() != id && parent.id() != 0)),
            "Invalid NTFS name or parent for record {id}"
        );
        if id == ROOT && parent.id() == ROOT && parent.sequence() != 0 && owner.sequence() != 0 {
            ensure!(parent == owner, "Stale NTFS root reference");
        }
        if rank > self.rank {
            let units = value[66..66 + len]
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes);
            self.name = Some(
                char::decode_utf16(units)
                    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect(),
            );
            self.rank = rank;
            self.parent = parent;
            if !self.has_info {
                self.modified = i64_at(value, 16)?;
            }
        }
        Ok(())
    }

    pub(super) fn needs_list(&self, record: &Record<'_>) -> bool {
        // A POSIX hard link is usable, but an extension can still contain a
        // higher-ranked Win32 link with a different parent.
        self.has_list
            && (self.rank < 3 || !self.has_info || (!record.directory && self.data.is_none()))
    }

    pub(super) fn finish(
        self,
        record: &Record<'_>,
        expects_data: bool,
    ) -> Result<Option<ParsedEntry>> {
        let id = record.reference.id();
        ensure!(
            !expects_data || self.data.is_some(),
            "Missing listed NTFS data for record {id}"
        );
        let Some(name) = self.name else {
            // Reserved records and files pending final deletion can be nameless.
            ensure!(
                id != ROOT && (id < 16 || record.links == 0),
                "Missing NTFS name for record {id}"
            );
            return Ok(None);
        };
        ensure!(
            id != ROOT || record.directory,
            "Invalid NTFS root directory"
        );
        ensure!(
            !self.continuation || self.data.is_some(),
            "Missing first NTFS data extent for record {id}"
        );
        let (size, allocated) = if record.directory {
            (0, 0)
        } else {
            self.data.unwrap_or_default()
        };
        let entry = Entry {
            id,
            parent_id: if id == ROOT { 0 } else { self.parent.id() },
            name,
            is_directory: record.directory,
            size,
            allocated,
            modified_utc: if self.modified > 0 {
                self.modified / 10_000_000 - 11_644_473_600
            } else {
                0
            },
            reparse: self.reparse,
        };
        Ok(Some(ParsedEntry {
            entry,
            reference: record.reference,
            parent: self.parent,
        }))
    }
}

fn data_sizes(a: &[u8], geo: Geometry) -> Result<(i64, i64)> {
    let capacity = i64_at(a, 40)?;
    let length = i64_at(a, 48)?;
    let allocated = if u16_at(a, 12)? & 0x80ff != 0 {
        // Sparse and compressed files report actual allocation separately.
        ensure!(u16_at(a, 32)? >= 72, "Missing NTFS physical allocation");
        i64_at(a, 64)?
    } else {
        capacity
    };
    ensure!(
        (0..=capacity).contains(&length)
            && (0..=capacity).contains(&allocated)
            && allocated <= geo.cluster_size * geo.clusters
            && allocated % geo.cluster_size == 0,
        "Invalid NTFS data sizes"
    );
    Ok((length, allocated))
}

#[derive(Default)]
pub(super) struct Extensions {
    pub parts: Vec<FileRef>,
    pub expects_data: bool,
    seen: HashSet<FileRef>,
}

impl Extensions {
    pub(super) fn add_list(
        &mut self,
        mut list: &[u8],
        base: FileRef,
        mft: bool,
        cancel: &AtomicBool,
    ) -> Result<()> {
        while !list.is_empty() {
            check_cancel(cancel)?;
            let len = u16_at(list, 4)? as usize;
            ensure!(
                len >= 26 && len.is_multiple_of(8) && len <= list.len(),
                "Invalid NTFS attribute list entry"
            );
            let (item, tail) = list.split_at(len);
            list = tail;
            if item[6] != 0 {
                ensure!(
                    item[7] >= 26 && item[7] as usize + 2 * item[6] as usize <= len,
                    "Invalid NTFS attribute list name"
                );
                continue;
            }
            let kind = u32_at(item, 0)?;
            let part = FileRef::read(item, 16)?;
            let first_data = kind == DATA && i64_at(item, 8)? == 0;
            // Even a continuation implies an unnamed stream. If VCN 0 is
            // missing, retry the raw record or fail instead of publishing zero.
            self.expects_data |= kind == DATA;
            // Only the MFT stream itself needs all VCNs. For ordinary files the
            // initial extent contains the authoritative size and allocation.
            let needed = if mft {
                kind == DATA
            } else {
                first_data || matches!(kind, STANDARD_INFO | FILE_NAME | REPARSE_POINT)
            };
            if needed && part != base {
                ensure!(
                    part.id() != base.id(),
                    TreeChanged("Stale NTFS base reference in attribute list".into())
                );
                if self.seen.insert(part) {
                    self.parts.push(part);
                }
            }
        }
        Ok(())
    }
}
