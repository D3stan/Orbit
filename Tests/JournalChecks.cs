using System.Reflection;
using System.Text;
using Orbit.Core;
using static System.Buffers.Binary.BinaryPrimitives;

public static class JournalChecks
{
    private const BindingFlags PrivateStatic = BindingFlags.NonPublic | BindingFlags.Static;
    private const ulong JournalId = 0xFEDC_BA98_7654_3210, Serial = 0xABCD_1234_5678_90EF;
    private const uint Delete = 0x200, RenameOld = 0x1000, RenameNew = 0x2000;

    // ReadOnlySpan cannot be boxed for MethodInfo.Invoke, and ParseState returns a private struct.
    private delegate T StateParser<T>(ReadOnlySpan<byte> data, ulong serial);
    private delegate long PageParser(ReadOnlySpan<byte> page, long start, long end, HashSet<long> ids,
        CancellationToken token = default);

    public static void Run()
    {
        var state = typeof(Journal).GetMethod("ParseState", PrivateStatic)!;
        typeof(JournalChecks).GetMethod(nameof(CheckState), PrivateStatic)!.MakeGenericMethod(state.ReturnType)
            .CreateDelegate<Action<MethodInfo>>()(state);
        var parse = typeof(Journal).GetMethod("ParsePage", PrivateStatic)!.CreateDelegate<PageParser>();
        CheckChanges(parse);
        CheckInvalidPages(parse);
        CheckPreconditions();
    }

    private static void CheckState<T>(MethodInfo method) where T : struct
    {
        var parse = method.CreateDelegate<StateParser<T>>();
        var validate = typeof(T).GetMethod("Validate")!;
        object Field(T state, string name) => typeof(T).GetProperty(name)!.GetValue(state)!;

        foreach (int length in new[] { 56, 60, 80 })
        {
            var state = parse(StateData(length), Serial);
            Equal(new Cursor(JournalId, 500, Serial), (Cursor)Field(state, "Current"), "journal cursor");
            Equal(length == 56 ? 0 : 2, (ushort)Field(state, "MinMajor"), "minimum record version");
            Equal(length == 56 ? 0 : 4, (ushort)Field(state, "MaxMajor"), "maximum record version");
        }

        var start = new Cursor(JournalId, 100, Serial);
        var to = start with { NextUsn = 500 };
        foreach (var (first, lowest) in new[] { (100, 50), (50, 100) })
        {
            var state = parse(StateData(first: first, lowest: lowest), Serial);
            Equal(100L, (long)Field(state, "First"), "effective start of journal");
            var check = validate.CreateDelegate<Action<Cursor, Cursor>>(state);
            check(start, to);
            check(to, to);
            Invalid(() => check(start with { NextUsn = 99 }, to), "expired checkpoint");
            Invalid(() => check(start with { NextUsn = 0 }, to), "journal wrapped past zero");
            Invalid(() => check(start, to with { NextUsn = 501 }), "future endpoint");
            Invalid(() => check(start with { Serial = 1 }, to with { Serial = 1 }), "replaced volume");
            Invalid(() => check(start with { JournalId = 1 }, to with { JournalId = 1 }), "replaced journal");
        }

        foreach (int size in new[] { 0, 55, 57, 58, 59 })
            Invalid(() => parse(StateData()[..size], Serial), $"truncated state ({size} bytes)");
        foreach (var (first, lowest) in new[] { (-1, 0), (0, -1), (501, 0), (0, 501) })
            Invalid(() => parse(StateData(first: first, lowest: lowest), Serial), $"bounds {first}/{lowest}");
        foreach (var (min, max) in new (ushort, ushort)[] { (1, 3), (3, 2), (2, 5) })
            Invalid(() => parse(StateData(min: min, max: max), Serial), $"versions {min}–{max}");
    }

