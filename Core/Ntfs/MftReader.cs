using System.Buffers.Binary;
using System.Text;

namespace Orbit.Core;

/// <summary>Reads the live NTFS volume. File numbers exclude NTFS sequence numbers.</summary>
public static partial class MftReader
{
    private const long IdMask = 0x0000_FFFF_FFFF_FFFFL;
    private const int Root = 5;
    private const int StandardInfo = 0x10, AttributeList = 0x20, FileName = 0x30, Data = 0x80, ReparsePoint = 0xc0;

    public static IEnumerable<Entry> Read(string drive, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        using var device = new Device(drive);
        foreach (var entry in new Volume(device, token).Read()) yield return entry;
    }

    /// <summary>Looks up changed records on one handle, omitting missing and extension records.</summary>
    public static IEnumerable<Entry> ReadMany(string drive, IReadOnlyCollection<long> ids, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        ArgumentNullException.ThrowIfNull(ids);
        if (ids.Count == 0) yield break;
        using var device = new Device(drive);
        foreach (var entry in new Volume(device, token).ReadMany(ids)) yield return entry;
    }

    /// <summary>Returns null for an unused, deleted or extension record.</summary>
    public static Entry? ReadOne(string drive, long id)
    {
        if (id is < 0 or > IdMask) throw new ArgumentOutOfRangeException(nameof(id));
        using var device = new Device(drive);
        return new Volume(device, default).ReadOne(id);
    }

    private static ushort U16(ReadOnlySpan<byte> b, int i) => BinaryPrimitives.ReadUInt16LittleEndian(b[i..]);
    private static int I32(ReadOnlySpan<byte> b, int i) => BinaryPrimitives.ReadInt32LittleEndian(b[i..]);
    private static long I64(ReadOnlySpan<byte> b, int i) => BinaryPrimitives.ReadInt64LittleEndian(b[i..]);

    // NTFS 3.1 records have a redundant low DWORD. Older records place the USA here.
    // The actual 48-bit ID always comes from the stream position or the FSCTL result.
    private static bool MatchesId(ReadOnlySpan<byte> record, long id) =>
        U16(record, 4) < 48 || I32(record, 44) == unchecked((int)id);

    // The update sequence array (USA) protects the trailer of each 512-byte stride,
    // including on 4Kn drives. Also accept a native sector stride. FSCTL can return
    // records already restored in NTFS's cache; never apply a partial set of fixups.
    private static bool Prepare(Span<byte> record, int sectorSize, bool fromControl)
    {
        if (record.Length < 512 || !record[..4].SequenceEqual("FILE"u8)) return false;
        int usa = U16(record, 4), sectors = U16(record, 6) - 1;
        int first = U16(record, 20), used = I32(record, 24);
        if (first < 42 || first > used - 4L || used > record.Length || (first & 7) != 0 ||
            sectors <= 0 || usa < 42 || (usa & 1) != 0 || usa + 2 * (sectors + 1) > first) return false;
        int stride = record.Length / sectors;
        if ((stride != 512 && stride != sectorSize) || stride * sectors != record.Length ||
            usa + 2 * (sectors + 1) > stride - 2) return false;
        int marker = U16(record, usa);
        bool restored = false, protectedWord = false;
        for (int n = 1; n <= sectors; ++n)
        {
            int word = U16(record, n * stride - 2);
            if (word != marker)
            {
                if (!fromControl) return false;
                restored = true;
            }
            else if (fromControl && word != U16(record, usa + 2 * n)) protectedWord = true;
        }
        if (restored) return !protectedWord;
        for (int n = 1; n <= sectors; ++n)
            record.Slice(usa + 2 * n, 2).CopyTo(record.Slice(n * stride - 2, 2));
        return true;
    }

    private static ReadOnlySpan<byte> Attributes(ReadOnlySpan<byte> record) => record[U16(record, 20)..I32(record, 24)];

    private static ReadOnlySpan<byte> NextAttribute(ref ReadOnlySpan<byte> rest)
    {
        if (rest.Length >= 4 && I32(rest, 0) == -1) return default;
        if (rest.Length < 16) throw new InvalidDataException("Truncated NTFS attribute header.");
        int length = I32(rest, 4);
        int header = rest[8] == 0 ? 24 : 64;
        if (rest[8] > 1 || length < header || (length & 7) != 0 || length > rest.Length ||
            (rest[9] != 0 && (U16(rest, 10) < header || U16(rest, 10) + 2 * rest[9] > length)))
            throw new InvalidDataException("Invalid NTFS attribute bounds.");
        var attribute = rest[..length];
        rest = rest[length..];
        return attribute;
    }

    private static ReadOnlySpan<byte> Resident(ReadOnlySpan<byte> attribute)
    {
        int offset = U16(attribute, 20), length = I32(attribute, 16);
        if (offset < 24 || length < 0 || length > attribute.Length - offset)
            throw new InvalidDataException("Invalid resident NTFS value bounds.");
        return attribute.Slice(offset, length);
    }

    private struct Fields
    {
        public long Parent, Size, Allocated, Modified;
        public string? Name;
        public bool HasInfo, HasData, HasList, HasContinuation, Reparse;
        public int NameRank;

