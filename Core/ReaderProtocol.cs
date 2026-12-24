using System.Buffers.Binary;
using System.IO.Pipes;

namespace Orbit.Core;

// Compiled into both endpoints; the protocol is internal to each assembly. Each request
// gets one reply, except the two MFT reads which get zero or more batches followed by End.
internal enum ReaderMessage : byte
{
    Ready = 1, Capture, Changed, Read, ReadMany, Entries, End, InvalidJournal, Failure
}

internal sealed class ReaderPacket
{
    internal const int MaxIds = 100_000;
    internal const int BufferSize = 64 * 1024;
    private const int MaxBytes = 9 + MaxIds * sizeof(long);
    private const long MaxId = 0x0000_FFFF_FFFF_FFFFL;
    private const int Version = 1;

    private readonly MemoryStream _data = new(BufferSize);
    private readonly BinaryReader _read;
    private readonly BinaryWriter _write;

    internal ReaderPacket()
    {
        _read = new BinaryReader(_data);
        _write = new BinaryWriter(_data);
    }

    internal static string PipeName(Guid id) => $"Orbit.Reader.{id:N}";

    internal static string Drive(string drive)
    {
        if (drive is not { Length: 2 } || !char.IsAsciiLetter(drive[0]) || drive[1] != ':')
            throw new ArgumentException("Expected a Windows drive letter such as C:.", nameof(drive));
        return drive.ToUpperInvariant();
    }

    internal bool HasData => _data.Position < _data.Length;
    internal bool HasEntries => _data.Length > 5;
    internal bool Full => _data.Length >= BufferSize - 1024; // room for another 255-character name

    internal void RequireEnd()
    {
        if (HasData) throw new InvalidDataException("Unexpected data in NTFS reader packet.");
    }

    internal void Begin(ReaderMessage message)
    {
        _data.SetLength(0);
        _write.Write(0); // frame length, including header
        _write.Write((byte)message);
    }

    internal void Send(PipeStream pipe, CancellationToken token)
    {
        int size = (int)_data.Length;
        if (size > MaxBytes) throw new InvalidDataException("Oversize NTFS reader packet.");
        BinaryPrimitives.WriteInt32LittleEndian(_data.GetBuffer(), size);
        pipe.WriteAsync(_data.GetBuffer().AsMemory(0, size), token).AsTask()
            .WaitAsync(TimeSpan.FromMinutes(2)).GetAwaiter().GetResult();
    }

    internal async Task<ReaderMessage> ReceiveAsync(PipeStream pipe, CancellationToken token)
    {
        _data.SetLength(4);
        await pipe.ReadExactlyAsync(_data.GetBuffer().AsMemory(0, 4), token).ConfigureAwait(false);
        int size = BinaryPrimitives.ReadInt32LittleEndian(_data.GetBuffer());
        if (size is < 5 or > MaxBytes) throw new InvalidDataException("Invalid NTFS reader packet length.");
        _data.SetLength(size);
        await pipe.ReadExactlyAsync(_data.GetBuffer().AsMemory(4, size - 4), token).ConfigureAwait(false);
        _data.Position = 4;
        return (ReaderMessage)_read.ReadByte();
    }

    internal void WriteHello(string drive)
    {
        Begin(ReaderMessage.Ready);
        _write.Write(Version);
        _write.Write((byte)drive[0]);
    }

    internal void CheckHello(ReaderMessage message, string drive)
    {
        if (message != ReaderMessage.Ready || _read.ReadInt32() != Version || _read.ReadByte() != drive[0])
            throw new InvalidDataException("The NTFS reader does not match this version of Orbit or the selected drive.");
        RequireEnd();
    }

    internal void WriteError(string message) => _write.Write(message[..Math.Min(message.Length, 1024)]);
    internal string ReadError() => _read.ReadString();

    internal void WriteCursor(Cursor cursor)
    {
        _write.Write(cursor.JournalId);
        _write.Write(cursor.NextUsn);
        _write.Write(cursor.Serial);
    }

    internal Cursor ReadCursor() => new(_read.ReadUInt64(), _read.ReadInt64(), _read.ReadUInt64());

    internal void WriteIds(IReadOnlyCollection<long> ids)
    {
        int remaining = ids.Count;
        if ((uint)remaining > MaxIds) throw new ArgumentOutOfRangeException(nameof(ids));
        _write.Write(remaining);
        foreach (long id in ids)
        {
            if (--remaining < 0 || (ulong)id > MaxId) throw new ArgumentOutOfRangeException(nameof(ids));
            _write.Write(id);
        }
        if (remaining != 0) throw new ArgumentException("The record collection changed.", nameof(ids));
    }

    internal long[] ReadIds()
    {
        int count = _read.ReadInt32();
        if ((uint)count > MaxIds || _data.Length - _data.Position != count * sizeof(long))
            throw new InvalidDataException("Invalid NTFS record count.");
        var ids = new long[count];
        for (int i = 0; i < count; ++i)
        {
            ids[i] = _read.ReadInt64();
            if ((ulong)ids[i] > MaxId) throw new InvalidDataException("Invalid NTFS record number.");
        }
        return ids;
    }

    internal void WriteEntry(Entry entry)
    {
        _write.Write(entry.Id);
        _write.Write(entry.ParentId);
        _write.Write(entry.Name);
        _write.Write(entry.IsDirectory);
        _write.Write(entry.Size);
        _write.Write(entry.Allocated);
        _write.Write(entry.ModifiedUtc);
        _write.Write(entry.Reparse);
    }

    internal Entry ReadEntry() => new(_read.ReadInt64(), _read.ReadInt64(), _read.ReadString(),
        _read.ReadBoolean(), _read.ReadInt64(), _read.ReadInt64(), _read.ReadInt64(), _read.ReadBoolean());
}
