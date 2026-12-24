mod generator;

use anyhow::{Context, Result, ensure};
use generator::{BATCH, BRANCHES, Dataset, Totals};
use orbit_core::{Cursor, Entry, Item, ROOT, Search};
use orbit_index::{catalog, storage, writer};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::atomic::AtomicBool,
    time::Instant,
};

const INDEX_DIR: &str = "ORBIT_V2_INDEX_DIR";
const SANDBOX: &str = "ORBIT_BENCH_SANDBOX";
const MIB: f64 = 1_048_576.0;

fn main() -> ExitCode {
    let Some(count) = parse_count(env::args_os().skip(1)) else {
        eprintln!("Usage: orbit-bench [100000..4000000]");
        return ExitCode::from(2);
    };
    match run(count) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("FAIL: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn parse_count(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<usize> {
    let Some(arg) = args.next() else {
        return Some(100_000);
    };
    let count = arg.to_str()?.trim().parse().ok()?;
    (args.next().is_none() && (100_000..=4_000_000).contains(&count)).then_some(count)
}

fn run(count: usize) -> Result<ExitCode> {
    if let Some(sandbox) = env::var_os(SANDBOX) {
        let indexes = PathBuf::from(sandbox).join("indexes");
        ensure!(
            indexes.is_absolute() && env::var_os(INDEX_DIR).as_deref() == Some(indexes.as_os_str()),
            "missing private index directory override"
        );
        // Refuse any pre-existing store before making even a read-only catalog call.
        fs::create_dir(&indexes).context("creating a fresh benchmark store")?;
        benchmark(count, &indexes)?;
        return Ok(ExitCode::SUCCESS);
    }

    // Only the child sees the override. The parent owns cleanup even if it fails.
    let temp = env::temp_dir().join("opencode");
    fs::create_dir_all(&temp)?;
    let sandbox = tempfile::Builder::new()
        .prefix("orbit-bench-")
        .tempdir_in(temp)?;
    let status = Command::new(env::current_exe()?)
        .arg(count.to_string())
        .env(SANDBOX, sandbox.path())
        .env(INDEX_DIR, sandbox.path().join("indexes"))
        .status()?;
    sandbox
        .close()
        .context("removing temporary benchmark files")?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn benchmark(count: usize, indexes: &Path) -> Result<()> {
    let volume = storage::normalize(
        indexes
            .join("Synthetic")
            .to_str()
            .context("invalid temp path")?,
    )?;
    let mut data = Dataset::new(count);
    println!(
        "Synthetic index: {count} records, {} groups ({} nested)",
        data.groups,
        data.groups - data.direct
    );
    let cancel = AtomicBool::new(false);
    let mut cursor = Cursor {
        journal_id: 123,
        next_usn: 1000,
        serial: 456,
    };
    // Match v1's non-pooled, per-operation connections. Include configuration,
    // closing and any final WAL checkpoint in the time for each operation.
    let start = Instant::now();
    let mut db = storage::open(&volume, true)?;
    writer::replace(&mut db, &volume, Some(cursor), &cancel, |emit| {
        data.generate(emit)
    })?;
    drop(db);
    report("writer::replace (including generation)", start);
    validate(&volume, cursor, count, &data).context("after replace")?;

    let changes = data.changes();
    cursor.next_usn += BATCH as i64;
    let start = Instant::now();
    let mut db = storage::open(&volume, true)?;
    writer::update(&mut db, &changes, &[], cursor, &cancel)?;
    drop(db);
    report("writer::update (100 files)", start);
    validate(&volume, cursor, count, &data).context("after update")?;

    let start = Instant::now();
    let tree = catalog::tree(&storage::open(&volume, false)?, ROOT, 5, 1200)?;
    report("catalog::tree (root)", start);
    let root = ROOT.to_string();
    let children = tree.iter().filter(|item| item.parent_id == root);
    check_branches(&data, children).context("tree")?;

    let browse = Search {
        parent: Some(root),
        limit: BRANCHES,
        ..Search::default()
    };
    let start = Instant::now();
    let branches = catalog::search(&storage::open(&volume, false)?, &browse)?;
    report("catalog::search (browse root)", start);
    equal("branch count", BRANCHES, branches.len())?;
    check_branches(&data, branches.iter()).context("browse")?;

    let query = Search {
        query: "updated-".into(),
        limit: BATCH + 1,
        ..Search::default()
    };
    let start = Instant::now();
    let hits = catalog::search(&storage::open(&volume, false)?, &query)?;
    let by_id: HashMap<_, _> = hits.iter().map(|hit| (hit.id.as_str(), hit)).collect();
    report("catalog::search (updated files)", start);
    equal("search result count", BATCH, hits.len())?;
    check_hits(&data, &volume, &changes, &by_id)?;

    let mut disk = 0;
    for file in fs::read_dir(indexes)? {
        disk += file?.metadata()?.len();
    }
    let mut result = format!("PASS | index: {disk} bytes ({:.2} MiB)", disk as f64 / MIB);
    #[cfg(windows)]
    result.push_str(&format!(
        " | peak working set: {:.2} MiB",
        peak_working_set()? as f64 / MIB
    ));
    println!("{result}");
    Ok(())
}

fn report(operation: &str, start: Instant) {
    println!(
        "{operation}: {:.2} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

#[cfg(windows)]
fn peak_working_set() -> Result<usize> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // SAFETY: the current-process pseudo-handle is valid for this call, and
    // counters is a writable buffer of exactly the size passed to Windows.
    if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) } == 0 {
        return Err(std::io::Error::last_os_error()).context("reading process memory counters");
    }
    Ok(counters.PeakWorkingSetSize)
}

fn equal<T: PartialEq + std::fmt::Debug>(label: &str, expected: T, actual: T) -> Result<()> {
    ensure!(
        actual == expected,
        "{label}: expected {expected:?}, got {actual:?}"
    );
    Ok(())
}

fn totals(item: &Item) -> Totals {
    Totals {
        bytes: item.bytes,
        allocated: item.allocated,
        files: item.files,
    }
}

fn validate(volume: &str, cursor: Cursor, count: usize, data: &Dataset) -> Result<()> {
    let db = &storage::open(volume, false)?;
    equal("checkpoint", Some(cursor), writer::checkpoint(db)?)?;
    let total = data.total();
    equal(
        "generated files",
        (count - 1 - BRANCHES - data.groups) as i64,
        total.files,
    )?;
    equal("root totals", total, totals(&catalog::get(db, ROOT)?))?;
    let volumes = catalog::volumes()?;
    equal("volume count", 1, volumes.len())?;
    let summary = &volumes[0];
    equal("volume", volume, summary.volume.as_str())?;
    equal(
        "volume totals",
        total,
        Totals {
            bytes: summary.bytes,
            allocated: summary.allocated,
            files: summary.files,
        },
    )
}

fn check_branches<'a>(data: &Dataset, branches: impl Iterator<Item = &'a Item>) -> Result<()> {
    let mut seen = HashSet::new();
    for item in branches {
        let id = item.id.parse::<i64>()?;
        ensure!(
            (ROOT + 1..=ROOT + BRANCHES as i64).contains(&id) && seen.insert(id),
            "unexpected or duplicate branch id {id}"
        );
        let b = (id - ROOT - 1) as usize;
        ensure!(
            item.is_directory
                && item.parent_id == ROOT.to_string()
                && item.name == format!("branch-{b:02}"),
            "unexpected branch {item:?}"
        );
        equal(&item.name, data.expected[b], totals(item))?;
    }
    ensure!(!seen.is_empty(), "no root children");
    Ok(())
}

