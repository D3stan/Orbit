use std::collections::{HashSet, VecDeque};

use super::*;

mod slots;

const SERIAL: u64 = 0xabcd_1234_5678_90ef;
const JOURNAL_ID: u64 = 0xfedc_ba98_7654_3210;
static RUNNING: AtomicBool = AtomicBool::new(false);

fn cursor(next_usn: i64) -> Cursor {
    Cursor {
        journal_id: JOURNAL_ID,
        next_usn,
        serial: SERIAL,
    }
}

fn state_data(first: i64, lowest: i64, min: u16, max: u16) -> [u8; 80] {
    let mut data = [0; 80];
    data[..8].copy_from_slice(&JOURNAL_ID.to_le_bytes());
    data[8..16].copy_from_slice(&first.to_le_bytes());
    data[16..24].copy_from_slice(&500_i64.to_le_bytes());
    data[24..32].copy_from_slice(&lowest.to_le_bytes());
    data[56..58].copy_from_slice(&min.to_le_bytes());
    data[58..60].copy_from_slice(&max.to_le_bytes());
    data
}

fn state() -> State {
    State::parse(&state_data(0, 0, 2, 4), SERIAL).unwrap()
}

#[test]
fn checks_identity_order_and_interval_size_without_overflow() {
    let end = cursor(i64::MAX);
    let start = cursor(i64::MAX - 256 * 1024 * 1024);
    check_interval(start, end).unwrap();
    check_interval(end, end).unwrap();
    for bad in [
        Cursor { serial: 1, ..start },
        Cursor {
            journal_id: 1,
            ..start
        },
        cursor(-1),
        cursor(i64::MIN),
        cursor(start.next_usn - 1),
    ] {
        assert!(check_interval(bad, end).is_err(), "{bad:?}");
    }
    assert!(check_interval(end, start).is_err());
}

#[test]
fn accepts_legacy_and_versioned_states_and_checks_retention() {
    let data = state_data(0, 0, 2, 4);
    for length in [56, 60, 64, 80] {
        let state = State::parse(&data[..length], SERIAL).unwrap();
        assert_eq!(state.current, cursor(500));
        assert_eq!(state.versions, (length > 56).then_some((2, 4)));
    }

    for (first, lowest) in [(100, 50), (50, 100)] {
        let state = State::parse(&state_data(first, lowest, 2, 4), SERIAL).unwrap();
        state.validate(cursor(100), cursor(500)).unwrap();
        state.validate(cursor(500), cursor(500)).unwrap();
        assert_eq!(
            state
                .validate(cursor(99), cursor(500))
                .unwrap_err()
                .downcast_ref::<Churn>(),
            Some(&Churn::Trimmed)
        );
        assert!(
            !state
                .validate(cursor(99), cursor(501))
                .unwrap_err()
                .is::<Churn>()
        );
        assert!(state.validate(cursor(0), cursor(0)).is_err());
        assert!(state.validate(cursor(100), cursor(501)).is_err());
        for wrong in [
            Cursor {
                serial: 1,
                ..cursor(100)
            },
            Cursor {
                journal_id: 1,
                ..cursor(100)
            },
        ] {
            assert!(!state.validate(wrong, wrong).unwrap_err().is::<Churn>());
        }
    }
}

#[test]
fn rejects_incomplete_invalid_and_unsupported_states() {
    let data = state_data(0, 0, 2, 4);
    for length in [0, 55, 57, 58, 59] {
        assert!(State::parse(&data[..length], SERIAL).is_err());
    }
    for (first, lowest) in [(-1, 0), (0, -1), (501, 0), (0, 501)] {
        assert!(State::parse(&state_data(first, lowest, 2, 4), SERIAL).is_err());
    }
    for (min, max) in [(1, 3), (3, 2), (2, 5), (4, 4)] {
        assert!(State::parse(&state_data(0, 0, min, max), SERIAL).is_err());
    }
}

fn page(next: i64, records: &[Vec<u8>]) -> Vec<u8> {
    let mut data = next.to_le_bytes().to_vec();
    for record in records {
        data.extend(record);
    }
    data
}

