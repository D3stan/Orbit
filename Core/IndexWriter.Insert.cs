using Microsoft.Data.Sqlite;
using SQLitePCL;

namespace Orbit.Core;

public static partial class IndexWriter
{
    // Bind by position on the provider's existing transaction. This hot loop avoids
    // allocating a reader, boxing integers and resolving named parameters per file.
    private sealed class NodeInsert : IDisposable
    {
        private readonly sqlite3 _db;
        private readonly sqlite3_stmt _statement;

        public NodeInsert(SqliteTransaction tx, bool replace)
        {
            _db = tx.Connection!.Handle!;
            string sql = (replace ? "INSERT OR REPLACE " : "INSERT ") + """
                INTO nodes(id,parent,name,dir,size,allocated,modified,reparse,bytes,disk,latest,files)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?5,?6,?7,1-?4)
                """;
            Check(raw.sqlite3_prepare_v2(_db, sql, out _statement));
        }

        public void Add(Entry entry)
        {
            if (entry.Id == Root && !entry.IsDirectory) throw new InvalidDataException("Root must be a directory.");
            if (entry.Id == 0 && entry.IsDirectory) throw new InvalidDataException("Directory ID 0 is reserved.");
            if (entry.Size < 0 || entry.Allocated < 0) throw new InvalidDataException("Negative file size.");
            Check(raw.sqlite3_bind_int64(_statement, 1, entry.Id));
            Check(raw.sqlite3_bind_int64(_statement, 2, entry.Id == Root ? 0 : entry.ParentId));
            Check(raw.sqlite3_bind_text(_statement, 3, entry.Name));
            Check(raw.sqlite3_bind_int(_statement, 4, entry.IsDirectory ? 1 : 0));
            Check(raw.sqlite3_bind_int64(_statement, 5, entry.Size));
            Check(raw.sqlite3_bind_int64(_statement, 6, entry.Allocated));
            Check(raw.sqlite3_bind_int64(_statement, 7, entry.ModifiedUtc));
            Check(raw.sqlite3_bind_int(_statement, 8, entry.Reparse ? 1 : 0));
            int rc = raw.sqlite3_step(_statement);
            if (rc != raw.SQLITE_DONE) SqliteException.ThrowExceptionForRC(rc, _db);
            Check(raw.sqlite3_reset(_statement));
        }

        private void Check(int rc)
        {
            if (rc != raw.SQLITE_OK) SqliteException.ThrowExceptionForRC(rc, _db);
        }

        public void Dispose() => _statement.Dispose();
    }
}
