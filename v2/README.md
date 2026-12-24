# Orbit v2 for Windows — PREVIEW

Orbit shows where disk space goes and how folder sizes change over time. This Rust preview runs alongside C# v1 and keeps separate indexes. Scans are read-only for your files: Orbit writes its own local index and history, and never edits or deletes scanned files.

## First scan

1. Use a build from a source you trust. **This preview is unsigned.** The desktop app requires the Microsoft Edge WebView2 Runtime.
2. Extract the package to a local directory on a fixed drive. Keep all four executables together: `orbit-desktop.exe`, `orbit-reader.exe` (elevated helper), `orbit-mcp.exe` (optional MCP server) and `orbit-cli.exe` (command line).
3. Open `orbit-desktop.exe` as a regular user. Select a drive and choose **Standard scan**, or press `Ctrl+O` to choose a local folder. Choosing a new folder starts a Standard scan. Check **Skipped**: inaccessible items can leave totals incomplete.
4. Browse the map or search the index. Logical size measures file length; allocated size measures space used on disk. Open **Settings** with the gear at the top right or `Ctrl+,`. **Get started** walks through a first scan. **Display** saves your default map and can remember panel visibility and map height on this PC.

**Fast mode and monitoring are experimental.** Both require a whole NTFS drive, your explicit approval, Windows administrator consent (UAC) for `orbit-reader.exe`, and a readable USN change journal. The helper can see metadata outside your usual access rights. Approve it only for a drive you’re authorized to inspect. If the journal resets or too many changes accumulate, Orbit may rebuild the index. If the journal is unreadable or you decline elevation, use a standard scan.

The desktop checks that the reader matches the one built with it. Fast options are hidden when that check fails. Keep both files in the same trusted directory, away from junctions and links. The check cannot verify the publisher of an unsigned package. The desktop, CLI and MCP server refuse to run as administrator.

Monitoring is off by default. When enabled, Orbit reuses the approved reader and checks for changes once a minute until you stop it or close the desktop. A failed refresh or cancellation before commit leaves the previous snapshot available. Activity after the captured journal boundary can appear in the next refresh. The live filesystem is never frozen.

**If the drive is busy:** Windows can reuse a deleted folder’s record number while Orbit is reading the drive. Orbit checks which folder now occupies that record and verifies what happened to its old children. If a folder moved intact, it can keep its contents. Orbit rechecks affected records before publishing the result and can retry the full scan once. No busy folders are deliberately excluded. The first Fast refresh of an older index may need a full read to record directory identities.

If the journal loses changes, hits a replay limit or still has an unresolved directory reuse conflict, a first scan may show a **local estimate**. This requires a complete, validated file table. Sizes and paths may be stale. Estimates have no journal checkpoint, do not enter comparison history, and are unavailable to monitoring and MCP. Press `F5` to request another full scan. If there was already a saved scan, Orbit keeps it instead. Incomplete reads, storage failures and cancelled scans cannot produce an estimate.

## Explore a scan

- Switch between **Sunburst** and **Treemap**. Hover for size and share, click to inspect, and double-click a folder to explore it. Click the sunburst center to go up. Drag the divider to resize the chart. The map groups small entries; use the table or search to find individual items.
- On the map, use the arrow keys to move, `Space` to select, `Enter` to open and `Backspace` to go up. Use `Alt+Left`, `Alt+Right` and `Alt+Up` for navigation. `F5` refreshes the selected scan; the arrow beside Refresh opens scan options.
- Press `Ctrl+F` to search by name. Choose **Current folder** for direct children or **Entire scan** for all indexed paths in this location. Filters include files, folders, size and last modification time. Column sorting applies to the current page of results.
- **Add to review list** keeps a bookmark until you exit. **Reveal in Explorer** selects the current path. Orbit has no move or delete command.

### Command line

The CLI performs standard scans only. It writes JSON to standard output and diagnostic messages to standard error. Use an absolute local folder or a drive such as `D:`. Press Ctrl+C to cancel a scan.

```powershell
.\orbit-cli.exe scan 'C:\Projects'
.\orbit-cli.exe volumes
.\orbit-cli.exe browse 'C:\Projects' --limit 50
.\orbit-cli.exe find 'C:\Projects' cache --folders-only
.\orbit-cli.exe growth 'C:\Projects' --days 7
```

## History and privacy

Successful scans and updates save one folder-size snapshot per **UTC day** for up to 35 days. History includes the scan root and folders of at least 1 MiB. Later updates refresh that day’s snapshot. Scan the same root on different UTC days and select **Compare daily scans** to see up to 500 of the largest changes. Orbit uses the available earlier day closest to the chosen interval. A move, rename or crossing the size threshold can appear as a removal or addition. Switching scan methods or changing the physical volume resets that root’s history.

