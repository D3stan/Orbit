using Orbit.Core;

// Accept only a run ID so a standalone invocation can't scan an arbitrary path.
var run = Guid.ParseExact(args.Single(), "N");
var sandbox = Path.Combine(Path.GetTempPath(), "opencode", $"orbit-mcp-{run:N}");
var path = Path.Combine(sandbox, "Test files");
if (Directory.Exists(path)) throw new IOException("Fixture already exists.");
Environment.SetEnvironmentVariable("ORBIT_INDEX_DIR", Path.Combine(sandbox, "index"));

var archive = Directory.CreateDirectory(Path.Combine(path, "Archive"));
var recent = Directory.CreateDirectory(Path.Combine(path, "Recent"));
File.WriteAllBytes(Path.Combine(archive.FullName, "Report 100%_東京.bin"), new byte[8192]);
File.WriteAllBytes(Path.Combine(archive.FullName, "notes.txt"), new byte[64]);
File.WriteAllBytes(Path.Combine(recent.FullName, "Report new.bin"), new byte[256]);
var old = DateTimeOffset.FromUnixTimeSeconds(1_600_000_000).UtcDateTime;
// A folder's indexed timestamp includes the newest descendant.
foreach (var file in archive.GetFiles()) file.LastWriteTimeUtc = old;
archive.LastWriteTimeUtc = old;

Scanner.Scan(path, false, false, (_, _) => { }, default);
