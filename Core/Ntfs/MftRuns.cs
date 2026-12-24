namespace Orbit.Core;

public static partial class MftReader
{
    private readonly record struct Run(long Start, long End, long Physical);

    internal sealed partial class Volume
    {
        private List<Run> MftRuns()
        {
            var record = GetRecord(0);
            if (record.IsEmpty || I64(record, 32) != 0)
                throw new InvalidDataException("Missing $MFT base record.");
            long reference = (long)U16(record, 16) << 48;
            List<Run> runs = [];
            AddDataRuns(record, runs);
            if (Extensions(record, reference, mft: true, out _) is { } extensions)
            {
                foreach (long part in extensions)
                    AddDataRuns(ExtensionRecord(part, reference), runs);
            }
            ValidateRuns(runs, _mftLength);
            if (runs[0].Physical != _mftStart * _clusterSize)
                throw new InvalidDataException("$MFT run list disagrees with the NTFS volume header.");
            return runs;
        }

        private void AddDataRuns(ReadOnlySpan<byte> record, List<Run> runs)
        {
            var rest = Attributes(record);
            while (true)
            {
                var a = NextAttribute(ref rest);
                if (a.IsEmpty) return;
                if (I32(a, 0) != Data || a[9] != 0) continue;
                if (a[8] != 1 || (I64(a, 16) == 0 && (I64(a, 48) < _mftLength || I64(a, 56) < _mftLength)))
                    throw new InvalidDataException("Inconsistent $MFT data length.");
                AddRuns(a, runs);
            }
        }

        // Materialize references before the next FSCTL reuses the record buffer. For ordinary
        // files we need the sizes in VCN 0 only, never the remainder of a large run list.
        private HashSet<long>? Extensions(ReadOnlySpan<byte> record, long reference, bool mft, out bool expectsData)
        {
            expectsData = false;
            var rest = Attributes(record);
            HashSet<long>? result = null;
            while (true)
            {
                var a = NextAttribute(ref rest);
                if (a.IsEmpty) return result;
                if (I32(a, 0) != AttributeList) continue;
                var list = a[8] == 0 ? Resident(a) : ReadAttributeList(a);
                while (!list.IsEmpty)
                {
                    _token.ThrowIfCancellationRequested();
                    if (list.Length < 26) throw new InvalidDataException("Truncated NTFS attribute list.");
                    int length = U16(list, 4);
                    if (length < 26 || (length & 7) != 0 || length > list.Length ||
                        (list[6] != 0 && (list[7] < 26 || list[7] + 2 * list[6] > length)))
                        throw new InvalidDataException("Invalid NTFS attribute list entry.");
                    int type = I32(list, 0);
                    long part = I64(list, 16);
                    if (list[6] == 0 && type == Data && I64(list, 8) == 0) expectsData = true;
                    if (list[6] == 0 && part != reference && (mft ? type == Data :
                        type is StandardInfo or FileName or ReparsePoint || type == Data && I64(list, 8) == 0))
                    {
                        if ((part & IdMask) == (reference & IdMask))
                            throw new InvalidDataException("Stale NTFS base record in attribute list.");
                        (result ??= []).Add(part);
                    }
                    list = list[length..];
                }
            }
        }

        private ReadOnlySpan<byte> ReadAttributeList(ReadOnlySpan<byte> a)
        {
            long length = I64(a, 48);
            // Bound allocations from untrusted metadata. An attribute list must describe
            // its own complete mapping in the base segment; it can't reference itself.
            if (length is <= 0 or > 64 * 1024 * 1024 || I64(a, 56) < length)
                throw new InvalidDataException("Invalid or unsupported NTFS attribute list size.");
            List<Run> runs = [];
            AddRuns(a, runs);
            ValidateRuns(runs, length);
            var buffer = AlignedBuffer(RoundToSector((int)length));
            int index = 0;
            ReadStream(runs, ref index, 0, buffer.Span);
            return buffer.Span[..(int)length];
        }

        private static void ValidateRuns(List<Run> runs, long required)
        {
            runs.Sort(static (x, y) => x.Physical.CompareTo(y.Physical));
            for (int i = 1; i < runs.Count; ++i)
            {
                var previous = runs[i - 1];
                if (runs[i].Physical - previous.Physical < previous.End - previous.Start)
                    throw new InvalidDataException("Overlapping NTFS metadata clusters.");
            }
            runs.Sort(static (x, y) => x.Start.CompareTo(y.Start));
            long end = 0;
            foreach (var run in runs)
            {
                if (run.Start != end) throw new InvalidDataException("Overlapping or missing NTFS metadata runs.");
                end = run.End;
            }
            if (end < required) throw new InvalidDataException("Incomplete NTFS metadata run list.");
        }

        // Mapping pairs encode unsigned cluster counts and signed relative LCNs. The
        // LCN accumulator restarts at zero for each attribute extent, even at VCN > 0.
        private void AddRuns(ReadOnlySpan<byte> a, List<Run> runs)
        {
            if (a[8] != 1 || (U16(a, 12) & 0xc0ff) != 0)
                throw new InvalidDataException("Unsupported NTFS metadata stream format.");
            int pos = U16(a, 32);
            long vcn = I64(a, 16), last = I64(a, 24), lcn = 0;
            if (pos < 64 || pos >= a.Length || vcn < 0 || last < vcn || last >= _clusters)
                throw new InvalidDataException("Invalid NTFS metadata extent.");
            while (pos < a.Length && a[pos] != 0)
            {
                int header = a[pos++], countBytes = header & 15, deltaBytes = header >> 4;
                if (countBytes is < 1 or > 8 || deltaBytes is < 1 or > 8 ||
                    pos + countBytes + deltaBytes > a.Length)
                    throw new InvalidDataException("Invalid or sparse NTFS metadata run.");
                long count = 0;
                for (int i = 0; i < countBytes; i++) count |= (long)a[pos++] << (8 * i);
                long delta = 0;
                for (int i = 0; i < deltaBytes; i++) delta |= (long)a[pos++] << (8 * i);
                int shift = 64 - 8 * deltaBytes;
                delta = (delta << shift) >> shift;
                if (count <= 0 || count > last + 1 - vcn || delta <= -lcn || delta > _clusters - count - lcn)
                    throw new InvalidDataException("NTFS metadata run outside the volume or extent.");
                lcn += delta;
                runs.Add(new Run(vcn * _clusterSize, (vcn + count) * _clusterSize, lcn * _clusterSize));
                vcn += count;
            }
            if (pos == a.Length || vcn != last + 1)
                throw new InvalidDataException("Truncated NTFS mapping pairs.");
        }
    }
}
