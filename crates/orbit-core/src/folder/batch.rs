use crate::Entry;
use anyhow::{Result, ensure};
use std::{collections::HashSet, mem::offset_of};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FULL_DIR_INFO as Full,
    FILE_ID_BOTH_DIR_INFO as Both,
};

const RECORD_MASK: i64 = (1 << 48) - 1;
const SYNTHETIC: i64 = 1 << 62;

pub(super) fn unix_seconds(ticks: i64) -> i64 {
    if ticks > 0 {
        ticks / 10_000_000 - 11_644_473_600
    } else {
        0
    }
}

// Win32 returns variable-length entries aligned on 8-byte boundaries. Read
// words so that a name can be borrowed as UTF-16, even when it contains an
// unpaired surrogate. Only the display name goes through lossy conversion.
#[repr(align(8))]
pub(super) struct Batch(pub [u16; 32 * 1024]);

fn dword(words: &[u16], offset: usize) -> u32 {
    let i = offset / 2;
    u32::from(words[i]) | (u32::from(words[i + 1]) << 16)
}

fn large_integer(words: &[u16], offset: usize) -> i64 {
    i64::from(dword(words, offset)) | (i64::from(dword(words, offset + 4)) << 32)
}

// Both classes have the same fixed prefix through EaSize. The final record
// ends at its filename; Win32 doesn't report the length of the used buffer.
pub(super) struct Record<'a> {
    pub name: &'a [u16],
    data: &'a [u16],
    id: i64,
}

// A published ID omits the NTFS sequence number, and synthetic IDs describe
// paths. Keep the original identity separately for the check before descent.
pub(super) enum DirectoryId {
    FileReference(i64),
    Created(i64),
}

impl<'a> Record<'a> {
    pub fn take(remaining: &mut &'a [u16], with_ids: bool) -> Result<Self> {
        let header = if with_ids {
            offset_of!(Both, FileName)
        } else {
            offset_of!(Full, FileName)
        };
        let bytes = size_of_val(*remaining);
        ensure!(bytes >= header, "Short directory record");
        let next = dword(remaining, offset_of!(Full, NextEntryOffset)) as usize;
        let length = dword(remaining, offset_of!(Full, FileNameLength)) as usize;
        ensure!(
            next == 0 || (next.is_multiple_of(8) && next <= bytes - header),
            "Invalid directory record offset"
        );
        let end = if next == 0 { bytes } else { next };
        ensure!(
            length > 0 && length.is_multiple_of(2) && length <= end.saturating_sub(header),
            "Invalid directory name length"
        );
        let (data, rest) = remaining.split_at(end / 2);
        *remaining = rest;
        let name = &data[header / 2..(header + length) / 2];
        ensure!(
            !name.iter().any(|c| matches!(*c, 0 | 47 | 58 | 92)),
            "Invalid directory component"
        );
        let id = if with_ids {
            large_integer(data, offset_of!(Both, FileId))
        } else {
            0
        };
        Ok(Self { data, name, id })
    }

    pub fn directory_id(&self) -> DirectoryId {
        if self.id != 0 {
            DirectoryId::FileReference(self.id)
        } else {
            DirectoryId::Created(large_integer(self.data, offset_of!(Full, CreationTime)))
        }
    }

