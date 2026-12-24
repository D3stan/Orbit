# Orbit v2 desktop preview

Run from the repository root in PowerShell with Node 22.12+ and a locally installed Microsoft Edge or Google Chrome:

```powershell
npm.cmd --prefix v2/desktop ci
npm.cmd --prefix v2/desktop run build
npm.cmd --prefix v2/scripts/preview ci
npm.cmd --prefix v2/scripts/preview test
npm.cmd --prefix v2/scripts/preview run preview
```

`test` checks the bridge and HTTP server in Node without starting a browser. `preview` requires a current Chromium `Local State` seed at `%USERPROFILE%\.config\opencode\chrome-seed\Local State`. If the Windows password changed, refresh the seed before running. Every launch copies it into a unique profile under `%LOCALAPPDATA%\Temp\opencode`. A missing or invalid seed stops the run before launch. The runner closes the browser and loopback server and removes the temporary profile on exit.

The runner serves `v2/desktop/dist` on a random port at `127.0.0.1`. Playwright injects the synthetic `O:` drive into each page before the app starts. No Tauri process, database, real scan, or elevation is involved. The pages simulate an empty index, a missing reader and a saved scan. The runner checks the Standard default, Fast confirmation and cancellation, reader availability, and visible drive and folder names. It fails on uncaught browser errors, console errors, HTTP errors or external requests.

The Settings checks run in additional pages of the same seeded browser. They cover the toolbar gear, `Ctrl+,`, Get started, and persistence and reset of the default map, inspector visibility and map height. A simulated Fast journal error (`scanError`) exercises recovery with a Standard scan. A local estimate must show a warning, disable comparison, monitoring and sharing, and allow a fresh Fast scan with `F5`. The Node tests also verify that a failed Fast scan preserves the previous index and emits no scan events.

The MCP wizard checks start with no shares, then verify exact `--share O:` arguments for Standard and Fast indexes. Fast requires separate consent for `--include-elevated`; changing the selection clears that consent. The runner parses the OpenCode v2 and Generic MCP JSON with and without `ORBIT_V2_INDEX_DIR` and compares each preview with the text sent to an in-page clipboard stub. It also checks manual selection when copying fails and verifies that a missing executable blocks generation. The Windows clipboard and client settings stay untouched.

Screenshots default to `v2/scripts/preview/screenshots/`. To choose a directory, pass an absolute path after `--`:

```powershell
npm.cmd --prefix v2/scripts/preview run preview -- "$env:LOCALAPPDATA\Temp\opencode\orbit-shots"
```

Expect `overview-large.png`, `overview-compact.png`, `populated-large.png` and `populated-compact.png` at the Tauri window's default (1420 × 900) and minimum (940 × 620) sizes, plus `treemap.png` and `compare.png`. The runner then tests map and list navigation, breadcrumbs, search, filters and the review list. Use the paths printed by the current run; the runner leaves earlier files in place.

## README animation

With ImageMagick 7 on `PATH`, run `node v2/scripts/preview/preview.mjs brag-output --demo` from the repository root after building the desktop. This uses the same isolated browser and synthetic drive. It renders a silent loop to `brag-output/orbit.gif`, with individual frames in `brag-output/work`. The final example agent reply uses the names and sizes displayed in the search results. Review the frames before copying the GIF to `docs/orbit.gif`.

## Packaged desktop

After publishing, run `.\v2\scripts\Test-Desktop.ps1` from the repository root in an interactive, non-elevated PowerShell session. This test requires WebView2 and the same current `Local State` seed as the preview. It indexes a temporary one-file folder with the packaged CLI, starts the actual desktop with an isolated index and seeded WebView2 profile, checks the search box, file listing and inspector through Windows UI Automation, then closes the application and removes the fixture. It never starts the elevated reader or clicks a control.
