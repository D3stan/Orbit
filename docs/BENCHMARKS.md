# Orbit benchmarks

## Run the index benchmark

From the repository root in a regular Windows PowerShell session:

```powershell
cargo run --release --locked -p orbit-bench -- 100000
cargo run --release --locked -p orbit-bench -- 4000000
```

The runner generates 100,000 to 4,000,000 entries in an isolated temporary store, checks totals, paths, search results and checkpoints, and removes the store on exit. Allow several GiB of working space for the large run. Close other builds before timing.

## Reference measurements

Medians of four release runs on Windows 11 Pro x64 (build 26300), Ryzen 7 5700G, Rust 1.101.0 MSVC, commit `8fc7cc9`. Each run used a fresh process and index. These figures describe that revision and machine.

| Operation | Median |
| --- | ---: |
| Generate and index 4,000,000 records | 17.68 s |
| Apply 100 file changes | 154.50 ms |
| Build a five-level root tree, up to 1,200 items | 30.02 ms |
| List 64 root children | 2.15 ms |
| Find 100 updated files | 695.77 ms |
| Final index size | 436.80 MiB |
| Peak process working set | 162.27 MiB |

Index creation ranged from 14.90 to 19.55 seconds. It includes generating the records, rolling up folder totals, sorting indexes and saving the first history snapshot. Each timed operation includes opening, configuring and closing its SQLite connection. The benchmark excludes process startup, cleanup, filesystem enumeration, the elevated reader, rendering and MCP. It uses file-backed temporary sorts. Fast scans keep temporary sorts in memory and can use more RAM.

In a separate test on the same PC, the CLI scanned 20,000 generated 2 KiB files across 64 folders in 188.76 ms at the median. All four Standard scans reported 40,960,000 logical bytes, 81,920,000 allocated bytes and zero skips. That timing includes process launch through exit, with warm filesystem caches. Permissions, directory layout and drive activity can substantially change scan time.

## MCP analysis checks

The two larger MCP tests run separately from the default suite. They use generated SQLite data and require no drive scan or elevation.

```powershell
cargo test --release --locked -p orbit-mcp -- --ignored --nocapture
```

In one Windows x64 release run of `098c14b`, `five_million_rows` spent 2.26 s finding cleanup candidates and 3.69 s summarizing file types. It uses five million synthetic rows plus a root and a virtual disk in memory. The timings cover the analysis functions only.

`million_file_filtered_snapshot` creates an on-disk index with 1,000 folders of 1,000 files each. It excludes one folder and checks the resulting counts and paths. Each timing includes launching a new server, negotiating MCP, building the filtered view, making one call and shutting down. This run took 0.79 s to list scans, 0.53 s to browse a folder, 1.48 s to rank files, 1.15 s to search, 1.24 s to identify cleanup candidates and 1.54 s to summarize types. Filtered requests validate indexed names and rebuild visibility for each snapshot. Drive layout, exclusions and filesystem caching can change these times considerably.
