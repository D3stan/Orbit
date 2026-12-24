using System.Text;
using Orbit.Core;
using static System.Buffers.Binary.BinaryPrimitives;

public static class MftChecks
{
    private const long Mask = 0xffff_ffff_ffff, Parent = 0x8123_1234_5678;
    private const long Modified = 1_690_000_000;
    private const int Data = 0x80, List = 0x20;

    public static void Run()
    {
        foreach (var (sector, record, stride) in new[]
                 { (512, 1024, 512), (4096, 1024, 512), (4096, 4096, 512), (4096, 4096, 4096) })
            Fragmented(sector, record, stride);
        BlockBoundary();
        Bulk();
        InvalidMetadata();
        var cancelled = new CancellationToken(true);
        Throws<OperationCanceledException>(() => MftReader.Read("", cancelled).Any());
        Throws<OperationCanceledException>(() => MftReader.ReadMany("", [5], cancelled).Any());
        Throws<ArgumentOutOfRangeException>(() => MftReader.ReadOne("", Mask + 1));
        Check(!MftReader.ReadMany("", [], default).Any(), "empty batch");
    }

    private static void Fragmented(int sector, int size, int stride)
    {
        var disk = new Disk(sector, size, stride);
        int length = size * 25, clusters = (length + sector - 1) / sector;
        var list = Reference(Data, 15, 5);
        list.CopyTo(disk.Bytes, 6 * sector);
        disk.Set(0, 1, Name("$MFT"), Nonresident(List, list.Length, sector, 0, 0, [0x11, 1, 6]),
            Nonresident(Data, length, clusters * sector, 0, 4, [0x11, 3, 40, 0x11, 2, 226]));
        disk.Set(15, 1, Nonresident(Data, 0, 0, 5, clusters - 1, [0x11, (byte)(clusters - 5), 70]));
        WriteInt64LittleEndian(disk.Records[15].AsSpan(32), Ref(0));
        disk.Set(5, 3, Name("."));
        disk.Set(8, 1, Name("$BadClus"), Resident(Data, new byte[13], "BAD"), Resident(Data, []));
        disk.Set(11, 3, Name("$Extend"));
        disk.Set(12, 1); // Reserved record without a name.
        var unicode = new string('a', 187) + "東京💫";
        disk.Set(17, 1, Info(0x400), Name("DOS~1", 2), Name(unicode), Resident(Data, [1, 2, 3]));
        disk.Set(18, 3, Name("link"), Resident(0xc0, [1]), Resident(Data, [9]));
        disk.Set(19, 1, Name("compressed"), Nonresident(Data, 9000, 16384, 0, 3, [], 1, 4096));
        disk.Set(20, 1, Info(), Resident(List, [.. Reference(0x30, 21), .. Reference(Data, 21)]));
        disk.Set(21, 1, Name("external"), Resident(Data, [1, 2]));
        WriteInt64LittleEndian(disk.Records[21].AsSpan(32), Ref(20));
        disk.Set(22, 1, Name("sparse"), Nonresident(Data, 1L << 40, 1L << 40, 0, 0, [], 0x8000, 0));
        disk.Set(23, 0, Name("deleted"));
        disk.Set(24, 1, Name("tail"), Nonresident(Data, 4097, 8192, 0, 1, []));

        // Build the disk independently of the parser. Split a record across two runs,
        // use a negative relative LCN, then restart LCN at zero in another FILE record.
        var stream = new byte[clusters * sector];
        for (int i = 0; i < 25; ++i)
        {
            if (!disk.Records.ContainsKey(i)) disk.Set(i, 0);
            disk.Records[i].CopyTo(stream, i * size);
        }
        stream[18 * size + stride - 1] ^= 1; // Torn record, fetch the consistent copy via FSCTL.
        stream[19 * size] = 0;               // Unexpected signature must also be retried.
        stream.AsSpan(0, 3 * sector).CopyTo(disk.Bytes.AsSpan(40 * sector));
        stream.AsSpan(3 * sector, 2 * sector).CopyTo(disk.Bytes.AsSpan(10 * sector));
        stream.AsSpan(5 * sector).CopyTo(disk.Bytes.AsSpan(70 * sector));
        var volume = new MftReader.Volume(disk, default);
        var entries = volume.Read().ToDictionary(x => x.Id);
        Check(entries.Count == 10 && entries[0].Size == length && entries[0].Name == "$MFT", "metadata");
        Check(entries[5] is { ParentId: 0, IsDirectory: true } && entries[11].IsDirectory, "directories");
        Check(entries[8] is { Size: 0, Allocated: 0 }, "ignore named stream");
        Check(entries[17] == new Entry(17, 5, unicode, false, 3, 0, Modified, true), "name, USA and resident data");
        Check(entries[18] is { IsDirectory: true, Reparse: true, Size: 0, Allocated: 0 }, "reparse directory");
        Check(entries[19] is { Size: 9000, Allocated: 4096 }, "physical compressed allocation");
        Check(entries[20] is { Name: "external", Size: 2 }, "resident attribute list");
        Check(entries[22].Size == 1L << 40 && entries[22].Allocated == 0, "sparse allocation");
        Check(entries[24] is { Size: 4097, Allocated: 8192 }, "end of MFT");
        Check(disk.Requests.SequenceEqual(new long[] { 0, 15, 18, 19, 21 }), "batched reads and retries");
        Check(volume.ReadMany([0, 5, 8, 11, 12, 15, 17, 18, 19, 20, 21, 22, 23, 24]).SequenceEqual(entries.Values),
            "bulk and full reads agree");
        disk.Records[15][16] ^= 1;
        disk.UseRecordSequence = true; // FSCTL agrees with the new record, the attribute list is stale.
        Throws<InvalidDataException>(() => volume.Read().Any());
        disk.Records[21][38] ^= 1;
        Throws<InvalidDataException>(() => volume.ReadOne(20));
        disk.Set(21, 1, Name("external"));
        WriteInt64LittleEndian(disk.Records[21].AsSpan(32), Ref(20));
        Throws<InvalidDataException>(() => volume.ReadOne(20)); // Attribute list promises data.
    }

