//! Synthetic NTFS records and volume layout for offline parser checks.
//! No native handles, user files, elevation or volume access are needed.

use std::collections::BTreeMap;
use std::sync::Arc;

use orbit_core::NtfsEntry;

use super::*;

const MODIFIED: i64 = 1_690_000_000;
const SEQUENCE: u16 = 0x8001;
const FILETIME: i64 = (MODIFIED + 11_644_473_600) * 10_000_000;

fn put<const N: usize>(dst: &mut [u8], pos: usize, value: [u8; N]) {
    dst[pos..pos + N].copy_from_slice(&value);
}

fn reference(id: i64) -> [u8; 8] {
    (id as u64 | (u64::from(SEQUENCE) << 48)).to_le_bytes()
}

fn list_item(kind: u32, id: i64, vcn: i64) -> [u8; 32] {
    let mut item = [0; 32];
    put(&mut item, 0, kind.to_le_bytes());
    item[4] = 32;
    put(&mut item, 8, vcn.to_le_bytes());
    put(&mut item, 16, reference(id));
    item
}

fn info(flags: u32) -> Vec<u8> {
    let mut v = [0; 72];
    put(&mut v, 8, FILETIME.to_le_bytes());
    put(&mut v, 32, flags.to_le_bytes());
    resident(STANDARD_INFO, &v)
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn link(text: &str, namespace: u8, parent: i64) -> Vec<u8> {
    link_with_sequence(text, namespace, parent, SEQUENCE)
}

fn link_with_sequence(text: &str, namespace: u8, parent: i64, sequence: u16) -> Vec<u8> {
    let mut value = vec![0; 66];
    put(&mut value, 0, reference(parent));
    put(&mut value, 6, sequence.to_le_bytes());
    value[64] = text.encode_utf16().count() as u8;
    value[65] = namespace;
    value.extend(utf16(text));
    resident(FILE_NAME, &value)
}

fn name(text: &str) -> Vec<u8> {
    link(text, 1, 5)
}

fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
    named(kind, value, "")
}

fn named(kind: u32, value: &[u8], stream: &str) -> Vec<u8> {
    let stream = utf16(stream);
    let start = (24 + stream.len()).next_multiple_of(8);
    let len = (start + value.len()).next_multiple_of(8);
    let mut a = vec![0; len];
    put(&mut a, 0, kind.to_le_bytes());
    put(&mut a, 4, (len as u32).to_le_bytes());
    a[9] = (stream.len() / 2) as u8;
    a[10] = 24;
    a[24..24 + stream.len()].copy_from_slice(&stream);
    put(&mut a, 16, (value.len() as u32).to_le_bytes());
    put(&mut a, 20, (start as u16).to_le_bytes());
    a[start..start + value.len()].copy_from_slice(value);
    a
}

fn extent(kind: u32, length: i64, capacity: i64, first: i64, last: i64, pairs: &[u8]) -> Vec<u8> {
    let len = (65 + pairs.len()).next_multiple_of(8);
    let mut a = vec![0; len];
    put(&mut a, 0, kind.to_le_bytes());
    put(&mut a, 4, (len as u32).to_le_bytes());
    a[8] = 1;
    put(&mut a, 16, first.to_le_bytes());
    put(&mut a, 24, last.to_le_bytes());
    a[32] = 64;
    put(&mut a, 40, capacity.to_le_bytes());
    put(&mut a, 48, length.to_le_bytes());
    put(&mut a, 56, length.to_le_bytes());
    a[64..64 + pairs.len()].copy_from_slice(pairs);
    a
}

fn special_data(len: i64, capacity: i64, last: i64, flags: u16, physical: i64) -> Vec<u8> {
    let mut a = extent(DATA, len, capacity, 0, last, &[0; 8]);
    put(&mut a, 12, flags.to_le_bytes());
    a[32] = 72;
    put(&mut a, 64, physical.to_le_bytes());
    a
}

/// The FSCTL view of a record can differ from the raw disk image.
struct Disk {
    sector: usize,
    cluster: usize,
    size: usize,
    stride: usize,
    count: i64,
    clusters: i64,
    records: BTreeMap<i64, Vec<u8>>,
    bytes: Vec<u8>,
    requests: Vec<i64>,
    short_read: bool,
    short_control: bool,
    fail_request: Option<i64>,
    use_record_sequence: bool,
    cancel_after_request: Option<(usize, Arc<AtomicBool>)>,
}

impl Disk {
    fn new(sector: usize, size: usize, stride: usize) -> Self {
        Self {
            sector,
            cluster: sector,
            size,
            stride,
            count: 25,
            clusters: 128,
            records: BTreeMap::new(),
            bytes: vec![0; 128 * sector],
            requests: Vec::new(),
            short_read: false,
            short_control: false,
            fail_request: None,
            use_record_sequence: false,
            cancel_after_request: None,
        }
    }

    fn set(&mut self, id: i64, flags: u8, attrs: impl IntoIterator<Item = Vec<u8>>) {
        let mut rec = vec![0; self.size];
        rec[..4].copy_from_slice(b"FILE");
        let words = self.size / self.stride + 1;
        rec[4] = 48;
        put(&mut rec, 6, (words as u16).to_le_bytes());
        put(&mut rec, 16, SEQUENCE.to_le_bytes());
        rec[18] = 1;
        let mut pos = (48 + words * 2).next_multiple_of(8);
        put(&mut rec, 20, (pos as u16).to_le_bytes());
        rec[22] = flags;
        put(&mut rec, 28, (self.size as u32).to_le_bytes());
        put(&mut rec, 44, (id as u32).to_le_bytes());
        for attr in attrs {
            rec[pos..pos + attr.len()].copy_from_slice(&attr);
            pos += attr.len();
        }
        put(&mut rec, pos, u32::MAX.to_le_bytes());
        put(&mut rec, 24, (pos as u32 + 8).to_le_bytes());
        put(&mut rec, 48, 0xbeef_u16.to_le_bytes());
        for n in 1..words {
            let end = n * self.stride;
            rec.copy_within(end - 2..end, 48 + 2 * n);
            put(&mut rec, end - 2, 0xbeef_u16.to_le_bytes());
        }
        self.records.insert(id, rec);
    }

