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
