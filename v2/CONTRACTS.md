# Orbit v2 integration contracts

On Windows, the desktop and CLI call [orbit-engine](crates/orbit-engine/src/lib.rs) to scan. The engine rejects elevated callers, takes an OS lock per normalized root across processes and streams `orbit-core::Entry` records to `orbit-index`. The desktop, CLI and MCP server query committed indexes through [catalog](crates/orbit-index/src/catalog.rs). Scans leave user files unchanged. **Standard is the default and the only CLI scan mode.** Fast scans and monitoring are experimental.

## Storage and publication

- [Storage](crates/orbit-index/src/storage.rs) keys one SQLite database by the SHA-256 of the normalized drive (`C:`) or absolute local folder. Drive letters are uppercase; folder case is preserved. Normalization is lexical, so aliases can produce separate indexes. Use `%LOCALAPPDATA%\Orbit\v2\Indexes` or the absolute `ORBIT_V2_INDEX_DIR` override. Keep v1 databases separate.
- **Integration requirement:** call `storage::prepare_private_index` before sensitive writes. Use a trusted, private directory, including for SQLite sidecars. Indexes contain paths, names, sizes, timestamps and history, potentially from protected directories. Filename hashing and directory permissions provide no content encryption or isolation from other processes running as the user.
- The [writer](crates/orbit-index/src/writer.rs) publishes nodes, totals, metadata, checkpoint and history in one immediate SQLite transaction. Producer errors, invalid trees, overflow or cancellation observed before commit roll back the attempt. A cancelled first scan can leave an empty database. Cancellation is cooperative; it cannot undo a commit.
- Root directory `5` has parent `0`; NTFS file `$MFT` can itself have ID `0`. Children may arrive first. Every surviving non-root node needs a directory parent and a chain to the root. Stage a whole change batch before validating moves and deletions. Recompute both old and new ancestor chains bottom-up. Directory totals include descendants: logical bytes, allocated bytes, file count and latest modification time (Unix seconds).

## Scan sources and recovery

**Standard.** Enumerate local directories with the caller's permissions. An unreadable or reparse-point root fails. Record child reparse points without descending into them. Failed subdirectory opens or listings increase `skipped`; totals can be partial. Count the first path per known NTFS record number. Without usable IDs, derive synthetic IDs from parent and name; hard links can then count multiple times.

**Integration requirement:** pass the skipped count and root handle's Win32 volume serial from `folder::scan_with_serial` to `writer::replace_standard`. Store `standard:<serial>` with no journal checkpoint. A change of root or stored serial (including switching between standard and fast modes) clears incompatible history.

**Fast.** Use an approved reader session for one whole local NTFS drive with an existing readable USN journal. Orbit never creates a journal. The [MFT reader](crates/orbit-ntfs/src/mft.rs) emits one preferred name per named, in-use base record, checks directory references and resolves extension records. Named streams, resident data and filesystem overhead complicate comparisons with drive usage.

1. Resume from the committed `(volume serial, journal ID, next USN)` unless forced or missing. For a baseline, capture a start cursor, stream the MFT, build indexes, then capture the end and replay changes inside the same transaction.
2. Read one half-open interval `[start, end)` with matching identities, at most **256 MiB of USN span and 100,000 distinct MFT slots**. Validate journal availability before and after a nonempty read. Reread current records for those slots. Only a complete successful response establishes deletions by omission. Reject duplicate or unexpected results and a missing requested root.
3. A stale checkpoint, journal gap/reset, oversized interval, detected directory slot reuse or inconsistent incremental tree can trigger a fresh baseline. Retry a baseline **once** if its replay loses a usable interval. An unreadable starting journal, failed metadata read, transport failure or SQLite error aborts the attempt. Never advance the checkpoint on partial results.

The cursor bounds journal replay. Neither scan freezes the filesystem: rereads may see later changes, and activity beyond the captured end may appear on a subsequent refresh.

## Catalog and history

- Treat `id` and `parentId` as decimal strings across JSON and JavaScript. Keep numeric sizes for display. IDs are local to an index; NTFS uses 48-bit slots that can be reused, and synthetic IDs can change on rename.
- Each catalog query holds one SQLite read snapshot through path reconstruction. `folder` returns breadcrumbs, focus and map descendants together. Separate calls, pages and roots can see different commits.
- Search matches literal name substrings, excludes the root and limits a parent filter to direct children. Order by logical bytes descending, then numeric ID ascending. Search limit `0` means 100; the cap is 500. Trees are flat, parent-first and exclude the focus. Desktop maps request up to five levels and 1,500 descendants.
- Keep one snapshot per recorded UTC day in a 35-day window: root plus directories with at least 1 MiB logical size. Refresh same-day changes, including paths below renamed folders. Even an empty update records a new day. Growth compares the latest day with the earlier snapshot nearest the target (older wins ties). Match by ID **and** path; missing rows count as zero. Moves and threshold crossings can appear as additions or removals.

## Permission boundaries

**Desktop.** [Tauri commands](desktop/src-tauri/src/main.rs) restrict roots to enumerated drives, known folders, existing indexes and native picker selections. [The webview API](desktop/src/api.ts) exposes bounded catalog views and scan controls. Explorer reveal rechecks the indexed ID, expected path, root containment and existence before requesting selection. A live path can still change. One scan or monitor job runs at a time. Monitoring is opt-in, reuses the session and waits 60 seconds between passes. Stop or window destruction signals cancellation.

**Elevation.** Require explicit desktop approval and Windows elevation for the sibling `orbit-reader.exe`. **Integration requirement:** hold the file returned by [`pairing::verify_reader`](desktop/src-tauri/src/pairing.rs) through approval and `Client::start`. The embedded digest detects a mismatched helper; the unsigned preview cannot authenticate a replaced package. The [reader](crates/orbit-reader/src/worker.rs) checks the drive mapping against the selected volume GUID and uses one volume handle. Its local named pipe checks peer process IDs and carries only journal and MFT operations. The helper receives no database path and returns metadata only.

**MCP.** The [stdio server](crates/orbit-mcp/src/access.rs) opens indexes read-only and shares nothing by default. Repeat `--share` for exact indexed roots or use `--share-all` for current and future roots. Journal-backed indexes additionally require `--include-elevated`. Check the single metadata row, exact root and journal permission in the same read snapshot as the query; validate returned paths, including history, against that root. [Tools](crates/orbit-mcp/src/tools.rs) list, browse, find, rank, filter stale folders and compare growth. They cannot scan, elevate, run arbitrary SQL, read file contents or change user files. Clients can forward sensitive metadata elsewhere.
