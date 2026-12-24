using System.Globalization;
using Microsoft.Data.Sqlite;
using SQLitePCL;

namespace Orbit.Core;

// A live MFT traversal is not a snapshot. If an ancestor moved behind the
// scanner, discarding its children would lose unchanged files after USN replay.
internal sealed class IncompleteTreeException() : IOException("The NTFS directory tree changed while Orbit was reading it. The previous index was preserved. Try the scan again.");

public static partial class IndexWriter
{
    private const long Root = 5;

    // Reuse yesterday's tree when the journal has no changes. Avoid writing anything
    // when we already have today's snapshot; on C: writes also appear in the USN log.
    internal static void EnsureToday(string volume, Cursor cursor, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        using (var db = Storage.Open(volume, false))
        using (var today = db.CreateCommand())
        {
            today.CommandText = "SELECT 1 FROM history WHERE day=$day AND id=5";
            today.Parameters.AddWithValue("$day", DateTimeOffset.UtcNow.ToUnixTimeSeconds() / 86400);
            if (today.ExecuteScalar() != null) return;
        }
        Update(volume, [], [], cursor, token);
    }

    public static Cursor? Checkpoint(string volume)
    {
        try
        {
            using var db = Storage.Open(volume, false);
            using var cmd = db.CreateCommand();
            // A cancelled first scan can leave an empty database.
            cmd.CommandText = "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='meta'";
            if (cmd.ExecuteScalar() is null) return null;
            cmd.CommandText = "SELECT journal,usn,serial FROM meta LIMIT 1";
            using var row = cmd.ExecuteReader();
            if (!row.Read() || row.IsDBNull(0) || row.IsDBNull(1) || row.IsDBNull(2) ||
                !ulong.TryParse(row.GetString(0), NumberStyles.None, CultureInfo.InvariantCulture, out var journal) ||
                !ulong.TryParse(row.GetString(2), NumberStyles.None, CultureInfo.InvariantCulture, out var serial))
                return null;
            return new Cursor(journal, row.GetInt64(1), serial);
        }
        catch (FileNotFoundException) { return null; }
        catch (DirectoryNotFoundException) { return null; }
    }

    public static void Replace(string volume, IEnumerable<Entry> entries, Cursor? cursor, Func<int> skipped,
        Action<long> progress, CancellationToken token)
    {
        Write(volume, token, tx =>
        {
            Execute(tx, Schema.ReplaceNodes);
            // A drive letter can be reassigned. Never compare a different NTFS
            // volume (or a different scan mode) with this drive's old snapshots.
            if (volume.Length == 2)
            {
                using var reset = Command(tx, "DELETE FROM history WHERE EXISTS (SELECT 1 FROM meta WHERE serial IS NOT $serial)");
                reset.Parameters.AddWithValue("$serial", (object?)cursor?.Serial.ToString(CultureInfo.InvariantCulture) ?? DBNull.Value);
                reset.ExecuteNonQuery();
            }
            var missing = Load(tx, entries, progress, token);
            Execute(tx, Schema.Indexes);
            if (cursor != null && missing.Count != 0) throw new IncompleteTreeException();
            long omitted = skipped() + Prune(tx, missing, token);
            Save(tx, volume, cursor, omitted, null, token);
        });
    }

    public static void Update(string volume, IEnumerable<Entry> changed, IEnumerable<long> deleted,
        Cursor cursor, CancellationToken token)
    {
        Write(volume, token, tx =>
        {
            var seeds = new HashSet<long>();
            bool rebuildPaths = ApplyChanges(tx, changed, deleted, seeds, token);
            var folders = Ancestors(tx, seeds, token);
            var missing = new List<long>();
            var order = new List<long>(folders.Count);
            using var totals = Command(tx, Schema.Recalculate);
            var key = totals.Parameters.Add("$id", SqliteType.Integer);
            totals.Prepare();
            foreach (long id in BottomUp(folders, token))
            {
                if (folders[id].Parent is null) { missing.Add(id); continue; }
                key.Value = id;
                totals.ExecuteNonQuery();
                order.Add(id);
            }
            long omitted = Prune(tx, missing, token);
            if (omitted != 0) throw new IncompleteTreeException();
            Save(tx, volume, cursor, omitted, rebuildPaths || omitted > 0 ? null : order, token,
                incremental: true);
        });
    }

