using Orbit.Core;

int passed = 0, failed = 0;
var a = At(10);
var b = At(20);
var c = At(30);
var d = At(40);

Test("missing index: capture before baseline and reconcile additions and deletions", s =>
{
    s.CheckpointError = new FileNotFoundException();
    s.Changes = () => [10, 12, 14];
    s.Records = () => [new(14), new(10)];
    s.Scan();
    Check(s.Replacements.SequenceEqual([a]) && s.Intervals.SequenceEqual([(a, b)]), "baseline interval");
    Check(s.Requests.Single().Order().SequenceEqual([10L, 12, 14]), "random read IDs");
    var update = s.Updates.Single();
    Check(update.To == b && update.Changed.SequenceEqual([10L, 14]) && update.Deleted.SequenceEqual([12L]),
        "incorrect delta");
}, a, b);

Test("caller-owned session survives recovery and multiple refreshes", s =>
{
    using var reader = ReaderClient.Start("Q:", default);
    s.Saved = a;
    s.Scan(session: reader);
    Check(s.Replacements.SequenceEqual([b]) && s.Saved == c, "did not rebuild after reset");
    s.Scan(session: reader);
    Check(s.Intervals.Last() == (c, c) && s.Updates.Count == 1, "unchanged cursor still needs validation");
    Check(s.SnapshotChecks == 1, "check daily history for unchanged volumes");
    s.Scan(session: reader);
    Check(s.Saved == d && s.Updates.Count == 2 && s.Requests.Count == 0, "empty interval must advance");
    Check(s.Disposals == 0, "scanner closed caller-owned session");
}, b with { JournalId = 3 }, b, c, c, d);

foreach (var (name, invalid) in new[]
{
    ("negative USN", At(-1)), ("future USN", d),
    ("replaced volume", a with { Serial = 1 }), ("reset journal", a with { JournalId = 2 })
})
{
    Test($"invalid checkpoint: {name}", s =>
    {
        s.Saved = invalid;
        s.Scan();
        Check(s.Replacements.SequenceEqual([c]) && s.Updates.Single().To == d, "unsafe checkpoint reused");
        Check(s.Intervals.Last() == (c, d), "did not use fresh cursor after recovery");
    }, b, c, d);
}

Test("equal cursors rejected by reader still require recovery", s =>
{
    s.Saved = a;
    s.Changes = () => s.Intervals.Count == 1 ? throw new InvalidOperationException("trimmed") : [];
    s.Scan();
    Check(s.Intervals.SequenceEqual([(a, a), (b, c)]) && s.Replacements.SequenceEqual([b]), "skipped validation");
}, a, b, c);

Test("journal wraps during forced rebuild: retry with fresh start", s =>
{
    s.Saved = a;
    s.Changes = () => s.Intervals.Count == 1 ? throw new InvalidOperationException("wrapped") : [];
    s.Scan(force: true);
    Check(s.Checkpoints == 0 && s.Replacements.SequenceEqual([a, c]), "wrong rebuild count or cursor");
    Check(s.Intervals.SequenceEqual([(a, b), (c, d)]) && s.Updates.Single().To == d, "wrong catch-up");
}, a, b, c, d);

Test("persistent wrap: stop at two baselines, preserve latest start", s =>
{
    s.Changes = () => throw new InvalidOperationException("wrapped");
    Throws<InvalidOperationException>(() => s.Scan());
    Check(s.Replacements.SequenceEqual([a, c]) && s.Saved == c && s.UpdateAttempts == 0, "retry bound");
}, a, b, c, d);

Test("journal unavailable: full scan removes stale checkpoint", s =>
{
    s.Saved = a;
    s.Scan();
    Check(s.Replacements.SequenceEqual([null]) && s.Saved == null && s.UpdateAttempts == 0, "stale cursor");
}, null, null);

Test("journal lost during catch-up: retry without a checkpoint", s =>
{
    s.Scan();
    Check(s.Replacements.SequenceEqual([a, null]) && s.Saved == null, "retained unusable start cursor");
    Check(s.Intervals.Count == 0 && s.UpdateAttempts == 0, "attempted update without journal");
}, a, null, null);

Test("large interval: rebuild before collecting IDs", s =>
{
    s.Saved = a;
    s.Scan();
    Check(s.Intervals.SequenceEqual([(c, d)]) && s.Replacements.SequenceEqual([c]), "journal byte limit");
}, At(a.NextUsn + 256L * 1024 * 1024 + 1), c, d);