fn named(version: u16, usn: i64, reference: u64, reason: u32, name: &str) -> Vec<u8> {
    let header = if version == 2 { 60 } else { 76 };
    let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let len = (header + name.len()).next_multiple_of(8);
    let mut record = vec![0; len];
    record[..4].copy_from_slice(&(len as u32).to_le_bytes());
    record[4..6].copy_from_slice(&version.to_le_bytes());
    record[8..16].copy_from_slice(&reference.to_le_bytes());
    record[header - 36..header - 28].copy_from_slice(&usn.to_le_bytes());
    record[header - 20..header - 16].copy_from_slice(&reason.to_le_bytes());
    record[header - 4..header - 2].copy_from_slice(&(name.len() as u16).to_le_bytes());
    record[header - 2..header].copy_from_slice(&(header as u16).to_le_bytes());
    record[header..header + name.len()].copy_from_slice(&name);
    record
}

fn extents(usn: i64) -> Vec<u8> {
    let mut record = vec![0; 80];
    record[..4].copy_from_slice(&80_u32.to_le_bytes());
    record[4] = 4;
    record[8..16].copy_from_slice(&0xffff_1000_0000_0001_u64.to_le_bytes());
    record[40..48].copy_from_slice(&usn.to_le_bytes());
    record[48] = 1;
    record[60] = 1;
    record[62] = 16;
    record[72..].copy_from_slice(&4096_i64.to_le_bytes());
    record
}

#[test]
fn collects_distinct_slots_across_pages_and_excludes_the_endpoint() {
    let start = 1 << 36;
    let end = start + 640;
    let renamed = 0xabcd_8000_1234_5678;
    let first = page(
        start + 256,
        &[
            named(2, start, u64::MAX, 0x200, "gone.txt"),
            named(3, start + 128, renamed, 0x1000, "old.txt"),
        ],
    );
    let mut ids = HashMap::new();
    let next = state()
        .parse_page(&first, start, end, &mut ids, &RUNNING)
        .unwrap();
    assert_eq!(next, start + 256);
    assert_eq!(
        ids.keys().copied().collect::<HashSet<_>>(),
        HashSet::from([0xffff_ffff_ffff, 0x8000_1234_5678])
    );

    let last = page(
        end + 128,
        &[
            named(3, next, renamed, 0x2000, "新🚀.txt"),
            named(2, next + 128, 0x0001_8000_1234_5678, 0x200, "reused"),
            extents(next + 256),
            named(2, end, 99, 0x200, "later"),
        ],
    );
    assert_eq!(
        state()
            .parse_page(&last, next, end, &mut ids, &RUNNING)
            .unwrap(),
        end + 128
    );
    assert_eq!(
        ids.keys().copied().collect::<HashSet<_>>(),
        HashSet::from([0xffff_ffff_ffff, 0x8000_1234_5678, 0x1000_0000_0001])
    );
    ids.clear();
    state()
        .parse_page(&last, next, next + 128, &mut ids, &RUNNING)
        .unwrap();
    assert_eq!(ids.keys().copied().collect::<Vec<_>>(), [0x8000_1234_5678]);
    ids.clear();
    assert!(
        state()
            .parse_page(&first, start, end, &mut ids, &AtomicBool::new(true))
            .is_err()
    );
    assert!(ids.is_empty());
}

fn reject(page: Vec<u8>) {
    assert!(
        state()
            .parse_page(&page, 100, 500, &mut HashMap::new(), &RUNNING)
            .is_err(),
        "Accepted {page:?}"
    );
}

#[test]
fn rejects_truncated_stalled_or_unordered_pages() {
    let record = |usn| named(2, usn, 7, 0x200, "ab");
    reject(vec![0; 7]);
    reject(page(100, &[]));
    reject(page(200, &[]));
    reject(page(100, &[record(100)]));
    reject(page(99, &[record(100)]));
    reject(page(500, &[record(100), vec![0; 7]]));
    reject(page(500, &[record(99)]));
    reject(page(500, &[record(500)]));
    reject(page(500, &[record(100), record(100)]));
    reject(page(500, &[record(200), record(100)]));
    // A late write must not hide an out-of-order change inside the interval.
    reject(page(700, &[record(100), record(500), record(300)]));
    for length in [-8_i32, 0, 56, 62, 72, i32::MAX] {
        let mut bad = named(2, 100, 7, 0x200, "a");
        bad[..4].copy_from_slice(&length.to_le_bytes());
        reject(page(500, &[bad]));
    }
}

