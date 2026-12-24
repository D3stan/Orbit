# Orbit for Windows

Orbit shows which folders take up space on Windows and how they grow over time. Explore a sunburst, compare folders in a treemap, or ask an agent about a saved scan. Inspired by [Radix for macOS](https://github.com/colinvkim/Radix).

![Orbit explores a 267 GiB sample scan, finds two video clips, selects one scan in MCP setup and shows an example agent reply.](docs/orbit.gif)

*Orbit v2 with a fictional drive and an illustrative agent query. Scans leave your files untouched. Orbit stores its own local index and history.*

## Get started with v2

The [Rust, Tauri and React preview](v2/README.md) runs on Windows x64 with the WebView2 Runtime. It is **unsigned**. Build from a trusted checkout in a regular PowerShell session with the [build prerequisites](v2/README.md#build-from-source):

```powershell
.\v2\scripts\Publish.ps1 -Zip
.\dist\Orbit-v2\orbit-desktop.exe
```

1. Press `Ctrl+O` to scan a local folder or select a drive and choose **Standard scan**. Check **Skipped** for inaccessible items. **Fast NTFS scan** is optional and requires separate administrator approval.
2. Double-click a large folder to see what’s inside. Press `Ctrl+F`, choose **Entire scan**, and search for an extension like `.mov`. The review list bookmarks items for this session. Orbit has no file deletion command.
3. Open the **Settings** gear (`Ctrl+,`) for the first-scan guide, default map, layout preferences and MCP setup. Use `F5` to refresh. Compare daily scans after scanning the same location on different UTC days.

See [permissions and first-scan recovery](v2/README.md#first-scan), [benchmarks](v2/BENCHMARKS.md) and [how the scanner works](v2/CONTRACTS.md).

## Ask an agent about disk usage

**Sharing starts empty.** In **Settings → MCP setup**, choose only the saved scans your agent should see. Select **Generate configuration**, choose **OpenCode v2** or **Generic MCP**, and copy the entry into your client’s configuration. [Setup instructions and privacy details](v2/README.md#optional-mcp-access) explain the extra consent for Fast indexes.

Try these prompts with a connected agent:

> Use `orbit_volumes` to list the scans I shared. Which locations can you see?

> On the shared studio drive, find the largest `.mov` files. Show their paths and sizes in GiB, then add up the files only.

> Which folders grew the most over the past week? Give me the actual comparison dates and flag any missing history.

For the demo drive, the agent calls `orbit_find` with `{"volume":"O:","query":".mov"}`. This searches for a substring, so the agent checks that each match is a file whose name ends in `.mov` before adding its size. The server also offers `orbit_browse`, `orbit_largest`, `orbit_stale_folders` and `orbit_growth`. It can query saved metadata only. File names and paths can still be sensitive and your client may send them to a model provider.

## Versions

| Version | Start here | Requirements |
| --- | --- | --- |
| [v2 preview](v2/README.md) · Rust, Tauri and React | `dist\Orbit-v2\orbit-desktop.exe` or `dist\Orbit-v2.zip` | Windows x64, WebView2 Runtime |
| v1 · C# and WPF | `dist\Orbit\Orbit.exe` or `dist\Orbit.zip` | Windows x64, .NET 9 Desktop Runtime |

The two versions use separate indexes, history and MCP settings. Build outputs are local. The original C# source is tagged [`orbit-v1`](https://github.com/D3stan/Orbit/tree/orbit-v1).

<details>
<summary>Legacy v1: setup, controls, MCP and build instructions</summary>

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

</details>
