using System.Security.Cryptography;
using System.Text;

namespace Orbit.Core;

public static class Scanner
{
    // Bound both the cost of collecting journal records and the random MFT reads.
    private const long MaxJournalBytes = 256L * 1024 * 1024;
    private const int MaxChangedIds = 100_000;

    public static void Scan(string volume, bool ntfs, bool force, Action<string, long> progress,
        CancellationToken token, ReaderClient? session = null)
    {
        token.ThrowIfCancellationRequested();
        ArgumentException.ThrowIfNullOrWhiteSpace(volume);
        ArgumentNullException.ThrowIfNull(progress);
        bool drive = volume.Length is 2 or 3 && char.IsAsciiLetter(volume[0]) && volume[1] == ':' &&
            (volume.Length == 2 || volume[2] is '\\' or '/');
        if (ntfs && !drive)
            throw new ArgumentException("NTFS scans require a drive such as C:.", nameof(volume));
        if (!drive && !Path.IsPathFullyQualified(volume))
            throw new ArgumentException("Provide an absolute folder path or drive letter.", nameof(volume));

        string root = Storage.Normalize(drive ? volume[..2] : volume);
        var key = SHA256.HashData(Encoding.UTF8.GetBytes(root.ToUpperInvariant()));
        using var writer = new Mutex(false, @"Global\Orbit.Scan." + Convert.ToHexString(key));
        try
        {
            if (WaitHandle.WaitAny([token.WaitHandle, writer]) == 0) token.ThrowIfCancellationRequested();
        }
        catch (AbandonedMutexException) { /* Ownership transferred when the previous writer exited. */ }

        try
        {
            token.ThrowIfCancellationRequested();
            if (ntfs)
            {
                using var owned = session == null ? ReaderClient.Start(root, token) : null;
                ScanNtfs(root, session ?? owned!, force, progress, token);
            }
            else
            {
                int skipped = 0;
                // A bare drive letter resolves to the drive's current directory in Win32.
                string path = root.Length == 2 && root[1] == ':' ? root + @"\" : root;
                if (!Directory.Exists(path)) throw new DirectoryNotFoundException("This location is missing or no longer accessible.");
                if ((File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0)
                    throw new IOException("Choose the target folder directly. Orbit does not scan through junctions or folder links.");
                progress("Scanning folders", 0);
                var entries = FolderReader.Read(path, denied =>
                {
                    if (StringComparer.OrdinalIgnoreCase.Equals(denied, path))
                        throw new UnauthorizedAccessException("Orbit cannot list this root folder. The previous index was preserved.");
                    skipped++;
                }, token);
                IndexWriter.Replace(root, entries, null, () => skipped, n => progress("Scanning folders", n), token);
            }
        }
        finally { writer.ReleaseMutex(); }
    }

    private static void ScanNtfs(string drive, ReaderClient reader, bool force,
        Action<string, long> progress, CancellationToken token)
    {
        Cursor? previous = null;
        if (!force)
        {
            try { previous = IndexWriter.Checkpoint(drive); }
            catch (FileNotFoundException) { }
            catch (DirectoryNotFoundException) { }
        }

        if (previous != null && TryUpdate(drive, reader, previous, progress, token)) return;

        // A very busy volume may wrap during the scan. Allow one fresh baseline, never
        // chase our own index writes in a loop. Each replacement saves its START cursor
        // so an interrupted catch-up can safely be replayed by the next invocation.
        for (int attempt = 0; attempt < 2; attempt++)
        {
            token.ThrowIfCancellationRequested();
            Cursor? start;
            try { start = reader.Capture(); }
            catch (InvalidOperationException e)
            {
                start = null;
                progress($"USN journal unavailable; full MFT scan without a checkpoint. {e.Message}", 0);
            }

            progress("Scanning MFT", 0);
            try
            {
                IndexWriter.Replace(drive, reader.Read(token), start, () => 0,
                    n => progress("Scanning MFT", n), token);
            }
            catch (IncompleteTreeException) when (attempt == 0)
            {
                progress("Directory moved during scan. Retrying", 0);
                continue;
            }
            if (start == null || TryUpdate(drive, reader, start, progress, token)) return;
        }

        throw new InvalidOperationException("Unable to catch up with the USN journal after two full MFT scans. Retry when disk activity slows.");
    }

    private static bool TryUpdate(string drive, ReaderClient reader, Cursor from,
        Action<string, long> progress, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        progress("Reading USN journal", 0);
        Cursor to;
        IReadOnlyCollection<long> ids;
        try
        {
            to = reader.Capture();
            if (from.NextUsn >= 0 && to.NextUsn - from.NextUsn > MaxJournalBytes)
                throw new InvalidOperationException("The journal interval is too large.");
            // Changed validates the volume serial, journal ID and retained USN range.
            ids = reader.Changed(from, to, token);
            if (ids.Count > MaxChangedIds)
                throw new InvalidOperationException($"Too many changed records ({ids.Count:N0}).");
        }
        catch (InvalidOperationException e)
        {
            progress($"Cannot apply USN changes. {e.Message}", 0);
            return false;
        }

        token.ThrowIfCancellationRequested();
        if (from == to)
        {
            IndexWriter.EnsureToday(drive, to, token);
            progress("Index is up to date", 0);
            return true;
        }

        // Determine deletions before handing either collection to the transaction.
        var deleted = new HashSet<long>(ids);
        var changed = new List<Entry>(ids.Count);
        if (ids.Count != 0)
        {
            progress("Reading changed MFT records", 0);
            foreach (var entry in reader.ReadMany(ids, token))
            {
                token.ThrowIfCancellationRequested();
                deleted.Remove(entry.Id);
                changed.Add(entry);
                if (changed.Count % 1024 == 0) progress("Reading changed MFT records", changed.Count);
            }
        }
        progress("Applying USN changes", ids.Count);
        token.ThrowIfCancellationRequested();
        try { IndexWriter.Update(drive, changed, deleted, to, token); }
        catch (IncompleteTreeException)
        {
            progress("An ancestor was missing. Rebuilding the index", 0);
            return false;
        }
        return true;
    }
}
