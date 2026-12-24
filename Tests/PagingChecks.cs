using Orbit.Core;

public static class PagingChecks
{
    private const long Root = 5;

    public static void Run(string volume)
    {
        CheckUnindexed(volume);
        CheckPaths(volume);

        // These are index roots only. The host filesystem needn't support case-sensitive siblings.
        string upper = Path.Combine(volume, "Case");
        string lower = Path.Combine(volume, "case");
        if (StringComparer.OrdinalIgnoreCase.Equals(Storage.FileFor(upper), Storage.FileFor(lower)))
            throw new Exception("Case-distinct roots share an index file.");

        const string folder = "O'Brien 100%_東京";
        const long parent = 10;
        // Interleave sizes and reverse name order so ties must be broken by ID across pages.
        var files = Enumerable.Range(1, 1017)
            .Select(i => FileEntry(100 + i, parent, $"item-{1018 - i:D4}.bin", i % 3 * 1024))
            .ToArray();
        IndexWriter.Replace(upper, [Folder(Root, 0, "Case"), Folder(parent, Root, folder),
            FileEntry(11, Root, "outside.bin", 4096), .. files.Reverse()],
            null, () => 0, _ => { }, CancellationToken.None);
        IndexWriter.Replace(lower, [Folder(Root, 0, "case"), FileEntry(parent, Root, "other.bin", 7)],
            null, () => 0, _ => { }, CancellationToken.None);

        var roots = Catalog.Volumes();
        Equal((long)files.Length + 1, roots.Single(s => s.Volume == upper).Files, "upper root count");
        Equal(7L, roots.Single(s => s.Volume == lower).Bytes, "lower root bytes");
        Equal(Path.Combine(lower, "other.bin"), Catalog.Browse(lower).Single().Path, "lower root lookup");
        Equal(upper, Catalog.Get(upper + @"\", Root).Path, "root path with trailing separator");
        Equal(Path.Combine(upper, folder), Catalog.Get(upper, parent).Path, "upper root lookup");

        var expected = files.OrderByDescending(f => f.Size).ThenBy(f => f.Id).ToArray();
        const int pageSize = 500;
        for (int offset = 0; offset < expected.Length; offset += pageSize)
        {
            var page = Catalog.Browse(upper, parent, pageSize, offset);
            Equal(Math.Min(pageSize, expected.Length - offset), page.Count, $"page length at {offset}");
            for (int i = 0; i < page.Count; i++)
            {
                var entry = expected[offset + i];
                Equal((entry.Id, entry.Size, Path.Combine(upper, folder, entry.Name)),
                    (page[i].Id, page[i].Bytes, page[i].Path), $"child at {offset + i}");
            }
        }

        Equal(100, Catalog.Browse(upper, parent).Count, "default page size");
        Equal(expected[499].Id, Catalog.Browse(upper, parent, 1, 499).Single().Id, "single-row page");
        Equal(0, Catalog.Browse(upper, parent, pageSize, expected.Length).Count, "end of results");
        Equal(0, Catalog.Browse(upper, parent, pageSize, int.MaxValue).Count, "maximum offset");
        foreach (int limit in new[] { 0, -1, int.MinValue })
        {
            Equal(0, Catalog.Browse(upper, parent, limit).Count, $"browse limit {limit}");
            Equal(0, Catalog.Find(upper, "item", limit).Count, $"find limit {limit}");
            Equal(0, Catalog.InFolder(upper, parent, "item", limit).Count, $"folder limit {limit}");
        }
        Equal(1, Catalog.Find(upper, "item", 1).Count, "find limit");
        Equal(1, Catalog.InFolder(upper, parent, "item", 1).Count, "folder limit");
        Equal(3, Catalog.Tree(upper, Root, depth: 2, budget: 3).Values.Sum(items => items.Count), "tree budget");
    }

    private static void CheckUnindexed(string volume)
    {
        string[] Files() => Directory.GetFiles(Storage.Location).Order(StringComparer.Ordinal).ToArray();
        var before = Files();
        Missing(() => Catalog.Get(volume, Root), nameof(Catalog.Get));
        Missing(() => Catalog.Browse(volume), nameof(Catalog.Browse));
        Missing(() => Catalog.Find(volume, "item"), nameof(Catalog.Find));
        Missing(() => Catalog.InFolder(volume, Root, "item"), nameof(Catalog.InFolder));
        Missing(() => Catalog.Tree(volume, Root), nameof(Catalog.Tree));
        Missing(() => Catalog.Growth(volume), nameof(Catalog.Growth));

        void Missing(Action query, string name)
        {
            try { query(); }
            catch (FileNotFoundException)
            {
                if (!before.SequenceEqual(Files())) throw new Exception($"{name} changed the index directory.");
                return;
            }
            throw new Exception($"{name} accepted an unindexed folder.");
        }
    }

    private static void CheckPaths(string volume)
    {
        Equal("Z:", Storage.Normalize(@"z:\"), "drive root");
        Equal(Storage.FileFor("Z:"), Storage.FileFor("z:/"), "drive aliases");
        Equal(Storage.FileFor(volume), Storage.FileFor(Path.Combine(volume, "child", "..")), "folder aliases");
        foreach (string path in new[] { "", "relative", @"Z:relative", @"\rooted", @"\\server\share", @"\\?\Z:\folder" })
        {
            try { Storage.FileFor(path); }
            catch (ArgumentException) { continue; }
            throw new Exception($"Accepted invalid local path '{path}'.");
        }
    }

    private static Entry Folder(long id, long parent, string name) =>
        new(id, parent, name, true, 0, 0, 1_600_000_000, false);

    private static Entry FileEntry(long id, long parent, string name, long size) =>
        new(id, parent, name, false, size, size, 1_600_000_000, false);

    private static void Equal<T>(T expected, T actual, string context)
    {
        if (!EqualityComparer<T>.Default.Equals(expected, actual))
            throw new Exception($"{context}: expected {expected}, got {actual}.");
    }
}