#[test]
fn rejects_unknown_versions_and_unmappable_file_ids() {
    for major in [1, 5] {
        reject(page(500, &[named(major, 100, 7, 0x200, "ab")]));
    }
    for mut record in [named(3, 100, 7, 0x200, "ab"), extents(100)] {
        record[23] = 1;
        reject(page(500, &[record]));
    }
    let data = state_data(0, 0, 2, 3);
    for length in [56, 80] {
        let state = State::parse(&data[..length], SERIAL).unwrap();
        assert!(
            state
                .parse_page(
                    &page(500, &[extents(100)]),
                    100,
                    500,
                    &mut HashMap::new(),
                    &RUNNING
                )
                .is_err()
        );
    }
}

#[test]
fn rejects_invalid_utf16_bounds_and_extent_arrays() {
    for (major, header) in [(2, 60), (3, 76)] {
        for (offset, bytes) in [
            (header - 2, 4_u16),
            (header + 1, 2),
            (header, 3),
            (header, 6),
            (header + 6, 0),
        ] {
            let mut bad = named(major, 100, 7, 0x200, "ab");
            bad[header - 4..header - 2].copy_from_slice(&bytes.to_le_bytes());
            bad[header - 2..header].copy_from_slice(&(offset as u16).to_le_bytes());
            reject(page(500, &[bad]));
        }
    }
    for (count, size) in [(1_u16, 0_u16), (1, 15), (2, 16), (u16::MAX, u16::MAX)] {
        let mut bad = extents(100);
        bad[60..62].copy_from_slice(&count.to_le_bytes());
        bad[62..64].copy_from_slice(&size.to_le_bytes());
        reject(page(500, &[bad]));
    }
}

#[test]
fn stops_before_collecting_the_100001st_distinct_slot() {
    let mut ids: HashMap<_, _> = (0..99_999)
        .map(|id| (id, parse::Evidence::new(id, 0)))
        .collect();
    let full = page(
        300,
        &[named(2, 100, 99_999, 1, "a"), named(2, 200, 7, 1, "b")],
    );
    state()
        .parse_page(&full, 100, 500, &mut ids, &RUNNING)
        .unwrap();
    assert_eq!(ids.len(), 100_000);
    let overflow = page(500, &[named(3, 300, 100_000, 1, "c")]);
    assert_eq!(
        state()
            .parse_page(&overflow, 300, 500, &mut ids, &RUNNING)
            .unwrap_err()
            .downcast_ref::<Churn>(),
        Some(&Churn::TooManyChanges)
    );
    assert_eq!(ids.len(), 100_000);
    assert!(!ids.contains_key(&100_000));
}

#[test]
fn reused_directory_slots_across_pages_require_rebuilding() {
    for (before_dir, after_dir) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut old = named(2, 100, (7 << 48) | 99, 0x200, "deleted");
        let mut new = named(3, 300, (8 << 48) | 99, 0x100, "new");
        if before_dir {
            old[52] = 0x10;
        }
        if after_dir {
            new[68] = 0x10;
        }
        let mut volume = Script::default();
        let data = state_data(0, 0, 2, 4);
        volume.query(SERIAL, &data);
        volume.records(300, &[old]);
        volume.records(500, &[new]);
        volume.query(SERIAL, &data);
        let result = collect(&mut volume, cursor(100), cursor(500), &RUNNING);
        if before_dir || after_dir {
            assert_eq!(
                result.unwrap_err().downcast_ref::<Churn>(),
                Some(&Churn::DirectoryReused)
            );
        } else {
            assert_eq!(result.unwrap(), [99]);
        }
        assert!(volume.responses.is_empty());
    }
}

#[test]
fn rejects_bad_drives_and_checks_preconditions_before_open() {
    for drive in ["", "1:", "C", "C:/", "X:\\folder", r"\\.\C:", "é:", "C:\0"] {
        assert!(
            capture(drive)
                .unwrap_err()
                .to_string()
                .contains("drive letter")
        );
    }
    let cancelled = AtomicBool::new(true);
    let err = changed("", cursor(0), cursor(0), &cancelled).unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    let err = changed("", cursor(0), cursor(MAX_INTERVAL + 1), &RUNNING).unwrap_err();
    assert!(err.to_string().contains("256 MiB"));
}

#[derive(Default)]
struct Script<'a> {
    responses: VecDeque<(u32, Vec<u8>)>,
    reads: Vec<Vec<u8>>,
    cancel_on_read: Option<&'a AtomicBool>,
}

