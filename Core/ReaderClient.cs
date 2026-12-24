using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.Principal;
using Microsoft.Win32.SafeHandles;

namespace Orbit.Core;

/// <summary>One drive, one on-demand reader process. Finish each enumeration before starting another request.</summary>
public sealed class ReaderClient : IDisposable
{
    private readonly NamedPipeServerStream _pipe;
    private readonly ReaderPacket _packet = new();
    private readonly CancellationTokenSource _stop = new();
    private readonly CancellationToken _stopping;
    private readonly CancellationTokenRegistration _cancel;
    private int _busy, _closed;

    private ReaderClient(NamedPipeServerStream pipe, CancellationToken token)
    {
        _pipe = pipe;
        _stopping = _stop.Token;
        _cancel = token.Register(Close);
    }

    [DllImport("kernel32.dll", ExactSpelling = true)]
    private static extern bool GetNamedPipeClientProcessId(SafePipeHandle pipe, out uint pid);

    public static ReaderClient Start(string drive, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        drive = ReaderPacket.Drive(drive);
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException("NTFS scans require Windows.");
        using var identity = WindowsIdentity.GetCurrent();
        if (new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator))
            throw new UnauthorizedAccessException("Run Orbit as a standard user. Only its NTFS reader needs elevation.");

