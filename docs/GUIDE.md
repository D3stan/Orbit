# Orbit for Windows

Orbit shows where disk space goes and how folder sizes change over time. It writes its own local index and history and leaves your files untouched.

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

Orbit stores names, paths, sizes and timestamps in one unencrypted SQLite database per scanned root. Fresh installations use `%LOCALAPPDATA%\Orbit\Data\Indexes`. Orbit continues to use an existing Rust preview store in place. Keep the directory private. Other software running as you or as administrator can read it.

**Upgrading from an earlier preview:** Extract the app to a fresh folder. Use the new build for future scans, as older previews may be unable to update a newer index. Check your display preferences and regenerate MCP configuration if the executable path changed. Fast scans record directory identities, so replacing a folder at the same path can appear as a removal and an addition in history.

The default store requires private permissions on a fixed local NTFS drive. To use another location, set `ORBIT_STORE_DIR` to an absolute, dedicated directory before starting each Orbit program, including the MCP server. You manage permissions on Standard scan overrides. For Fast, the override must already exist and pass the same privacy checks as the default store. Orbit rejects links, shared permissions or unrelated files there. It leaves existing permissions unchanged. Fast scans can require more memory because SQLite keeps temporary sorts in memory.

### Optional MCP access

**No roots are shared by default.** The Model Context Protocol (MCP) server lets a connected agent query saved scans. It cannot start a scan, request elevation, open file contents or change your files.

1. Scan a specific folder or drive. Open **Settings → MCP setup** and select the exact scans to share. To hide private folders, enter absolute paths under **Exclude folders**, one per line. Leaving everything unchecked with no exclusions generates a configuration that shares nothing.
2. For a Fast index, review **Allow Fast indexes**. This permission applies to all selected locations, including future Fast scans that replace a Standard scan. Use separate server configurations to isolate permissions.
3. Click **Generate configuration**. For **Claude Code**, use **Copy command**, review the `claude mcp add` command and run it in PowerShell from your project directory. Check with `claude mcp get orbit`. To revoke access, run `claude mcp remove orbit` from the same directory. Orbit never runs these commands. For **OpenCode** or **Generic MCP**, use **Copy configuration**. All three options use the bundled server and include `ORBIT_STORE_DIR` for an explicit override. Regenerate the configuration after moving the package.
4. In OpenCode, merge the `orbit` entry into `mcp.servers` in `opencode.json`. Other JSON clients using `mcpServers` can use the generic entry. Keep existing servers. Paste the full JSON only into an empty configuration. Save and reload the client if required. For OpenCode, `opencode mcp list` shows the connection status.
5. Ask: “Use `orbit_volumes` to list the scans I shared.” Check that only the intended roots appear. Then try “Use `orbit_largest` to show the ten largest files in my shared folder.” For comparisons, `orbit_growth` needs history on different UTC days. Remove the client entry or its `--share` arguments and reload the client to revoke access. Closing Settings clears the wizard selections; it cannot change a configuration you already copied.

To configure a client manually, launch `orbit-mcp.exe` over standard input/output with one `--share` per indexed root. For example, from the package directory:

```powershell
.\orbit-mcp.exe --share 'C:\Projects' --share 'D:\Photos' --exclude 'C:\Projects\Private'
```

The server provides read-only access to indexed metadata. Names and paths can reveal sensitive information, and your client may send results to a model provider. Share only roots you have permission to disclose. To narrow access, scan and share a specific folder instead of its entire drive.

Repeat `--exclude` for each folder to hide. This filters the path, its descendants and any separately indexed roots beneath it for this server. Folder totals reflect visible data. History comparisons are unavailable on filtered roots, because older names and totals could expose private data. Exclusions follow indexed paths, case-insensitively. If you rename or move a private folder, update the configuration **before refreshing**. Other paths to the same data, such as hard links, can still be visible. Keep the client configuration private: it contains the excluded paths. For sensitive data, prefer sharing only a separately scanned public folder.

