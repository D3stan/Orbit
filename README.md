# Orbit for Windows

Orbit is a Windows disk usage explorer inspired by [Radix for macOS](https://github.com/colinvkim/Radix). It maps local drives and folders, searches indexed names, and compares folder sizes over time. **Orbit does not delete user files.** The review list saves selections for the current session only.

| Version | Start here | Requirements |
| --- | --- | --- |
| [v2 preview](v2/README.md) · Rust, Tauri and React | `dist\Orbit-v2\orbit-desktop.exe` or `dist\Orbit-v2.zip` | Windows x64, WebView2 Runtime |
| v1 · C# and WPF | `dist\Orbit\Orbit.exe` or `dist\Orbit.zip` | Windows x64, .NET 9 Desktop Runtime |

The two versions have separate indexes, history and MCP settings. The v1 source is tagged `orbit-v1`. For the unsigned v2 preview, start with a Standard scan as a regular user. See the [v2 instructions](v2/README.md) for permissions, usage, building and testing, and [benchmarks](v2/BENCHMARKS.md) for the measurements and their limits. The rest of this page covers **v1**.

## Run and scan

Install the [.NET 9 Desktop Runtime for Windows x64](https://dotnet.microsoft.com/en-us/download/dotnet/9.0). Run `dist\Orbit\Orbit.exe` or extract the entire ZIP and run `Orbit.exe`. Keep `Orbit.Reader.exe`, `Orbit.Mcp.exe`, and all sibling files and directories together.

- **Folder scan:** Press `Ctrl+O` and choose a local folder, or select a drive and choose **Standard scan**. Both use your current permissions and skip inaccessible paths and directory junction targets. Check **Skipped** for access issues. If Orbit opens an existing index, press `F5` to refresh it.
- **Fast NTFS scan:** Select an NTFS drive under **Drives**, choose **Fast NTFS scan…**, and approve the administrator prompt. The reader scans the Master File Table (MFT). Later scans can use the USN change journal to update changed records. If the journal cannot cover the interval, Orbit can rebuild the index from the MFT.
- **Monitoring:** Off by default. On an NTFS drive, manually select **Scan and monitor…** or **Monitor changes…** and approve the administrator prompt. Orbit checks for changes every minute while open. Choose **Stop monitoring** or close Orbit to stop.

## Explore the results

Switch between **Sunburst** for the folder hierarchy and **Treemap** to compare areas. Hover for size and share, click to inspect, and double-click a folder to enter it. Click the sunburst center to go up.

| Shortcut | Action |
| --- | --- |
| `Alt+Left` / `Alt+Right` / `Alt+Up` | Back, forward, or parent folder |
| `Ctrl+F` / `Esc` | Focus search or clear it. Use the scope button to switch between the current folder and the whole index. |
| Arrow keys on the map | Left/right move between items; up/down move to a parent or child. |
| `Space` / `Enter` / `Backspace` on the map | Select, enter a folder, or go up |

**Size** and map proportions use logical bytes (file lengths). **On disk** in the inspector shows allocated bytes reported by the filesystem. Compression, sparse files, and cluster rounding can make these differ.

NTFS scans count one path per file ID where available, so a hard-linked file may appear under only one folder. Skipped paths, alternate data streams, and filesystem overhead can make totals differ from the used space Windows reports. Parent totals include their children; adding both double-counts data.

**Compare daily scans** needs snapshots of the same location on two different UTC days. Orbit keeps up to 35 days of history, with one snapshot per scan day for the root and folders of at least 1 MiB. It compares the latest snapshot with the earlier one closest to the requested interval. Renames and moves appear as removals and additions. A missing folder may have fallen below the threshold. Switching between standard and journal-backed drive scans resets drive history. Older entries cannot be reconstructed from a new index.

## Local data and optional MCP access

Orbit stores SQLite indexes and history in `%LOCALAPPDATA%\Orbit\Indexes`. To change the location, set `ORBIT_INDEX_DIR` to the same absolute directory for the desktop app and MCP server before starting them. Indexes contain names, paths, sizes, and timestamps. An elevated scan can expose names from restricted folders. Protect this directory and connect only trusted clients: tool results can disclose those paths to a client and its model provider.

For a drive with millions of files, allow several GB of working space during a rebuild. To keep the index on a different drive, choose a local, private folder via `ORBIT_INDEX_DIR` before the first scan. Keep the app and its helper together in a trusted folder. This build is unsigned. Only approve the Windows prompt when you initiated a fast scan and the prompt identifies the expected `Orbit.Reader.exe`. Use the same Windows account for approval.

Scan in Orbit first. The six read-only MCP tools query saved metadata over standard input/output. They cannot start scans or return file contents. For OpenCode, merge the Orbit server entry from the generated `opencode.mcp.example.json` into your configuration. The ZIP example assumes `C:\Orbit\Orbit.Mcp.exe`; adjust the command to match your extraction path.

| Tool | Example arguments | Result |
| --- | --- | --- |
| `orbit_volumes` | `{}` | Indexed drives and folder roots. Use a returned `volume` in the calls below. |
| `orbit_browse` | `{"volume":"C:","limit":100,"offset":0}` | Direct children. Pass a returned folder's numeric `id` as `parent` to descend. Increase `offset` by `limit` to page. |
| `orbit_find` | `{"volume":"C:","query":"cache"}` | Entries whose names contain the query |
| `orbit_largest` | `{"volume":"C:","filesOnly":true,"limit":10}` | Largest indexed files. Use `foldersOnly` instead for folder totals. |
| `orbit_stale_folders` | `{"volume":"C:","days":180,"minBytes":1048576}` | Folders with older modification times. Age alone cannot establish disuse. |
| `orbit_growth` | `{"volume":"C:","days":7}` | Folder size changes between available snapshots |

## Build and test

From the source root on Windows with the .NET 9 SDK, run in PowerShell:

```powershell
dotnet build Orbit.sln -c Release
dotnet run --project .\Tests\Orbit.Tests.csproj -c Release
dotnet run --project .\CoordinatorTests -c Release
dotnet run --project .\UiTests -c Release
dotnet run --project .\Bench -c Release -- 100000
.\scripts\Test-Mcp.ps1
.\scripts\Publish.ps1 -Zip
.\scripts\Test-Package.ps1
```

The tests exercise folder scans, index updates, queries, cancellation, and the MCP protocol using temporary data. Publishing creates `dist\Orbit\` and `dist\Orbit.zip`. Omit `-Zip` to publish only the directory.
