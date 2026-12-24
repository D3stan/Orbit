# Orbit v2 performance measurements

## Four million generated index records

Windows 11 Pro x64 (build 26300), AMD Ryzen 7 5700G, Release builds of C# v1 (`orbit-v1`, .NET 9) and Rust v2 (`8fc7cc9`, Rust 1.101.0 MSVC). Each of four pairs used a fresh process and a fresh temporary index per implementation. The programs alternated first position. Values are medians; lower is better for each row.

| Measurement | C# v1 | Rust v2 | Reduction |
| --- | ---: | ---: | ---: |
| Generate and index 4,000,000 records | 22.89 s | 17.68 s | 22.8% |
| Apply 100 file changes | 174.68 ms | 154.50 ms | 11.6% |
| Build root tree | 40.97 ms | 30.02 ms | 26.7% |
| List 64 root children | 3.65 ms | 2.15 ms | 41.0% |
| Find 100 updated files | 774.70 ms | 695.77 ms | 10.2% |
| Final index files | 485.05 MiB | 436.80 MiB | 9.9% |
| Process peak working set | 320.04 MiB | 162.27 MiB | 49.3% |

Index creation ranged from 20.65 to 24.82 seconds in v1 and 14.90 to 19.55 seconds in v2. Other stages had overlapping ranges. Four pairs on one machine provide a local comparison; machine activity, warm filesystem caches and first-use costs can affect results.

Both implementations include opening, configuring and closing a SQLite connection in each operation. The timers exclude process startup and fixture cleanup. Replacement includes generating folders and files, rolling up totals, building indexes and saving the first history snapshot. The update changes names, sizes and timestamps of existing files in 100 groups. The tree budget is five levels and 1,200 items. The search asks for 101 results for `updated-`, which matches exactly 100 names and requires a full search. The runners verify totals, journal checkpoints, branches, search results and a nested path.

These measurements cover the index and catalog. They exclude filesystem enumeration, live MFT and USN reads, the helper connection, desktop rendering and MCP. The Rust runner uses the Standard writer's file-backed sort configuration. The Fast writer uses in-memory temporary tables, so its peak working set may be higher. Final index size is the sum of file lengths after closing connections; temporary disk usage can be higher. The two versions store different temporary root paths in their history rows.

### Reproduce from the repository root

```powershell
dotnet build .\Bench\Orbit.Bench.csproj -c Release
& "$env:USERPROFILE\.cargo\bin\cargo.exe" build --manifest-path .\v2\Cargo.toml --release --locked -p orbit-bench
.\v2\scripts\Compare-Bench.ps1 -Records 4000000 -Iterations 4 -JsonPath .\orbit-benchmark.json
```

The JSON includes every stage in execution order and the unrounded medians. The scripts use disposable indexes under `%TEMP%\opencode` and leave the normal Orbit stores alone. Set `-Records 100000` for a shorter check. Run the large comparison with several GiB of free space and other builds stopped.