        public void Collect(ReadOnlySpan<byte> record, long id, int clusterSize, long clusters)
        {
            var rest = Attributes(record);
            while (true)
            {
                var a = NextAttribute(ref rest);
                if (a.IsEmpty) return;
                if (a[9] != 0) continue; // Exclude named streams.
                bool resident = a[8] == 0;
                var value = resident ? Resident(a) : default;
                switch (I32(a, 0))
                {
                    case AttributeList:
                        HasList = true;
                        break;
                    case StandardInfo:
                        if (value.Length < 36) throw new InvalidDataException("Invalid NTFS standard information.");
                        HasInfo = true;
                        Modified = I64(value, 8);
                        Reparse |= (I32(value, 32) & 0x400) != 0;
                        break;
                    case ReparsePoint:
                        Reparse = true;
                        break;
                    case FileName:
                        if (value.Length < 66) throw new InvalidDataException("Invalid NTFS file name.");
                        // Emit one link per file number, preferring a long name over a DOS alias.
                        int rank = value[65] switch { 1 or 3 => 3, 0 => 2, 2 => 1, _ => 0 };
                        int bytes = value[64] * 2;
                        long parent = I64(value, 0) & IdMask;
                        if (rank == 0 || bytes == 0 || bytes > value.Length - 66 ||
                            (id != Root && (parent == id || parent == 0)))
                            throw new InvalidDataException($"Invalid NTFS name or parent for record {id}.");
                        if (rank <= NameRank) break;
                        NameRank = rank;
                        Name = Encoding.Unicode.GetString(value.Slice(66, bytes));
                        Parent = parent;
                        if (!HasInfo) Modified = I64(value, 16);
                        break;
                    case Data when !HasData:
                        if (resident)
                        {
                            Size = value.Length; // Resident bytes occupy the MFT, no extra clusters.
                        }
                        else
                        {
                            if (I64(a, 16) != 0)
                            {
                                HasContinuation = true; // No authoritative sizes in a continuation.
                                break;
                            }
                            long length = I64(a, 48);
                            bool sparseOrCompressed = (U16(a, 12) & 0x80ff) != 0;
                            if (sparseOrCompressed && (a.Length < 72 || U16(a, 32) < 72))
                                throw new InvalidDataException("Missing NTFS physical allocation size.");
                            long allocated = I64(a, sparseOrCompressed ? 64 : 40);
                            long capacity = I64(a, 40);
                            if (length < 0 || capacity < length || allocated < 0 || allocated > capacity ||
                                allocated > clusters * clusterSize || allocated % clusterSize != 0)
                                throw new InvalidDataException($"Invalid NTFS data sizes for record {id}.");
                            Size = length;
                            Allocated = allocated;
                        }
                        HasData = true;
                        break;
                }
            }
        }
    }

    internal sealed partial class Volume
    {
        internal IEnumerable<Entry> Read()
        {
            var runs = MftRuns();
            var block = AlignedBuffer(4 * 1024 * 1024);
            int run = 0;
            for (long offset = 0; offset < _mftLength;)
            {
                int count = (int)Math.Min(block.Length, _mftLength - offset);
                ReadStream(runs, ref run, offset, block.Span[..RoundToSector(count)]);
                for (int pos = 0; pos < count; pos += _recordSize)
                {
                    _token.ThrowIfCancellationRequested();
                    var entry = ParseDiskRecord((offset + pos) / _recordSize, block.Span.Slice(pos, _recordSize));
                    if (entry != null) yield return entry;
                }
                offset += count;
            }
        }

        internal IEnumerable<Entry> ReadMany(IReadOnlyCollection<long> ids)
        {
            foreach (long id in ids)
            {
                _token.ThrowIfCancellationRequested();
                if (id is < 0 or > IdMask) throw new ArgumentOutOfRangeException(nameof(ids));
                if (ReadOne(id) is { } entry) yield return entry;
            }
        }

        internal Entry? ReadOne(long id) => ParseRecord(id, GetRecord(id));

        private Entry? ParseDiskRecord(long id, Span<byte> record)
        {
            if (Prepare(record, _sectorSize, false) && MatchesId(record, id))
            {
                try { return ParseRecord(id, record); }
                catch (InvalidDataException) { /* Retry via NTFS below. */ }
            }
            // A raw read can race a live update. Confirm even an unexpected signature
            // through NTFS, so a stale extent cannot silently erase a block of files.
            return ReadOne(id);
        }

        private Entry? ParseRecord(long id, ReadOnlySpan<byte> record)
        {
            if (record.IsEmpty || (U16(record, 22) & 1) == 0 || I64(record, 32) != 0) return null;
            bool directory = (U16(record, 22) & 2) != 0;
            int links = U16(record, 18); // Extension lookups can reuse the base record's buffer.
            Fields fields = default;
            fields.Collect(record, id, _clusterSize, _clusters);
            if (fields.HasList && (fields.NameRank < 2 || !fields.HasInfo || (!directory && !fields.HasData)))
            {
                long reference = id | ((long)U16(record, 16) << 48);
                if (Extensions(record, reference, mft: false, out bool expectsData) is { } extensions)
                {
                    foreach (long extension in extensions)
                        fields.Collect(ExtensionRecord(extension, reference), id, _clusterSize, _clusters);
                }
                if (expectsData && !fields.HasData)
                    throw new InvalidDataException($"Missing listed NTFS data attribute for record {id}.");
            }
            // Reserved records and files pending final deletion can be in use without
            // any names. Named metadata files (including $MFT, ID 0) are valid entries.
            if (fields.Name == null)
            {
                if (id == Root || (id >= 16 && links != 0))
                    throw new InvalidDataException($"Missing NTFS name for record {id}.");
                return null;
            }
            if (id == Root && !directory) throw new InvalidDataException("Invalid NTFS root directory.");
            if (fields.HasContinuation && !fields.HasData)
                throw new InvalidDataException($"Missing first NTFS data extent for record {id}.");
            long unix = fields.Modified > 0 ? fields.Modified / TimeSpan.TicksPerSecond - 11644473600L : 0;
            return new Entry(id, id == Root ? 0 : fields.Parent, fields.Name, directory,
                directory ? 0 : fields.Size, directory ? 0 : fields.Allocated, unix, fields.Reparse);
        }
    }
}
