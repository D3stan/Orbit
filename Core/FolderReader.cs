using System.Buffers.Binary;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace Orbit.Core;

/// <summary>Windows directory scan using the caller's ordinary list-directory rights.</summary>
public static class FolderReader
{
    private const long Root = 5;
    private const long IdMask = 0x0000_FFFF_FFFF_FFFFL;
    private const int FileIdBothDirectoryInfo = 10, FileFullDirectoryInfo = 14;
    private const int NoMoreFiles = 18;

    /// <summary>Reports inaccessible paths through skipped. Only the first NTFS hard link is counted.</summary>
    public static IEnumerable<Entry> Read(string path, Action<string> skipped, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        var root = new DirectoryInfo(Path.TrimEndingDirectorySeparator(Path.GetFullPath(path)));
        FileAttributes attributes;
        long modified;
        try
        {
            attributes = root.Attributes;
            if (attributes == (FileAttributes)(-1) || !attributes.HasFlag(FileAttributes.Directory))
                throw new DirectoryNotFoundException(root.FullName);
            modified = new DateTimeOffset(root.LastWriteTimeUtc).ToUnixTimeSeconds();
        }
        catch (Exception ex) when (ex is UnauthorizedAccessException or IOException)
        {
            skipped(root.FullName);
            yield break;
        }

        bool reparse = attributes.HasFlag(FileAttributes.ReparsePoint);
        yield return new Entry(Root, 0, root.Name, true, 0, 0, modified, reparse);
        if (reparse) yield break;

        var pending = new Stack<(string Path, long Id)>();
        pending.Push((root.FullName, Root));
        var seen = new HashSet<long> { Root };
        var buffer = new byte[64 * 1024];
        bool ntfs = false;
        while (pending.TryPop(out var dir))
        {
            token.ThrowIfCancellationRequested();
            using var handle = CreateFileW(Extended(dir.Path), 1 /* FILE_LIST_DIRECTORY */,
                FileShare.ReadWrite | FileShare.Delete, 0, FileMode.Open,
                0x02000000 /* BACKUP_SEMANTICS */ | 0x00200000 /* OPEN_REPARSE_POINT */, 0);
            if (handle.IsInvalid)
            {
                skipped(dir.Path);
                continue;
            }

            if (dir.Id == Root)
            {
                var fs = new StringBuilder(64);
                ntfs = GetVolumeInformationByHandleW(handle, 0, 0, 0, 0, 0, fs, fs.Capacity)
                    && string.Equals(fs.ToString(), "NTFS", StringComparison.OrdinalIgnoreCase);
            }

            // Both directory information classes return allocation and EOF in batches. Only
            // use 64-bit file references on NTFS; ReFS needs 128 bits and FAT IDs can change.
            bool withIds = ntfs;
            bool first = true;
            while (true)
            {
                token.ThrowIfCancellationRequested();
                if (!GetFileInformationByHandleEx(handle, withIds ? FileIdBothDirectoryInfo : FileFullDirectoryInfo,
                        buffer, buffer.Length))
                {
                    int error = Marshal.GetLastWin32Error();
                    if (first && withIds && error is 1 or 50 or 87)
                    {
                        withIds = false;
                        continue;
                    }
                    if (error != NoMoreFiles) skipped(dir.Path);
                    break;
                }
                first = false;
                int offset = 0;
                do
                {
                    token.ThrowIfCancellationRequested();
                    var entry = Decode(buffer, ref offset, dir.Id, withIds, seen);
                    if (entry is null) continue;
                    if (entry.IsDirectory && !entry.Reparse)
                        pending.Push((Path.Join(dir.Path, entry.Name), entry.Id));
                    yield return entry;
                } while (offset != 0);
            }
        }
    }

    private static Entry? Decode(byte[] buffer, ref int offset, long parent, bool withIds, HashSet<long> seen)
    {
        // FILE_ID_BOTH_DIR_INFO and FILE_FULL_DIR_INFO share a prefix through EaSize.
        ReadOnlySpan<byte> data = buffer.AsSpan(offset);
        int next = BinaryPrimitives.ReadInt32LittleEndian(data);
        offset = next == 0 ? 0 : offset + next;
        int bytes = BinaryPrimitives.ReadInt32LittleEndian(data[60..]);
        var name = MemoryMarshal.Cast<byte, char>(data.Slice(withIds ? 104 : 68, bytes));
        if (name is "." or "..") return null;

        long id = withIds ? BinaryPrimitives.ReadInt64LittleEndian(data[96..]) & IdMask : 0;
        if (id == 0)
        {
            // Keep deterministic path IDs outside the NTFS record range, even across restarts.
            ulong hash = (ulong)parent;
            foreach (char c in name) hash = unchecked((hash ^ c) * 1099511628211UL);
            id = (long)(hash & long.MaxValue) | (1L << 62);
            while (!seen.Add(id)) id = id == long.MaxValue ? 1L << 62 : id + 1;
        }
        else if (!seen.Add(id)) return null;

        var attrs = (FileAttributes)BinaryPrimitives.ReadInt32LittleEndian(data[56..]);
        bool directory = (attrs & FileAttributes.Directory) != 0;
        bool reparse = (attrs & FileAttributes.ReparsePoint) != 0;
        long write = BinaryPrimitives.ReadInt64LittleEndian(data[24..]);
        // These are the directory entry's own sizes, including any locally stored bytes
        // of cloud placeholders. No file or reparse target is opened to retrieve them.
        long size = directory ? 0 : BinaryPrimitives.ReadInt64LittleEndian(data[40..]);
        long allocated = directory ? 0 : BinaryPrimitives.ReadInt64LittleEndian(data[48..]);
        return new Entry(id, parent, new string(name), directory, size, allocated,
            write > 0 ? write / TimeSpan.TicksPerSecond - 11644473600L : 0, reparse);
    }

    private static string Extended(string path) => path.StartsWith(@"\\?\", StringComparison.Ordinal) ? path :
        path.StartsWith(@"\\", StringComparison.Ordinal) ? @"\\?\UNC\" + path[2..] : @"\\?\" + path;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(string name, int access, FileShare share, nint security,
        FileMode mode, int flags, nint template);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle handle, int infoClass,
        [Out] byte[] buffer, int length);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern bool GetVolumeInformationByHandleW(SafeFileHandle handle, nint label, int labelLength,
        nint serial, nint componentLength, nint flags, StringBuilder fileSystem, int length);
}