impl Script<'_> {
    fn query(&mut self, serial: u64, journal: &[u8]) {
        let mut volume = vec![0; 96];
        volume[..8].copy_from_slice(&serial.to_le_bytes());
        self.responses
            .push_back((FSCTL_GET_NTFS_VOLUME_DATA, volume));
        self.responses
            .push_back((FSCTL_QUERY_USN_JOURNAL, journal.to_vec()));
    }

    fn page(&mut self, next: i64, usn: i64, slot: u64) {
        self.records(next, &[named(2, usn, slot, 1, "file")]);
    }

    fn records(&mut self, next: i64, records: &[Vec<u8>]) {
        self.responses
            .push_back((FSCTL_READ_USN_JOURNAL, page(next, records)));
    }
}

impl Device for Script<'_> {
    fn control<'a>(&mut self, code: u32, input: &[u8], output: &'a mut [u8]) -> Result<&'a [u8]> {
        let (expected, response) = self
            .responses
            .pop_front()
            .expect("unexpected journal request");
        assert_eq!(code, expected);
        if code == FSCTL_READ_USN_JOURNAL {
            assert!(
                input
                    .as_ptr()
                    .cast::<READ_USN_JOURNAL_DATA_V1>()
                    .is_aligned()
            );
            assert!(output.as_ptr().cast::<i64>().is_aligned());
            assert_eq!(output.len(), 256 * 1024);
            self.reads.push(input.to_vec());
            if let Some(cancel) = self.cancel_on_read {
                cancel.store(true, Ordering::Relaxed);
            }
        } else {
            assert!(input.is_empty());
        }
        if response.is_empty() {
            anyhow::bail!("Simulated journal I/O failure");
        }
        output[..response.len()].copy_from_slice(&response);
        Ok(&output[..response.len()])
    }
}

#[test]
fn sends_nonblocking_legacy_and_versioned_reads_and_follows_continuation() {
    let state = state_data(0, 0, 2, 4);
    let mut after = state;
    after[16..24].copy_from_slice(&600_i64.to_le_bytes());
    for len in [56, 60, 64, 80] {
        let mut volume = Script::default();
        volume.query(SERIAL, &state[..len]);
        volume.page(256, 100, 42);
        volume.page(600, 256, 7);
        volume.query(SERIAL, &after[..len]);
        let ids = collect(&mut volume, cursor(100), cursor(500), &RUNNING).unwrap();
        assert_eq!(ids, [7, 42]);
        assert!(volume.responses.is_empty());
        assert_eq!(volume.reads.len(), 2);
        for (request, start) in volume.reads.iter().zip([100_i64, 256]) {
            assert_eq!(request.len(), if len == 56 { 40 } else { 48 });
            assert_eq!(&request[..8], &start.to_le_bytes());
            assert_eq!(&request[8..12], &[0xff; 4]);
            assert_eq!(&request[12..32], &[0; 20]);
            assert_eq!(&request[32..40], &JOURNAL_ID.to_le_bytes());
            if len > 56 {
                assert_eq!(&request[40..], &[2, 0, 4, 0, 0, 0, 0, 0]);
            }
        }
    }
}

#[test]
fn handles_range_tracking_with_a_v3_close_after_v4_extents() {
    let mut state = state_data(0, 0, 3, 4);
    state[60] = 1; // FLAG_USN_TRACK_MODIFIED_RANGES_ENABLE
    let mut volume = Script::default();
    volume.query(SERIAL, &state);
    let close = named(3, 208, 0xffff_1000_0000_0001, 0x8000_0001, "file");
    let later = named(3, 296, 99, 1, "other");
    volume.responses.push_back((
        FSCTL_READ_USN_JOURNAL,
        page(384, &[extents(128), close, later]),
    ));
    volume.query(SERIAL, &state);
    let ids = collect(&mut volume, cursor(128), cursor(296), &RUNNING).unwrap();
    assert_eq!(ids, [0x1000_0000_0001]);
    assert_eq!(&volume.reads[0][40..44], &[3, 0, 4, 0]);
    assert!(volume.responses.is_empty());
}