    fn edit(&mut self, id: i64) -> &mut [u8] {
        self.records.get_mut(&id).unwrap()
    }

    fn read(&mut self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        Volume::new(self, &AtomicBool::new(false))?.read(&mut |entry| {
            entries.push(entry);
            Ok(())
        })?;
        Ok(entries)
    }

    fn many(&mut self, ids: &[i64]) -> Result<Vec<Entry>> {
        Volume::new(self, &AtomicBool::new(false))?.read_many(ids)
    }

    fn read_ntfs(&mut self) -> Result<Vec<NtfsEntry>> {
        let mut entries = Vec::new();
        Volume::new(self, &AtomicBool::new(false))?.read_ntfs(&mut |item| {
            entries.push(item);
            Ok(())
        })?;
        Ok(entries)
    }

    fn many_ntfs(&mut self, ids: &[i64]) -> Result<Vec<NtfsEntry>> {
        Volume::new(self, &AtomicBool::new(false))?.read_many_ntfs(ids)
    }
}

impl Device for Disk {
    fn control(&mut self, code: u32, input: &[u8], output: &mut [u8]) -> Result<usize> {
        if code == 0x90064 {
            assert!(input.is_empty());
            put(output, 16, self.clusters.to_le_bytes());
            put(output, 40, (self.sector as u32).to_le_bytes());
            put(output, 44, (self.cluster as u32).to_le_bytes());
            put(output, 48, (self.size as u32).to_le_bytes());
            put(output, 56, (self.count * self.size as i64).to_le_bytes());
            put(output, 64, 40_i64.to_le_bytes());
            return Ok(96);
        }
        assert_eq!(code, 0x90068);
        let request = i64::from_le_bytes(input.try_into().unwrap());
        self.requests.push(request);
        if self.fail_request == Some(request) {
            return Err(std::io::Error::other("mock NTFS lookup failure")).context("control");
        }
        if let Some((count, cancel)) = &self.cancel_after_request
            && self.requests.len() == *count
        {
            cancel.store(true, Ordering::Relaxed);
        }
        let (&id, rec) = self
            .records
            .range(..=request)
            .rev()
            .find(|&(&id, rec)| id == request || rec[22] != 0)
            .context("Missing mock record")?;
        put(output, 0, reference(id));
        if self.use_record_sequence {
            output[6..8].copy_from_slice(&rec[16..18]);
        }
        put(output, 8, (self.size as u32).to_le_bytes());
        output[12..12 + self.size].copy_from_slice(rec);
        Ok(if self.short_control {
            11
        } else {
            12 + self.size
        })
    }

    fn read_at(&mut self, position: i64, dst: &mut [u8]) -> Result<usize> {
        let pos = usize::try_from(position)?;
        assert!(pos.is_multiple_of(self.sector));
        assert!(dst.len().is_multiple_of(self.sector));
        assert_eq!(dst.as_ptr().align_offset(self.sector), 0);
        if self.short_read {
            return Ok(23);
        }
        // Deliberately return short, whole-sector reads to force retries.
        let len = dst.len().min(self.sector * 2);
        dst[..len].copy_from_slice(&self.bytes[pos..pos + len]);
        Ok(len)
    }
}

fn fragmented(sector: usize, size: usize, stride: usize) -> Disk {
    let mut disk = Disk::new(sector, size, stride);
    let length = size * 25;
    let clusters = length.div_ceil(sector);
    let list = list_item(DATA, 15, 5);
    put(&mut disk.bytes, 6 * sector, list);
    disk.set(
        0,
        1,
        [
            name("$MFT"),
            extent(
                ATTRIBUTE_LIST,
                list.len() as i64,
                sector as i64,
                0,
                0,
                &[0x11, 1, 6],
            ),
            extent(
                DATA,
                length as i64,
                (clusters * sector) as i64,
                0,
                4,
                &[0x11, 3, 40, 0x11, 2, 226],
            ),
        ],
    );
    disk.set(
        15,
        1,
        [extent(
            DATA,
            0,
            0,
            5,
            clusters as i64 - 1,
            &[0x11, (clusters - 5) as u8, 70],
        )],
    );
    put(disk.edit(15), 32, reference(0));
    disk.set(5, 3, [name(".")]);
    disk.set(
        8,
        1,
        [
            name("$BadClus"),
            named(DATA, &[0; 13], "BAD"),
            resident(DATA, &[]),
        ],
    );
    disk.set(11, 3, [name("$Extend")]);
    disk.set(12, 1, []);
    let unicode = "a".repeat(187) + "東京💫";
    disk.set(
        17,
        1,
        [
            info(0x400),
            link("DOS~1", 2, 5),
            name(&unicode),
            resident(DATA, &[1, 2, 3]),
        ],
    );
    disk.set(
        18,
        3,
        [
            name("link"),
            resident(REPARSE_POINT, &[1]),
            resident(DATA, &[9]),
        ],
    );
    disk.set(
        19,
        1,
        [name("compressed"), special_data(9000, 16384, 3, 1, 4096)],
    );
    let list = [list_item(FILE_NAME, 21, 0), list_item(DATA, 21, 0)].concat();
    disk.set(20, 1, [info(0), resident(ATTRIBUTE_LIST, &list)]);
    disk.set(21, 1, [name("external"), resident(DATA, &[1, 2])]);
    put(disk.edit(21), 32, reference(20));
    disk.set(
        22,
        1,
        [name("sparse"), special_data(1 << 40, 1 << 40, 0, 0x8000, 0)],
    );
    disk.set(23, 0, [name("deleted")]);
    disk.set(24, 1, [name("tail"), extent(DATA, 4097, 8192, 0, 1, &[])]);

    // Split the stream across three runs, including a negative relative LCN
    // and a continuation whose first LCN is absolute. Corrupt only the raw view.
    let mut stream = vec![0; clusters * sector];
    for id in 0..25 {
        if !disk.records.contains_key(&id) {
            disk.set(id, 0, []);
        }
        let pos = id as usize * size;
        stream[pos..pos + size].copy_from_slice(&disk.records[&id]);
    }
    stream[18 * size + stride - 1] ^= 1;
    stream[19 * size] = 0;
    for (first, end, physical) in [(0, 3, 40), (3, 5, 10), (5, clusters, 70)] {
        let bytes = &stream[first * sector..end * sector];
        let pos = physical * sector;
        disk.bytes[pos..pos + bytes.len()].copy_from_slice(bytes);
    }
    disk
}

