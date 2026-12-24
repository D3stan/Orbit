# Orbit v2 for Windows — PREVIEW

Orbit shows where disk space goes and how folder sizes change over time. This Rust preview runs alongside C# v1 and keeps separate indexes. Scans are read-only for your files: Orbit writes its own local index and history, and never edits or deletes scanned files.

## First scan

1. Use a build from a source you trust. **This preview is unsigned.** The desktop app requires the Microsoft Edge WebView2 Runtime.
2. Extract the package and keep all four executables together: `orbit-desktop.exe`, `orbit-reader.exe` (elevated helper), `orbit-mcp.exe` (optional MCP server) and `orbit-cli.exe` (command line).
3. Open `orbit-desktop.exe` as a regular user. Choose a local folder or drive you have permission to inspect and run a **standard scan**. Check the skipped count: inaccessible items can leave totals incomplete.
4. Browse the map or search the index. Logical size measures file length; allocated size measures space used on disk. Results reflect the last successful scan or update.

**Fast mode and monitoring are experimental.** Both require a whole NTFS drive, your explicit approval, Windows administrator consent (UAC) for `orbit-reader.exe`, and a readable USN change journal. The helper can see metadata outside your usual access rights. Approve it only for a drive you’re authorized to inspect. If the journal resets or too many changes accumulate, Orbit may rebuild the index. If the journal is unreadable or you decline elevation, use a standard scan.

## History and privacy

Successful scans and updates save one folder-size snapshot per **UTC day**. Later updates refresh that day’s snapshot. Scan the same root on different UTC days to compare growth. Days without updates have no snapshot, and moving or renaming a folder can appear as a removal and an addition.

Orbit stores names, paths, sizes and timestamps locally in one SQLite database per scanned root under `%LOCALAPPDATA%\Orbit\v2\Indexes`. File contents are excluded. Keep this directory private. To change it, set `ORBIT_V2_INDEX_DIR` to an absolute directory before starting each v2 program, including the MCP server. Use a dedicated directory separate from v1.

### Optional MCP access

**No roots are shared by default.** Scan each root first, then configure your MCP client to launch `orbit-mcp.exe` with one `--share` per indexed root. For example, from the package directory:

```powershell
.\orbit-mcp.exe --share 'C:\Projects' --share 'D:\Photos'
```

The server provides read-only access to indexed metadata. Names and paths can reveal sensitive information, and your client may send results to a model provider. Share only roots you have permission to disclose. To narrow access, scan and share a specific folder instead of its entire drive.

## Build from source

On Windows with Rust (MSVC), Visual Studio C++ Build Tools, the Windows SDK and Node.js with npm installed, run this in PowerShell from the repository root:

```powershell
.\v2\scripts\Publish.ps1 -Zip
```

The script packages the executables in `dist/Orbit-v2` and creates a ZIP. For implementation details, see the [integration contracts](CONTRACTS.md) and [scan engine](crates/orbit-engine/src/lib.rs).
