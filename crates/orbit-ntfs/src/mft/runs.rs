use anyhow::{Context, Result, bail, ensure};

use super::record::{Record, Value};
use super::{DATA, Geometry, i64_at, u16_at};

/// A contiguous mapping of stream bytes [start, end) onto the volume.
pub(super) struct Run {
    pub start: i64,
    pub end: i64,
    pub physical: i64,
}

#[derive(Default)]
pub(super) struct Runs(Vec<Run>);

impl Runs {
    pub(super) fn add_mft_record(&mut self, record: &Record<'_>, geo: Geometry) -> Result<()> {
        let mut attrs = record.attributes();
        while let Some((kind, value)) = attrs.next()? {
            if kind != DATA {
                continue;
            }
            let Value::Nonresident(a) = value else {
                bail!("Resident $MFT data stream");
            };
            if i64_at(a, 16)? == 0 {
                ensure!(
                    i64_at(a, 48)? >= geo.mft_len && i64_at(a, 56)? >= geo.mft_len,
                    "Inconsistent $MFT data length"
                );
            }
            self.add_extent(a, geo)?;
        }
        Ok(())
    }

    pub(super) fn add_extent(&mut self, a: &[u8], geo: Geometry) -> Result<()> {
        ensure!(
            u16_at(a, 12)? & 0xc0ff == 0,
            "Unsupported NTFS metadata stream format"
        );
        let mut vcn = i64_at(a, 16)?;
        let last = i64_at(a, 24)?;
        let offset = u16_at(a, 32)? as usize;
        ensure!(
            offset >= 64 && vcn >= 0 && vcn <= last && last < geo.clusters,
            "Invalid NTFS metadata extent"
        );
        let mut pairs = a
            .get(offset..)
            .context("Invalid NTFS mapping pairs offset")?;
        // Each attribute extent starts with an absolute LCN, even at VCN > 0.
        // Subsequent LCNs are signed deltas. Lengths are always unsigned.
        let mut lcn = 0_i64;
        loop {
            let (&header, tail) = pairs
                .split_first()
                .context("Unterminated NTFS mapping pairs")?;
            if header == 0 {
                break;
            }
            let width = (header & 15) as usize;
            let delta_width = (header >> 4) as usize;
            ensure!(
                (1..=8).contains(&width)
                    && (1..=8).contains(&delta_width)
                    && width + delta_width <= tail.len(),
                "Invalid or sparse NTFS metadata run"
            );
            let (count_bytes, tail) = tail.split_at(width);
            let (delta_bytes, rest) = tail.split_at(delta_width);
            pairs = rest;

            let mut count = [0; 8];
            count[..width].copy_from_slice(count_bytes);
            let count = i64::from_le_bytes(count);
            let sign = (delta_bytes[delta_width - 1] as i8 >> 7) as u8;
            let mut delta = [sign; 8];
            delta[..delta_width].copy_from_slice(delta_bytes);
            lcn = lcn
                .checked_add(i64::from_le_bytes(delta))
                .context("NTFS LCN overflow")?;
            ensure!(
                count > 0 && count <= last + 1 - vcn && lcn > 0 && lcn <= geo.clusters - count,
                "NTFS metadata run outside the volume or extent"
            );
            self.0.push(Run {
                start: vcn * geo.cluster_size,
                end: (vcn + count) * geo.cluster_size,
                physical: lcn * geo.cluster_size,
            });
            vcn += count;
        }
        ensure!(vcn == last + 1, "Incomplete NTFS mapping pairs");
        Ok(())
    }

    /// An untrusted runlist must be disjoint on disk and contiguous in the
    /// stream, regardless of the order of its extent records.
    pub(super) fn finish(mut self, required: i64) -> Result<Vec<Run>> {
        self.0.sort_unstable_by_key(|r| r.physical);
        for pair in self.0.windows(2) {
            let previous = &pair[0];
            ensure!(
                pair[1].physical - previous.physical >= previous.end - previous.start,
                "Overlapping NTFS metadata clusters"
            );
        }
        self.0.sort_unstable_by_key(|r| r.start);
        let mut end = 0;
        for run in &self.0 {
            ensure!(
                run.start == end,
                "Overlapping or missing NTFS metadata runs"
            );
            end = run.end;
        }
        ensure!(end >= required, "Incomplete NTFS metadata run list");
        Ok(self.0)
    }
}
