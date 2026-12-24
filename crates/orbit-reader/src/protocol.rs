//! Private, little-endian protocol. Frames are length-prefixed; the length includes
//! the opcode and excludes the prefix. Neither paths nor raw disk buffers are requests.

use crate::JournalChurn;
use anyhow::{Context, Result, bail, ensure};
use orbit_core::{Cursor, Entry, InvalidJournal, JournalSlot, NtfsEntry};

const VERSION: u8 = 4;
const MAX_ID: i64 = 0x0000_ffff_ffff_ffff;
const MAX_JOURNAL: i64 = 256 * 1024 * 1024;
pub(crate) const MAX_IDS: usize = 100_000;
pub(crate) const MAX_ENTRIES: usize = 512;
// One complete journal reply is the largest frame: opcode, then a record
// number, two sequences and a flag byte per slot. No native struct padding.
const SLOT_BYTES: usize = 8 + 2 + 2 + 1;
const LAST_TYPE_KNOWN: u8 = 0x20;
const LAST_DIRECTORY: u8 = 0x40;
const MAX_PAYLOAD: usize = 1 + MAX_IDS * SLOT_BYTES;

pub(crate) fn drive(value: &str) -> Result<String> {
    ensure!(
        matches!(value.as_bytes(), [b'A'..=b'Z' | b'a'..=b'z', b':']),
        "Expected a single drive letter such as C:"
    );
    Ok(value.to_ascii_uppercase())
}

pub(crate) fn valid_interval(from: Cursor, to: Cursor) -> bool {
    from.serial == to.serial
        && from.journal_id == to.journal_id
        && from.next_usn >= 0
        && to.next_usn >= from.next_usn
        && to.next_usn - from.next_usn <= MAX_JOURNAL
}

fn check_id(id: i64) -> Result<()> {
    ensure!((0..=MAX_ID).contains(&id), "Invalid NTFS record number");
    Ok(())
}

pub(crate) fn check_ids(ids: &[i64]) -> Result<()> {
    ensure!(ids.len() <= MAX_IDS, "Too many NTFS record numbers");
    ids.iter().copied().try_for_each(check_id)
}

pub(crate) fn check_slots(slots: &[JournalSlot]) -> Result<()> {
    ensure!(slots.len() <= MAX_IDS, "Too many NTFS journal slots");
    let mut previous = -1;
    for slot in slots {
        check_id(slot.id)?;
        ensure!(
            slot.id > previous,
            "Unordered or duplicate NTFS journal slot"
        );
        previous = slot.id;
        // A sequence change may return to the starting value. Such a wrap,
        // a regression or an unknown sequence must never look conclusive.
        let unknown = slot.first == 0 || slot.last == 0;
        let wrapped = slot.reused && slot.last <= slot.first;
        // Without reuse, a directory observation belongs to the final generation.
        // A later named file in that generation must have marked it ambiguous.
        let consistent_type = match slot.last_directory {
            Some(true) => slot.directory,
            Some(false) => !slot.directory || slot.reused || slot.ambiguous,
            None => !slot.directory || slot.reused,
        };
        ensure!(
            (slot.first == slot.last || slot.reused)
                && (!(unknown || wrapped) || slot.ambiguous)
                && (!slot.deleted || slot.structural)
                && consistent_type,
            "Inconsistent NTFS journal evidence"
        );
    }
    Ok(())
}

fn check_entry(entry: &Entry) -> Result<()> {
    check_id(entry.id)?;
    check_id(entry.parent_id)?;
    ensure!(
        entry.size >= 0 && entry.allocated >= 0,
        "Negative file size"
    );
    ensure!(
        entry.name.len() <= 3 * 255 && entry.name.encode_utf16().count() <= 255,
        "Oversized NTFS name"
    );
    // An MFT name is a single path component, including in the presence of
    // damaged on-disk metadata. Only the volume root can be named ".".
    ensure!(
        !entry.name.is_empty()
            && !entry.name.contains(['\0', '/', '\\', ':'])
            && entry.name != ".."
            && (entry.name != "." || entry.id == orbit_core::ROOT),
        "Invalid NTFS name"
    );
    Ok(())
}

