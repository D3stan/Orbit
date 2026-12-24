using Orbit.Core;

const long Root = 5;
const long Old = 1_600_000_000, Recent = 1_750_000_000;
const long Large = 5_000_000_000;
var sandbox = Directory.CreateDirectory(Path.Combine(Path.GetTempPath(), "opencode", $"orbit-{Guid.NewGuid():N}"));
var previous = Environment.GetEnvironmentVariable("ORBIT_INDEX_DIR");
Environment.SetEnvironmentVariable("ORBIT_INDEX_DIR", sandbox.CreateSubdirectory("index").FullName);
int failed = 0;
try
{
    Run("scan and refresh", ScanFolder);
    Run("search and stale folders", Queries);
    Run("incremental updates", Deltas);
    Run("cancellation and rollback", Cancellation);
    Run("journal parser", _ => JournalChecks.Run());
    Run("MFT parser and fragmented volumes", _ => MftChecks.Run());
    Run("daily history", HistoryChecks.Run);
    Run("unchanged day snapshot", Unchanged);
    Run("snapshot isolation on volume replacement", ReplacedVolume);
    Run("interrupted directory moves", MissingAncestor);
    Run("pagination and storage boundaries", PagingChecks.Run);
    Run("search beyond first page", BeyondFirstPage);
    return failed == 0 ? 0 : 1;
}
finally
{
    Environment.SetEnvironmentVariable("ORBIT_INDEX_DIR", previous);
    sandbox.Delete(recursive: true);
}

void Run(string name, Action<string> test)
{
    try
    {
        test(sandbox.CreateSubdirectory(name).FullName);
        Console.WriteLine($"PASS {name}");
    }
    catch (Exception e)
    {
        failed++;
        Console.Error.WriteLine($"FAIL {name}: {e}");
    }
}

static void ScanFolder(string volume)
{
    const string name = "O'Brien [100%]_東京 🚀.bin";
    var folder = Directory.CreateDirectory(Path.Combine(volume, "Sub Folder"));
    var original = Path.Combine(folder.FullName, name);
    File.WriteAllBytes(original, new byte[8193]);
    File.SetLastWriteTimeUtc(original, DateTimeOffset.FromUnixTimeSeconds(Old).UtcDateTime);
    File.WriteAllBytes(Path.Combine(volume, "zero.txt"), []);
    Scanner.Scan(volume, false, true, (_, _) => { }, CancellationToken.None);

    var summary = Catalog.Volumes().Single(s => s.Volume == volume);
    Equal(0L, summary.Skipped, "skipped paths");
    Equal(8193L, summary.Bytes, "scanned bytes");
    Equal(2L, summary.Files, "zero-byte file counts");
    Equal(null, IndexWriter.Checkpoint(volume), "folder scan has no journal");
    var sub = Catalog.Browse(volume).Single(i => i.IsDirectory);
    var file = Catalog.Browse(volume, sub.Id).Single();
    Equal(name, file.Name, "Unicode name");
    Equal(original, file.Path, "nested path");
    Equal(Old, file.ModifiedUtc, "Unix timestamp");
    Equal(file.Id, Catalog.Find(volume, "O'Brien").Single().Id, "quoted search");
    Totals(volume, sub.Id, 8193, file.Allocated, 1);
    Totals(volume, Root, 8193, summary.Allocated, 2);

    File.Delete(original);
    File.WriteAllBytes(Path.Combine(volume, "new.bin"), new byte[47]);
    Cancelled(() => Scanner.Scan(volume, false, true, (_, _) => { }, new CancellationToken(true)));
    Equal(original, Catalog.Find(volume, "東京").Single().Path, "cancelled scan preserves old snapshot");
    Scanner.Scan(volume, false, false, (_, _) => { }, CancellationToken.None);
    Equal(0, Catalog.Find(volume, "東京").Count(), "refresh removes old search hit");
    Equal(47L, Catalog.Find(volume, "new.bin").Single().Bytes, "refresh indexes new file");
    var refreshed = Catalog.Volumes().Single(s => s.Volume == volume);
    Totals(volume, Root, 47, refreshed.Allocated, 2);
    Totals(volume, Catalog.Browse(volume).Single(i => i.IsDirectory).Id, 0, 0, 0);
    var moved = volume + "-moved";
    Directory.Move(volume, moved);
    try
    {
        Scanner.Scan(volume, false, true, (_, _) => { }, CancellationToken.None);
        throw new Exception("A missing root must not replace the previous index.");
    }
    catch (DirectoryNotFoundException) { }
    Totals(volume, Root, 47, refreshed.Allocated, 2);
}

