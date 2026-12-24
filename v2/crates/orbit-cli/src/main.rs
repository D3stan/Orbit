use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use clap::{Args, Parser, value_parser};
use orbit_core::{ROOT, Search};
use orbit_index::{catalog, storage};

#[derive(Parser)]
#[command(
    version,
    about = "Scan local folders and query Orbit v2 indexes as JSON",
    after_help = "PATH is a local drive (C:) or an absolute folder. Use the same PATH for scans and queries.\nIDs in JSON are decimal strings. The root ID is 5.\n\nExamples:\n  orbit-cli scan \"C:\\My Files\"\n  orbit-cli browse \"C:\\My Files\" --limit 20\n  orbit-cli find \"C:\\My Files\" cache --folders-only"
)]
enum Command {
    /// Scan with your current permissions. Press Ctrl+C to cancel.
    Scan {
        #[arg(value_parser = parse_path)]
        path: String,
    },
    /// List indexed drives and folders with their scan summaries.
    Volumes,
    /// List direct children of an indexed folder.
    Browse {
        #[arg(value_parser = parse_path)]
        path: String,
        /// Folder ID (defaults to the root).
        #[arg(long, default_value_t = ROOT, value_parser = value_parser!(i64).range(1..))]
        parent: i64,
        #[command(flatten)]
        page: Page,
    },
    /// Find indexed entries by name and optional filters.
    Find {
        #[arg(value_parser = parse_path)]
        path: String,
        /// Text to match in names. Omit to search all names.
        query: Option<String>,
        /// Restrict results to direct children of this folder ID.
        #[arg(long, value_parser = value_parser!(i64).range(1..))]
        parent: Option<i64>,
        /// Minimum logical size, in bytes.
        #[arg(long, default_value_t = 0, value_parser = value_parser!(i64).range(0..))]
        min_bytes: i64,
        /// Modified before this UTC Unix timestamp in seconds (0 disables).
        #[arg(long, default_value_t = 0, value_parser = value_parser!(i64).range(0..))]
        before_utc: i64,
        #[arg(long, conflicts_with = "files_only")]
        folders_only: bool,
        #[arg(long)]
        files_only: bool,
        #[command(flatten)]
        page: Page,
    },
    /// Compare folder sizes using available daily snapshots.
    Growth {
        #[arg(value_parser = parse_path)]
        path: String,
        /// Number of UTC days to look back (1–3650).
        #[arg(long, default_value_t = 7, value_parser = value_parser!(i64).range(1..=3650))]
        days: i64,
        /// Maximum changes to return (1–500).
        #[arg(long, default_value_t = 100, value_parser = value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    /// Return a flat list of descendants, parents first.
    Tree {
        #[arg(value_parser = parse_path)]
        path: String,
        /// Start below this folder ID.
        #[arg(long, default_value_t = ROOT, value_parser = value_parser!(i64).range(1..))]
        parent: i64,
        /// Maximum levels below the starting folder (1–64).
        #[arg(long, default_value_t = 3, value_parser = value_parser!(u32).range(1..=64))]
        depth: u32,
        /// Maximum total entries (1–50000).
        #[arg(long, default_value_t = 1000, value_parser = value_parser!(u32).range(1..=50000))]
        budget: u32,
    },
    /// Look up a single indexed entry by decimal ID.
    Get {
        #[arg(value_parser = parse_path)]
        path: String,
        #[arg(value_parser = value_parser!(i64).range(0..))]
        id: i64,
    },
}

#[derive(Args)]
struct Page {
    /// Maximum entries to return (1–500).
    #[arg(long, default_value_t = 100, value_parser = value_parser!(u32).range(1..=500))]
    limit: u32,
    /// Number of matching entries to skip.
    #[arg(long, default_value_t = 0)]
    offset: u32,
}

fn parse_path(path: &str) -> Result<String, String> {
    storage::normalize(path).map_err(|e| e.to_string())
}

fn index(path: &str) -> Result<rusqlite::Connection> {
    storage::open(path, false).with_context(|| format!("Cannot open Orbit v2 index for {path}"))
}

fn json(value: &impl serde::Serialize) -> Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn search(path: &str, page: Page, mut filters: Search) -> Result<()> {
    filters.limit = page.limit as usize;
    filters.offset = page.offset as usize;
    json(&catalog::search(&index(path)?, &filters)?)
}

fn main() -> Result<()> {
    orbit_core::require_unprivileged()?;
    match Command::parse() {
        Command::Scan { path } => {
            static CANCEL: AtomicBool = AtomicBool::new(false);
            ctrlc::set_handler(|| CANCEL.store(true, Ordering::Relaxed))
                .context("Could not register Ctrl+C handler")?;
            let summary = orbit_engine::scan(&path, false, false, &CANCEL, &mut |_, _| {}, None)
                .with_context(|| format!("Scanning {path}"))?;
            json(&summary)
        }
        Command::Volumes => json(&catalog::volumes()?),
        Command::Browse { path, parent, page } => search(
            &path,
            page,
            Search {
                parent: Some(parent.to_string()),
                ..Search::default()
            },
        ),
        Command::Find {
            path,
            query,
            parent,
            min_bytes,
            before_utc,
            folders_only,
            files_only,
            page,
        } => search(
            &path,
            page,
            Search {
                query: query.unwrap_or_default(),
                parent: parent.map(|id| id.to_string()),
                min_bytes,
                before_utc,
                folders_only,
                files_only,
                ..Search::default()
            },
        ),
        Command::Growth { path, days, limit } => {
            json(&catalog::growth(&index(&path)?, days, limit as usize)?)
        }
        Command::Tree {
            path,
            parent,
            depth,
            budget,
        } => json(&catalog::tree(
            &index(&path)?,
            parent,
            depth as usize,
            budget as usize,
        )?),
        Command::Get { path, id } => json(&catalog::get(&index(&path)?, id)?),
    }
}