#[test]
fn fragmented_mft_and_bulk_lookups_agree() -> Result<()> {
    for (sector, size, stride) in [
        (512, 1024, 512),
        (4096, 1024, 512),
        (4096, 4096, 512),
        (4096, 4096, 4096),
    ] {
        let mut disk = fragmented(sector, size, stride);
        let entries = disk.read()?;
        assert_eq!(disk.requests, [0, 15, 18, 19, 21]);
        let ids = [0, 5, 8, 11, 12, 15, 17, 18, 19, 20, 21, 22, 23, 24];
        assert_eq!(disk.many(&ids)?, entries);
        let by_id: BTreeMap<_, _> = entries.into_iter().map(|e| (e.id, e)).collect();
        assert_eq!(by_id.len(), 10);
        assert_eq!(by_id[&0].name, "$MFT");
        assert_eq!(by_id[&0].size, 25 * size as i64);
        assert_eq!(by_id[&5].parent_id, 0);
        assert!(by_id[&5].is_directory && by_id[&11].is_directory);
        assert_eq!((by_id[&8].size, by_id[&8].allocated), (0, 0));
        assert_eq!(
            by_id[&17],
            Entry {
                id: 17,
                parent_id: 5,
                name: "a".repeat(187) + "東京💫",
                is_directory: false,
                size: 3,
                allocated: 0,
                modified_utc: MODIFIED,
                reparse: true,
            }
        );
        assert!(by_id[&18].is_directory && by_id[&18].reparse);
        assert_eq!((by_id[&18].size, by_id[&18].allocated), (0, 0));
        assert_eq!((by_id[&19].size, by_id[&19].allocated), (9000, 4096));
        assert_eq!(by_id[&20].name, "external");
        assert_eq!(by_id[&20].size, 2);
        assert_eq!((by_id[&22].size, by_id[&22].allocated), (1 << 40, 0));
        assert_eq!((by_id[&24].size, by_id[&24].allocated), (4097, 8192));
    }
    Ok(())
}

#[test]
fn scan_uses_the_same_control_record_for_mft_mapping_and_entry() -> Result<()> {
    let mut disk = fragmented(512, 1024, 512);
    // Raw reads bypass the NTFS cache. An older, intact record zero still
    // passes the USA, signature, sequence and record number checks.
    let mut older = Disk::new(512, 1024, 512);
    older.set(
        0,
        1,
        [
            name("$MFT"),
            extent(DATA, 20480, 20480, 0, 39, &[0x11, 40, 40]),
        ],
    );
    disk.bytes[40 * 512..42 * 512].copy_from_slice(&older.records[&0]);
    let entries = disk.read()?;
    assert_eq!(entries[0].id, 0);
    assert_eq!(entries[0].size, 25 * 1024);
    assert_eq!(disk.requests, [0, 15, 18, 19, 21]);
    assert_eq!(disk.many(&[0])?, [entries[0].clone()]);
    Ok(())
}

// A complete, single-run image. Parent validation should never need to look
// up a child or parent through FSCTL, even when the reference is invalid.
fn simple_disk(setup: impl FnOnce(&mut Disk)) -> Disk {
    let mut disk = Disk::new(512, 1024, 512);
    disk.set(
        0,
        1,
        [
            name("$MFT"),
            extent(DATA, 25600, 25600, 0, 49, &[0x11, 50, 40]),
        ],
    );
    disk.set(5, 3, [name(".")]);
    setup(&mut disk);
    for id in 0..disk.count {
        if !disk.records.contains_key(&id) {
            disk.set(id, 0, []);
        }
        let pos = 40 * disk.sector + id as usize * disk.size;
        disk.bytes[pos..pos + disk.size].copy_from_slice(&disk.records[&id]);
    }
    disk
}

fn simple_scan(setup: impl FnOnce(&mut Disk)) -> Result<Vec<Entry>> {
    let mut disk = simple_disk(setup);
    let result = disk.read();
    assert_eq!(disk.requests, [0]);
    result
}

#[test]
fn preallocation_survives_a_full_read_and_targeted_rereads() -> Result<()> {
    const GIB: i64 = 1 << 30;
    let attrs = |size: i64, allocated: i64| {
        let clusters = allocated / 512;
        let mut pairs = [0x14, 0, 0, 0, 0, 100];
        put(&mut pairs, 1, (clusters as u32).to_le_bytes());
        [
            name("pagefile.sys"),
            extent(DATA, size, allocated, 0, clusters - 1, &pairs),
        ]
    };
    let mut disk = simple_disk(|disk| {
        // Only the MFT is backed by bytes in this synthetic 64 GiB volume.
        disk.clusters = 64 * GIB / 512;
        disk.set(17, 1, attrs(42 * GIB, 56 * GIB));
    });
    let entries = disk.read_ntfs()?;
    let file = entries.iter().find(|e| e.entry.id == 17).unwrap();
    assert_eq!(
        (file.entry.size, file.entry.allocated),
        (42 * GIB, 56 * GIB)
    );
    assert_eq!(disk.requests, [0]);
    assert_eq!(disk.many_ntfs(&[17])?[0], *file);

    // An intact raw image can lag NTFS. A targeted lookup must take both
    // fields from the new control record even when the identity is unchanged.
    disk.set(17, 1, attrs(43 * GIB, 44 * GIB));
    let current = &disk.many_ntfs(&[17])?[0].entry;
    assert_eq!((current.size, current.allocated), (43 * GIB, 44 * GIB));
    Ok(())
}