        // The development override must never be passed to ShellExecute/runas.
        string? testExe = Environment.GetEnvironmentVariable("ORBIT_READER_EXE");
        string path = testExe ?? Path.Combine(AppContext.BaseDirectory, "Orbit.Reader.exe");
        if (!Path.IsPathFullyQualified(path) || !char.IsAsciiLetter(path[0]) || path[1] != ':' ||
            !path.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) || !File.Exists(path))
            throw new FileNotFoundException("Cannot find the local Orbit NTFS reader executable.", path);

        var id = Guid.NewGuid();
        var launch = new ProcessStartInfo(path)
        {
            WorkingDirectory = Path.GetDirectoryName(path)!,
            UseShellExecute = testExe == null,
            Verb = testExe == null ? "runas" : "",
            WindowStyle = ProcessWindowStyle.Hidden,
            CreateNoWindow = true,
            ArgumentList = { id.ToString("N"), Environment.ProcessId.ToString(CultureInfo.InvariantCulture), drive }
        };
        var pipe = new NamedPipeServerStream(ReaderPacket.PipeName(id), PipeDirection.InOut, 1,
            PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly | PipeOptions.FirstPipeInstance,
            ReaderPacket.BufferSize, ReaderPacket.BufferSize);
        try
        {
            using var worker = Process.Start(launch) ?? throw new IOException("Could not start the NTFS reader.");
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
            timeout.CancelAfter(TimeSpan.FromSeconds(20));
            try
            {
                var connected = pipe.WaitForConnectionAsync(timeout.Token);
                var exited = worker.WaitForExitAsync(timeout.Token);
                if (Task.WhenAny(connected, exited).GetAwaiter().GetResult() == exited)
                {
                    exited.GetAwaiter().GetResult();
                    throw new IOException("The NTFS reader exited before connecting. Approve elevation with the same Windows account.");
                }
                connected.GetAwaiter().GetResult();
                if (!GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid) || pid != worker.Id)
                    throw new UnauthorizedAccessException("Unexpected process on the NTFS reader pipe.");

                var hello = new ReaderPacket();
                hello.CheckHello(hello.ReceiveAsync(pipe, timeout.Token).GetAwaiter().GetResult(), drive);
                token.ThrowIfCancellationRequested();
                return new ReaderClient(pipe, token);
            }
            catch (OperationCanceledException) when (!token.IsCancellationRequested)
            {
                throw new TimeoutException("Timed out connecting to the NTFS reader.");
            }
            finally { timeout.Cancel(); }
        }
        catch (Win32Exception e) when (e.NativeErrorCode == 1223)
        {
            pipe.Dispose();
            throw new OperationCanceledException("Administrator approval was cancelled.", e, token);
        }
        catch
        {
            pipe.Dispose();
            throw;
        }
    }

    public Cursor Capture()
    {
        using var call = new Call(this, ReaderMessage.Capture, default);
        call.Send();
        call.Receive(ReaderMessage.Capture);
        Cursor cursor = _packet.ReadCursor();
        call.Complete();
        return cursor;
    }

    public IReadOnlyCollection<long> Changed(Cursor from, Cursor to, CancellationToken token)
    {
        ArgumentNullException.ThrowIfNull(from);
        ArgumentNullException.ThrowIfNull(to);
        using var call = new Call(this, ReaderMessage.Changed, token);
        _packet.WriteCursor(from);
        _packet.WriteCursor(to);
        call.Send();
        call.Receive(ReaderMessage.Changed);
        long[] ids = _packet.ReadIds();
        call.Complete();
        return ids;
    }

    public IEnumerable<Entry> Read(CancellationToken token) => Entries(null, token);

    public IEnumerable<Entry> ReadMany(IReadOnlyCollection<long> ids, CancellationToken token)
    {
        ArgumentNullException.ThrowIfNull(ids);
        return Entries(ids, token);
    }

    private IEnumerable<Entry> Entries(IReadOnlyCollection<long>? ids, CancellationToken token)
    {
        using var call = new Call(this, ids == null ? ReaderMessage.Read : ReaderMessage.ReadMany, token);
        if (ids != null) _packet.WriteIds(ids);
        call.Send();
        while (call.Receive(ReaderMessage.End) == ReaderMessage.Entries)
        {
            while (_packet.HasData)
            {
                _stopping.ThrowIfCancellationRequested();
                yield return _packet.ReadEntry();
            }
        }
        call.Complete();
    }

    // A partial read (including a consumer breaking out of foreach) must close the pipe:
    // otherwise more batches from this request could be mistaken for the next response.
    private sealed class Call : IDisposable
    {
        private readonly ReaderClient _owner;
        private readonly CancellationTokenRegistration _cancel;
        private bool _complete;

        internal Call(ReaderClient owner, ReaderMessage command, CancellationToken token)
        {
            token.ThrowIfCancellationRequested();
            owner._stopping.ThrowIfCancellationRequested();
            if (Interlocked.Exchange(ref owner._busy, 1) != 0)
                throw new InvalidOperationException("Another NTFS reader request is already in progress.");
            _owner = owner;
            _cancel = token.Register(owner.Close);
            owner._packet.Begin(command);
        }

        internal void Send()
        {
            try { _owner._packet.Send(_owner._pipe, _owner._stopping); }
            catch (Exception) when (_owner._stopping.IsCancellationRequested)
            { throw new OperationCanceledException(_owner._stopping); }
        }

        internal ReaderMessage Receive(ReaderMessage expected)
        {
            ReaderMessage message;
            try
            {
                message = _owner._packet.ReceiveAsync(_owner._pipe, _owner._stopping)
                    .WaitAsync(TimeSpan.FromMinutes(2)).GetAwaiter().GetResult();
            }
            catch (Exception) when (_owner._stopping.IsCancellationRequested)
            { throw new OperationCanceledException(_owner._stopping); }
            if (message == ReaderMessage.InvalidJournal && expected is ReaderMessage.Capture or ReaderMessage.Changed)
            {
                string error = _owner._packet.ReadError();
                Complete(); // scanner can fall back to a full scan on this same session
                throw new InvalidOperationException(error);
            }
            if (message == ReaderMessage.Failure) throw new IOException(_owner._packet.ReadError());
            if (message != expected && !(expected == ReaderMessage.End && message == ReaderMessage.Entries))
                throw new InvalidDataException("Unexpected NTFS reader response.");
            return message;
        }

        internal void Complete()
        {
            _owner._packet.RequireEnd();
            _owner._stopping.ThrowIfCancellationRequested();
            _complete = true;
        }

        public void Dispose()
        {
            _cancel.Dispose();
            if (!_complete) _owner.Dispose();
            Volatile.Write(ref _owner._busy, 0);
        }
    }

    private void Close()
    {
        if (Interlocked.Exchange(ref _closed, 1) != 0) return;
        _stop.Cancel();
        _pipe.Dispose();
        _stop.Dispose();
    }

    public void Dispose()
    {
        Close();
        _cancel.Dispose();
    }
}