// The elevated side can report only a known stage and a numeric Win32 code
// (zero if absent). Never serialize provider errors, paths or record details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Stage {
    VerifyVolume = 1,
    OpenVolume = 2,
    Capture = 3,
    Changed = 4,
    Read = 5,
    ReadMany = 6,
    ValidateEntries = 7,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Packet {
    Hello(u8),
    Capture,
    Changed(Cursor, Cursor),
    Read,
    ReadMany(Vec<i64>),
    Checkpoint(Cursor),
    Slots(Vec<JournalSlot>),
    Entries(Vec<NtfsEntry>),
    End,
    JournalUnavailable(u32),
    Failure(Stage, u32),
    TreeChanged,
    JournalChurn(JournalChurn),
    InvalidJournal(InvalidJournal),
}

impl Packet {
    pub(crate) fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![0; 4];
        match self {
            Self::Hello(letter) => out.extend([1, VERSION, *letter]),
            Self::Capture => out.push(2),
            Self::Changed(from, to) => {
                out.push(3);
                put_cursor(&mut out, *from);
                put_cursor(&mut out, *to);
            }
            Self::Read => out.push(4),
            Self::ReadMany(ids) => {
                check_ids(ids)?;
                out.push(5);
                out.reserve(ids.len() * 8);
                for id in ids {
                    out.extend(id.to_le_bytes());
                }
            }
            Self::Checkpoint(cursor) => {
                out.push(6);
                put_cursor(&mut out, *cursor);
            }
            Self::Slots(slots) => {
                check_slots(slots)?;
                out.push(7);
                out.reserve(slots.len() * SLOT_BYTES);
                for slot in slots {
                    out.extend(slot.id.to_le_bytes());
                    out.extend(slot.first.to_le_bytes());
                    out.extend(slot.last.to_le_bytes());
                    let last_type = match slot.last_directory {
                        None => 0,
                        Some(false) => LAST_TYPE_KNOWN,
                        Some(true) => LAST_TYPE_KNOWN | LAST_DIRECTORY,
                    };
                    out.push(
                        u8::from(slot.directory)
                            | (u8::from(slot.reused) << 1)
                            | (u8::from(slot.deleted) << 2)
                            | (u8::from(slot.ambiguous) << 3)
                            | (u8::from(slot.structural) << 4)
                            | last_type,
                    );
                }
            }
            Self::Entries(entries) => {
                ensure!(
                    (1..=MAX_ENTRIES).contains(&entries.len()),
                    "Invalid batch size"
                );
                out.push(8);
                out.reserve(entries.len() * 80);
                for record in entries {
                    let entry = &record.entry;
                    check_entry(entry)?;
                    out.extend(entry.id.to_le_bytes());
                    out.extend(entry.parent_id.to_le_bytes());
                    out.extend(record.sequence.to_le_bytes());
                    out.extend(record.parent_sequence.to_le_bytes());
                    out.extend(entry.size.to_le_bytes());
                    out.extend(entry.allocated.to_le_bytes());
                    out.extend(entry.modified_utc.to_le_bytes());
                    out.push(u8::from(entry.is_directory) | (u8::from(entry.reparse) << 1));
                    out.extend((entry.name.len() as u16).to_le_bytes());
                    out.extend_from_slice(entry.name.as_bytes());
                }
            }
            Self::End => out.push(9),
            Self::JournalUnavailable(code) => {
                out.push(10);
                out.extend(code.to_le_bytes());
            }
            Self::Failure(stage, code) => {
                out.extend([11, *stage as u8]);
                out.extend(code.to_le_bytes());
            }
            Self::TreeChanged => out.push(12),
            Self::JournalChurn(reason) => out.push(match reason {
                JournalChurn::Trimmed => 13,
                JournalChurn::TooManyChanges => 14,
                JournalChurn::DirectoryReused => 15,
            }),
            Self::InvalidJournal(reason) => out.extend([16, *reason as u8]),
        }
        let len = out.len() - 4;
        ensure!(len <= MAX_PAYLOAD, "Oversized reader packet");
        out[..4].copy_from_slice(&(len as u32).to_le_bytes());
        Ok(out)
    }

    pub(crate) fn receive(mut read_exact: impl FnMut(&mut [u8]) -> Result<()>) -> Result<Self> {
        let mut prefix = [0; 4];
        read_exact(&mut prefix)?;
        let len = u32::from_le_bytes(prefix) as usize;
        ensure!(
            (1..=MAX_PAYLOAD).contains(&len),
            "Invalid reader packet length"
        );
        let mut bytes = vec![0; len];
        read_exact(&mut bytes)?;
        Self::decode(&bytes)
    }

    fn decode(mut data: &[u8]) -> Result<Self> {
        let [code] = take(&mut data)?;
        let packet = match code {
            1 => {
                let [version, letter] = take(&mut data)?;
                ensure!(
                    version == VERSION && letter.is_ascii_uppercase(),
                    "Incompatible reader"
                );
                Self::Hello(letter)
            }
            2 => Self::Capture,
            3 => Self::Changed(cursor(&mut data)?, cursor(&mut data)?),
            4 => Self::Read,
            5 => {
                ensure!(
                    data.len().is_multiple_of(8) && data.len() / 8 <= MAX_IDS,
                    "Invalid ID list"
                );
                let mut ids = Vec::with_capacity(data.len() / 8);
                while !data.is_empty() {
                    let id = i64::from_le_bytes(take(&mut data)?);
                    check_id(id)?;
                    ids.push(id);
                }
                Self::ReadMany(ids)
            }
            6 => Self::Checkpoint(cursor(&mut data)?),
            7 => {
                ensure!(
                    data.len().is_multiple_of(SLOT_BYTES) && data.len() / SLOT_BYTES <= MAX_IDS,
                    "Invalid NTFS journal slot list"
                );
                let mut slots = Vec::with_capacity(data.len() / SLOT_BYTES);
                while !data.is_empty() {
                    let id = i64::from_le_bytes(take(&mut data)?);
                    let first = u16::from_le_bytes(take(&mut data)?);
                    let last = u16::from_le_bytes(take(&mut data)?);
                    let [flags] = take(&mut data)?;
                    let known = flags & LAST_TYPE_KNOWN != 0;
                    let last_directory = flags & LAST_DIRECTORY != 0;
                    ensure!(
                        flags & 0x80 == 0 && (known || !last_directory),
                        "Invalid NTFS journal flags"
                    );
                    slots.push(JournalSlot {
                        id,
                        first,
                        last,
                        directory: flags & 1 != 0,
                        last_directory: known.then_some(last_directory),
                        reused: flags & 2 != 0,
                        deleted: flags & 4 != 0,
                        ambiguous: flags & 8 != 0,
                        structural: flags & 16 != 0,
                    });
                }
                check_slots(&slots)?;
                Self::Slots(slots)
            }
            8 => {
                ensure!(!data.is_empty(), "Empty NTFS entry batch");
                let mut entries = Vec::with_capacity(MAX_ENTRIES);
                while !data.is_empty() {
                    ensure!(entries.len() < MAX_ENTRIES, "Oversized NTFS entry batch");
                    let id = i64::from_le_bytes(take(&mut data)?);
                    let parent_id = i64::from_le_bytes(take(&mut data)?);
                    let sequence = u16::from_le_bytes(take(&mut data)?);
                    let parent_sequence = u16::from_le_bytes(take(&mut data)?);
                    let size = i64::from_le_bytes(take(&mut data)?);
                    let allocated = i64::from_le_bytes(take(&mut data)?);
                    let modified_utc = i64::from_le_bytes(take(&mut data)?);
                    let [flags] = take(&mut data)?;
                    ensure!(flags <= 3, "Invalid NTFS entry flags");
                    let length = u16::from_le_bytes(take(&mut data)?) as usize;
                    ensure!(
                        length <= 3 * 255 && length <= data.len(),
                        "Invalid NTFS name length"
                    );
                    let (name, rest) = data.split_at(length);
                    data = rest;
                    let entry = Entry {
                        id,
                        parent_id,
                        size,
                        allocated,
                        modified_utc,
                        name: str::from_utf8(name)
                            .context("Invalid NTFS name encoding")?
                            .to_owned(),
                        is_directory: flags & 1 != 0,
                        reparse: flags & 2 != 0,
                    };
                    check_entry(&entry)?;
                    entries.push(NtfsEntry {
                        entry,
                        sequence,
                        parent_sequence,
                    });
                }
                Self::Entries(entries)
            }
            9 => Self::End,
            10 => Self::JournalUnavailable(u32::from_le_bytes(take(&mut data)?)),
            11 => {
                let stage = match take(&mut data)? {
                    [1] => Stage::VerifyVolume,
                    [2] => Stage::OpenVolume,
                    [3] => Stage::Capture,
                    [4] => Stage::Changed,
                    [5] => Stage::Read,
                    [6] => Stage::ReadMany,
                    [7] => Stage::ValidateEntries,
                    _ => bail!("Unknown NTFS reader failure stage"),
                };
                Self::Failure(stage, u32::from_le_bytes(take(&mut data)?))
            }
            12 => Self::TreeChanged,
            13 => Self::JournalChurn(JournalChurn::Trimmed),
            14 => Self::JournalChurn(JournalChurn::TooManyChanges),
            15 => Self::JournalChurn(JournalChurn::DirectoryReused),
            16 => Self::InvalidJournal(match take(&mut data)? {
                [1] => InvalidJournal::Stalled,
                [2] => InvalidJournal::Gap,
                [3] => InvalidJournal::Version,
                [4] => InvalidJournal::Length,
                [5] => InvalidJournal::Order,
                [6] => InvalidJournal::FileId,
                [7] => InvalidJournal::Extents,
                [8] => InvalidJournal::Name,
                [9] => InvalidJournal::Regressed,
                [10] => InvalidJournal::Replaced,
                _ => bail!("Unknown NTFS journal failure"),
            }),
            _ => bail!("Unknown NTFS reader message"),
        };
        ensure!(data.is_empty(), "Unexpected data in NTFS reader packet");
        Ok(packet)
    }
}