#[test]
fn only_the_first_unnamed_extent_supplies_stream_sizes() -> Result<()> {
    let mut disk = simple_disk(|disk| {
        let list = [list_item(DATA, 18, 0), list_item(DATA, 17, 4)].concat();
        disk.set(
            17,
            1,
            [
                info(0),
                resident(ATTRIBUTE_LIST, &list),
                name("split"),
                extent(DATA, 0, 0, 4, 15, &[0x11, 12, 110]),
                named(DATA, &[1; 8], "extra"),
            ],
        );
        disk.set(18, 1, [extent(DATA, 4097, 8192, 0, 3, &[0x11, 4, 100])]);
        put(disk.edit(18), 32, reference(17));
    });
    let entries = disk.read()?;
    let file = entries.iter().find(|e| e.id == 17).unwrap();
    assert_eq!((file.size, file.allocated), (4097, 8192));
    assert_eq!(disk.many(&[17, 18])?, std::slice::from_ref(file));
    Ok(())
}

#[test]
fn a_listed_continuation_requires_a_first_extent_even_on_retry() -> Result<()> {
    let mut disk = simple_disk(|disk| {
        disk.set(
            17,
            1,
            [
                name("split"),
                resident(ATTRIBUTE_LIST, &list_item(DATA, 18, 4)),
            ],
        );
        disk.set(18, 1, [extent(DATA, 0, 0, 4, 15, &[0x11, 12, 110])]);
        put(disk.edit(18), 32, reference(17));
    });
    let error = disk.many(&[17]).unwrap_err();
    assert!(format!("{error:#}").contains("Missing listed NTFS data"));
    assert!(disk.read().is_err());

    // Leave the incomplete raw record intact but repair the NTFS reply.
    disk.set(
        17,
        1,
        [
            name("split"),
            extent(DATA, 4097, 8192, 0, 15, &[0x11, 16, 100]),
        ],
    );
    disk.requests.clear();
    let entries = disk.read()?;
    assert_eq!(disk.requests, [0, 17]);
    let file = entries.iter().find(|e| e.id == 17).unwrap();
    assert_eq!((file.size, file.allocated), (4097, 8192));
    Ok(())
}

#[test]
fn sparse_and_compressed_allocation_is_bounded_by_physical_volume_size() -> Result<()> {
    const GIB: i64 = 1 << 30;
    let mut disk = Disk::new(4096, 1024, 512);
    disk.clusters = 16 * GIB / 4096;
    disk.set(5, 3, [name(".")]);
    for flags in [1, 0x8000] {
        let data =
            |physical| special_data(42 * GIB, 42 * GIB, 42 * GIB / 4096 - 1, flags, physical);
        disk.set(17, 1, [name("file"), data(6 * GIB)]);
        let file = &disk.many(&[17])?[0];
        assert_eq!((file.size, file.allocated), (42 * GIB, 6 * GIB));
        for invalid in [i64::MIN, -4096, 4097, 17 * GIB, i64::MAX] {
            disk.set(17, 1, [name("file"), data(invalid)]);
            assert!(disk.many(&[17]).is_err(), "flags {flags:#x}: {invalid}");
        }
    }
    Ok(())
}

#[test]
fn identities_preserve_unknowns_and_exclude_the_root_self_link() -> Result<()> {
    for root_sequence in [0, SEQUENCE] {
        let mut disk = simple_disk(|disk| {
            disk.use_record_sequence = true;
            put(disk.edit(5), 16, root_sequence.to_le_bytes());
            disk.set(16, 3, [name("parent")]);
            put(disk.edit(16), 16, 0_u16.to_le_bytes());
            disk.set(17, 1, [link_with_sequence("known", 1, 16, 42)]);
            put(disk.edit(17), 16, u16::MAX.to_le_bytes());
            disk.set(18, 1, [link_with_sequence("unknown", 1, 16, 0)]);
        });
        let items = disk.read_ntfs()?;
        assert_eq!(disk.requests, [0]);
        assert_eq!(
            items
                .iter()
                .map(|i| (i.entry.id, i.entry.parent_id, i.sequence, i.parent_sequence))
                .collect::<Vec<_>>(),
            [
                (0, 5, SEQUENCE, SEQUENCE),
                (5, 0, root_sequence, 0),
                (16, 5, 0, SEQUENCE),
                (17, 16, u16::MAX, 42),
                (18, 16, SEQUENCE, 0),
            ]
        );
        assert_eq!(disk.many_ntfs(&[0, 5, 16, 17, 18])?, items);
        assert_eq!(
            disk.many_ntfs(&[18, 17])?,
            [items[4].clone(), items[3].clone()]
        );
    }
    Ok(())
}

#[test]
fn full_scan_checks_reused_directories_in_either_order() -> Result<()> {
    for child in [17, 19] {
        let scan = |sequence: u16| {
            simple_scan(|disk| {
                disk.set(18, 3, [name("parent")]);
                put(disk.edit(18), 16, sequence.to_le_bytes());
                disk.set(child, 1, [link("child", 1, 18)]);
            })
        };
        assert_eq!(scan(SEQUENCE)?.len(), 4);
        assert_eq!(scan(0)?.len(), 4); // Unknown directory sequence.
        let err = scan(SEQUENCE + 1).unwrap_err();
        assert!(err.is::<TreeChanged>());
        assert!(err.to_string().contains("sequences for directory 18"));
    }
    Ok(())
}

#[test]
fn unknown_sequences_cannot_erase_conflicting_child_references() -> Result<()> {
    for parent in [16, 20] {
        let scan = |last| {
            simple_scan(|disk| {
                disk.set(parent, 3, [name("parent")]);
                put(disk.edit(parent), 16, 0_u16.to_le_bytes());
                disk.set(17, 1, [link("first", 1, parent)]);
                disk.set(18, 1, [link_with_sequence("unknown", 1, parent, 0)]);
                disk.set(19, 3, [link_with_sequence("last", 1, parent, last)]);
            })
        };
        assert_eq!(scan(SEQUENCE)?.len(), 6);
        assert!(scan(1).unwrap_err().to_string().contains("Conflicting"));
    }
    Ok(())
}

