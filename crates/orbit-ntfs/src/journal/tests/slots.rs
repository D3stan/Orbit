use std::mem::offset_of;

use orbit_core::InvalidJournal;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows_sys::Win32::System::Ioctl::{
    USN_REASON_BASIC_INFO_CHANGE, USN_REASON_CLOSE, USN_REASON_DATA_OVERWRITE,
    USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_HARD_LINK_CHANGE,
    USN_REASON_OBJECT_ID_CHANGE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
    USN_REASON_REPARSE_POINT_CHANGE, USN_RECORD_V2, USN_RECORD_V3, USN_RECORD_V4,
};

use super::*;

fn record(major: u16, usn: i64, reference: u64, reason: u32, directory: bool) -> Vec<u8> {
    let mut bytes = if major == 4 {
        extents(usn)
    } else {
        named(major, usn, reference, 0, "a")
    };
    let (reason_at, attributes) = match major {
        2 => (
            offset_of!(USN_RECORD_V2, Reason),
            Some(offset_of!(USN_RECORD_V2, FileAttributes)),
        ),
        3 => (
            offset_of!(USN_RECORD_V3, Reason),
            Some(offset_of!(USN_RECORD_V3, FileAttributes)),
        ),
        4 => {
            assert!(!directory);
            let id = offset_of!(USN_RECORD_V4, FileReferenceNumber);
            bytes[id..id + 8].copy_from_slice(&reference.to_le_bytes());
            (offset_of!(USN_RECORD_V4, Reason), None)
        }
        _ => unreachable!(),
    };
    bytes[reason_at..reason_at + 4].copy_from_slice(&reason.to_le_bytes());
    if directory {
        let offset = attributes.unwrap();
        bytes[offset..offset + 4].copy_from_slice(&FILE_ATTRIBUTE_DIRECTORY.to_le_bytes());
    }
    bytes
}

fn read_script(volume: &mut Script) -> Vec<JournalSlot> {
    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    let result = collect_slots(volume, cursor(0), cursor(400), &RUNNING).unwrap();
    assert!(volume.responses.is_empty());
    result
}

#[test]
fn carries_evidence_across_pages_and_excludes_later_generations_at_the_end() {
    let old = 0x1234_8000_1234_5678;
    let new = 0x1235_8000_1234_5678;
    let other = 0x0007_0000_0000_0001;
    let mut volume = Script::default();
    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    volume.records(
        160,
        &[
            record(2, 0, old, USN_REASON_FILE_DELETE, true),
            record(3, 80, other, USN_REASON_FILE_DELETE, false),
        ],
    );
    volume.records(
        320,
        &[
            record(3, 160, new, USN_REASON_FILE_CREATE, false),
            record(2, 240, other, USN_REASON_CLOSE, false),
        ],
    );
    volume.records(
        480,
        &[
            record(4, 320, new, USN_REASON_DATA_OVERWRITE, false),
            record(3, 400, old, USN_REASON_FILE_DELETE, true),
        ],
    );
    assert_eq!(
        read_script(&mut volume),
        [
            JournalSlot {
                id: 1,
                first: 7,
                last: 7,
                last_directory: Some(false),
                deleted: true,
                structural: true,
                ..JournalSlot::default()
            },
            JournalSlot {
                id: 0x8000_1234_5678,
                first: 0x1234,
                last: 0x1235,
                directory: true,
                last_directory: Some(false),
                reused: true,
                structural: true,
                ..JournalSlot::default()
            }
        ]
    );
    assert_eq!(volume.reads.len(), 3);
}

#[test]
fn extent_in_a_new_generation_resets_only_the_generation_specific_evidence() {
    let mut volume = Script::default();
    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    volume.records(
        80,
        &[record(2, 0, 5 << 48 | 3, USN_REASON_FILE_DELETE, true)],
    );
    volume.records(
        400,
        &[record(4, 80, 6 << 48 | 3, USN_REASON_DATA_OVERWRITE, false)],
    );
    assert_eq!(
        read_script(&mut volume),
        [JournalSlot {
            id: 3,
            first: 5,
            last: 6,
            directory: true,
            last_directory: None,
            reused: true,
            deleted: false,
            ambiguous: false,
            structural: true,
        }]
    );
}

