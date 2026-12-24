using System.Diagnostics;
using Orbit.Core;

const int Root = 5, Branches = 64, Batch = 100;
const long Timestamp = 1_750_000_000;
int count = 100_000;
if (args.Length > 1 || args.Length == 1 && (!int.TryParse(args[0], out count) || count is < 100_000 or > 4_000_000))
{
    Console.Error.WriteLine("Usage: dotnet run -c Release --project Bench -- [100000..4000000]");
    return 2;
}

// Each group consumes one folder and twelve files. Spread leftover records over the first groups.
int groups = Math.DivRem(count - 1 - Branches, 13, out int extra);
int direct = groups - groups * 15 / 100;
var expected = new Totals[Branches];
var sandbox = Directory.CreateDirectory(Path.Combine(Path.GetTempPath(), "opencode", $"orbit-bench-{Guid.NewGuid():N}"));
var previous = Environment.GetEnvironmentVariable("ORBIT_INDEX_DIR");
string volume = Path.Combine(sandbox.FullName, "Synthetic");
using var process = Process.GetCurrentProcess();
try
{
    Environment.SetEnvironmentVariable("ORBIT_INDEX_DIR", sandbox.FullName);
    Console.WriteLine($"Synthetic index: {count:N0} records, {groups:N0} groups ({groups - direct:N0} nested)");
    var cursor = new Cursor(123, 1000, 456);
    var timer = Stopwatch.StartNew();
    IndexWriter.Replace(volume, Generate(), cursor, () => 0, _ => { }, CancellationToken.None);
    Report("IndexWriter.Replace (including generation)", timer);
    Validate(cursor);

    // Change one file in each of 100 distinct groups, including the deepest group.
    var changes = new Entry[Batch];
    for (int i = 0; i < Batch; i++)
    {
        int group = groups - 1 - i * groups / Batch;
        var file = FileEntry(group, 1);
        long growth = (i + 1) * 4096;
        changes[i] = file with { Name = "updated-" + file.Name, Size = file.Size + growth,
            Allocated = file.Allocated + growth, ModifiedUtc = Timestamp + 1 };
        expected[Branch(group)] += new Totals(growth, growth, 0);
    }
    cursor = cursor with { NextUsn = cursor.NextUsn + Batch };
    timer.Restart();
    IndexWriter.Update(volume, changes, [], cursor, CancellationToken.None);
    Report($"IndexWriter.Update ({Batch} files)", timer);
    Validate(cursor);

    timer.Restart();
    var tree = Catalog.Tree(volume, Root);
    Report("Catalog.Tree (root)", timer);
    foreach (var branch in tree[Root]) CheckBranch(branch);
    if (!tree[Root].Any()) throw new InvalidDataException("Tree has no root children.");

    timer.Restart();
    var branches = Catalog.Browse(volume, Root, Branches).ToArray();
    Report("Catalog.Browse (root)", timer);
    Equal(Branches, branches.Select(b => b.Id).Distinct().Count(), "distinct branches");
    foreach (var branch in branches) CheckBranch(branch);

    timer.Restart();
    var hits = Catalog.Find(volume, "updated-", Batch + 1).ToDictionary(item => item.Id);
    Report("Catalog.Find (updated files)", timer);
    Equal(Batch, hits.Count, "search result count");
    foreach (var file in changes)
    {
        var hit = hits[file.Id];
        Equal((file.Name, file.ParentId, file.Size, file.Allocated, file.ModifiedUtc),
            (hit.Name, hit.ParentId, hit.Bytes, hit.Allocated, hit.ModifiedUtc), $"search hit {file.Id}");
    }
    int last = groups - 1;
    Equal(Path.Combine(volume, $"branch-{Branch(last):D2}", $"group-{last - direct:D6}",
        $"group-{last:D6}", changes[0].Name), hits[changes[0].Id].Path, "deep path");
    long disk = sandbox.EnumerateFiles("*", SearchOption.AllDirectories).Sum(f => f.Length);
    process.Refresh();
    Console.WriteLine($"PASS | index: {disk:N0} bytes ({disk / 1048576d:F2} MiB) | peak working set: {process.PeakWorkingSet64 / 1048576d:F2} MiB");
    return 0;
}
catch (Exception e)
{
    Console.Error.WriteLine($"FAIL: {e}");
    return 1;
}
finally
{
    Environment.SetEnvironmentVariable("ORBIT_INDEX_DIR", previous);
    sandbox.Delete(recursive: true);
}

// Group numbers from 'direct' onward are children of the first groups in order.
int Branch(int group) => (group % direct) % Branches;
static long GroupId(int group) => 1000L + 16L * group;

static Entry FileEntry(int group, int number)
{
    long id = GroupId(group) + number;
    long size = 1 + id * 7919 % 1_048_576;
    return new(id, GroupId(group), $"file-{id:D8}.bin", false, size, (size + 4095) / 4096 * 4096, Timestamp, false);
}

IEnumerable<Entry> Generate()
{
    yield return new(Root, 0, "Synthetic", true, 0, 0, Timestamp, false);
    for (int b = 0; b < Branches; b++)
        yield return new(Root + 1 + b, Root, $"branch-{b:D2}", true, 0, 0, Timestamp, false);
    for (int g = 0; g < groups; g++)
    {
        int branch = Branch(g);
        long parent = g < direct ? Root + 1 + branch : GroupId(g - direct);
        yield return new(GroupId(g), parent, $"group-{g:D6}", true, 0, 0, Timestamp, false);
        for (int n = 1; n <= (g < extra ? 13 : 12); n++)
        {
            var file = FileEntry(g, n);
            expected[branch] += new Totals(file.Size, file.Allocated, 1);
            yield return file;
        }
    }
}

void Validate(Cursor cursor)
{
    Equal(cursor, IndexWriter.Checkpoint(volume), "checkpoint");
    var total = expected.Aggregate((a, b) => a + b);
    Equal((long)count - 1 - Branches - groups, total.Files, "generated files");
    var root = Catalog.Get(volume, Root) ?? throw new InvalidDataException("Missing root.");
    Equal(total, new Totals(root.Bytes, root.Allocated, root.Files), "root totals");
    var summary = Catalog.Volumes().Single();
    Equal(total, new Totals(summary.Bytes, summary.Allocated, summary.Files), "volume totals");
}

void CheckBranch(Item branch) => Equal(expected[branch.Id - Root - 1],
    new Totals(branch.Bytes, branch.Allocated, branch.Files), branch.Name);

static void Equal<T>(T expected, T actual, string label)
{
    if (!EqualityComparer<T>.Default.Equals(expected, actual))
        throw new InvalidDataException($"{label}: expected {expected}, got {actual}");
}

static void Report(string operation, Stopwatch timer)
{
    timer.Stop();
    Console.WriteLine($"{operation}: {timer.Elapsed.TotalMilliseconds:N2} ms");
}

readonly record struct Totals(long Bytes, long Allocated, long Files)
{
    public static Totals operator +(Totals a, Totals b) =>
        new(a.Bytes + b.Bytes, a.Allocated + b.Allocated, a.Files + b.Files);
}