#[test]
fn full_scan_requires_named_directories_even_for_unknown_sequences() {
    for parent in [16, 17, 18, 19, 0x8123_0000_0014] {
        let err = simple_scan(|disk| {
            disk.set(16, 0, [name("deleted")]);
            disk.set(17, 1, [name("file")]);
            disk.set(18, 3, [name("extension")]);
            put(disk.edit(18), 32, reference(17));
            disk.set(19, 3, []);
            disk.edit(19)[18] = 0;
            disk.set(20, 3, [name("same low DWORD")]);
            disk.set(21, 1, [link_with_sequence("child", 1, parent, 0)]);
        })
        .unwrap_err();
        assert!(err.is::<TreeChanged>());
        assert!(
            err.to_string()
                .contains(&format!("NTFS parent directory {parent}"))
        );
    }
}

#[test]
fn full_scan_requires_root_and_checks_its_children() -> Result<()> {
    let err = simple_scan(|disk| disk.set(5, 0, [])).unwrap_err();
    assert!(!err.is::<TreeChanged>());
    assert!(err.to_string().contains("Missing NTFS root"));
    let err = simple_scan(|disk| disk.set(5, 3, [link(".", 1, 17)])).unwrap_err();
    assert!(!err.is::<TreeChanged>());
    assert!(err.to_string().contains("Invalid NTFS root parent"));
    let entries = simple_scan(|disk| disk.set(5, 3, [link(".", 1, 0)]))?;
    assert_eq!(entries[1].parent_id, 0);
    // $MFT points to the root before the root itself has been read.
    let err = simple_scan(|disk| {
        disk.set(5, 3, [link_with_sequence(".", 1, 5, 0)]);
        put(disk.edit(5), 16, 42_u16.to_le_bytes());
    })
    .unwrap_err();
    assert!(err.to_string().contains("sequences for directory 5"));
    let entries = simple_scan(|disk| put(disk.edit(5), 16, 0_u16.to_le_bytes()))?;
    assert_eq!(entries[1].parent_id, 0);
    Ok(())
}

#[test]
fn full_scan_uses_only_the_preferred_link_including_extension_and_retry() -> Result<()> {
    let mut disk = fragmented(512, 1024, 512);
    // 18 is torn on disk and re-read via FSCTL. The name for 20 is in 21.
    disk.use_record_sequence = true;
    put(disk.edit(18), 16, 7_u16.to_le_bytes());
    let set_links = |disk: &mut Disk, sequence| {
        disk.set(
            21,
            1,
            [
                link("DOS~1", 2, 23),
                link_with_sequence("chosen", 1, 18, sequence),
                link("other", 3, 18),
                resident(DATA, &[1, 2]),
            ],
        );
        put(disk.edit(21), 32, reference(20));
    };
    set_links(&mut disk, 7);
    let entries = disk.read_ntfs()?;
    let parent = entries.iter().find(|i| i.entry.id == 18).unwrap();
    assert_eq!((parent.sequence, parent.parent_sequence), (7, SEQUENCE));
    let item = entries.iter().find(|i| i.entry.id == 20).unwrap();
    assert_eq!(
        (item.entry.name.as_str(), item.entry.parent_id),
        ("chosen", 18)
    );
    assert_eq!((item.sequence, item.parent_sequence), (SEQUENCE, 7));
    assert_eq!(disk.requests, [0, 15, 18, 19, 21]);
    disk.requests.clear();
    assert_eq!(disk.many_ntfs(&[20])?[0], *item);
    assert_eq!(disk.requests, [20, 21, 18]);
    set_links(&mut disk, SEQUENCE);
    assert!(
        disk.read()
            .unwrap_err()
            .to_string()
            .contains("sequences for directory 18")
    );
    let err = disk.many(&[20]).unwrap_err();
    assert!(err.to_string().contains("sequences for directory 18"));
    Ok(())
}

#[test]
fn stale_extensions_and_missing_listed_data_fail() {
    let mut disk = fragmented(512, 1024, 512);
    disk.edit(15)[16] ^= 1;
    disk.use_record_sequence = true;
    // FSCTL and record agree, but the reference in the list is stale.
    assert!(disk.read().unwrap_err().is::<TreeChanged>());
    disk.edit(21)[38] ^= 1;
    let err = disk.many(&[20]).unwrap_err();
    assert!(err.is::<TreeChanged>());
    assert!(format!("{err:#}").contains("Stale NTFS extension 21 for record 20"));
    disk.records.remove(&21);
    assert!(disk.many(&[20]).unwrap_err().is::<TreeChanged>());
    disk.set(21, 1, [name("external")]);
    put(disk.edit(21), 32, reference(20));
    // An intact reference but missing data is a format error, not slot reuse.
    assert!(!disk.many(&[20]).unwrap_err().is::<TreeChanged>());
    let mut stale = list_item(DATA, 20, 0);
    stale[22] ^= 1;
    disk.set(20, 1, [name("base"), resident(ATTRIBUTE_LIST, &stale)]);
    assert!(disk.many(&[20]).unwrap_err().is::<TreeChanged>());
}

#[test]
fn stale_raw_extension_rechecks_the_base_once_and_respects_deletion() -> Result<()> {
    for deleted in [false, true] {
        let mut disk = fragmented(512, 1024, 512);
        // The raw image still points at 21. NTFS has freed that extension and
        // either moved the name into the base or deleted the file altogether.
        disk.records.remove(&21);
        if deleted {
            disk.records.remove(&20);
        } else {
            disk.set(20, 1, [name("updated"), resident(DATA, &[3])]);
        }
        let entries = disk.read()?;
        assert_eq!(disk.requests, [0, 15, 18, 19, 21, 20]);
        assert_eq!(
            entries
                .iter()
                .find(|e| e.id == 20)
                .map(|e| (e.name.as_str(), e.size)),
            (!deleted).then_some(("updated", 1))
        );
        assert_eq!(entries.last().unwrap().id, 24);
    }
    Ok(())
}

#[test]
fn extension_device_errors_are_fatal_even_if_the_base_was_deleted() {
    let mut disk = fragmented(512, 1024, 512);
    disk.records.remove(&20);
    disk.fail_request = Some(21);
    let error = disk.read().unwrap_err();
    assert!(error.is::<std::io::Error>() && !error.is::<TreeChanged>());
    assert_eq!(disk.requests, [0, 15, 18, 19, 21]);

    // A broken control response for the extension must also survive the
    // outer raw-record recovery path, even when a second lookup could succeed.
    disk.fail_request = None;
    disk.requests.clear();
    disk.edit(21)[0] = 0;
    let error = disk.read().unwrap_err();
    assert!(!error.is::<TreeChanged>());
    assert!(format!("{error:#}").contains("Invalid FILE signature"));
    assert_eq!(disk.requests, [0, 15, 18, 19, 21]);
}