#[test]
fn named_directory_after_reuse_supplies_the_type_across_extent_records() {
    let old = 5 << 48 | 3;
    let new = 6 << 48 | 3;
    let mut volume = Script::default();
    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    volume.records(
        400,
        &[
            record(3, 0, old, USN_REASON_FILE_DELETE, false),
            record(4, 80, new, USN_REASON_DATA_OVERWRITE, false),
            record(2, 160, new, USN_REASON_FILE_CREATE, true),
            record(4, 240, new, USN_REASON_DATA_OVERWRITE, false),
        ],
    );
    let slots = read_script(&mut volume);
    assert_eq!(slots[0].last_directory, Some(true));
    assert!(slots[0].directory && slots[0].reused && !slots[0].ambiguous);
}

#[test]
fn reads_the_sdk_reason_for_each_version_and_never_infers_a_type_from_extents() {
    for major in [2, 3, 4] {
        for (reason, structural) in [
            (USN_REASON_FILE_CREATE, true),
            (USN_REASON_FILE_DELETE, true),
            (USN_REASON_RENAME_OLD_NAME, true),
            (USN_REASON_RENAME_NEW_NAME, true),
            (USN_REASON_HARD_LINK_CHANGE, true),
            (USN_REASON_REPARSE_POINT_CHANGE, true),
            (USN_REASON_OBJECT_ID_CHANGE, true),
            (0x4000_0000, true), // unknown
            (USN_REASON_DATA_OVERWRITE, false),
            (USN_REASON_BASIC_INFO_CHANGE, false),
            (USN_REASON_CLOSE, false),
        ] {
            let mut volume = Script::default();
            volume.query(SERIAL, &state_data(0, 0, 2, 4));
            volume.records(
                400,
                &[record(
                    major,
                    0,
                    u64::MAX,
                    reason | USN_REASON_CLOSE,
                    major != 4,
                )],
            );
            assert_eq!(
                read_script(&mut volume),
                [JournalSlot {
                    id: 0xffff_ffff_ffff,
                    first: u16::MAX,
                    last: u16::MAX,
                    directory: major != 4,
                    last_directory: (major != 4).then_some(true),
                    deleted: reason == USN_REASON_FILE_DELETE,
                    structural,
                    ..JournalSlot::default()
                }],
                "version {major}, reason {reason:#x}"
            );
        }
    }
}

#[test]
fn reuse_and_ambiguity_survive_later_records_even_when_the_endpoints_match() {
    for (sequences, reused, ambiguous) in [
        ([7, 7, 7], false, false),
        ([0, 0, 0], false, true),
        ([0, 1, 2], true, true),
        ([7, 0, 8], true, true),
        ([7, 8, 7], true, true),
        ([8, 7, 9], true, true),
        ([u16::MAX, 1, 2], true, true),
        ([7, 8, 9], true, false),
    ] {
        let mut volume = Script::default();
        volume.query(SERIAL, &state_data(0, 0, 2, 4));
        for (index, sequence) in sequences.into_iter().enumerate() {
            let usn = index as i64 * 160;
            let reference = u64::from(sequence) << 48 | 99;
            volume.records(
                (usn + 160).min(400),
                &[record(2, usn, reference, USN_REASON_FILE_DELETE, true)],
            );
        }
        assert_eq!(
            read_script(&mut volume),
            [JournalSlot {
                id: 99,
                first: sequences[0],
                last: sequences[2],
                reused,
                ambiguous,
                deleted: true,
                structural: true,
                directory: true,
                last_directory: Some(true),
            }],
            "{sequences:?}"
        );
    }
}