    private static void BlockBoundary()
    {
        const int cluster = 4096, size = 1024, length = 4 * 1024 * 1024 + size;
        var disk = new Disk(512, size, 512, cluster, 1100) { Count = length / size };
        disk.Set(0, 1, Name("$MFT"), Nonresident(Data, length, 1025 * cluster, 0, 1024,
            [0x12, 0x00, 0x04, 40, 0x11, 1, 226]));
        disk.Set(5, 3, Name("."));
        disk.Set(4096, 1, Name("after block"), Resident(Data, [7, 8]));
        for (int id = 0; id < 4096; ++id)
        {
            if (!disk.Records.ContainsKey(id)) disk.Set(id, 0);
            disk.Records[id].CopyTo(disk.Bytes, 40 * cluster + id * size);
        }
        disk.Records[4096].CopyTo(disk.Bytes, 10 * cluster);
        var files = new MftReader.Volume(disk, default).Read().ToArray();
        Check(files.Length == 3 && files[^1] is { Id: 4096, Name: "after block", Size: 2 }, "4 MiB boundary");
        Check(disk.Requests.SequenceEqual(new long[] { 0 }), "no per-record calls on the sequential path");
    }

    private static void Bulk()
    {
        const long id = 0xffff_8000_0000;
        var disk = new Disk(512, 1024, 512) { Count = id + 1, Clusters = 1L << 50 };
        disk.Set(5, 3, Name("."));
        disk.Set(16, 0, Name("deleted"));
        disk.Set(id, 1, Name("current", 1, Parent), Info(), Resident(Data, [123]));
        // An FSCTL may return an already restored record; leave the saved words unchanged.
        disk.Records[id][510] = disk.Records[id][511] = 0;
        disk.Records[id][1022] = disk.Records[id][1023] = 0;
        using var cancel = new CancellationTokenSource();
        var volume = new MftReader.Volume(disk, cancel.Token);
        var latest = volume.ReadMany([16, 17, id, Mask]).Single();
        Check(latest == new Entry(id, Parent, "current", false, 1, 0, Modified, false), "48-bit IDs");
        Check(disk.Requests.SequenceEqual(new long[] { 16, 17, id }), "past EOF and earlier FSCTL result");
        disk.Records[id][16] ^= 1;
        Throws<InvalidDataException>(() => volume.ReadOne(id)); // FSCTL reference and record sequence disagree.
        Throws<ArgumentOutOfRangeException>(() => volume.ReadMany([-1]).Any());
        using var enumerator = volume.ReadMany([5, id]).GetEnumerator();
        Check(enumerator.MoveNext(), "first lookup");
        cancel.Cancel();
        Throws<OperationCanceledException>(() => enumerator.MoveNext());
    }

