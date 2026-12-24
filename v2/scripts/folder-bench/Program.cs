using System.Text.Json;
using Orbit.Core;

// Accept only a generated run ID, never a scan path. Require an isolated index too.
if (args is not [var id] || !Guid.TryParseExact(id, "N", out var run))
    throw new ArgumentException("Use Compare-Folder.ps1 to generate the fixture.");
var sandbox = Path.Combine(Environment.GetEnvironmentVariable("TEMP")!, "opencode", $"orbit-folder-{run:N}");
if (Path.GetDirectoryName(Storage.Location) != sandbox || File.GetAttributes(sandbox).HasFlag(FileAttributes.ReparsePoint))
    throw new InvalidOperationException("Expected a temporary benchmark index.");

Scanner.Scan(Path.Combine(sandbox, "fixture"), ntfs: false, force: false, (_, _) => { }, CancellationToken.None);
Console.WriteLine(JsonSerializer.Serialize(Catalog.Volumes().Single(), JsonSerializerOptions.Web));