    private static void Write(string volume, CancellationToken token, Action<SqliteTransaction> write)
    {
        token.ThrowIfCancellationRequested();
        using var db = Storage.Open(volume, true);
        // Let large CREATE INDEX sorts spill to disk instead of retaining millions of keys.
        using (var settings = new SqliteCommand("PRAGMA temp_store=FILE", db)) settings.ExecuteNonQuery();
        using var tx = db.BeginTransaction();
        var handle = db.Handle!;
        try
        {
            // Even a single statement (building an index or taking a snapshot) can take seconds.
            if (token.CanBeCanceled)
                raw.sqlite3_progress_handler(handle, 8192, _ => token.IsCancellationRequested ? 1 : 0, null);
            write(tx);
        }
        catch (SqliteException ex) when (ex.SqliteErrorCode == raw.SQLITE_INTERRUPT && token.IsCancellationRequested)
        {
            throw new OperationCanceledException("Indexing cancelled.", ex, token);
        }
        finally
        {
            if (token.CanBeCanceled) raw.sqlite3_progress_handler(handle, 0, null, null);
        }
        token.ThrowIfCancellationRequested();
        tx.Commit();
    }

    private static void Save(SqliteTransaction tx, string volume, Cursor? cursor, long skipped,
        List<long>? order, CancellationToken token, bool incremental = false)
    {
        long scanned = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        using var meta = Command(tx, incremental ? """
            UPDATE meta SET scanned=$time,skipped=skipped+$skipped,journal=$journal,usn=$usn,serial=$serial
            """ : """
            DELETE FROM meta;
            INSERT INTO meta(root,scanned,skipped,journal,usn,serial) VALUES($root,$time,$skipped,$journal,$usn,$serial)
            """);
        if (!incremental) meta.Parameters.AddWithValue("$root", volume);
        meta.Parameters.AddWithValue("$time", scanned);
        meta.Parameters.AddWithValue("$skipped", skipped);
        meta.Parameters.AddWithValue("$journal", (object?)cursor?.JournalId.ToString(CultureInfo.InvariantCulture) ?? DBNull.Value);
        meta.Parameters.AddWithValue("$usn", (object?)cursor?.NextUsn ?? DBNull.Value);
        meta.Parameters.AddWithValue("$serial", (object?)cursor?.Serial.ToString(CultureInfo.InvariantCulture) ?? DBNull.Value);
        if (meta.ExecuteNonQuery() != 1 && incremental) throw new InvalidDataException("Missing index metadata.");

        long day = scanned / 86400;
        string path = volume.Length == 2 && volume[1] == ':' ? volume + @"\" : volume;
        if (order != null)
        {
            using var today = Command(tx, "SELECT 1 FROM history WHERE day=$day AND id=5");
            today.Parameters.AddWithValue("$day", day);
            if (today.ExecuteScalar() is null) order = null;
        }
        using var snapshot = Command(tx, order == null ? Schema.Snapshot : Schema.RefreshFolder);
        snapshot.Parameters.AddWithValue("$day", day);
        snapshot.Parameters.AddWithValue("$path", path);
        if (order == null) snapshot.ExecuteNonQuery();
        else
        {
            // Refresh parents first so a newly qualifying child can use its parent's path.
            var key = snapshot.Parameters.Add("$id", SqliteType.Integer);
            snapshot.Prepare();
            for (int i = order.Count - 1; i >= 0; --i)
            {
                token.ThrowIfCancellationRequested();
                key.Value = order[i];
                snapshot.ExecuteNonQuery();
            }
        }
    }

    private static SqliteCommand Command(SqliteTransaction tx, string sql) => new(sql, tx.Connection, tx);

    private static void Execute(SqliteTransaction tx, string sql)
    {
        using var cmd = Command(tx, sql);
        cmd.ExecuteNonQuery();
    }
}