    private static byte[] StateData(int length = 80, long first = 0, long lowest = 0, ushort min = 2, ushort max = 4)
    {
        var data = new byte[80];
        WriteUInt64LittleEndian(data, JournalId);
        WriteInt64LittleEndian(data.AsSpan(8), first);
        WriteInt64LittleEndian(data.AsSpan(16), 500);
        WriteInt64LittleEndian(data.AsSpan(24), lowest);
        WriteUInt16LittleEndian(data.AsSpan(56), min);
        WriteUInt16LittleEndian(data.AsSpan(58), max);
        return data[..length];
    }

    private static void CheckChanges(PageParser parse)
    {
        const long start = 1L << 36, end = start + 640;
        const ulong renamed = 0xABCD_8000_1234_5678;
        var first = Page(start + 256,
            Named(2, start, ulong.MaxValue, Delete, "gone.txt"),
            Named(3, start + 128, renamed, RenameOld, "old.txt"));
        var ids = new HashSet<long>();
        long next = parse(first, start, end, ids);
        Equal(start + 256, next, "continuation USN including padding");
        if (!ids.SetEquals([0xFFFF_FFFF_FFFFL, 0x8000_1234_5678L]))
            throw new Exception("Expected 48-bit IDs for deletion and old rename before the page break");

        var last = Page(end + 128,
            Named(3, next, renamed, RenameNew, "新🚀.txt"),
            Named(2, next + 128, 0x0001_8000_1234_5678, Delete, "reused"),
            Extents(next + 256), Named(2, end, 99, Delete, "later"));
        Equal(end + 128, parse(last, next, end, ids), "continuation past requested end");
        if (!ids.SetEquals([0xFFFF_FFFF_FFFFL, 0x8000_1234_5678L, 0x1000_0000_0001L]))
            throw new Exception("Expected distinct MFT IDs across pages and exclusion of the end USN");

        ids.Clear();
        parse(last, next, next + 128, ids);
        Equal(0x8000_1234_5678L, ids.Single(), "new rename alone");
        ids.Clear();
        Cancelled(() => parse(first, start, end, ids, new CancellationToken(true)));
        Equal(0, ids.Count, "cancelled page changed the ID set");
    }

    private static void CheckInvalidPages(PageParser parse)
    {
        void Reject(byte[] page, string reason) => Invalid(() => parse(page, 100, 500, []), reason);
        byte[] Record(long usn = 100) => Named(2, usn, 7, Delete, "ab");
        Reject(new byte[7], "missing continuation");
        Reject(Page(200), "empty page");
        Reject(Page(100, Record()), "stalled continuation");
        Reject(Page(99, Record()), "backward continuation");
        Reject(Page(500, Record(), new byte[7]), "trailing partial record");
        Reject(Page(500, Record(99)), "USN before start");
        Reject(Page(500, Record(500)), "USN at continuation");
        Reject(Page(500, Record(), Record()), "duplicate USN");
        Reject(Page(500, Record(200), Record()), "decreasing USN");

        var unaligned = Named(2, 100, 7, Delete, "a")[..62];
        WriteInt32LittleEndian(unaligned, unaligned.Length);
        Reject(Page(500, unaligned), "unaligned record with valid name bounds");
        foreach (int length in new[] { -8, 0, 56, 72, int.MaxValue })
        {
            var record = Record();
            WriteInt32LittleEndian(record, length);
            Reject(Page(500, record), $"record length {length}");
        }
        foreach (ushort version in new ushort[] { 1, 5 })
        {
            var record = Record();
            WriteUInt16LittleEndian(record.AsSpan(4), version);
            Reject(Page(500, record), $"record version {version}");
        }
        foreach (var record in new[] { Named(3, 100, 7, Delete, "ab"), Extents(100) })
        {
            record[23] = 1;
            Reject(Page(500, record), "unmappable 128-bit ID");
        }
        foreach (ushort version in new ushort[] { 2, 3 })
        {
            int header = version == 2 ? 60 : 76;
            foreach (var (offset, bytes) in new[] { (-2, 4), (1, 2), (0, 3), (0, 6), (6, 0) })
            {
                var record = Named(version, 100, 7, Delete, "ab");
                WriteUInt16LittleEndian(record.AsSpan(header - 4), (ushort)bytes);
                WriteUInt16LittleEndian(record.AsSpan(header - 2), (ushort)(header + offset));
                Reject(Page(500, record), $"V{version} name offset +{offset}, length {bytes}");
            }
        }
        foreach (var (count, size) in new (ushort, ushort)[] { (1, 0), (1, 15), (2, 16), (65535, 65535) })
        {
            var record = Extents(100);
            WriteUInt16LittleEndian(record.AsSpan(60), count);
            WriteUInt16LittleEndian(record.AsSpan(62), size);
            Reject(Page(500, record), $"extent array {count} × {size}");
        }
    }

