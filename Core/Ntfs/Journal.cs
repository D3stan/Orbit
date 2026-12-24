using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
using static System.Buffers.Binary.BinaryPrimitives;

namespace Orbit.Core;

public sealed record Cursor(ulong JournalId, long NextUsn, ulong Serial);

/// <summary>Reads an existing NTFS change journal. An invalid interval requires a full scan.</summary>
public static class Journal
{
    private const uint GetNtfsVolumeData = 0x90064, QueryUsnJournal = 0x900F4, ReadUsnJournal = 0x900BB;
    private const long IdMask = 0x0000_FFFF_FFFF_FFFFL;

    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    private static extern bool DeviceIoControl(SafeFileHandle handle, uint code,
        [In] byte[]? input, int inputLength, [Out] byte[] output, int outputLength,
        out int bytesReturned, IntPtr overlapped);

    public static Cursor Capture(string drive)
    {
        using var volume = Open(drive);
        return Query(volume).Current;
    }

    /// <summary>Returns distinct MFT record numbers for changes in [from.NextUsn, to.NextUsn).</summary>
    public static IReadOnlyCollection<long> Changed(string drive, Cursor from, Cursor to, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        if (from.Serial != to.Serial || from.JournalId != to.JournalId ||
            from.NextUsn < 0 || from.NextUsn > to.NextUsn)
            throw new InvalidOperationException("The volume or journal changed, or the USN interval is invalid.");

        using var volume = Open(drive);
        var state = Query(volume);
        state.Validate(from, to);
        token.ThrowIfCancellationRequested();
        if (from.NextUsn == to.NextUsn) return Array.Empty<long>();

        // READ_USN_JOURNAL_DATA_V0/V1. All reasons, including open files; never wait for new data.
        var request = new byte[state.MaxMajor == 0 ? 40 : 48];
        WriteUInt32LittleEndian(request.AsSpan(8), uint.MaxValue);
        WriteUInt64LittleEndian(request.AsSpan(32), from.JournalId);
        if (state.MaxMajor != 0)
        {
            WriteUInt16LittleEndian(request.AsSpan(40), state.MinMajor);
            WriteUInt16LittleEndian(request.AsSpan(42), state.MaxMajor);
        }

        var ids = new HashSet<long>();
        var buffer = new byte[256 * 1024];
        long start = from.NextUsn;
        while (start < to.NextUsn)
        {
            token.ThrowIfCancellationRequested();
            WriteInt64LittleEndian(request, start);
            var page = Control(volume, ReadUsnJournal, request, buffer);
            start = ParsePage(page, start, to.NextUsn, ids, token);
        }

        // StartUsn == 0 means "first available". Catch a concurrent trim even in that case.
        Query(volume).Validate(from, to);
        token.ThrowIfCancellationRequested();
        return ids;
    }

    private static SafeFileHandle Open(string drive)
    {
        if (drive is not { Length: 2 } || !char.IsAsciiLetter(drive[0]) || drive[1] != ':')
            throw new ArgumentException("Expected a Windows drive letter such as C:.", nameof(drive));
        if (!OperatingSystem.IsWindows()) throw new InvalidOperationException("NTFS journals require Windows.");
        try
        {
            return File.OpenHandle(@"\\.\" + drive, FileMode.Open, FileAccess.Read,
                FileShare.ReadWrite | FileShare.Delete);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or NotSupportedException)
        {
            throw new InvalidOperationException($"Cannot open {drive} to read the NTFS journal: {ex.Message}", ex);
        }
    }

    private static ReadOnlySpan<byte> Control(SafeFileHandle volume, uint code, byte[]? input, byte[] output)
    {
        if (!DeviceIoControl(volume, code, input, input?.Length ?? 0, output, output.Length, out int n, IntPtr.Zero))
        {
            var error = new Win32Exception(Marshal.GetLastWin32Error());
            throw new InvalidOperationException(
                $"NTFS journal request 0x{code:X} failed: {error.Message} (Win32 {error.NativeErrorCode}).", error);
        }
        if (n < 0 || n > output.Length) throw new InvalidOperationException("Invalid NTFS response length.");
        return output.AsSpan(0, n);
    }

