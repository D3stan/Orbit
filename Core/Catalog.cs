using Microsoft.Data.Sqlite;

namespace Orbit.Core;

/// <summary>Reads committed indexes without consulting the live file system.</summary>
public static class Catalog
{
    private const long Root = 5;
    private const string Columns = "id,parent,name,dir,bytes,disk,latest,files,reparse";
    private const string Children = $"SELECT {Columns} FROM nodes WHERE parent=$parent ORDER BY bytes DESC LIMIT $limit";

    public static IReadOnlyList<Summary> Volumes()
    {
        var volumes = new List<Summary>();
        foreach (string volume in Storage.Roots())
        {
            try
            {
                using var db = Storage.Open(volume, false);
                using var cmd = db.CreateCommand();
                cmd.CommandText = """
                    SELECT root,scanned,skipped,journal IS NOT NULL,bytes,disk,files
                    FROM meta JOIN nodes ON nodes.id=5 LIMIT 1
                    """;
                using var row = cmd.ExecuteReader();
                if (row.Read())
                    volumes.Add(new Summary(row.GetString(0), row.GetInt64(1), row.GetInt64(2), row.GetBoolean(3),
                        row.GetInt64(4), row.GetInt64(5), row.GetInt64(6)));
            }
            catch (Exception ex) when (ex is SqliteException or IOException or UnauthorizedAccessException)
            {
                // One unavailable index should not hide the others.
            }
        }
        volumes.Sort((a, b) => StringComparer.OrdinalIgnoreCase.Compare(a.Volume, b.Volume));
        return volumes;
    }

    public static Item Get(string volume, long id)
    {
        using var db = Storage.Open(volume, false);
        using var tx = db.BeginTransaction(deferred: true);
        using var paths = new Paths(tx);
        using var cmd = Command(tx, $"SELECT {Columns} FROM nodes WHERE id=$id");
        cmd.Parameters.AddWithValue("$id", id);
        using var row = cmd.ExecuteReader();
        if (!row.Read()) throw new KeyNotFoundException($"Item {id} is not in the current index.");
        return paths.Read(row);
    }

    /// <summary>Direct children, ordered by descending bytes then ascending ID for stable paging.</summary>
    public static IReadOnlyList<Item> Browse(string volume, long parent = Root, int limit = 100, int offset = 0) =>
        Search(volume, parent, "", limit, 0, 0, false, false, offset);

    /// <summary>Literal name substring. An empty query matches both files and folders by default.
    /// For folders the timestamp includes all descendants. Zero disables the exclusive cutoff.</summary>
    public static IReadOnlyList<Item> Find(string volume, string query, int limit = 100, long minBytes = 0,
        long beforeUtc = 0, bool foldersOnly = false, bool filesOnly = false) =>
        Search(volume, null, query, limit, minBytes, beforeUtc, foldersOnly, filesOnly);

    /// <summary>Applies the same filters as Find to direct children before limiting the results.</summary>
    public static IReadOnlyList<Item> InFolder(string volume, long parent, string query, int limit = 500,
        long minBytes = 0, long beforeUtc = 0, bool foldersOnly = false, bool filesOnly = false) =>
        Search(volume, parent, query, limit, minBytes, beforeUtc, foldersOnly, filesOnly);