    private static void CheckPreconditions()
    {
        // An invalid drive guarantees even a regression in validation cannot open a volume.
        var start = new Cursor(JournalId, 100, Serial);
        var to = start with { NextUsn = 500 };
        Cancelled(() => Journal.Changed("", start, to, new CancellationToken(true)));
        foreach (var bad in new[] { start with { Serial = 1 }, start with { JournalId = 1 },
                     start with { NextUsn = -1 }, start with { NextUsn = 501 } })
            Invalid(() => Journal.Changed("", bad, to, default), $"invalid interval from {bad}");
    }

    private static byte[] Page(long next, params byte[][] records)
    {
        var page = new byte[8 + records.Sum(r => r.Length)];
        WriteInt64LittleEndian(page, next);
        int offset = 8;
        foreach (var record in records)
        {
            record.CopyTo(page, offset);
            offset += record.Length;
        }
        return page;
    }

    private static byte[] Named(ushort version, long usn, ulong reference, uint reason, string name)
    {
        ushort header = (ushort)(version == 2 ? 60 : 76);
        byte[] text = Encoding.Unicode.GetBytes(name);
        var record = new byte[(header + text.Length + 7) & ~7];
        WriteInt32LittleEndian(record, record.Length);
        WriteUInt16LittleEndian(record.AsSpan(4), version);
        WriteUInt64LittleEndian(record.AsSpan(8), reference);
        WriteUInt64LittleEndian(record.AsSpan(version == 2 ? 16 : 24), 5);
        WriteInt64LittleEndian(record.AsSpan(version == 2 ? 24 : 40), usn);
        WriteUInt32LittleEndian(record.AsSpan(version == 2 ? 40 : 56), reason);
        WriteUInt16LittleEndian(record.AsSpan(header - 4), (ushort)text.Length);
        WriteUInt16LittleEndian(record.AsSpan(header - 2), header);
        text.CopyTo(record, header);
        return record;
    }

    private static byte[] Extents(long usn)
    {
        var record = new byte[80];
        WriteInt32LittleEndian(record, record.Length);
        WriteUInt16LittleEndian(record.AsSpan(4), 4);
        WriteUInt64LittleEndian(record.AsSpan(8), 0xFFFF_1000_0000_0001);
        WriteInt64LittleEndian(record.AsSpan(40), usn);
        WriteUInt32LittleEndian(record.AsSpan(48), 1); // USN_REASON_DATA_OVERWRITE
        WriteUInt16LittleEndian(record.AsSpan(60), 1);
        WriteUInt16LittleEndian(record.AsSpan(62), 16);
        WriteInt64LittleEndian(record.AsSpan(72), 4096);
        return record;
    }

    private static void Invalid(Action action, string context)
    {
        try { action(); }
        catch (InvalidOperationException) { return; }
        throw new Exception($"Accepted {context}");
    }

    private static void Cancelled(Action action)
    {
        try { action(); }
        catch (OperationCanceledException) { return; }
        throw new Exception("Expected journal cancellation");
    }

    private static void Equal<T>(T expected, T actual, string context)
    {
        if (!EqualityComparer<T>.Default.Equals(expected, actual))
            throw new Exception($"{context}: expected {expected}, got {actual}");
    }
}