#[test]
fn preferred_win32_link_in_an_extension_beats_a_posix_base_link() -> Result<()> {
    let mut disk = fragmented(512, 1024, 512);
    // A file with several hard links can spill $FILE_NAME out of the base
    // without moving either standard information or the initial data extent.
    disk.use_record_sequence = true;
    let mut extension = list_item(FILE_NAME, 21, 0);
    put(&mut extension, 22, 9_u16.to_le_bytes());
    let list = [
        list_item(STANDARD_INFO, 20, 0),
        list_item(FILE_NAME, 20, 0),
        extension,
        list_item(DATA, 20, 0),
    ]
    .concat();
    disk.set(
        20,
        1,
        [
            info(0),
            resident(ATTRIBUTE_LIST, &list),
            link("posix", 0, 11),
            resident(DATA, &[1, 2]),
        ],
    );
    disk.edit(20)[18] = 2;
    disk.set(21, 1, [link("windows", 3, 5)]);
    put(disk.edit(21), 16, 9_u16.to_le_bytes());
    put(disk.edit(21), 32, reference(20));
    let pos = (70 + 2 * 20 - 5) * 512;
    disk.bytes[pos..pos + 1024].copy_from_slice(&disk.records[&20]);
    let entries = disk.read_ntfs()?;
    let item = entries.iter().find(|i| i.entry.id == 20).unwrap();
    assert_eq!(item.sequence, SEQUENCE); // Base record, not extension 21.
    let file = &item.entry;
    assert_eq!(
        (file.name.as_str(), file.parent_id, file.size),
        ("windows", 5, 2)
    );
    assert_eq!(disk.many_ntfs(&[20])?[0], *item);
    // Even with a usable base name, don't trust a reused extension record.
    disk.edit(21)[38] ^= 1;
    assert!(disk.read().unwrap_err().is::<TreeChanged>());
    Ok(())
}

#[test]
fn crosses_four_mib_boundary_without_per_record_requests() -> Result<()> {
    let mut disk = Disk::new(512, 1024, 512);
    disk.cluster = 4096;
    disk.clusters = 1100;
    disk.count = 4097;
    disk.bytes.resize(1100 * 4096, 0);
    let runs = [0x12, 0, 4, 40, 0x11, 1, 226];
    disk.set(
        0,
        1,
        [
            name("$MFT"),
            extent(DATA, 4097 * 1024, 1025 * 4096, 0, 1024, &runs),
        ],
    );
    disk.set(5, 3, [name(".")]);
    disk.set(4096, 3, [name("after block")]);
    for id in 0..=4096 {
        if (16..4096).contains(&id) {
            disk.set(id, 1, [link("child", 1, 4096), resident(DATA, &[7, 8])]);
        } else if !disk.records.contains_key(&id) {
            disk.set(id, 0, []);
        }
        let pos = if id == 4096 {
            10 * 4096
        } else {
            40 * 4096 + id as usize * 1024
        };
        disk.bytes[pos..pos + 1024].copy_from_slice(&disk.records[&id]);
    }
    let files = disk.read()?;
    assert_eq!(files.len(), 4083);
    assert!(
        files[2..4082]
            .iter()
            .all(|f| f.parent_id == 4096 && f.size == 2)
    );
    let parent = files.last().unwrap();
    assert_eq!((parent.id, parent.name.as_str()), (4096, "after block"));
    assert_eq!(disk.requests, [0]);
    disk.bytes[10 * 4096 + 16] ^= 1;
    let err = disk.read().unwrap_err();
    assert!(err.to_string().contains("sequences for directory 4096"));
    assert_eq!(disk.requests, [0, 0]);
    Ok(())
}

#[test]
fn bulk_checks_only_distinct_direct_parents_and_preserves_order() -> Result<()> {
    let mut disk = Disk::new(512, 1024, 512);
    // Neither the root nor the grandparent is part of this change set.
    disk.set(16, 3, [link("parent", 1, 12)]);
    disk.set(17, 1, [link("first", 1, 16)]);
    disk.set(18, 3, [link("other parent", 1, 12)]);
    disk.set(19, 3, [link_with_sequence("second", 1, 16, 0)]);
    disk.set(20, 1, [link("third", 1, 18)]);
    disk.set(21, 0, [name("deleted")]);
    let entries = disk.many(&[20, 21, 19, 22, 17, 19])?;
    assert_eq!(
        entries.iter().map(|e| e.id).collect::<Vec<_>>(),
        [20, 19, 17, 19]
    );
    assert_eq!(disk.requests[..6], [20, 21, 19, 22, 17, 19]);
    disk.requests[6..].sort_unstable();
    assert_eq!(disk.requests[6..], [16, 18]);
    Ok(())
}

#[test]
fn bulk_checks_directory_sequences_in_either_order_and_outside_batch() -> Result<()> {
    for ids in [&[17, 18][..], &[18, 17], &[17]] {
        let mut disk = Disk::new(512, 1024, 512);
        disk.use_record_sequence = true;
        disk.set(5, 3, [name(".")]);
        disk.set(17, 1, [link("child", 1, 18)]);
        disk.set(18, 3, [name("parent")]);
        for sequence in [SEQUENCE, 0] {
            put(disk.edit(18), 16, sequence.to_le_bytes());
            disk.requests.clear();
            let entries = disk.many(ids)?;
            assert_eq!(entries.iter().map(|e| e.id).collect::<Vec<_>>(), ids);
            assert_eq!(disk.requests.iter().filter(|&&id| id == 18).count(), 1);
        }
        put(disk.edit(18), 16, (SEQUENCE + 1).to_le_bytes());
        let err = disk.many(ids).unwrap_err();
        assert!(err.is::<TreeChanged>());
        assert!(err.to_string().contains("sequences for directory 18"));
    }
    Ok(())
}

