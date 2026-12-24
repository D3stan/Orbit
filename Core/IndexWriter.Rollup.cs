using Microsoft.Data.Sqlite;

namespace Orbit.Core;

public static partial class IndexWriter
{
    // One accumulator per directory, even if its children precede its MFT record.
    // Parent stays null for a missing directory, e.g. one removed during a live scan.
    private sealed class Folder
    {
        public long? Parent;
        public int Pending;
        public long Bytes, Disk, Files;
        public long Latest = long.MinValue;

        public void Add(long bytes, long disk, long latest, long files)
        {
            checked
            {
                Bytes += bytes;
                Disk += disk;
                Files += files;
            }
            Latest = Math.Max(Latest, latest);
        }
    }

    private static List<long> Load(SqliteTransaction tx, IEnumerable<Entry> entries, Action<long> progress,
        CancellationToken token)
    {
        var folders = new Dictionary<long, Folder>();
        Folder Get(long id)
        {
            if (!folders.TryGetValue(id, out var folder)) folders.Add(id, folder = new Folder());
            return folder;
        }

        long count = 0;
        using (var insert = new NodeInsert(tx, replace: false))
        {
            foreach (var entry in entries)
            {
                token.ThrowIfCancellationRequested();
                insert.Add(entry);
                if (entry.IsDirectory)
                {
                    var folder = Get(entry.Id);
                    folder.Parent = entry.Id == Root ? 0 : entry.ParentId;
                    folder.Add(entry.Size, entry.Allocated, entry.ModifiedUtc, 0);
                    if (entry.Id != Root) Get(entry.ParentId);
                }
                else Get(entry.ParentId).Add(entry.Size, entry.Allocated, entry.ModifiedUtc, 1);
                if (++count % 16384 == 0) progress(count);
            }
        }
        if (count % 16384 != 0) progress(count);
        token.ThrowIfCancellationRequested();
        if (count == 0) throw new DirectoryNotFoundException("The scan root is missing or inaccessible.");
        if (!folders.TryGetValue(Root, out var root) || root.Parent != 0)
            throw new InvalidDataException("Could not read the root directory. The previous index was preserved.");

        var missing = new List<long>();
        using var update = Command(tx, "UPDATE nodes SET bytes=$bytes,disk=$disk,latest=$latest,files=$files WHERE id=$id");
        var key = update.Parameters.Add("$id", SqliteType.Integer);
        var bytes = update.Parameters.Add("$bytes", SqliteType.Integer);
        var disk = update.Parameters.Add("$disk", SqliteType.Integer);
        var latest = update.Parameters.Add("$latest", SqliteType.Integer);
        var files = update.Parameters.Add("$files", SqliteType.Integer);
        update.Prepare();
        foreach (long id in BottomUp(folders, token))
        {
            var folder = folders[id];
            if (folder.Parent is null) { missing.Add(id); continue; }
            if (id != Root)
                folders[folder.Parent.Value].Add(folder.Bytes, folder.Disk, folder.Latest, folder.Files);
            key.Value = id;
            bytes.Value = folder.Bytes;
            disk.Value = folder.Disk;
            latest.Value = folder.Latest;
            files.Value = folder.Files;
            update.ExecuteNonQuery();
        }
        return missing;
    }

    // Only queue a parent after every affected child has been processed. This also
    // handles arbitrary depth without recursion and detects disconnected cycles.
    private static IEnumerable<long> BottomUp(Dictionary<long, Folder> folders, CancellationToken token)
    {
        foreach (var (id, folder) in folders)
        {
            token.ThrowIfCancellationRequested();
            if (id != Root && folder.Parent is long parent) folders[parent].Pending++;
        }
        var ready = new Queue<long>();
        foreach (var (id, folder) in folders)
            if (folder.Pending == 0) ready.Enqueue(id);
        int remaining = folders.Count;
        while (ready.TryDequeue(out long id))
        {
            token.ThrowIfCancellationRequested();
            yield return id;
            --remaining;
            if (id != Root && folders[id].Parent is long parent && --folders[parent].Pending == 0)
                ready.Enqueue(parent);
        }
        if (remaining != 0) throw new InvalidDataException("Cycle in indexed parent directories.");
    }

    private static bool ApplyChanges(SqliteTransaction tx, IEnumerable<Entry> changed, IEnumerable<long> deleted,
        HashSet<long> seeds, CancellationToken token)
    {
        bool rebuildPaths = false;
        using var old = Command(tx, """
            SELECT parent,dir,CASE WHEN dir=1 AND bytes>=1048576 THEN name END FROM nodes WHERE id=$id
            """);
        var key = old.Parameters.Add("$id", SqliteType.Integer);
        old.Prepare();
        void TrackPrevious(long id, Entry? current)
        {
            key.Value = id;
            using var row = old.ExecuteReader();
            if (!row.Read()) return;
            long parent = row.GetInt64(0);
            if (id != Root) seeds.Add(parent);
            if (!row.GetBoolean(1)) return;
            seeds.Add(id);
            // Only folders in the snapshot can have untouched descendants with saved paths.
            if (!row.IsDBNull(2) && (current is not { IsDirectory: true } || current.ParentId != parent ||
                current.Name != row.GetString(2)))
                rebuildPaths = true;
        }

        using var remove = Command(tx, "DELETE FROM nodes WHERE id=$id");
        var deletedKey = remove.Parameters.Add("$id", SqliteType.Integer);
        remove.Prepare();
        foreach (long id in deleted)
        {
            token.ThrowIfCancellationRequested();
            if (id == Root) throw new InvalidDataException("Cannot delete the volume root.");
            TrackPrevious(id, null);
            deletedKey.Value = id;
            remove.ExecuteNonQuery();
        }
        using var insert = new NodeInsert(tx, replace: true);
        foreach (var entry in changed)
        {
            token.ThrowIfCancellationRequested();
            TrackPrevious(entry.Id, entry);
            insert.Add(entry);
            if (entry.Id != Root) seeds.Add(entry.ParentId);
            if (entry.IsDirectory) seeds.Add(entry.Id);
        }
        return rebuildPaths;
    }

    private static Dictionary<long, Folder> Ancestors(SqliteTransaction tx, HashSet<long> seeds, CancellationToken token)
    {
        using var lookup = Command(tx, "SELECT parent FROM nodes WHERE id=$id AND dir=1");
        var key = lookup.Parameters.Add("$id", SqliteType.Integer);
        lookup.Prepare();
        var folders = new Dictionary<long, Folder>();
        foreach (long seed in seeds)
        {
            long id = seed;
            while (!folders.ContainsKey(id))
            {
                token.ThrowIfCancellationRequested();
                key.Value = id;
                var folder = new Folder { Parent = lookup.ExecuteScalar() as long? };
                folders.Add(id, folder);
                if (id == Root || folder.Parent is null) break;
                id = folder.Parent.Value;
            }
        }
        return folders;
    }

    // Wait until moves have been applied so children moved out of a removed
    // directory survive. Never leave unreachable rows for Catalog.Find to return.
    private static long Prune(SqliteTransaction tx, List<long> missing, CancellationToken token)
    {
        if (missing.Count == 0) return 0;
        using var remove = Command(tx, Schema.DeleteDescendants);
        var key = remove.Parameters.Add("$id", SqliteType.Integer);
        remove.Prepare();
        long count = 0;
        foreach (long id in missing)
        {
            token.ThrowIfCancellationRequested();
            key.Value = id;
            count += remove.ExecuteNonQuery();
        }
        return count;
    }
}
