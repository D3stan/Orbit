namespace Orbit.Core;

internal sealed class IncompleteTreeException : IOException;
public sealed record Cursor(ulong JournalId, long NextUsn, ulong Serial);
public sealed record Entry(long Id);

// Each synchronous test gets a fresh script. No Core assembly, files, or reader processes.
internal sealed class Scenario
{
    public static Scenario Current { get; set; } = null!;
    public Cursor? Saved;
    public int Starts, Disposals, FullReads, UpdateAttempts, Checkpoints, SnapshotChecks;
    public Exception? CheckpointError;
    public Queue<Cursor?> Captures { get; } = new(); // null simulates an unavailable journal
    public List<(Cursor From, Cursor To)> Intervals { get; } = [];
    public List<Cursor?> Replacements { get; } = [];
    public List<(long[] Changed, long[] Deleted, Cursor To)> Updates { get; } = [];
    public List<long[]> Requests { get; } = [];
    public Func<IReadOnlyCollection<long>> Changes = () => [];
    public Func<IEnumerable<Entry>> Records = () => [];
    public Action? DuringFullRead;

    public void Scan(bool force = false, CancellationToken token = default, ReaderClient? session = null,
        Action<string, long>? progress = null) =>
        Scanner.Scan("q:/", true, force, progress ?? ((_, _) => { }), token, session);
}

internal static class Storage
{
    public static string Normalize(string volume) => volume.ToUpperInvariant();
}

internal static class FolderReader
{
    public static IEnumerable<Entry> Read(string path, Action<string> skipped, CancellationToken token) =>
        throw new Exception("Unexpected folder scan");
}

public sealed class ReaderClient : IDisposable
{
    private readonly Scenario script = Scenario.Current;
    private bool disposed;
    private ReaderClient() { }

    public static ReaderClient Start(string root, CancellationToken token)
    {
        if (root != "Q:") throw new Exception($"Unexpected drive: {root}");
        var s = Scenario.Current;
        if (++s.Starts != s.Disposals + 1) throw new Exception("Nested reader start");
        return new ReaderClient();
    }

    public void Dispose()
    {
        ObjectDisposedException.ThrowIf(disposed, this);
        disposed = true;
        script.Disposals++;
    }

    public Cursor Capture()
    {
        ObjectDisposedException.ThrowIf(disposed, this);
        if (!script.Captures.TryDequeue(out var next)) throw new Exception("Unexpected journal capture");
        return next ?? throw new InvalidOperationException("Journal unavailable");
    }

    public IReadOnlyCollection<long> Changed(Cursor from, Cursor to, CancellationToken token)
    {
        ObjectDisposedException.ThrowIf(disposed, this);
        token.ThrowIfCancellationRequested();
        script.Intervals.Add((from, to));
        // Model the reader's contract; the coordinator must recover from a rejected interval.
        if (from.NextUsn < 0 || from.NextUsn > to.NextUsn ||
            from.Serial != to.Serial || from.JournalId != to.JournalId)
            throw new InvalidOperationException("Invalid journal interval");
        return script.Changes();
    }

    public IEnumerable<Entry> Read(CancellationToken token)
    {
        ObjectDisposedException.ThrowIf(disposed, this);
        token.ThrowIfCancellationRequested();
        script.FullReads++;
        yield return new Entry(5);
        script.DuringFullRead?.Invoke();
        token.ThrowIfCancellationRequested();
    }

    public IEnumerable<Entry> ReadMany(IReadOnlyCollection<long> ids, CancellationToken token)
    {
        ObjectDisposedException.ThrowIf(disposed, this);
        token.ThrowIfCancellationRequested();
        script.Requests.Add(ids.ToArray());
        return script.Records();
    }
}

internal static class IndexWriter
{
    public static void EnsureToday(string root, Cursor cursor, CancellationToken token) => Scenario.Current.SnapshotChecks++;

    public static Cursor? Checkpoint(string root)
    {
        var s = Scenario.Current;
        s.Checkpoints++;
        if (s.CheckpointError != null) throw s.CheckpointError;
        return s.Saved;
    }

    public static void Replace(string root, IEnumerable<Entry> entries, Cursor? start, Func<int> skipped,
        Action<long> progress, CancellationToken token)
    {
        var s = Scenario.Current;
        long count = 0;
        foreach (var entry in entries) progress(++count);
        token.ThrowIfCancellationRequested();
        s.Replacements.Add(start);
        s.Saved = start;
    }

    public static void Update(string root, IEnumerable<Entry> changed, IEnumerable<long> deleted,
        Cursor to, CancellationToken token)
    {
        var s = Scenario.Current;
        s.UpdateAttempts++;
        token.ThrowIfCancellationRequested();
        s.Updates.Add((changed.Select(e => e.Id).Order().ToArray(), deleted.Order().ToArray(), to));
        s.Saved = to;
    }
}