#[test]
fn bulk_checks_root_self_reference_when_only_the_child_changed() -> Result<()> {
    let mut disk = Disk::new(512, 1024, 512);
    disk.use_record_sequence = true;
    disk.set(17, 1, [name("child")]);
    for (parent, sequence) in [(5, SEQUENCE), (0, 0)] {
        disk.set(5, 3, [link_with_sequence(".", 1, parent, sequence)]);
        put(disk.edit(5), 16, 0_u16.to_le_bytes());
        assert_eq!(disk.many(&[17])?.len(), 1);
    }
    disk.set(5, 3, [link_with_sequence(".", 1, 5, 1)]);
    put(disk.edit(5), 16, 0_u16.to_le_bytes());
    let err = disk.many(&[17]).unwrap_err();
    assert!(err.to_string().contains("sequences for directory 5"));
    disk.set(5, 3, [link(".", 1, 12)]);
    let err = disk.many(&[17]).unwrap_err();
    assert!(err.to_string().contains("Invalid NTFS root parent"));
    Ok(())
}

#[test]
fn bulk_rejects_conflicting_children_even_with_unknown_sequences() {
    let mut disk = Disk::new(512, 1024, 512);
    disk.use_record_sequence = true;
    disk.set(16, 3, [name("parent")]);
    put(disk.edit(16), 16, 0_u16.to_le_bytes());
    disk.set(17, 1, [link("first", 1, 16)]);
    disk.set(18, 1, [link_with_sequence("unknown", 1, 16, 0)]);
    disk.set(19, 1, [link_with_sequence("last", 1, 16, 1)]);
    let err = disk.many(&[17, 18, 19]).unwrap_err();
    assert!(err.to_string().contains("sequences for directory 16"));
    assert_eq!(disk.requests, [17, 18, 19]);
}

#[test]
fn bulk_rejects_missing_and_non_directory_parents_without_rereading_requests() {
    let mut disk = Disk::new(512, 1024, 512);
    disk.set(5, 3, [name(".")]);
    disk.set(16, 0, [name("deleted")]);
    disk.set(17, 1, [name("file")]);
    disk.set(18, 3, [name("extension")]);
    put(disk.edit(18), 32, reference(17));
    disk.set(19, 3, []);
    disk.edit(19)[18] = 0;
    // Slot 20 is absent; FSCTL returns a lower in-use record. 25 is past EOF.
    for parent in [16, 17, 18, 19, 20, 25] {
        disk.set(21, 1, [link_with_sequence("child", 1, parent, 0)]);
        for ids in [&[21][..], &[21, parent], &[parent, 21]] {
            disk.requests.clear();
            let err = disk.many(ids).unwrap_err();
            assert!(err.is::<TreeChanged>());
            assert!(
                err.to_string()
                    .contains(&format!("NTFS parent directory {parent}"))
            );
            let count = disk.requests.iter().filter(|&&id| id == parent).count();
            assert_eq!(count, usize::from(parent < disk.count));
        }
    }
}

#[test]
fn bulk_preserves_48_bit_ids_and_accepts_restored_trailers() -> Result<()> {
    let mut disk = Disk::new(512, 1024, 512);
    let id = 0xffff_8000_0000;
    let parent = 0x8123_1234_5678;
    disk.count = id + 1;
    disk.clusters = 1 << 50;
    disk.set(5, 3, [name(".")]);
    disk.set(16, 0, [name("deleted")]);
    disk.set(parent, 3, [name("parent")]);
    disk.set(
        id,
        1,
        [link("current", 1, parent), info(0), resident(DATA, &[123])],
    );
    put(disk.edit(id), 510, [0; 2]);
    put(disk.edit(id), 1022, [0; 2]);
    assert_eq!(
        disk.many(&[16, 17, id, ID_MASK])?,
        [Entry {
            id,
            parent_id: parent,
            name: "current".into(),
            is_directory: false,
            size: 1,
            allocated: 0,
            modified_utc: MODIFIED,
            reparse: false,
        }]
    );
    assert_eq!(disk.requests, [16, 17, id, parent]);
    disk.edit(id)[16] ^= 1;
    // A self-contradictory FSCTL reply is not a race between separate reads.
    assert!(!disk.many(&[id]).unwrap_err().is::<TreeChanged>());
    assert!(disk.many(&[-1]).is_err());
    Ok(())
}

#[test]
fn invalid_mapping_pairs_and_incomplete_reads_fail() {
    let mut disk = Disk::new(512, 1024, 512);
    let cases: &[&[u8]] = &[
        &[0x11, 50, 39],
        &[0x01, 50],
        &[0x11, 0, 40],
        &[0x11, 49, 40],
        &[0x11, 50, 120],
        &[0x11, 25, 40, 0x11, 25, 4],
        &[0x88, 50, 40],
        &[0x11, 25, 40, 0x11, 25, 216],
        &[
            0x11, 25, 40, 0x81, 25, 255, 255, 255, 255, 255, 255, 255, 127,
        ],
    ];
    for pairs in cases {
        disk.set(0, 1, [extent(DATA, 25600, 25600, 0, 49, pairs)]);
        disk.requests.clear();
        assert!(
            !disk.read().unwrap_err().is::<TreeChanged>(),
            "pairs {pairs:?}"
        );
        assert_eq!(
            disk.requests,
            [0],
            "bad mapping reached the scan: {pairs:?}"
        );
    }
    disk.set(0, 1, [extent(DATA, 25600, 25600, 0, 49, &[0x11, 50, 40])]);
    disk.short_read = true;
    assert!(!disk.read().unwrap_err().is::<TreeChanged>());
}

