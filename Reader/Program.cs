using System.Globalization;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.Principal;
using Microsoft.Win32.SafeHandles;

namespace Orbit.Core;

internal static class Program
{
    [DllImport("kernel32.dll", ExactSpelling = true)]
    private static extern bool GetNamedPipeServerProcessId(SafePipeHandle pipe, out uint pid);

    private static int Main(string[] args)
    {
        try
        {
            if (args.Length != 3 || !Guid.TryParseExact(args[0], "N", out var id) || id == Guid.Empty ||
                !uint.TryParse(args[1], NumberStyles.None, CultureInfo.InvariantCulture, out uint parent) || parent == 0)
                return 2;
            string drive = ReaderPacket.Drive(args[2]);

            // The server runs at medium integrity. It must never be able to impersonate us.
            using var pipe = new NamedPipeClientStream(".", ReaderPacket.PipeName(id), PipeDirection.InOut,
                PipeOptions.Asynchronous, TokenImpersonationLevel.Anonymous);
            pipe.Connect(10_000);
            using var identity = WindowsIdentity.GetCurrent();
            // CurrentUserOnly on the server sets the owner to the unelevated user's SID.
            // An elevated token's default *owner* may be Administrators; compare the user SID.
            if (!GetNamedPipeServerProcessId(pipe.SafePipeHandle, out uint pid) || pid != parent ||
                pipe.GetAccessControl().GetOwner(typeof(SecurityIdentifier)) != identity.User)
                return 3;

            Serve(pipe, drive);
            return 0;
        }
        catch (EndOfStreamException) { return 0; } // The caller closed its only connection.
        catch (OperationCanceledException) { return 0; }
        catch (Exception) { return 1; } // Includes disconnects. No prompts, dumps or log files.
    }

    private static void Serve(PipeStream pipe, string drive)
    {
        using var stop = new CancellationTokenSource();
        var token = stop.Token;
        var request = new ReaderPacket();
        var reply = new ReaderPacket();
        reply.WriteHello(drive);
        reply.Send(pipe, token);

        // Keep a read outstanding while scanning. Closing the other end cancels the scan
        // even if the current journal/MFT operation has not emitted a single result yet.
        async Task<ReaderMessage> NextRequest()
        {
            try { return await request.ReceiveAsync(pipe, token).ConfigureAwait(false); }
            catch { stop.Cancel(); throw; }
        }

        var next = NextRequest();
        while (true)
        {
            var command = next.WaitAsync(TimeSpan.FromMinutes(10)).GetAwaiter().GetResult();
            if (command is not (ReaderMessage.Capture or ReaderMessage.Changed or ReaderMessage.Read or ReaderMessage.ReadMany))
                throw new InvalidDataException("Unknown NTFS reader command.");
            var from = command == ReaderMessage.Changed ? request.ReadCursor() : null;
            var to = command == ReaderMessage.Changed ? request.ReadCursor() : null;
            var ids = command == ReaderMessage.ReadMany ? request.ReadIds() : null;
            request.RequireEnd();
            next = NextRequest();

            try
            {
                token.ThrowIfCancellationRequested();
                switch (command)
                {
                    case ReaderMessage.Capture:
                        reply.Begin(command);
                        reply.WriteCursor(Journal.Capture(drive));
                        break;
                    case ReaderMessage.Changed:
                        if (from!.NextUsn < 0 || to!.NextUsn < from.NextUsn ||
                            to.NextUsn - from.NextUsn > 256L * 1024 * 1024)
                            throw new InvalidOperationException("Invalid or oversized journal interval.");
                        var changed = Journal.Changed(drive, from, to, token);
                        if (changed.Count > ReaderPacket.MaxIds)
                            throw new InvalidOperationException("Too many changed records for an incremental scan.");
                        reply.Begin(command);
                        reply.WriteIds(changed);
                        break;
                    case ReaderMessage.Read:
                    case ReaderMessage.ReadMany:
                        var entries = ids == null ? MftReader.Read(drive, token) : MftReader.ReadMany(drive, ids, token);
                        reply.Begin(ReaderMessage.Entries);
                        foreach (Entry entry in entries)
                        {
                            reply.WriteEntry(entry);
                            if (!reply.Full) continue;
                            reply.Send(pipe, token);
                            reply.Begin(ReaderMessage.Entries);
                        }
                        if (reply.HasEntries) reply.Send(pipe, token);
                        reply.Begin(ReaderMessage.End);
                        break;
                }
            }
            catch (InvalidOperationException e) when (command is ReaderMessage.Capture or ReaderMessage.Changed)
            {
                reply.Begin(ReaderMessage.InvalidJournal);
                reply.WriteError(e.Message);
            }
            catch (Exception e) when (e is IOException or InvalidDataException or UnauthorizedAccessException or InvalidOperationException)
            {
                reply.Begin(ReaderMessage.Failure);
                reply.WriteError(e.Message);
                reply.Send(pipe, token);
                return;
            }
            reply.Send(pipe, token);
        }
    }
}