fn take<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
    let (head, rest) = data
        .split_first_chunk()
        .context("Truncated NTFS reader packet")?;
    *data = rest;
    Ok(*head)
}

fn put_cursor(out: &mut Vec<u8>, cursor: Cursor) {
    out.extend(cursor.journal_id.to_le_bytes());
    out.extend(cursor.next_usn.to_le_bytes());
    out.extend(cursor.serial.to_le_bytes());
}

fn cursor(data: &mut &[u8]) -> Result<Cursor> {
    Ok(Cursor {
        journal_id: u64::from_le_bytes(take(data)?),
        next_usn: i64::from_le_bytes(take(data)?),
        serial: u64::from_le_bytes(take(data)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn receive(mut bytes: &[u8]) -> Result<Packet> {
        Packet::receive(|target| Ok(bytes.read_exact(target)?))
    }

    fn sample() -> NtfsEntry {
        NtfsEntry {
            entry: Entry {
                id: MAX_ID,
                parent_id: 5,
                name: "ø日🌒".into(),
                is_directory: false,
                size: i64::MAX,
                allocated: 4096,
                modified_utc: -512,
                reparse: true,
            },
            sequence: u16::MAX,
            parent_sequence: 0x1234,
        }
    }

    #[test]
    fn only_bare_drive_letters_are_accepted() {
        assert_eq!(drive("q:").unwrap(), "Q:");
        for input in [
            "",
            "C",
            "C:/",
            "C:\\tmp",
            "\\\\.\\C:",
            "\\\\share",
            "C:\0",
            "Q: R:",
            "1:",
            "à:",
        ] {
            assert!(drive(input).is_err());
        }
    }

    #[test]
    fn journal_checks_identity_limits_and_overflow() {
        let start = Cursor {
            journal_id: 4,
            next_usn: 0,
            serial: 5,
        };
        assert!(valid_interval(
            start,
            Cursor {
                next_usn: MAX_JOURNAL,
                ..start
            }
        ));
        for invalid in [
            Cursor {
                journal_id: 3,
                ..start
            },
            Cursor {
                next_usn: -1,
                ..start
            },
            Cursor { serial: 9, ..start },
            Cursor {
                next_usn: MAX_JOURNAL + 1,
                ..start
            },
        ] {
            assert!(!valid_interval(start, invalid));
        }
        assert!(!valid_interval(
            Cursor {
                next_usn: i64::MIN,
                ..start
            },
            Cursor {
                next_usn: i64::MAX,
                ..start
            }
        ));
    }

    #[test]
    fn round_trip_and_reject_truncated_packets() {
        let c = Cursor {
            journal_id: u64::MAX,
            next_usn: i64::MAX,
            serial: u64::MAX - 1,
        };
        for packet in [
            Packet::Hello(b'Z'),
            Packet::Capture,
            Packet::Changed(c, c),
            Packet::Read,
            Packet::ReadMany(vec![0, 5, MAX_ID]),
            Packet::Checkpoint(c),
            Packet::Slots(vec![]),
            Packet::Slots(vec![JournalSlot {
                id: MAX_ID,
                first: 1,
                last: u16::MAX,
                directory: true,
                last_directory: Some(true),
                reused: true,
                deleted: true,
                ambiguous: false,
                structural: true,
            }]),
            Packet::Entries(vec![sample(), sample()]),
            Packet::End,
            Packet::JournalUnavailable(0),
            Packet::JournalUnavailable(1179),
            Packet::Failure(Stage::VerifyVolume, 0),
            Packet::Failure(Stage::OpenVolume, 5),
            Packet::Failure(Stage::Capture, u32::MAX),
            Packet::Failure(Stage::Changed, 123),
            Packet::Failure(Stage::Read, 1),
            Packet::Failure(Stage::ReadMany, 2),
            Packet::Failure(Stage::ValidateEntries, 0),
            Packet::TreeChanged,
            Packet::JournalChurn(JournalChurn::Trimmed),
            Packet::JournalChurn(JournalChurn::TooManyChanges),
            Packet::JournalChurn(JournalChurn::DirectoryReused),
            Packet::InvalidJournal(InvalidJournal::Stalled),
            Packet::InvalidJournal(InvalidJournal::Gap),
            Packet::InvalidJournal(InvalidJournal::Version),
            Packet::InvalidJournal(InvalidJournal::Length),
            Packet::InvalidJournal(InvalidJournal::Order),
            Packet::InvalidJournal(InvalidJournal::FileId),
            Packet::InvalidJournal(InvalidJournal::Extents),
            Packet::InvalidJournal(InvalidJournal::Name),
            Packet::InvalidJournal(InvalidJournal::Regressed),
            Packet::InvalidJournal(InvalidJournal::Replaced),
        ] {
            let frame = packet.encode().unwrap();
            assert_eq!(receive(&frame).unwrap(), packet);
            for end in 0..frame.len() {
                assert!(receive(&frame[..end]).is_err());
            }
        }
    }

    #[test]
    fn v4_keeps_mft_sequences_separate_from_record_numbers() -> Result<()> {
        assert_eq!(Packet::Hello(b'X').encode()?, [3, 0, 0, 0, 1, 4, b'X']);
        assert!(Packet::decode(&[1, 3, b'X']).is_err());
        let packet = Packet::Entries(vec![
            sample(),
            NtfsEntry {
                sequence: 0,
                parent_sequence: 0,
                ..sample()
            },
        ]);
        let frame = packet.encode()?;
        assert_eq!(&frame[5..13], &MAX_ID.to_le_bytes());
        assert_eq!(&frame[13..21], &5_i64.to_le_bytes());
        assert_eq!(&frame[21..25], &[0xff, 0xff, 0x34, 0x12]);
        assert_eq!(receive(&frame)?, packet);
        for offset in [5, 13] {
            let mut malformed = frame.clone();
            malformed[offset + 6] = 1; // Sequence bits in a slot ID.
            assert!(receive(&malformed).is_err());
        }
        let mut malformed = frame;
        malformed[25 + 3 * 8] |= 4; // Reserved entry flag.
        assert!(receive(&malformed).is_err());
        Ok(())
    }

    #[test]
    fn journal_evidence_preserves_ambiguity_and_generation_changes() -> Result<()> {
        let packet = Packet::Slots(vec![
            JournalSlot {
                id: 0,
                ambiguous: true,
                ..Default::default()
            },
            JournalSlot {
                id: 1,
                first: 0x1234,
                last: 0x1234,
                directory: true,
                reused: true,
                ambiguous: true,
                ..Default::default()
            },
            JournalSlot {
                id: MAX_ID,
                first: u16::MAX,
                last: 1,
                last_directory: Some(false),
                reused: true,
                deleted: true,
                ambiguous: true,
                structural: true,
                ..Default::default()
            },
        ]);
        let frame = packet.encode()?;
        assert_eq!(frame.len(), 5 + 3 * SLOT_BYTES);
        assert_eq!(frame[4], 7);
        assert_eq!(frame[4 + SLOT_BYTES], 0x08);
        assert_eq!(frame[4 + 2 * SLOT_BYTES], 0x0b);
        assert_eq!(&frame[frame.len() - 5..], &[0xff, 0xff, 1, 0, 0x3e]);
        assert_eq!(receive(&frame)?, packet);
        Ok(())
    }

    #[test]
    fn v4_preserves_the_final_type_independently_of_earlier_directories() -> Result<()> {
        for (last_directory, flags) in [(None, 0x03), (Some(false), 0x23), (Some(true), 0x63)] {
            let packet = Packet::Slots(vec![JournalSlot {
                id: 7,
                first: 1,
                last: 2,
                directory: true,
                last_directory,
                reused: true,
                ..Default::default()
            }]);
            let frame = packet.encode()?;
            assert_eq!(frame.len(), 5 + SLOT_BYTES);
            assert_eq!(frame[4 + SLOT_BYTES], flags);
            assert_eq!(receive(&frame)?, packet);
        }
        // A contradictory named record within one generation retains both observations.
        let packet = Packet::Slots(vec![JournalSlot {
            id: 7,
            first: 1,
            last: 1,
            directory: true,
            last_directory: Some(false),
            ambiguous: true,
            ..Default::default()
        }]);
        assert_eq!(receive(&packet.encode()?)?, packet);
        Ok(())
    }

    #[test]
    fn invalid_slot_evidence_is_rejected_on_both_sides() {
        for (id, first, last, flags) in [
            (-1, 1, 1, 0),
            (MAX_ID + 1, 1, 1, 0),
            (1, 0, 0, 0), // Unknown without ambiguity.
            (1, 0, 2, 2),
            (1, 1, 2, 0),    // Missing reuse flag.
            (1, 1, 2, 8),    // Ambiguity does not erase reuse.
            (1, 2, 1, 2),    // Regression without ambiguity.
            (1, 2, 2, 2),    // Wrap back to the first generation.
            (1, 1, 1, 4),    // Delete is a structural change.
            (1, 1, 1, 0x01), // A directory record supplies a type without reuse.
            (1, 1, 1, 0x09), // Ambiguity cannot erase a named record.
            (1, 1, 1, 0x21), // A contradictory file requires ambiguity or reuse.
            (1, 1, 2, 0x62), // A final directory requires aggregate directory evidence.
        ] {
            let slot = JournalSlot {
                id,
                first,
                last,
                directory: flags & 1 != 0,
                last_directory: (flags & 0x20 != 0).then_some(flags & 0x40 != 0),
                reused: flags & 2 != 0,
                deleted: flags & 4 != 0,
                ambiguous: flags & 8 != 0,
                ..Default::default()
            };
            assert!(Packet::Slots(vec![slot]).encode().is_err());
            let mut bytes = vec![7];
            bytes.extend(id.to_le_bytes());
            bytes.extend(first.to_le_bytes());
            bytes.extend(last.to_le_bytes());
            bytes.push(flags);
            assert!(Packet::decode(&bytes).is_err());
        }
    }

    #[test]
    fn journal_slots_require_complete_ordered_records_and_known_flags() -> Result<()> {
        let slot = JournalSlot {
            id: 7,
            first: 1,
            last: 1,
            ..Default::default()
        };
        let frame = Packet::Slots(vec![slot]).encode()?;
        for len in 1..SLOT_BYTES {
            assert!(Packet::decode(&frame[4..5 + len]).is_err());
        }
        // Directory without a known type, or a reserved bit.
        for invalid in [0x40, 0x41, 0x80] {
            let mut malformed = frame.clone();
            *malformed.last_mut().unwrap() |= invalid;
            assert!(receive(&malformed).is_err());
        }
        for id in [slot.id, slot.id - 1] {
            let next = JournalSlot { id, ..slot };
            assert!(Packet::Slots(vec![slot, next]).encode().is_err());
            let mut bytes = frame[4..].to_vec();
            bytes.extend_from_slice(&Packet::Slots(vec![next]).encode()?[5..]);
            assert!(Packet::decode(&bytes).is_err());
        }
        let slots = (0..=MAX_IDS as i64).map(|id| JournalSlot { id, ..slot });
        assert!(Packet::Slots(slots.collect()).encode().is_err());
        Ok(())
    }

    #[test]
    fn only_single_components_cross_the_pipe() {
        for name in ["", ".", "..", "a/b", r"a\b", "a\0b", "a:b"] {
            let mut entry = sample();
            entry.entry.name = name.into();
            assert!(Packet::Entries(vec![entry]).encode().is_err());
        }
        let mut root = sample();
        root.entry = Entry {
            name: ".".into(),
            id: orbit_core::ROOT,
            parent_id: 0,
            is_directory: true,
            ..root.entry
        };
        let frame = Packet::Entries(vec![root]).encode().unwrap();
        assert!(receive(&frame).is_ok());
        let mut frame = Packet::Entries(vec![sample()]).encode().unwrap();
        let first = frame.len() - sample().entry.name.len();
        frame[first..].fill(b'\\');
        assert!(receive(&frame).is_err());
    }

    #[test]
    fn reject_malformed_data_and_bound_allocations() {
        for len in [0, (MAX_PAYLOAD + 1) as u32, u32::MAX] {
            let mut calls = 0;
            assert!(
                Packet::receive(|part| {
                    calls += 1;
                    part.copy_from_slice(&len.to_le_bytes());
                    Ok(())
                })
                .is_err()
            );
            assert_eq!(calls, 1);
        }
        for packet in [
            &[0][..],
            &[1, VERSION + 1, b'C'],
            &[4, 4],
            &[5, 3],
            &[8],
            &[8, 0],
            &[6, 0],
            &[9, 0],
            &[10],
            &[10, 0, 0, 0, 0, 0],
            &[11],
            &[11, 0, 0, 0, 0, 0],
            &[11, 255, 0, 0, 0, 0],
            &[11, 1, 0, 0, 0, 0, 0],
            &[12, 0],
            &[13, 0],
            &[14, 0],
            &[15, 0],
            &[16],
            &[16, 0],
            &[16, 11],
            &[16, 1, 1],
            &[255],
        ] {
            assert!(Packet::decode(packet).is_err());
        }
        for invalid in [-1, MAX_ID + 1] {
            let mut frame = vec![5];
            frame.extend(invalid.to_le_bytes());
            assert!(Packet::decode(&frame).is_err());
            assert!(Packet::ReadMany(vec![invalid]).encode().is_err());
        }
        let maximum = Packet::ReadMany(vec![MAX_ID; MAX_IDS]);
        assert_eq!(receive(&maximum.encode().unwrap()).unwrap(), maximum);
        assert!(Packet::ReadMany(vec![0; MAX_IDS + 1]).encode().is_err());
        // A longer request now fits inside the transport's journal reply limit.
        let mut bytes = maximum.encode().unwrap();
        bytes.extend(0_i64.to_le_bytes());
        assert!(Packet::decode(&bytes[4..]).is_err());
        assert!(
            Packet::Entries(vec![sample(); MAX_ENTRIES + 1])
                .encode()
                .is_err()
        );
        let mut entry = sample();
        entry.entry.name = "🌒".repeat(128);
        assert!(Packet::Entries(vec![entry]).encode().is_err());
        let mut frame = Packet::Entries(vec![sample()]).encode().unwrap();
        *frame.last_mut().unwrap() = 255;
        assert!(receive(&frame).is_err());
    }
}
