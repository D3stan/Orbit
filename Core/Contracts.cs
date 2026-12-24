namespace Orbit.Core;

public sealed record Entry(long Id, long ParentId, string Name, bool IsDirectory, long Size,
    long Allocated, long ModifiedUtc, bool Reparse);

public sealed record Item(long Id, long ParentId, string Name, string Path, bool IsDirectory,
    long Bytes, long Allocated, long ModifiedUtc, long Files, bool Reparse);

public sealed record Summary(string Volume, long Scanned, long Skipped, bool Journal, long Bytes,
    long Allocated, long Files);

public sealed record Change(string Path, long Previous, long Current, long Delta);
public sealed record Comparison(long BaselineDay, long CurrentDay, IReadOnlyList<Change> Changes);
