namespace Orbit.Core;

internal static class Schema
{
    // Rebuild secondary indexes once, after the bulk load and directory rollup.
    internal const string ReplaceNodes = """
        DROP TABLE IF EXISTS nodes;
        CREATE TABLE nodes(
            id INTEGER PRIMARY KEY, parent INTEGER NOT NULL, name TEXT NOT NULL,
            dir INTEGER NOT NULL, size INTEGER NOT NULL, allocated INTEGER NOT NULL,
            modified INTEGER NOT NULL, reparse INTEGER NOT NULL, bytes INTEGER NOT NULL,
            disk INTEGER NOT NULL, latest INTEGER NOT NULL, files INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meta(
            root TEXT NOT NULL, scanned INTEGER NOT NULL, skipped INTEGER NOT NULL,
            journal TEXT, usn INTEGER, serial TEXT
        );
        CREATE TABLE IF NOT EXISTS history(
            day INTEGER NOT NULL, id INTEGER NOT NULL, path TEXT NOT NULL,
            bytes INTEGER NOT NULL, PRIMARY KEY(day,id)
        ) WITHOUT ROWID;
        """;

    // Cover both ordered child pages and the totals query. Reading a wide folder's
    // totals in bytes order otherwise requires a random table lookup for every child.
    internal const string Indexes = """
        CREATE INDEX nodes_parent ON nodes(parent,bytes DESC,id,disk,latest,files);
        CREATE INDEX nodes_bytes ON nodes(bytes DESC);
        CREATE INDEX nodes_history ON nodes(parent,id,bytes,name) WHERE dir=1 AND bytes>=1048576;
        """;

    internal const string Recalculate = """
        UPDATE nodes SET (bytes,disk,latest,files) = (
            SELECT nodes.size + coalesce(sum(c.bytes),0), nodes.allocated + coalesce(sum(c.disk),0),
                   max(nodes.modified,coalesce(max(c.latest),nodes.modified)), coalesce(sum(c.files),0)
            FROM nodes c WHERE c.parent=$id
        ) WHERE id=$id;
        """;

    internal const string DeleteDescendants = """
        WITH RECURSIVE gone(id) AS (
            SELECT id FROM nodes WHERE parent=$id AND id<>5
            UNION
            SELECT n.id FROM gone g JOIN nodes n ON n.parent=g.id WHERE n.id<>5
        )
        DELETE FROM nodes WHERE id IN (SELECT id FROM gone);
        """;

    // Every ancestor of a qualifying folder also qualifies. Only descend through
    // those directories, even when millions of files share a single parent.
    internal const string Snapshot = """
        DELETE FROM history WHERE day <= $day-35 OR day=$day;
        WITH RECURSIVE folders(id,path,bytes) AS (
            SELECT id,$path,bytes FROM nodes WHERE id=5
            UNION ALL
            SELECT n.id,rtrim(f.path,'\') || '\' || n.name,n.bytes
            FROM folders f CROSS JOIN nodes n INDEXED BY nodes_history ON n.parent=f.id
            WHERE n.dir=1 AND n.bytes>=1048576 AND n.id<>5
        )
        INSERT INTO history(day,id,path,bytes) SELECT $day,id,path,bytes FROM folders;
        """;

    internal const string RefreshFolder = """
        DELETE FROM history WHERE day=$day AND id=$id;
        INSERT INTO history(day,id,path,bytes)
        SELECT $day,n.id,CASE WHEN n.id=5 THEN $path ELSE rtrim(p.path,'\') || '\' || n.name END,n.bytes
        FROM nodes n LEFT JOIN history p ON p.day=$day AND p.id=n.parent
        WHERE n.id=$id AND (n.id=5 OR n.bytes>=1048576);
        """;
}
