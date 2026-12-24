# Orbit desktop preview

Run from the repository root in PowerShell with Node 22.12+ and a locally installed Microsoft Edge or Google Chrome:

```powershell
npm.cmd --prefix desktop ci
npm.cmd --prefix desktop run build
npm.cmd --prefix scripts/preview ci
npm.cmd --prefix scripts/preview test
npm.cmd --prefix scripts/preview run preview
```

`test` checks the bridge and HTTP server in Node without starting a browser. `preview` requires a current Chromium `Local State` seed at `%USERPROFILE%\.config\opencode\chrome-seed\Local State`. If the Windows password changed, refresh the seed before running. Every launch copies it into a unique profile under `%LOCALAPPDATA%\Temp\opencode`. A missing or invalid seed stops the run before launch. The runner closes the browser and loopback server and removes the temporary profile on exit.

The runner serves `desktop/dist` on a random port at `127.0.0.1`. Playwright injects the synthetic `O:` drive into each page before the app starts. No Tauri process, database, real scan, or elevation is involved. The pages simulate an empty index, a missing reader and a saved scan. The runner checks the Standard default, Fast confirmation and cancellation, reader availability, and visible drive and folder names. It fails on uncaught browser errors, console errors, HTTP errors or external requests.

The Settings checks run in additional pages of the same seeded browser. They cover the toolbar gear, `Ctrl+,`, Get started, and persistence and reset of the default map, inspector visibility and map height. A simulated Fast journal error (`scanError`) exercises recovery with a Standard scan. A local estimate must show a warning, disable comparison, monitoring and sharing, and allow a fresh Fast scan with `F5`. The Node tests also verify that a failed Fast scan preserves the previous index and emits no scan events.

The MCP wizard checks start with no shares, then verify exact `--share O:` arguments for Standard and Fast indexes. Fast requires separate consent for `--include-elevated`; changing the selection or exclusions clears that consent. The runner checks OpenCode and Generic MCP JSON and Claude Code PowerShell commands with and without `ORBIT_STORE_DIR`. It checks invalid exclusions, quoting, the in-page clipboard stub, manual selection when copying fails and missing executables. The Windows clipboard and client settings stay untouched.

Rescan checks use synthetic requests, including malformed JSON, unknown roots, changed timestamps, estimates and missing readers. They exercise cancellation during verification, simulated denial of elevation, and one approved Standard request. The bridge records the scan arguments without touching disk data.

Screenshots default to `scripts/preview/screenshots/`. To choose a directory, pass an absolute path after `--`:

```powershell
npm.cmd --prefix scripts/preview run preview -- "$env:LOCALAPPDATA\Temp\opencode\orbit-shots"
```

Expect `overview-large.png`, `overview-compact.png`, `populated-large.png` and `populated-compact.png` at the Tauri window's default (1420 × 900) and minimum (940 × 620) sizes, plus `treemap.png` and `compare.png`. The runner then tests map and list navigation, breadcrumbs, search, filters and the review list. Use the paths printed by the current run; the runner leaves earlier files in place.

## Demo and README animation

Build the desktop first. Use FFmpeg with libx264 and AAC on `PATH` or set `$env:FFMPEG` to the executable. Choose a fresh output directory to keep earlier runs. Both commands use the same isolated browser and synthetic drive.

```powershell
node scripts/preview/preview.mjs brag-output --demo --stills
node scripts/preview/preview.mjs brag-output --demo
```

Inspect the scene and transition frames under `work` before running the full render. It produces a 20-second 1080p video at 30 fps with an original score (`brag.mp4`), the first frame (`brag.jpg`) and a silent looping preview (`orbit.gif`). The agent reply is illustrative and uses the filenames and sizes from the app. Review the encoded outputs before copying the MP4 to `docs/orbit.mp4` and the GIF to `docs/orbit.gif`.

## Packaged desktop

After publishing, run `.\scripts\Test-Desktop.ps1` from the repository root in an interactive, non-elevated PowerShell session. This test requires WebView2 and the same current `Local State` seed as the preview. It indexes a temporary one-file folder with the packaged CLI, starts the actual desktop with an isolated index and seeded WebView2 profile, checks the search box, file listing and inspector through Windows UI Automation, then closes the application and removes the fixture. It never starts the elevated reader or clicks a control.