    pub fn entry(&self, parent_id: i64, seen: &mut HashSet<i64>) -> Option<Entry> {
        if matches!(self.name, [46] | [46, 46]) {
            return None;
        }
        let record = self.id & RECORD_MASK;
        let id = if record == 0 {
            // Derive deterministic path IDs on FAT, ReFS and providers
            // without usable IDs. Keep them outside the NTFS record range.
            let hash = self.name.iter().fold(parent_id as u64, |hash, &c| {
                (hash ^ u64::from(c)).wrapping_mul(1_099_511_628_211)
            });
            let mut id = (hash as i64 & i64::MAX) | SYNTHETIC;
            while !seen.insert(id) {
                id = id.checked_add(1).unwrap_or(SYNTHETIC);
            }
            id
        } else if seen.insert(record) {
            record
        } else {
            return None; // Only count the first NTFS hard link.
        };
        let attrs = dword(self.data, offset_of!(Full, FileAttributes));
        let is_directory = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
        let (size, allocated) = if is_directory {
            (0, 0)
        } else {
            (
                large_integer(self.data, offset_of!(Full, EndOfFile)),
                large_integer(self.data, offset_of!(Full, AllocationSize)),
            )
        };
        Some(Entry {
            id,
            parent_id,
            name: String::from_utf16_lossy(self.name),
            is_directory,
            size,
            allocated,
            modified_utc: unix_seconds(large_integer(self.data, offset_of!(Full, LastWriteTime))),
            reparse: attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ROOT;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_SPARSE_FILE,
    };

    #[test]
    fn both_directory_classes_preserve_logical_and_allocated_bytes() -> Result<()> {
        const GIB: i64 = 1 << 30;
        // Encode the documented Win32 layouts independently of the decoder.
        for (with_ids, name_start) in [(true, 52), (false, 34)] {
            for (name, attrs, size, allocated) in [
                ("pagefile.sys", 0, 42 * GIB, 56 * GIB),
                ("sparse", FILE_ATTRIBUTE_SPARSE_FILE, 1 << 40, 0),
                ("compressed", FILE_ATTRIBUTE_COMPRESSED, 5 * GIB + 1, 4096),
                ("large", 0, i64::MAX - 4096, i64::MAX - 4095),
            ] {
                let mut words = vec![0; name_start];
                words[28] = attrs as u16;
                words[30] = (name.len() * 2) as u16;
                if with_ids {
                    words[48] = 193;
                }
                for (start, value) in [(20, size), (24, allocated)] {
                    for i in 0..4 {
                        words[start + i] = (value >> (16 * i)) as u16;
                    }
                }
                words.extend(name.encode_utf16());
                let record = Record::take(&mut words.as_slice(), with_ids)?;
                let entry = record.entry(ROOT, &mut HashSet::new()).unwrap();
                assert_eq!(entry.name, name);
                assert_eq!((entry.size, entry.allocated), (size, allocated));
            }
        }
        Ok(())
    }

    #[test]
    fn decodes_offsets_sizes_times_and_ntfs_links() -> Result<()> {
        let mut words = [0; 112];
        words[0] = 112; // NextEntryOffset in bytes
        for record in words.chunks_mut(56) {
            record[30] = 2;
            record[52] = b'x' as u16;
            record[48] = 193;
            record[51] = 0xffff; // sequence number
            record[22] = 1; // EOF = 2^32
            record[24] = 4096;
            let ticks: i64 = 116_444_736_019_999_999;
            for i in 0..4 {
                record[12 + i] = (ticks >> (16 * i)) as u16;
            }
        }
        let mut data = words.as_slice();
        let mut seen = HashSet::new();
        let record = Record::take(&mut data, true)?;
        assert!(
            matches!(record.directory_id(), DirectoryId::FileReference(id) if id == (-1i64 << 48) | 193)
        );
        let entry = record.entry(ROOT, &mut seen).unwrap();
        assert_eq!(
            (entry.id, entry.size, entry.allocated, entry.modified_utc),
            (193, 1 << 32, 4096, 1)
        );
        assert!(Record::take(&mut data, true)?.entry(7, &mut seen).is_none());
        assert!(data.is_empty());
        Ok(())
    }

    #[test]
    fn full_and_missing_ids_share_stable_fallback() -> Result<()> {
        let mut words = [0; 54];
        words[4] = 23; // CreationTime
        words[30] = 2;
        words[34] = b'a' as u16;
        words[52] = b'a' as u16;
        let full = Record::take(&mut words.as_slice(), false)?;
        let both = Record::take(&mut words.as_slice(), true)?;
        assert!(matches!(full.directory_id(), DirectoryId::Created(23)));
        assert!(matches!(both.directory_id(), DirectoryId::Created(23)));
        let mut seen = HashSet::new();
        let id = full.entry(ROOT, &mut seen).unwrap().id;
        assert_eq!(id, SYNTHETIC | (100 * 1_099_511_628_211));
        assert_eq!(both.entry(ROOT, &mut HashSet::new()).unwrap().id, id);
        assert_eq!(both.entry(ROOT, &mut seen).unwrap().id, id + 1);
        assert_ne!(full.entry(7, &mut seen).unwrap().id, id);
        Ok(())
    }

    #[test]
    fn rejects_truncated_overlapping_and_invalid_records() {
        let mut words = [0; 80];
        for (next, length) in [(0, 0), (0, 1), (0, 100), (8, 2), (73, 2), (72, 6), (160, 2)] {
            words[0] = next;
            words[30] = length;
            words[34] = b'x' as u16;
            assert!(Record::take(&mut words.as_slice(), false).is_err());
        }
        assert!(Record::take(&mut &words[..51], true).is_err());
        words[0] = 0;
        for c in [0, 47, 58, 92] {
            words[34] = c;
            assert!(Record::take(&mut words.as_slice(), false).is_err());
        }
    }
}