    private static void InvalidMetadata()
    {
        var disk = new Disk(512, 1024, 512);
        var volume = new MftReader.Volume(disk, default);
        foreach (var pairs in new byte[][]
                 { [0x11, 50, 39], [0x01, 50], [0x11, 0, 40], [0x11, 49, 40], [0x11, 50, 120],
                     [0x11, 25, 40, 0x11, 25, 4], [0x88, 50, 40], [0x11, 25, 40, 0x11, 25, 216] })
        {
            disk.Set(0, 1, Nonresident(Data, 25600, 25600, 0, 49, pairs));
            Throws<InvalidDataException>(() => volume.Read().Any());
        }
        disk.Set(0, 1, Nonresident(Data, 25600, 25600, 0, 49, [0x11, 50, 40]));
        disk.ShortRead = true;
        Throws<EndOfStreamException>(() => volume.Read().Any());
        disk.Set(17, 1, Name("mixed fixups"));
        disk.Records[17][510] = disk.Records[17][511] = 0;
        Throws<InvalidDataException>(() => volume.ReadOne(17));
        disk.Set(17, 1, Name("bad"), Nonresident(Data, 1, -1, 0, 0, []));
        Throws<InvalidDataException>(() => volume.ReadOne(17));
        disk.Set(17, 1, Name("bad"), Resident(List, new byte[32]));
        Throws<InvalidDataException>(() => volume.ReadOne(17));
        disk.Records[17][60] = 0; // First attribute length zero.
        Throws<InvalidDataException>(() => volume.ReadOne(17));
        disk.ShortControl = true;
        Throws<InvalidDataException>(() => volume.ReadOne(17));
        disk.Clusters = long.MaxValue;
        Throws<InvalidDataException>(() => new MftReader.Volume(disk, default));
    }

    private static long Ref(long id) => id | (0x8001L << 48);

    private static byte[] Reference(int type, long id, long vcn = 0)
    {
        byte[] a = new byte[32];
        WriteInt32LittleEndian(a, type);
        a[4] = 32;
        WriteInt64LittleEndian(a.AsSpan(8), vcn);
        WriteInt64LittleEndian(a.AsSpan(16), Ref(id));
        return a;
    }

    private static byte[] Info(int flags = 0)
    {
        byte[] b = new byte[72];
        WriteInt64LittleEndian(b.AsSpan(8), DateTimeOffset.FromUnixTimeSeconds(Modified).ToFileTime());
        WriteInt32LittleEndian(b.AsSpan(32), flags);
        return Resident(0x10, b);
    }

    private static byte[] Name(string text, byte kind = 1, long parent = 5)
    {
        byte[] n = new byte[66 + 2 * text.Length];
        WriteInt64LittleEndian(n, Ref(parent));
        n[64] = (byte)text.Length;
        n[65] = kind;
        Encoding.Unicode.GetBytes(text, n.AsSpan(66));
        return Resident(0x30, n);
    }

    private static byte[] Resident(int type, byte[] value, string stream = "")
    {
        int start = (24 + 2 * stream.Length + 7) & ~7;
        byte[] a = new byte[(start + value.Length + 7) & ~7];
        WriteInt32LittleEndian(a, type);
        WriteInt32LittleEndian(a.AsSpan(4), a.Length);
        a[9] = (byte)stream.Length;
        a[10] = 24;
        Encoding.Unicode.GetBytes(stream, a.AsSpan(24));
        WriteInt32LittleEndian(a.AsSpan(16), value.Length);
        a[20] = (byte)start;
        value.CopyTo(a, start);
        return a;
    }