#[test]
fn follows_advancing_continuation_across_variable_length_page_padding() {
    let boundary = 1_i64 << 36;
    let end = boundary + 72;
    let mut data = state_data(0, 0, 2, 4);
    data[16..24].copy_from_slice(&end.to_le_bytes());
    let mut volume = Script::default();
    volume.query(SERIAL, &data);
    volume
        .responses
        .push_back((FSCTL_READ_USN_JOURNAL, page(boundary, &[])));
    volume.page(end, boundary, 42);
    volume.query(SERIAL, &data);
    let ids = collect(&mut volume, cursor(boundary - 64), cursor(end), &RUNNING).unwrap();
    assert_eq!(ids, [42]);
    assert_eq!(&volume.reads[1][..8], &boundary.to_le_bytes());
    assert!(volume.responses.is_empty());

    // No progress, an unaligned cursor, stopping mid-page or an entirely
    // missing page cannot be accounted for by page-end padding.
    for (start, next) in [(0, 0), (7, 0), (48, 8), (4096, 0)] {
        assert!(
            state()
                .parse_page(
                    &page(boundary - next, &[]),
                    boundary - start,
                    end,
                    &mut HashMap::new(),
                    &RUNNING,
                )
                .is_err()
        );
    }
}

#[test]
fn rejects_a_continuation_or_previous_query_beyond_the_final_journal_end() {
    for (initial, continuation) in [(500_i64, 600), (600, 500)] {
        let mut data = state_data(0, 0, 2, 4);
        data[16..24].copy_from_slice(&initial.to_le_bytes());
        let mut volume = Script::default();
        volume.query(SERIAL, &data);
        volume.page(continuation, 100, 42);
        volume.query(SERIAL, &state_data(0, 0, 2, 4));
        assert!(collect(&mut volume, cursor(100), cursor(500), &RUNNING).is_err());
        assert!(volume.responses.is_empty());
    }
}

#[test]
fn even_empty_intervals_require_a_retained_checkpoint_on_the_same_volume() {
    let mut volume = Script::default();
    let state = state_data(100, 0, 2, 4);
    volume.query(SERIAL, &state);
    volume.query(SERIAL, &state);
    volume.query(1, &state);
    let read = |v: &mut Script, usn| collect(v, cursor(usn), cursor(usn), &RUNNING);
    assert!(read(&mut volume, 100).unwrap().is_empty());
    assert!(read(&mut volume, 99).is_err());
    assert!(read(&mut volume, 100).is_err());
    assert!(volume.reads.is_empty());
    assert!(volume.responses.is_empty());
}

#[test]
fn discards_changes_if_trim_reset_or_replacement_occurs_during_a_read() {
    let initial = state_data(0, 0, 2, 4);
    let mut reset = initial;
    reset[0] ^= 1;
    for (serial, after) in [
        (SERIAL, state_data(100, 0, 2, 4)),
        (SERIAL, reset),
        (1, initial),
    ] {
        let mut volume = Script::default();
        volume.query(SERIAL, &initial);
        volume.page(500, 100, 42);
        volume.query(serial, &after);
        assert!(collect(&mut volume, cursor(0), cursor(500), &RUNNING).is_err());
        assert!(volume.responses.is_empty());
    }
}

#[test]
fn detects_truncated_volume_and_cancellation_during_io() {
    let cancel = AtomicBool::new(false);
    let mut volume = Script {
        cancel_on_read: Some(&cancel),
        ..Script::default()
    };
    volume
        .responses
        .push_back((FSCTL_GET_NTFS_VOLUME_DATA, vec![0; 95]));
    assert!(query(&mut volume, &cancel).is_err());
    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    volume.page(256, 100, 42);
    let err = collect(&mut volume, cursor(100), cursor(500), &cancel).unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    assert!(volume.responses.is_empty());
}

#[test]
fn failed_journal_query_aborts_capture_and_discards_completed_reads() {
    let mut volume = Script::default();
    volume.query(SERIAL, &[]);
    assert!(query(&mut volume, &RUNNING).is_err());
    assert!(volume.responses.is_empty());
    assert!(volume.reads.is_empty());

    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    volume.page(500, 100, 42);
    volume.query(SERIAL, &[]);
    let err = collect(&mut volume, cursor(100), cursor(500), &RUNNING).unwrap_err();
    assert_eq!(err.to_string(), "Simulated journal I/O failure");
    assert_eq!(volume.reads.len(), 1);
    assert!(volume.responses.is_empty());
}

#[test]
fn propagates_device_errors_after_partial_progress() {
    let mut volume = Script::default();
    volume.query(SERIAL, &state_data(0, 0, 2, 4));
    volume.page(256, 100, 42);
    volume
        .responses
        .push_back((FSCTL_READ_USN_JOURNAL, Vec::new()));
    let err = collect(&mut volume, cursor(100), cursor(500), &RUNNING).unwrap_err();
    assert_eq!(err.to_string(), "Simulated journal I/O failure");
    assert_eq!(volume.reads.len(), 2);
}