fn check_hits(
    data: &Dataset,
    volume: &str,
    changes: &[Entry],
    by_id: &HashMap<&str, &Item>,
) -> Result<()> {
    equal("distinct search hits", BATCH, by_id.len())?;
    for file in changes {
        let hit = by_id
            .get(file.id.to_string().as_str())
            .with_context(|| format!("missing search hit {}", file.id))?;
        ensure!(
            !hit.is_directory
                && hit.name == file.name
                && hit.parent_id == file.parent_id.to_string()
                && hit.bytes == file.size
                && hit.allocated == file.allocated
                && hit.modified_utc == file.modified_utc,
            "search hit {}: expected {file:?}, got {hit:?}",
            file.id
        );
    }
    let last = data.groups - 1;
    let path = format!(
        r"{volume}\branch-{:02}\group-{:06}\group-{last:06}\{}",
        data.branch(last),
        last - data.direct,
        changes[0].name
    );
    equal(
        "deep path",
        path.as_str(),
        by_id[changes[0].id.to_string().as_str()].path.as_str(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_count_bounds() {
        let parse = |args: &[&str]| parse_count(args.iter().map(std::ffi::OsString::from));
        assert_eq!(parse(&[]), Some(100_000));
        assert_eq!(parse(&["100000"]), Some(100_000));
        assert_eq!(parse(&["4000000"]), Some(4_000_000));
        assert_eq!(parse(&["99999"]), None);
        assert_eq!(parse(&["4000001"]), None);
        assert_eq!(parse(&["100000", "200000"]), None);
        assert_eq!(parse(&["bad"]), None);
    }
}