    private static IReadOnlyList<Item> Search(string volume, long? parent, string query, int limit,
        long minBytes, long beforeUtc, bool foldersOnly, bool filesOnly, int offset = 0)
    {
        if (limit <= 0 || (foldersOnly && filesOnly)) return [];
        using var db = Storage.Open(volume, false);
        using var tx = db.BeginTransaction(deferred: true);
        using var paths = new Paths(tx);
        // An unrestricted substring can require checking every name. Avoid random table
        // lookups in size-index order for that scan; SQLite retains just the top N rows.
        string source = parent is null && query.Length > 0 && minBytes <= 0 ? "nodes NOT INDEXED" : "nodes";
        using var cmd = Command(tx, $"SELECT {Columns} FROM {source} WHERE id<>5");
        if (parent.HasValue)
        {
            cmd.CommandText += " AND parent=$parent";
            cmd.Parameters.AddWithValue("$parent", parent.Value);
        }
        if (minBytes > 0)
        {
            cmd.CommandText += " AND bytes >= $min";
            cmd.Parameters.AddWithValue("$min", minBytes);
        }
        if (foldersOnly) cmd.CommandText += " AND dir=1";
        if (filesOnly) cmd.CommandText += " AND dir=0";
        if (beforeUtc != 0)
        {
            cmd.CommandText += " AND latest > 0 AND latest < $before";
            cmd.Parameters.AddWithValue("$before", beforeUtc);
        }
        if (query.Length > 0)
        {
            // SQLite LIKE folds ASCII only. Keep the common case native and escape wildcards.
            if (query.Length <= 512 && !query.Contains('\0') && System.Text.Ascii.IsValid(query))
            {
                cmd.CommandText += " AND name LIKE $pattern ESCAPE '!'";
                cmd.Parameters.AddWithValue("$pattern", "%" + query.Replace("!", "!!").Replace("%", "!%")
                    .Replace("_", "!_") + "%");
            }
            else
            {
                db.CreateFunction<string, bool>("matches_name", name => name.Contains(query, StringComparison.OrdinalIgnoreCase));
                cmd.CommandText += " AND matches_name(name)";
            }
        }
        cmd.CommandText += " ORDER BY bytes DESC,id ASC LIMIT $limit";
        cmd.Parameters.AddWithValue("$limit", limit);
        if (offset > 0)
        {
            cmd.CommandText += " OFFSET $offset";
            cmd.Parameters.AddWithValue("$offset", offset);
        }
        return paths.List(cmd);
    }

    /// <summary>Largest children by parent, up to depth edges and budget total entries.</summary>
    public static IReadOnlyDictionary<long, IReadOnlyList<Item>> Tree(string volume, long parent,
        int depth = 5, int budget = 1200)
    {
        var tree = new Dictionary<long, IReadOnlyList<Item>>();
        if (depth <= 0 || budget <= 0) return tree;
        using var db = Storage.Open(volume, false);
        using var tx = db.BeginTransaction(deferred: true);
        using var paths = new Paths(tx);
        using var cmd = Command(tx, Children);
        var folder = cmd.Parameters.Add("$parent", SqliteType.Integer);
        var take = cmd.Parameters.Add("$limit", SqliteType.Integer);
        cmd.Prepare();

        // Allocate each ring's width in proportion to visible arcs. A wide directory
        // shouldn't crowd out all its siblings or use up the budget for deeper rings.
        var pending = new PriorityQueue<(long Id, int Level, double Share), long>();
        pending.Enqueue((parent, 1, 1), 0);
        double width = Math.Ceiling((double)budget / depth);
        while (budget > 0 && pending.TryDequeue(out var next, out _))
        {
            if (tree.ContainsKey(next.Id)) continue;
            folder.Value = next.Id;
            take.Value = Math.Clamp((int)Math.Ceiling(width * next.Share), 1, budget);
            var children = paths.List(cmd);
            tree.Add(next.Id, children);
            budget -= children.Count;
            if (next.Level == depth) continue;
            double visible = children.Sum(item => (double)item.Bytes);
            foreach (var item in children)
                if (item.IsDirectory && item.Bytes > 0)
                    pending.Enqueue((item.Id, next.Level + 1, next.Share * item.Bytes / visible), -item.Bytes);
        }
        return tree;
    }