static void Queries(string volume)
{
    IndexWriter.Replace(volume, [
        Folder(Root, 0, Path.GetFileName(volume)),
        Folder(10, Root, "Cache-old"), Folder(11, Root, "Cache-new", Recent),
        Folder(12, Root, "Cache-small"),
        new(20, 10, "Cache_100%.dat", false, 500, 1024, Old, false),
        new(21, 11, "CacheX1000.dat", false, 700, 2048, Recent, false),
        new(22, 12, "other.txt", false, 20, 32, Old, false)
    ], null, () => 3, _ => { }, CancellationToken.None);

    Equal(3L, Catalog.Volumes().Single(s => s.Volume == volume).Skipped, "skipped count persisted");
    Equal(5, Catalog.Find(volume, "aChE").Count(), "case-insensitive substring");
    Equal(20L, Catalog.Find(volume, "_").Single().Id, "literal underscore");
    Equal(20L, Catalog.Find(volume, "%").Single().Id, "literal percent");
    Equal(0, Catalog.Find(volume, "' OR 1=1 --").Count(), "literal SQL-like query");
    Equal(11L, Catalog.Browse(volume, Root, 1).Single().Id, "largest child first");
    Equal(11L, Catalog.Find(volume, "", 1, foldersOnly: true).Single().Id, "largest folder");
    var stale = Catalog.Find(volume, "", minBytes: 500, beforeUtc: Recent, foldersOnly: true).Single();
    Equal(10L, stale.Id, "stale folder at minimum size, excluding recent folders and old files");
    Equal(Old, stale.ModifiedUtc, "folder timestamp");
    Equal(0, Catalog.Growth(volume).Changes.Count(), "no growth before a second day");
}

static void Deltas(string volume)
{
    var cursor = Seed(volume);
    Totals(volume, Root, Large + 17, 5120, 2);
    Totals(volume, 10, Large + 17, 5120, 2);
    Totals(volume, 12, Large, 4096, 1);
    Totals(volume, 11, 0, 0, 0);

    // Move a populated directory without supplying any of its unchanged descendants.
    cursor = cursor with { NextUsn = 200 };
    IndexWriter.Update(volume, [Folder(12, 11, "moved")], [], cursor, CancellationToken.None);
    Totals(volume, 10, 17, 1024, 1);
    Totals(volume, 11, Large, 4096, 1);
    Totals(volume, Root, Large + 17, 5120, 2);
    Equal(0, Catalog.Find(volume, "nested").Count(), "old folder name removed");
    var path = Path.Combine(volume, "B", "moved", "payload.bin");
    Equal(path, Catalog.Find(volume, "payload").Single().Path, "unchanged descendant follows move");
    var tree = Catalog.Tree(volume, Root);
    Equal(12L, tree[11].Single().Id, "new parent in tree");
    Equal(20L, tree[12].Single().Id, "leaf in tree");
    Equal(21L, tree[10].Single().Id, "old parent in tree");
    Equal(cursor, IndexWriter.Checkpoint(volume), "move checkpoint");

    cursor = cursor with { NextUsn = 300 };
    IndexWriter.Update(volume, [
        new(20, 12, "renamed.bin", false, 80, 128, Recent, false),
        new(22, 10, "added.bin", false, 30, 64, Recent, false)
    ], [21], cursor, CancellationToken.None);
    Equal(0, Catalog.Find(volume, "payload").Count(), "old file name removed");
    Equal(0, Catalog.Find(volume, "remove.me").Count(), "deleted file removed");
    Equal(20L, Catalog.Find(volume, "renamed").Single().Id, "rename preserves identity");
    Totals(volume, 10, 30, 64, 1);
    Totals(volume, 12, 80, 128, 1);
    Totals(volume, 11, 80, 128, 1);
    Totals(volume, Root, 110, 192, 2);
    var summary = Catalog.Volumes().Single(s => s.Volume == volume);
    Equal((110L, 192L, 2L), (summary.Bytes, summary.Allocated, summary.Files), "updated volume summary");

    cursor = cursor with { NextUsn = 400 };
    IndexWriter.Update(volume, [], [20, 12], cursor, CancellationToken.None);
    Totals(volume, 11, 0, 0, 0);
    Totals(volume, Root, 30, 64, 1);
    Equal(0, Catalog.Browse(volume, 11).Count(), "empty parent after deletion");
    Equal(cursor, IndexWriter.Checkpoint(volume), "delete checkpoint");
}

static void BeyondFirstPage(string volume)
{
    IEnumerable<Entry> Fixture()
    {
        yield return Folder(Root, 0, "Many");
        for (int i = 0; i < 501; i++)
        {
            yield return Folder(i + 10, Root, $"Sample {i}");
            yield return new(10_000 + i, i + 10, "payload.bin", false, 400, 4096, Old, false);
        }
        yield return new(60_001, Root, "sample target.txt", false, 1, 4096, Old, false);
    }
    IndexWriter.Replace(volume, Fixture(), null, () => 0, _ => { }, CancellationToken.None);
    Equal(60_001L, Catalog.Find(volume, "sample", 500, filesOnly:true).Single().Id, "apply file predicate before limit");
    Equal(60_001L, Catalog.InFolder(volume, Root, "target", 500).Single().Id, "query all direct children");
    Equal(0, Catalog.InFolder(volume, Root, "payload").Count, "exclude nested children");
}