Standard scans skip junction targets and count one path per known NTFS file ID. Windows may temporarily prevent renaming directories during enumeration. Named streams, inaccessible files and filesystem overhead can cause differences from Windows disk usage. Parent sizes already include descendants. Map areas use logical bytes. Sizes use binary units (1 GiB = 1,024 MiB). IDs are decimal strings to preserve their precision.

Orbit stores names, paths, sizes and timestamps in one unencrypted SQLite database per scanned root under `%LOCALAPPDATA%\Orbit\v2\Indexes`. File contents are excluded. Keep the directory private. Other software running as you or as administrator can read it. Orbit keeps v1 indexes and history separate and leaves them in place.

**Upgrading from an earlier v2 preview:** Once this build saves a scan, older previews cannot update that root’s index. Use the new build for future scans. Fast scans now record directory identities, so replacing a folder at the same path can appear as a removal and an addition in history.

The default store requires private permissions on a fixed local NTFS drive. To use another location, set `ORBIT_V2_INDEX_DIR` to an absolute, dedicated directory before starting each v2 program, including the MCP server. You manage permissions on Standard scan overrides. For Fast, the override must already exist and pass the same privacy checks as the default store. Orbit rejects links, shared permissions or unrelated files there. It leaves existing permissions unchanged. Fast scans can require more memory because SQLite keeps temporary sorts in memory.

### Optional MCP access

**No roots are shared by default.** The Model Context Protocol (MCP) server lets a connected agent query saved scans. It cannot start a scan, request elevation, open file contents or change your files.

1. Scan a specific folder or drive. Open **Settings → MCP setup** and select the exact scans to share. Leaving everything unchecked generates a configuration that shares nothing.
2. For a Fast index, review **Allow Fast indexes**. This permission applies to all selected locations, including future Fast scans that replace a Standard scan. Use separate server configurations to isolate permissions.
3. Click **Generate configuration**. Choose **OpenCode v2** or **Generic MCP**, then **Copy configuration**. The generated JSON uses the executable next to the running desktop and includes `ORBIT_V2_INDEX_DIR` if set. Keep the package in that location or regenerate the configuration after moving it.
4. In OpenCode v2, merge the `orbit` entry into `mcp.servers` in `opencode.json`. Other clients using `mcpServers` can use the generic entry. Keep existing servers. Paste the full JSON only into an empty configuration. Save and reload the client if required. For OpenCode, `opencode mcp list` shows the connection status.
5. Ask: “Use `orbit_volumes` to list the scans I shared.” Check that only the intended roots appear. Then try “Use `orbit_largest` to show the ten largest files in my shared folder.” For comparisons, `orbit_growth` needs history on different UTC days. Remove the client entry or its `--share` arguments and reload the client to revoke access. Closing Settings clears the wizard selections; it cannot change a configuration you already copied.

To configure a client manually, launch `orbit-mcp.exe` over standard input/output with one `--share` per indexed root. For example, from the package directory:

```powershell
.\orbit-mcp.exe --share 'C:\Projects' --share 'D:\Photos'
```

The server provides read-only access to indexed metadata. Names and paths can reveal sensitive information, and your client may send results to a model provider. Share only roots you have permission to disclose. To narrow access, scan and share a specific folder instead of its entire drive.

Sharing a standard index does **not** authorize access to a subsequent fast scan. Journal-backed indexes require the additional `--include-elevated` flag. `--share-all` covers current and future roots, so prefer individual `--share` arguments. The packaged `opencode.mcp.example.json` starts with no shares. To use it, adjust the executable path and add the chosen arguments as separate strings to its `command` array. No client registration is performed by Orbit.

## Build from source

On Windows x64 with stable Rust (MSVC via rustup), Visual Studio C++ Build Tools, the Windows SDK and Node.js 22.12+ with npm, run this in a regular PowerShell session from the repository root:

```powershell
.\v2\scripts\Publish.ps1 -Zip
.\v2\scripts\Test-Package.ps1 -BinDir .\dist\Orbit-v2 -ZipPath .\dist\Orbit-v2.zip
.\v2\scripts\Test-Mcp.ps1 -BinDir .\dist\Orbit-v2
```

The publish script builds the React interface, packages the Rust executables in `dist/Orbit-v2` and creates `dist/Orbit-v2.zip`. It embeds the packaged reader's SHA-256 digest in the Tauri desktop. The smoke tests use temporary files without elevation. For development, run `cargo test --workspace --locked` in `v2` after building the frontend. See the [integration contracts](CONTRACTS.md) and [desktop preview tests](scripts/preview/README.md) in a source checkout.

**Preview limits:** This build is unsigned. Fast mode still needs testing across Windows versions, NTFS layouts and sustained monitoring workloads. Use Standard for routine evaluation.
