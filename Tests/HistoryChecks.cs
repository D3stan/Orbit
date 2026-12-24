using Orbit.Core;

public static class HistoryChecks
{
    private const long MiB = 1L << 20;
    private const long Root = 5;

    public static void Run(string volume)
    {
        Replace(current: false);
        long baseline = UnixDay() - 8;
        using (var db = Storage.Open(volume, true))
        using (var cmd = db.CreateCommand())
        {
            cmd.CommandText = "UPDATE history SET day = $baseline";
            cmd.Parameters.AddWithValue("$baseline", baseline);
            if (cmd.ExecuteNonQuery() == 0) throw new Exception("First snapshot recorded no folder history.");
        }

        long startDay = UnixDay();
        Replace(current: true);
        long endDay = UnixDay(); // Allow a replacement spanning UTC midnight.
        var result = Catalog.Growth(volume, days: 7, limit: 100);
        if (result.BaselineDay != baseline || result.CurrentDay < startDay || result.CurrentDay > endDay)
            throw new Exception($"Expected history days {baseline} and {startDay}..{endDay}, " +
                $"got {result.BaselineDay} and {result.CurrentDay}.");

        // The root total stays constant. Growing includes an unchanged 2 MiB subtree.
        var changes = result.Changes.ToDictionary(change => change.Path);
        Check("Growing", 4, 9);
        Check("Shrinking", 8, 5);
        Check("Removed", 6, 0);
        Check("Added", 0, 4);
        if (changes.Count != 0) throw new Exception($"Unexpected growth entries: {string.Join(", ", changes.Keys)}");

        void Check(string name, long previous, long current)
        {
            string path = Path.Combine(volume, name);
            var expected = new Change(path, previous * MiB, current * MiB, (current - previous) * MiB);
            if (!changes.Remove(path, out var actual) || actual != expected)
                throw new Exception($"Expected {expected}, got {actual?.ToString() ?? "no change"}.");
        }

        void Replace(bool current)
        {
            IndexWriter.Replace(volume, [
                Folder(Root, 0, Path.GetFileName(volume)),
                Folder(10, Root, "Growing"), Payload(20, 10, current ? 7 : 2),
                Folder(11, Root, "Shrinking"), Payload(21, 11, current ? 5 : 8),
                Folder(12, 10, "Stable"), Payload(22, 12, 2),
                current ? Folder(14, Root, "Added") : Folder(13, Root, "Removed"),
                current ? Payload(24, 14, 4) : Payload(23, 13, 6)
            ], null, () => 0, _ => { }, CancellationToken.None);
        }
    }

    private static long UnixDay() => DateTimeOffset.UtcNow.ToUnixTimeSeconds() / 86400;

    private static Entry Folder(long id, long parent, string name) =>
        new(id, parent, name, true, 0, 0, 1_600_000_000, false);

    private static Entry Payload(long id, long parent, long sizeMiB) =>
        new(id, parent, "payload.bin", false, sizeMiB * MiB, 4096, 1_600_000_000, false);
}