    private readonly record struct State(Cursor Current, long First, ushort MinMajor, ushort MaxMajor)
    {
        public void Validate(Cursor from, Cursor to)
        {
            if (Current.Serial != from.Serial || Current.JournalId != from.JournalId)
                throw new InvalidOperationException("The volume or NTFS journal was replaced.");
            if (from.NextUsn < First || to.NextUsn > Current.NextUsn)
                throw new InvalidOperationException("The requested NTFS journal interval is no longer available.");
        }
    }

    private static State Query(SafeFileHandle volume)
    {
        var ntfs = Control(volume, GetNtfsVolumeData, null, new byte[96]);
        if (ntfs.Length < 96) throw new InvalidOperationException("Incomplete NTFS volume information.");
        var data = Control(volume, QueryUsnJournal, null, new byte[80]);
        return ParseState(data, ReadUInt64LittleEndian(ntfs));
    }

    private static State ParseState(ReadOnlySpan<byte> data, ulong serial)
    {
        if (data.Length < 56 || data.Length is > 56 and < 60)
            throw new InvalidOperationException("Incomplete NTFS journal information.");

        // FirstUsn advances when old records expire. LowestValidUsn excludes earlier journal instances.
        long first = ReadInt64LittleEndian(data[8..]), next = ReadInt64LittleEndian(data[16..]);
        long lowest = ReadInt64LittleEndian(data[24..]);
        if (first < 0 || lowest < 0 || next < Math.Max(first, lowest))
            throw new InvalidOperationException("Invalid NTFS journal bounds.");
        ushort min = 0, max = 0;
        if (data.Length >= 60) // USN_JOURNAL_DATA_V1 or later
        {
            min = ReadUInt16LittleEndian(data[56..]);
            max = ReadUInt16LittleEndian(data[58..]);
            if (min < 2 || max > 4 || min > max)
                throw new InvalidOperationException($"Unsupported NTFS journal versions {min}–{max}.");
        }
        var current = new Cursor(ReadUInt64LittleEndian(data), next, serial);
        return new State(current, Math.Max(first, lowest), min, max);
    }

    private static long ParsePage(ReadOnlySpan<byte> page, long start, long end, HashSet<long> ids,
        CancellationToken token)
    {
        if (page.Length <= 8 || ReadInt64LittleEndian(page) <= start)
            throw new InvalidOperationException("NTFS journal ended before the requested USN.");
        // Use the continuation USN supplied by NTFS; padding can separate consecutive records.
        long next = ReadInt64LittleEndian(page), previous = start - 1;
        var rest = page[8..];
        while (!rest.IsEmpty)
        {
            token.ThrowIfCancellationRequested();
            if (rest.Length < 8) throw new InvalidOperationException("Truncated USN record header.");
            int length = ReadInt32LittleEndian(rest);
            int version = ReadUInt16LittleEndian(rest[4..]);
            int header = version switch
            {
                2 => 60, 3 => 76, 4 => 64,
                _ => throw new InvalidOperationException($"Unsupported USN record version {version}.")
            };
            if (length < header || length > rest.Length || (length & 7) != 0)
                throw new InvalidOperationException("Invalid USN record length.");
            var record = rest[..length];
            long usn = ReadInt64LittleEndian(record[(version == 2 ? 24 : 40)..]);
            if (usn <= previous || usn >= next)
                throw new InvalidOperationException("USN record outside its journal interval.");
            if (usn >= end) break; // New writes may share the last page with the requested interval.

            if (version >= 3 && ReadUInt64LittleEndian(record[16..]) != 0)
                throw new InvalidOperationException("A 128-bit file ID cannot be mapped to an NTFS record.");
            if (version == 4)
            {
                int count = ReadUInt16LittleEndian(record[60..]), size = ReadUInt16LittleEndian(record[62..]);
                if (size < 16 || count > (length - header) / size)
                    throw new InvalidOperationException("Invalid USN extent array.");
            }
            else
            {
                int bytes = ReadUInt16LittleEndian(record[(header - 4)..]);
                int offset = ReadUInt16LittleEndian(record[(header - 2)..]);
                if (((offset | bytes) & 1) != 0 || offset < header || bytes > length - offset)
                    throw new InvalidOperationException("Invalid USN file name bounds.");
            }
            ids.Add(ReadInt64LittleEndian(record[8..]) & IdMask);
            previous = usn;
            rest = rest[length..];
        }
        return next;
    }
}