    /// <summary>Compares the most recent snapshot to the older snapshot nearest the requested
    /// interval. Missing days are reported as zero. A missing folder counts as zero recorded
    /// bytes, which can also mean it crossed the snapshot size threshold.</summary>
    public static Comparison Growth(string volume, int days = 7, int limit = 100)
    {
        using var db = Storage.Open(volume, false);
        using var tx = db.BeginTransaction(deferred: true);
        using var dates = Command(tx, "SELECT max(day) FROM history");
        if (dates.ExecuteScalar() is not long current) return new Comparison(0, 0, []);

        // Two index seeks bracket the target without sorting every row of every day.
        dates.CommandText = """
            SELECT day FROM (
                SELECT max(day) AS day FROM history WHERE day <= $target
                UNION ALL
                SELECT min(day) FROM history WHERE day > $target AND day < $now
            ) WHERE day IS NOT NULL ORDER BY abs(day-$target), day LIMIT 1
            """;
        dates.Parameters.AddWithValue("$target", current - Math.Max(1, days));
        dates.Parameters.AddWithValue("$now", current);
        if (dates.ExecuteScalar() is not long baseline) return new Comparison(0, current, []);
        if (limit <= 0) return new Comparison(baseline, current, []);

        using var cmd = Command(tx, """
            WITH changes(id,path,previous,current) AS (
                SELECT n.id,n.path,coalesce(o.bytes,0),n.bytes FROM history n
                LEFT JOIN history o ON o.day=$old AND o.id=n.id AND o.path=n.path WHERE n.day=$now
                UNION ALL
                SELECT o.id,o.path,o.bytes,0 FROM history o
                WHERE o.day=$old AND NOT EXISTS (SELECT 1 FROM history n WHERE n.day=$now AND n.id=o.id AND n.path=o.path)
            )
            SELECT path,previous,current,current-previous AS delta FROM changes
            WHERE previous<>current ORDER BY abs(current-previous) DESC,path,id LIMIT $limit
            """);
        cmd.Parameters.AddWithValue("$old", baseline);
        cmd.Parameters.AddWithValue("$now", current);
        cmd.Parameters.AddWithValue("$limit", limit);
        var changes = new List<Change>();
        using var rows = cmd.ExecuteReader();
        while (rows.Read())
            changes.Add(new Change(rows.GetString(0), rows.GetInt64(1), rows.GetInt64(2), rows.GetInt64(3)));
        return new Comparison(baseline, current, changes);
    }

    private static SqliteCommand Command(SqliteTransaction tx, string sql) => new(sql, tx.Connection, tx);

    // Resolve only returned items, sharing directory prefixes across an entire read snapshot.
    private sealed class Paths : IDisposable
    {
        private readonly Dictionary<long, string> _folders = [];
        private readonly SqliteCommand _lookup;

        public Paths(SqliteTransaction tx)
        {
            using var cmd = Command(tx, "SELECT root FROM meta LIMIT 1");
            string root = cmd.ExecuteScalar() as string ?? throw new InvalidDataException("Index has no recorded root.");
            _folders[Root] = root.Length == 2 && root[1] == ':' ? root + @"\" : root;
            _lookup = Command(tx, "SELECT parent,name FROM nodes WHERE id=$id AND dir=1");
            _lookup.Parameters.Add("$id", SqliteType.Integer);
        }

        public void Dispose() => _lookup.Dispose();

        public List<Item> List(SqliteCommand cmd)
        {
            var result = new List<Item>();
            using var rows = cmd.ExecuteReader();
            while (rows.Read()) result.Add(Read(rows));
            return result;
        }

        public Item Read(SqliteDataReader row)
        {
            long id = row.GetInt64(0), parent = row.GetInt64(1);
            string name = row.GetString(2);
            bool folder = row.GetBoolean(3);
            string path = id == Root ? _folders[Root] : Path.Join(DirectoryPath(parent), name);
            if (folder) _folders[id] = path;
            return new Item(id, parent, name, path, folder, row.GetInt64(4), row.GetInt64(5),
                row.GetInt64(6), row.GetInt64(7), row.GetBoolean(8));
        }

        private string DirectoryPath(long id)
        {
            if (_folders.TryGetValue(id, out var path)) return path;
            var chain = new Stack<(long Id, string Name)>();
            var seen = new HashSet<long>();
            while (!_folders.TryGetValue(id, out path))
            {
                if (!seen.Add(id)) throw new InvalidDataException("Cycle in indexed parent directories.");
                _lookup.Parameters[0].Value = id;
                using var row = _lookup.ExecuteReader();
                if (!row.Read()) throw new InvalidDataException($"Missing indexed parent directory {id}.");
                chain.Push((id, row.GetString(1)));
                id = row.GetInt64(0);
            }
            while (chain.TryPop(out var folder))
                _folders[folder.Id] = path = Path.Join(path, folder.Name);
            return path;
        }
    }
}