static Cursor Seed(string volume)
{
    var cursor = new Cursor(ulong.MaxValue - 1, 100, ulong.MaxValue - 2);
    IndexWriter.Replace(volume, [
        Folder(Root, 0, Path.GetFileName(volume)), Folder(10, Root, "A"), Folder(11, Root, "B"),
        Folder(12, 10, "nested"),
        new(20, 12, "payload.bin", false, Large, 4096, Old, false),
        new(21, 10, "remove.me", false, 17, 1024, Old, false)
    ], cursor, () => 0, _ => { }, CancellationToken.None);
    Equal(cursor, IndexWriter.Checkpoint(volume), "full-width cursor round trip");
    return cursor;
}

static void Unchanged(string volume)
{
    var cursor = Seed(volume);
    using (var db = Storage.Open(volume, true))
    using (var cmd = db.CreateCommand())
    {
        cmd.CommandText = "UPDATE history SET day=day-1";
        cmd.ExecuteNonQuery();
    }
    IndexWriter.EnsureToday(volume, cursor, default);
    var result = Catalog.Growth(volume, 1);
    Equal(1L, result.CurrentDay - result.BaselineDay, "unchanged journal still snapshots on new UTC day");
    Equal(0, result.Changes.Count, "unchanged day has no deltas");
}

static void ReplacedVolume(string _)
{
    // The volume is a logical key in ORBIT_INDEX_DIR. No device is opened.
    const string volume = "Z:";
    var cursor = Seed(volume);
    using (var db = Storage.Open(volume, true))
    using (var cmd = db.CreateCommand())
    {
        cmd.CommandText = "UPDATE history SET day=day-1";
        cmd.ExecuteNonQuery();
    }
    IndexWriter.Replace(volume, [Folder(5, 0, "."), new(0, 5, "$MFT", false, 2048, 4096, Old, false)],
        cursor with { Serial = 1234 }, () => 0, _ => { }, default);
    Equal(0L, Catalog.Growth(volume, 1).BaselineDay, "drive serial change clears previous snapshots");
    Equal(2048L, Catalog.Get(volume, Root).Bytes, "root counts MFT");
    Equal(@"Z:\$MFT", Catalog.Get(volume, 0).Path, "file record 0");
}

static void MissingAncestor(string volume)
{
    var cursor = Seed(volume);
    var next = cursor with { NextUsn = cursor.NextUsn + 1 };
    void Reject(Action action)
    {
        try { action(); throw new Exception("Expected an inconsistent NTFS tree to be rejected"); }
        catch (IncompleteTreeException) { }
        Equal(cursor, IndexWriter.Checkpoint(volume), "old checkpoint intact");
        Equal(Large, Catalog.Get(volume, 20).Bytes, "unchanged subtree preserved");
    }
    Reject(() => IndexWriter.Update(volume, [Folder(12, 404, "moved")], [], next, default));
    Reject(() => IndexWriter.Replace(volume, [Folder(5, 0, "."), Folder(12, 404, "moved")], next, () => 0, _ => {}, default));
}

static void Cancellation(string volume)
{
    var cursor = Seed(volume);
    using var cancel = new CancellationTokenSource();
    IEnumerable<Entry> Interrupted()
    {
        yield return Folder(Root, 0, Path.GetFileName(volume));
        yield return Folder(99, Root, "partial");
        cancel.Cancel();
        yield return Folder(100, Root, "late");
    }

    Cancelled(() => IndexWriter.Replace(volume, Interrupted(), null, () => 0, _ => { }, cancel.Token));
    Equal(cursor, IndexWriter.Checkpoint(volume), "interrupted rebuild preserves checkpoint");
    Equal(0, Catalog.Find(volume, "partial").Count(), "no partial rebuild visible");
    Totals(volume, Root, Large + 17, 5120, 2);
    Cancelled(() => IndexWriter.Update(volume, [Folder(10, Root, "changed")], [20],
        cursor with { NextUsn = 200 }, cancel.Token));
    Equal(cursor, IndexWriter.Checkpoint(volume), "cancelled update preserves checkpoint");
    Equal(Path.Combine(volume, "A", "nested", "payload.bin"), Catalog.Find(volume, "payload").Single().Path,
        "cancelled update preserves names and files");
    Totals(volume, Root, Large + 17, 5120, 2);
}

static Entry Folder(long id, long parent, string name, long modified = Old) =>
    new(id, parent, name, true, 0, 0, modified, false);

static void Totals(string volume, long id, long bytes, long allocated, long files)
{
    var item = Catalog.Get(volume, id) ?? throw new Exception($"Missing item {id}");
    Equal((bytes, allocated, files), (item.Bytes, item.Allocated, item.Files), $"bytes, allocated, files for {item.Path}");
}

static void Cancelled(Action action)
{
    try { action(); }
    catch (OperationCanceledException) { return; }
    throw new Exception("Expected OperationCanceledException");
}

static void Equal<T>(T expected, T actual, string context)
{
    if (!EqualityComparer<T>.Default.Equals(expected, actual))
        throw new Exception($"{context}: expected {expected}, got {actual}");
}