#[test]
fn distinguishes_cumulative_reasons_and_extents_from_contradictory_named_evidence() {
    let id = 7 << 48 | 21;
    for (reason, directory, ambiguous) in [
        (USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE, true, false),
        (USN_REASON_CLOSE, true, false),
        (USN_REASON_FILE_CREATE, true, true),
        (USN_REASON_CLOSE, false, true),
    ] {
        let mut volume = Script::default();
        volume.query(SERIAL, &state_data(0, 0, 2, 4));
        volume.records(
            160,
            &[
                record(
                    2,
                    0,
                    id,
                    USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE,
                    true,
                ),
                record(4, 80, id, USN_REASON_DATA_OVERWRITE, false),
            ],
        );
        volume.records(400, &[record(3, 160, id, reason, directory)]);
        let slots = read_script(&mut volume);
        assert_eq!(slots[0].ambiguous, ambiguous);
        assert_eq!(slots[0].last_directory, Some(directory));
        assert!(slots[0].directory && slots[0].deleted && slots[0].structural);
        assert!(!slots[0].reused);
    }
}

fn reuse() -> Script<'static> {
    let mut volume = Script::default();
    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    volume.records(
        160,
        &[
            record(2, 0, 7 << 48 | 99, USN_REASON_FILE_DELETE, true),
            record(3, 80, 8 << 48 | 99, USN_REASON_FILE_CREATE, true),
        ],
    );
    volume
}

#[test]
fn rejects_oversized_or_cancelled_intervals_before_io_and_honors_cancellation_during_reads() {
    let mut volume = Script::default();
    let err =
        collect_slots(&mut volume, cursor(0), cursor(MAX_INTERVAL + 1), &RUNNING).unwrap_err();
    assert!(err.to_string().contains("256 MiB"));
    let cancel = AtomicBool::new(true);
    let err = collect_slots(&mut volume, cursor(0), cursor(0), &cancel).unwrap_err();
    assert!(err.to_string().contains("cancelled"));

    cancel.store(false, Ordering::Relaxed);
    let mut volume = reuse();
    volume.cancel_on_read = Some(&cancel);
    let err = collect_slots(&mut volume, cursor(0), cursor(400), &cancel).unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    assert!(!err.is::<Churn>());
    assert!(volume.responses.is_empty());
}

#[test]
fn reuse_never_masks_later_malformed_data_or_a_bad_final_query() {
    for legacy in [false, true] {
        let read_error = |mut volume: Script| {
            let err = if legacy {
                collect(&mut volume, cursor(0), cursor(400), &RUNNING).unwrap_err()
            } else {
                collect_slots(&mut volume, cursor(0), cursor(400), &RUNNING).unwrap_err()
            };
            assert!(volume.responses.is_empty());
            err
        };
        let mut invalid = extents(160);
        invalid[60] = 2;
        let mut high_id = named(3, 160, 7, 1, "a");
        high_id[23] = 1;
        for (records, expected) in [
            (vec![invalid], InvalidJournal::Extents),
            (vec![high_id], InvalidJournal::FileId),
            (vec![vec![0; 7]], InvalidJournal::Length),
            (vec![extents(400), extents(320)], InvalidJournal::Order),
        ] {
            let mut volume = reuse();
            volume.records(480, &records);
            assert_eq!(
                read_error(volume).downcast_ref::<InvalidJournal>(),
                Some(&expected)
            );
        }
        let mut replaced = reuse();
        replaced.page(400, 160, 9);
        replaced.query(SERIAL + 1, &state_data(0, 0, 2, 4));
        assert_eq!(
            read_error(replaced).downcast_ref::<InvalidJournal>(),
            Some(&InvalidJournal::Replaced)
        );

        let mut regressed = reuse();
        regressed.page(600, 160, 9);
        regressed.query(SERIAL, &state_data(0, 0, 2, 4));
        assert_eq!(
            read_error(regressed).downcast_ref::<InvalidJournal>(),
            Some(&InvalidJournal::Regressed)
        );

        let mut trimmed = reuse();
        trimmed.page(400, 160, 9);
        trimmed.query(SERIAL, &state_data(8, 0, 2, 4));
        assert_eq!(
            read_error(trimmed).downcast_ref::<Churn>(),
            Some(&Churn::Trimmed)
        );
    }
}