#[test]
fn validates_attribute_bounds_and_limits_metadata_reads() {
    let mut disk = Disk::new(512, 1024, 512);
    disk.set(5, 3, [name(".")]);
    let mut bad_name = name("bad");
    put(&mut bad_name, 16, u32::MAX.to_le_bytes());
    let mut bad_stream = named(DATA, &[], "ads");
    put(&mut bad_stream, 10, u16::MAX.to_le_bytes());
    let mut no_physical_size = special_data(1, 4096, 0, 1, 4096);
    no_physical_size[32] = 64;
    let oversized = 64 * 1024 * 1024 + 1;
    for attr in [
        bad_name,
        bad_stream,
        no_physical_size,
        extent(DATA, 0, 0, 1, 1, &[]), // Continuation without VCN 0.
        extent(ATTRIBUTE_LIST, oversized, oversized, 0, 0, &[0x11, 1, 6]),
        resident(ATTRIBUTE_LIST, &[0; 5]),
        resident(STANDARD_INFO, &[0; 35]),
    ] {
        disk.set(17, 1, [name("base"), attr]);
        assert!(!disk.many(&[17]).unwrap_err().is::<TreeChanged>());
    }
}

#[test]
fn validates_usa_before_mutation_and_accepts_legacy_record_headers() -> Result<()> {
    let mut disk = Disk::new(512, 1024, 512);
    disk.set(5, 3, [name(".")]);
    disk.set(17, 1, [name("legacy")]);
    let original = disk.records[&17].clone();
    for (pos, value) in [
        (4, 41),
        (4, 52),
        (6, 1),
        (6, u16::MAX),
        (20, 49),
        (20, 1024),
        (44, 18),
    ] {
        disk.records.insert(17, original.clone());
        put(disk.edit(17), pos, value.to_le_bytes());
        assert!(disk.many(&[17]).is_err());
    }
    disk.records.insert(17, original);
    let legacy = disk.edit(17);
    legacy.copy_within(48..54, 42);
    legacy[4] = 42;
    assert_eq!(disk.many(&[17])?[0].name, "legacy");
    Ok(())
}

#[test]
fn malformed_records_and_geometry_fail() {
    let mut disk = Disk::new(512, 1024, 512);
    disk.set(5, 3, [name(".")]);
    disk.set(17, 1, [name("mixed fixups")]);
    put(disk.edit(17), 510, [0; 2]);
    assert!(disk.many(&[17]).is_err());
    disk.set(17, 1, [name("bad"), extent(DATA, 1, -1, 0, 0, &[])]);
    assert!(disk.many(&[17]).is_err());
    disk.set(17, 1, [name("bad"), resident(ATTRIBUTE_LIST, &[0; 32])]);
    assert!(disk.many(&[17]).is_err());
    disk.edit(17)[60] = 0;
    assert!(disk.many(&[17]).is_err());
    disk.set(17, 1, [name("bad")]);
    disk.short_control = true;
    assert!(disk.many(&[17]).is_err());
    disk.clusters = i64::MAX;
    assert!(Volume::new(&mut disk, &AtomicBool::new(false)).is_err());
}

#[test]
fn hardlinks_are_counted_once_and_standard_info_overrides_name_time() -> Result<()> {
    let mut disk = Disk::new(512, 1024, 512);
    disk.set(11, 3, [name("parent")]);
    let mut first = link("first", 3, 11);
    put(&mut first, 24 + 16, (FILETIME - 10_000_000).to_le_bytes());
    let names = [
        link("DOS~1", 2, 12),
        link("posix", 0, 10),
        first,
        name("second"),
    ];
    disk.set(17, 1, names.clone());
    disk.set(18, 1, names.into_iter().chain([info(0)]));
    let files = disk.many(&[17, 18])?;
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|e| e.name == "first" && e.parent_id == 11));
    assert_eq!(files[0].modified_utc, MODIFIED - 1);
    assert_eq!(files[1].modified_utc, MODIFIED);
    Ok(())
}

#[test]
fn root_and_orphan_safeguards() -> Result<()> {
    let mut disk = Disk::new(512, 1024, 512);
    disk.set(5, 1, [name(".")]);
    assert!(disk.many(&[5]).is_err());
    disk.set(5, 3, []);
    assert!(disk.many(&[5]).is_err());
    disk.set(5, 3, [name(".")]);
    disk.edit(5)[56 + 24 + 6] ^= 1;
    assert!(disk.many(&[5]).is_err());
    disk.set(5, 3, [name(".")]);
    disk.set(17, 1, []);
    assert!(disk.many(&[17]).is_err());
    disk.edit(17)[18] = 0;
    assert!(disk.many(&[17])?.is_empty());
    for parent in [0, 17] {
        disk.set(17, 1, [link("invalid", 1, parent)]);
        assert!(disk.many(&[17]).is_err());
    }
    Ok(())
}

#[test]
fn cancellation_and_consumer_errors_stop_io() -> Result<()> {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut disk = fragmented(512, 1024, 512);
    let result = Volume::new(&mut disk, &cancel)?.read(&mut |_| anyhow::bail!("consumer stopped"));
    assert_eq!(result.unwrap_err().to_string(), "consumer stopped");
    let mut emitted = 0;
    let result = Volume::new(&mut disk, &cancel)?.read(&mut |_| {
        emitted += 1;
        cancel.store(true, Ordering::Relaxed);
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(emitted, 1);
    cancel.store(false, Ordering::Relaxed);
    disk.requests.clear();
    disk.cancel_after_request = Some((1, cancel.clone()));
    assert!(
        Volume::new(&mut disk, &cancel)?
            .read_many(&[5, 17])
            .is_err()
    );
    assert_eq!(disk.requests, [5]);
    for count in [1, 2] {
        cancel.store(false, Ordering::Relaxed);
        disk.requests.clear();
        disk.cancel_after_request = Some((count, cancel.clone()));
        let err = Volume::new(&mut disk, &cancel)?
            .read_many(&[17])
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(disk.requests, [17, 5][..count]);
    }
    Ok(())
}

#[test]
fn public_preconditions_do_not_open_devices() -> Result<()> {
    let cancel = AtomicBool::new(true);
    assert!(
        read("", &cancel, &mut |_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    assert!(
        read_many("", &[5], &cancel)
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    cancel.store(false, Ordering::Relaxed);
    assert!(read_many("", &[], &cancel)?.is_empty());
    assert!(
        read_many("", &[ID_MASK + 1], &cancel)
            .unwrap_err()
            .to_string()
            .contains("record number")
    );
    for drive in ["", "1:", "C", "C:/", r"\\.\C:", "a:\0"] {
        assert!(read_many(drive, &[5], &cancel).is_err());
    }
    Ok(())
}