Test("too many changed IDs: rebuild before random reads", s =>
{
    s.Saved = a;
    s.Changes = () => s.Intervals.Count == 1 ? Enumerable.Range(0, 100_001).Select(i => (long)i).ToArray() : [];
    s.Scan();
    Check(s.Requests.Count == 0 && s.Replacements.SequenceEqual([c]) && s.Saved == d, "record count limit");
}, b, c, d);

Run("pre-cancelled scan never starts a reader", s =>
{
    Throws<OperationCanceledException>(() => s.Scan(token: new CancellationToken(true)));
    Check(s.Starts == 0 && s.Checkpoints == 0, "work after cancellation");
}, expectedStarts: 0, captures: []);

Test("cancel during forced rebuild preserves old checkpoint", s =>
{
    using var cancel = new CancellationTokenSource();
    s.Saved = a;
    s.DuringFullRead = cancel.Cancel;
    Throws<OperationCanceledException>(() => s.Scan(force: true, token: cancel.Token));
    Check(s.Saved == a && s.Replacements.Count == 0 && s.FullReads == 1, "partial replacement");
}, b);

Test("cancel before applying changes, then replay from saved baseline", s =>
{
    using var cancel = new CancellationTokenSource();
    using var reader = ReaderClient.Start("Q:", default);
    s.Changes = () => [8];
    s.Records = () => [new(8)];
    Throws<OperationCanceledException>(() => s.Scan(token: cancel.Token, session: reader,
        progress: (stage, _) => { if (stage == "Applying USN changes") cancel.Cancel(); }));
    Check(s.Saved == a && s.UpdateAttempts == 0 && s.Disposals == 0, "cancelled update or premature close");
    s.Scan(session: reader);
    Check(s.Intervals.SequenceEqual([(a, b), (a, c)]) && s.Saved == c && s.FullReads == 1, "unsafe replay");
}, a, b, c);

Test("reader cancellation propagates without rebuilding", s =>
{
    s.Saved = a;
    s.Changes = () => throw new OperationCanceledException();
    Throws<OperationCanceledException>(() => s.Scan());
    Check(s.FullReads == 0 && s.UpdateAttempts == 0 && s.Saved == a, "cancellation swallowed");
}, b);

Test("cancel while enumerating changed records stops consumption immediately", s =>
{
    using var cancel = new CancellationTokenSource();
    s.Saved = a;
    s.Changes = () => [8, 9];
    s.Records = Interrupted;
    Throws<OperationCanceledException>(() => s.Scan(token: cancel.Token));
    Check(s.UpdateAttempts == 0 && s.Saved == a, "cancelled delta committed");
    IEnumerable<Entry> Interrupted()
    {
        cancel.Cancel();
        yield return new(8);
        throw new Exception("scanner kept reading after cancellation");
    }
}, b);

Test("failed random read must not turn missing records into deletions", s =>
{
    s.Saved = a;
    s.Changes = () => [8, 9];
    s.Records = Partial;
    Throws<IOException>(() => s.Scan());
    Check(s.FullReads == 0 && s.UpdateAttempts == 0 && s.Saved == a, "partial delta committed");
    static IEnumerable<Entry> Partial()
    {
        yield return new(8);
        throw new IOException("Reader disconnected");
    }
}, b);

Console.WriteLine($"Coordinator: {passed} passed, {failed} failed.");
return failed == 0 ? 0 : 1;

static Cursor At(long usn) => new(ulong.MaxValue, usn, ulong.MaxValue - 1);

void Test(string name, Action<Scenario> run, params Cursor?[] captures)
    => Run(name, run, captures, 1);

void Run(string name, Action<Scenario> run, Cursor?[] captures, int expectedStarts)
{
    var s = Scenario.Current = new Scenario();
    foreach (var cursor in captures) s.Captures.Enqueue(cursor);
    try
    {
        run(s);
        Check(s.Captures.Count == 0, $"{s.Captures.Count} unused captures");
        Check(s.Starts == expectedStarts && s.Disposals == s.Starts,
            $"expected {expectedStarts} reader(s), started {s.Starts}, disposed {s.Disposals}");
        Console.WriteLine($"PASS {name}");
        passed++;
    }
    catch (Exception e)
    {
        Console.Error.WriteLine($"FAIL {name}: {e}");
        failed++;
    }
}

static void Check(bool ok, string message)
{
    if (!ok) throw new Exception(message);
}

static void Throws<T>(Action action) where T : Exception
{
    try { action(); }
    catch (T) { return; }
    throw new Exception($"Expected {typeof(T).Name}");
}