    private static byte[] Nonresident(int type, long length, long allocation, long first, long last,
        byte[] pairs, ushort flags = 0, long physical = 0)
    {
        int start = flags == 0 ? 64 : 72;
        byte[] a = new byte[(start + pairs.Length + 8) & ~7];
        WriteInt32LittleEndian(a, type);
        WriteInt32LittleEndian(a.AsSpan(4), a.Length);
        a[8] = 1;
        WriteUInt16LittleEndian(a.AsSpan(12), flags);
        WriteInt64LittleEndian(a.AsSpan(16), first);
        WriteInt64LittleEndian(a.AsSpan(24), last);
        a[32] = (byte)start;
        WriteInt64LittleEndian(a.AsSpan(40), allocation);
        WriteInt64LittleEndian(a.AsSpan(48), length);
        WriteInt64LittleEndian(a.AsSpan(56), length);
        if (flags != 0) WriteInt64LittleEndian(a.AsSpan(64), physical);
        pairs.CopyTo(a, start);
        return a;
    }

    // No volume handle: simulate both DeviceIoControl replies and independent raw reads.
    private sealed class Disk(int sector, int size, int stride, int cluster = 0, int capacity = 128) : MftReader.IDevice
    {
        public readonly byte[] Bytes = new byte[capacity * Math.Max(sector, cluster)];
        public readonly Dictionary<long, byte[]> Records = [];
        public readonly List<long> Requests = [];
        public long Count = 25, Clusters = capacity;
        public bool ShortRead, ShortControl, UseRecordSequence;

        public void Set(long id, byte flags, params byte[][] attributes)
        {
            var record = Records[id] = new byte[size];
            "FILE"u8.CopyTo(record);
            record[4] = 48;
            record[6] = (byte)(size / stride + 1);
            WriteUInt16LittleEndian(record.AsSpan(16), 0x8001);
            record[18] = 1;
            int pos = (48 + record[6] * 2 + 7) & ~7;
            record[20] = (byte)pos;
            record[22] = flags;
            WriteInt32LittleEndian(record.AsSpan(28), size);
            WriteInt32LittleEndian(record.AsSpan(44), unchecked((int)id));
            foreach (var a in attributes) { a.CopyTo(record, pos); pos += a.Length; }
            WriteInt32LittleEndian(record.AsSpan(pos), -1);
            WriteInt32LittleEndian(record.AsSpan(24), pos + 8);
            WriteUInt16LittleEndian(record.AsSpan(48), 0xbeef);
            for (int n = 1; n <= size / stride; ++n)
            {
                var word = record.AsSpan(stride * n - 2, 2);
                word.CopyTo(record.AsSpan(48 + 2 * n));
                WriteUInt16LittleEndian(word, 0xbeef);
            }
        }

        public int Control(uint code, byte[]? input, byte[] output)
        {
            if (code == 0x90064)
            {
                WriteInt64LittleEndian(output.AsSpan(16), Clusters);
                WriteInt32LittleEndian(output.AsSpan(40), sector);
                WriteInt32LittleEndian(output.AsSpan(44), Math.Max(sector, cluster));
                WriteInt32LittleEndian(output.AsSpan(48), size);
                WriteInt64LittleEndian(output.AsSpan(56), Count * size);
                WriteInt64LittleEndian(output.AsSpan(64), 40);
                return 96;
            }
            Check(code == 0x90068, "unexpected FSCTL");
            long id = ReadInt64LittleEndian(input);
            Requests.Add(id);
            if (!Records.ContainsKey(id)) id = Records.Keys.Where(x => x < id && Records[x][22] != 0).Max();
            WriteInt64LittleEndian(output, Ref(id));
            if (UseRecordSequence) Records[id].AsSpan(16, 2).CopyTo(output.AsSpan(6));
            WriteInt32LittleEndian(output.AsSpan(8), size);
            Records[id].CopyTo(output, 12);
            return ShortControl ? 11 : 12 + size;
        }

        public int Read(Span<byte> destination, long position)
        {
            Check(position % sector == 0 && destination.Length % sector == 0, "sector alignment");
            if (ShortRead) return 23;
            int count = Math.Min(sector * 2, destination.Length);
            Bytes.AsSpan((int)position, count).CopyTo(destination);
            return count;
        }
    }

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new Exception($"MFT: {message}");
    }

    private static void Throws<T>(Action action) where T : Exception
    {
        try { action(); }
        catch (T) { return; }
        throw new Exception($"MFT: expected {typeof(T).Name}");
    }
}
