# Orbit

Orbit is a read-only disk space analyzer for Windows. Follow a large folder through a sunburst, compare files in a treemap, and see what grew since your last scan.

[![Orbit follows a 267 GiB sample drive down to two video clips, then shows an example query on a shared scan.](docs/orbit.gif)](docs/orbit.mp4)

[Watch the 20-second demo in 1080p](docs/orbit.mp4) · [User guide](docs/GUIDE.md) · [Build and test](#build-and-test)

## Find what’s taking up space

1. Open `orbit-desktop.exe` as a regular user. Press `Ctrl+O` to scan a folder, or pick a drive and choose **Standard scan**. Check **Skipped** for items Windows couldn’t read.
2. Double-click a folder on the map to explore it. Press `Ctrl+F`, select **Entire scan**, and search for a name or extension. Bookmark files in the review list or reveal them in Explorer.
3. Press `F5` to refresh. Scan the same location on two different UTC days to **Compare daily scans**. Orbit keeps up to 35 days of folder history.

Orbit saves names, paths, sizes and timestamps in a local SQLite index. It never edits, moves or deletes scanned files. **Fast NTFS scan** and optional monitoring use a separate administrator-approved reader to include protected locations and refresh from the Windows change journal. Both features are experimental. [Permissions and recovery](docs/GUIDE.md#first-scan)

## Query a saved scan

The CLI can scan folders and query the resulting index from the package directory:

```powershell
.\orbit-cli.exe scan 'C:\Projects'
.\orbit-cli.exe find 'C:\Projects' .mov --files-only
```

To ask an agent, open **Settings → MCP setup**. Select the scans to share, exclude any private folders, and choose OpenCode, Claude Code or Generic MCP. **Nothing is shared by default.** Fast indexes require separate consent. [Set up MCP](docs/GUIDE.md#optional-mcp-access)

Try asking: “Which folders under `C:\Projects` use the most space on disk? Count each subtree once. Show me build outputs and caches worth reviewing.” Orbit ranks by allocated size, explains why each candidate matched and leaves deletion decisions to you. [All nine tools and examples](docs/GUIDE.md#ask-about-disk-usage) · [How Windows measures space](docs/ALLOCATION.md)

## Build and test

Orbit uses Rust, Tauri, React and TypeScript. On Windows x64, install the WebView2 Runtime, stable Rust via rustup (MSVC), Visual Studio C++ Build Tools, the Windows SDK and Node.js 22.12+ with npm. Run from the repository root in a regular PowerShell session:

```powershell
.\scripts\Publish.ps1 -Zip
.\dist\Orbit\orbit-desktop.exe
```

The script also creates `dist\Orbit.zip`. Keep all four executables together. **This preview is unsigned.** Only approve `orbit-reader.exe` when you requested a Fast scan or monitoring and trust the build.

```powershell
cargo test --workspace --locked
.\scripts\Test-Package.ps1 -BinDir .\dist\Orbit -ZipPath .\dist\Orbit.zip
.\scripts\Test-Mcp.ps1 -BinDir .\dist\Orbit
```

[Scanner design](docs/CONTRACTS.md) · [Benchmarks](docs/BENCHMARKS.md) · [UI tests and demo renderer](scripts/preview/README.md)

Inspired by [Radix for macOS](https://github.com/colinvkim/Radix). The demo uses a fictional drive and an illustrative agent reply.
