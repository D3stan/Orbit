//! Deterministic synthetic entries and updates for the index benchmark.
use anyhow::Result;
use orbit_core::{Entry, ROOT};

pub const BRANCHES: usize = 64;
pub const BATCH: usize = 100;
const TIMESTAMP: i64 = 1_750_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub bytes: i64,
    pub allocated: i64,
    pub files: i64,
}

pub struct Dataset {
    pub groups: usize,
    pub direct: usize,
    extra: usize,
    pub expected: [Totals; BRANCHES],
}

impl Dataset {
    pub fn new(count: usize) -> Self {
        // Each group has one directory and twelve files. The first few groups
        // take one extra file each to reach the exact requested count.
        let remaining = count - 1 - BRANCHES;
        let groups = remaining / 13;
        Self {
            groups,
            direct: groups - groups * 15 / 100,
            extra: remaining % 13,
            expected: [Totals::default(); BRANCHES],
        }
    }

    pub fn branch(&self, group: usize) -> usize {
        (group % self.direct) % BRANCHES
    }

    pub fn generate(&mut self, emit: &mut dyn FnMut(Entry) -> Result<()>) -> Result<i64> {
        emit(directory(ROOT, 0, "Synthetic".into()))?;
        for b in 0..BRANCHES {
            emit(directory(
                ROOT + 1 + b as i64,
                ROOT,
                format!("branch-{b:02}"),
            ))?;
        }
        for g in 0..self.groups {
            let branch = self.branch(g);
            // Nested groups are children of the first direct groups, in order.
            let parent = if g < self.direct {
                ROOT + 1 + branch as i64
            } else {
                group_id(g - self.direct)
            };
            emit(directory(group_id(g), parent, format!("group-{g:06}")))?;
            let totals = &mut self.expected[branch];
            for n in 1..=if g < self.extra { 13 } else { 12 } {
                let file = file_entry(g, n);
                totals.bytes += file.size;
                totals.allocated += file.allocated;
                totals.files += 1;
                emit(file)?;
            }
        }
        Ok(0) // No skipped entries.
    }

    pub fn changes(&mut self) -> Vec<Entry> {
        let mut changes = Vec::with_capacity(BATCH);
        for i in 0..BATCH {
            let g = self.groups - 1 - i * self.groups / BATCH;
            let mut file = file_entry(g, 1);
            let growth = (i as i64 + 1) * 4096;
            file.name.insert_str(0, "updated-");
            file.size += growth;
            file.allocated += growth;
            file.modified_utc += 1;
            let branch = self.branch(g);
            self.expected[branch].bytes += growth;
            self.expected[branch].allocated += growth;
            changes.push(file);
        }
        changes
    }

    pub fn total(&self) -> Totals {
        Totals {
            bytes: self.expected.iter().map(|t| t.bytes).sum(),
            allocated: self.expected.iter().map(|t| t.allocated).sum(),
            files: self.expected.iter().map(|t| t.files).sum(),
        }
    }
}

fn group_id(group: usize) -> i64 {
    1000 + 16 * group as i64
}

fn directory(id: i64, parent_id: i64, name: String) -> Entry {
    Entry {
        id,
        parent_id,
        name,
        is_directory: true,
        size: 0,
        allocated: 0,
        modified_utc: TIMESTAMP,
        reparse: false,
    }
}

fn file_entry(group: usize, number: i64) -> Entry {
    let parent_id = group_id(group);
    let id = parent_id + number;
    let size = 1 + id * 7919 % 1_048_576;
    Entry {
        id,
        parent_id,
        name: format!("file-{id:08}.bin"),
        is_directory: false,
        size,
        allocated: (size + 4095) / 4096 * 4096,
        modified_utc: TIMESTAMP,
        reparse: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_stream_and_updates_are_deterministic() -> Result<()> {
        let mut data = Dataset::new(100_000);
        assert_eq!((data.groups, data.direct, data.extra), (7687, 6534, 4));
        let mut count = 0;
        let mut previous = 0;
        let skipped = data.generate(&mut |entry| {
            assert!(entry.id > previous);
            previous = entry.id;
            count += 1;
            match entry.id {
                5 => assert_eq!(entry, directory(5, 0, "Synthetic".into())),
                69 => assert_eq!(entry, directory(69, 5, "branch-63".into())),
                1001 => {
                    assert_eq!(entry.name, "file-00001001.bin");
                    assert_eq!(
                        (entry.parent_id, entry.size, entry.allocated),
                        (1000, 586888, 589824)
                    );
                }
                123976 => assert_eq!(entry, directory(123976, 19432, "group-007686".into())),
                _ => {}
            }
            Ok(())
        })?;
        assert_eq!((count, skipped, previous), (100_000, 0, 123988));
        let total = data.total();
        assert_eq!(
            (total.bytes, total.allocated, total.files),
            (48_367_534_274, 48_556_462_080, 92_248)
        );
        let batch = data.changes();
        assert_eq!(batch.len(), 100);
        assert!(batch.windows(2).all(|w| w[0].parent_id > w[1].parent_id));
        assert_eq!(batch[0].name, "updated-file-00123977.bin");
        assert_eq!(batch[0].modified_utc, 1_750_000_001);
        assert_eq!(batch[0].size, 306728 + 4096);
        assert_eq!(batch[99].id, 2217);
        assert_eq!(data.total().bytes - total.bytes, 20_684_800);
        assert_eq!(data.total().allocated - total.allocated, 20_684_800);
        assert_eq!(data.total().files, total.files);
        Ok(())
    }

    #[test]
    fn maximum_stream_totals_are_deterministic() -> Result<()> {
        let mut data = Dataset::new(4_000_000);
        assert_eq!((data.groups, data.direct), (307687, 261534));
        let mut count = 0;
        data.generate(&mut |_| {
            count += 1;
            Ok(())
        })?;
        assert_eq!(count, 4_000_000);
        let total = data.total();
        assert_eq!(
            (total.bytes, total.allocated, total.files),
            (1_935_803_036_930, 1_943_365_341_184, 3_692_248)
        );
        assert_eq!(data.changes()[0].id, 4_923_977);
        Ok(())
    }
}