Sharing a Standard index does **not** authorize access to a subsequent Fast scan. Journal-backed indexes require the additional `--include-elevated` flag. `--share-all` covers current and future roots, so prefer individual `--share` arguments. The packaged `opencode.mcp.example.json` starts with no shares. To use it, adjust the executable path and add the chosen arguments as separate strings to its `command` array. No client registration is performed by Orbit.

### Ask about disk usage

Start with `orbit_volumes`. Use a returned `volume` exactly as shown. For example, if you shared `C:`, use `{"volume":"C:","path":"Users\\Example\\AppData"}` to browse that folder directly. When sharing a folder, `path` is relative to that folder or an absolute path inside it. The server looks up paths in the saved index. Changes since the scan won’t appear until you refresh.

| Tool | What to ask |
| --- | --- |
| `orbit_volumes` | Which scans are shared? When did they finish and how many items were skipped? |
| `orbit_browse` | Show the immediate contents of a folder by `path` or decimal `parent` ID. |
| `orbit_largest` | Rank files and folders under `path`. Set `filesOnly: true` for files or `nonOverlapping: true` for disjoint immediate subfolders. |
| `orbit_find` | Find a literal `query` such as `.vhdx` anywhere below `path`. |
| `orbit_stale_folders` | Show folders under `path` whose most recent change was over `days` days ago. Age alone cannot prove they are unused. |
| `orbit_file_types` | Sum file counts, logical sizes and disk usage by category, including video and virtual disks. Each indexed file counts once. |
| `orbit_cleanup_candidates` | Group likely caches, dependencies, build outputs, temporary files, installers and virtual disks. Show the reason, confidence and review guidance for each candidate. |
| `orbit_growth` | Compare logical folder sizes against the nearest recorded day. Check `baselineDate` and `currentDate` before drawing conclusions. |
| `orbit_request_rescan` | Prepare a request for desktop review. No scan starts when an agent calls this tool. |

**Reading results.** MCP ranks by `allocated` (space on disk) by default. Use `sortBy: "logical"` for file length (`bytes`). `minBytes` uses the chosen metric. Parent totals include descendants: avoid adding parents and children together. Windows can reserve space beyond a file’s length or store a large sparse file in very little space. Allocation is an estimate of disk usage, not a guarantee of recoverable space. Leave system files such as `pagefile.sys` under Windows management.

**Review before acting.** A match describes a name, location or age in a saved scan. Confidence refers to the classification. Orbit flags likely installers after 90 days and marks virtual disks for low-confidence review. A disk may contain the only copy of a whole computer. Same-named disks may have different contents. Verify ownership, active use, backups and how to regenerate data before removing anything. Prefer the owning application’s cleanup or uninstall controls. Orbit has no deletion tool.

Cleanup results count each candidate once. For example, when `node_modules` qualifies, its nested build folders don’t appear again. `groups` summarizes all matches across pages. Orbit avoids suggesting an entire folder if it contains an excluded path, a recognized system file, a virtual disk or a reparse point. It can still suggest individual items within the visible parts of that folder.

**Rescans.** Have the agent show the exact `request` string. In Orbit, click the clipboard icon (**Review rescan request**) beside the Refresh menu. Paste the JSON and select **Review request**. Check the path and scan method before approving. Reject unexpected requests. The request is plain text, so anyone could compose one. It applies to a saved scan and can’t grant access, enable monitoring or bypass the native approval and UAC steps for Fast. A new scan updates the metadata visible to clients you already authorized.

**Client upgrade:** In 0.3, list responses are objects containing `items`, `total` and `hasMore`. Scripts reading a bare array must switch to `items`. Growth keeps `changes` and includes the same paging metadata. Paged tools take `offset` and `limit` (default 100, maximum 500). When `hasMore` is true, add the number returned to `offset` and repeat. UTC dates and scan age accompany the existing numeric timestamps. Check `filtered`, `skipped` and `scanAge` when interpreting results. On filtered scans `skipped` is `null`: Orbit only records that count for the entire scan.

**Preview limits:** This build is unsigned. Fast mode still needs testing across Windows versions, NTFS layouts and sustained monitoring workloads. Use Standard for routine evaluation.
