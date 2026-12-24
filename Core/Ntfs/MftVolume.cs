using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

[assembly: System.Runtime.CompilerServices.InternalsVisibleTo("Orbit.Tests")]

namespace Orbit.Core;

public static partial class MftReader
{
    // Keep Windows I/O separate from the format parser; tests use an in-memory device.
    internal interface IDevice
    {
        int Control(uint code, byte[]? input, byte[] output);
        int Read(Span<byte> destination, long position);
    }

    private sealed class Device : IDevice, IDisposable
    {
        private readonly SafeFileHandle _handle;

        [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
        private static extern bool DeviceIoControl(SafeFileHandle handle, uint code,
            [In] byte[]? input, int inputLength, [Out] byte[] output, int outputLength,
            out int bytesReturned, IntPtr overlapped);

        public Device(string drive)
        {
            if (drive is not { Length: 2 } || !char.IsAsciiLetter(drive[0]) || drive[1] != ':')
                throw new ArgumentException("Expected a Windows drive letter such as C:.", nameof(drive));
            _handle = File.OpenHandle(@"\\.\" + drive, FileMode.Open, FileAccess.Read,
                FileShare.ReadWrite | FileShare.Delete);
        }

        public int Control(uint code, byte[]? input, byte[] output)
        {
            if (!DeviceIoControl(_handle, code, input, input?.Length ?? 0, output, output.Length,
                    out int n, IntPtr.Zero))
            {
                var reason = new Win32Exception(Marshal.GetLastWin32Error());
                throw new IOException($"NTFS request 0x{code:X} failed: {reason.Message} (Win32 {reason.NativeErrorCode}).", reason);
            }
            return n;
        }

        public int Read(Span<byte> destination, long position) => RandomAccess.Read(_handle, destination, position);
        public void Dispose() => _handle.Dispose();
    }

    internal sealed partial class Volume
    {
        private const uint GetVolumeData = 0x90064, GetFileRecord = 0x90068;
        private readonly IDevice _device;
        private readonly CancellationToken _token;
        private readonly int _sectorSize, _clusterSize, _recordSize;
        private readonly long _clusters, _mftLength, _mftStart;
        private readonly byte[] _input = new byte[8], _output;

        internal Volume(IDevice device, CancellationToken token)
        {
            _token = token;
            _device = device;
            byte[] data = new byte[96]; // NTFS_VOLUME_DATA_BUFFER
            int n = _device.Control(GetVolumeData, null, data);
            _clusters = I64(data, 16);
            _sectorSize = I32(data, 40);
            _clusterSize = I32(data, 44);
            _recordSize = I32(data, 48);
            _mftLength = I64(data, 56);
            _mftStart = I64(data, 64);
            if (n != data.Length || !ValidSize(_sectorSize, 512, 65536) ||
                !ValidSize(_clusterSize, _sectorSize, 2 << 20) || !ValidSize(_recordSize, 512, 65536) ||
                _clusters <= 0 || _clusters > long.MaxValue / _clusterSize || _mftStart <= 0 || _mftStart >= _clusters ||
                _mftLength < 6L * _recordSize || _mftLength > _clusters * _clusterSize ||
                _mftLength % _recordSize != 0 || _mftLength / _recordSize - 1 > IdMask)
                throw new InvalidDataException("Invalid NTFS volume geometry.");
            _output = new byte[16 + _recordSize];
        }

        private static bool ValidSize(int size, int min, int max) =>
            size >= min && size <= max && (size & (size - 1)) == 0;

        // The result is valid only until the next GetRecord call on this volume.
        private ReadOnlySpan<byte> GetRecord(long id)
        {
            _token.ThrowIfCancellationRequested();
            if (id >= _mftLength / _recordSize) return default;
            System.Buffers.Binary.BinaryPrimitives.WriteInt64LittleEndian(_input, id);
            int n = _device.Control(GetFileRecord, _input, _output);
            if (n < 12 + _recordSize || n > _output.Length || I32(_output, 8) != _recordSize)
                throw new InvalidDataException($"Invalid NTFS record length for {id}.");
            // This FSCTL returns the nearest in-use file record at or below the requested ID.
            long returned = I64(_output, 0) & IdMask;
            if (returned < id) return default;
            var record = _output.AsSpan(12, _recordSize);
            if (returned == id && record[..4].SequenceEqual("FILE"u8) && (U16(record, 22) & 1) == 0)
                return default;
            int sequence = U16(_output, 6);
            if (returned > id || !Prepare(record, _sectorSize, true) || !MatchesId(record, id) ||
                (sequence != 0 && sequence != U16(record, 16)))
                throw new InvalidDataException($"Invalid NTFS file record for {id}.");
            return record;
        }

        private ReadOnlySpan<byte> ExtensionRecord(long reference, long expectedBase)
        {
            var part = GetRecord(reference & IdMask);
            if (part.IsEmpty || I64(part, 32) != expectedBase || U16(part, 16) != unchecked((ushort)(reference >> 48)))
                throw new InvalidDataException($"Stale NTFS extension reference for record {expectedBase & IdMask}.");
            return part;
        }

        private int RoundToSector(int count) => (count + _sectorSize - 1) & -_sectorSize;

        private Memory<byte> AlignedBuffer(int length)
        {
            // Volume handles may be non-buffered even when opened without FILE_FLAG_NO_BUFFERING.
            int alignment = Math.Max(4096, _sectorSize);
            var buffer = GC.AllocateUninitializedArray<byte>(length + alignment - 1, pinned: true);
            long address = Marshal.UnsafeAddrOfPinnedArrayElement(buffer, 0).ToInt64();
            return buffer.AsMemory((int)(-address & (alignment - 1)), length);
        }

        private void ReadStream(List<Run> runs, ref int index, long offset, Span<byte> destination)
        {
            while (!destination.IsEmpty)
            {
                _token.ThrowIfCancellationRequested();
                while (index < runs.Count && offset >= runs[index].End) ++index;
                if (index >= runs.Count || runs[index].Start > offset)
                    throw new InvalidDataException($"Missing NTFS extent at stream offset {offset}.");
                var run = runs[index];
                int count = (int)Math.Min(run.End - offset, destination.Length);
                int n = _device.Read(destination[..count], run.Physical + (offset - run.Start));
                if (n <= 0 || n > count || n % _sectorSize != 0)
                    throw new EndOfStreamException($"Incomplete NTFS volume read at stream offset {offset}.");
                offset += n;
                destination = destination[n..];
            }
        }
    }
}
