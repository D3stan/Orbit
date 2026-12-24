use anyhow::{Result, bail, ensure};
use orbit_core::Summary;
use orbit_index::{catalog, storage};
use rusqlite::Connection;
use std::{collections::BTreeSet, ffi::OsString};

mod exclusions;

pub const USAGE: &str = r"Usage: orbit-mcp [--share <drive-or-absolute-folder> ... | --share-all] [--exclude <absolute-path> ...] [--include-elevated]
No indexes are shared by default. Repeat --share for exact indexed roots (e.g. C: or C:\Work).
Use --share-all only with trusted clients: it covers all current and future roots.
Repeat --exclude to hide indexed paths and descendants, including separately indexed roots.
Exclusions are case-insensitive and apply to paths. Growth is unavailable on filtered roots.
Journal-backed indexes require --include-elevated in addition to --share or --share-all.
They can reveal metadata outside your usual access rights.";

#[derive(Default)]
pub struct Shares {
    roots: BTreeSet<String>,
    excluded: BTreeSet<String>,
    all: bool,
    include_elevated: bool,
}

/// Normalize only local index identifiers, without resolving paths on the live filesystem.
pub fn root(value: &str) -> Option<String> {
    if value.encode_utf16().count() > 32767
        || value.chars().any(char::is_control)
        || value
            .split(['/', '\\'])
            .any(|part| matches!(part, "." | ".."))
    {
        return None;
    }
    storage::normalize(value).ok()
}

impl Shares {
    pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Self>> {
        let mut shares = Self::default();
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--help" | "-h") => return Ok(None),
                Some("--include-elevated") if !shares.include_elevated => {
                    shares.include_elevated = true;
                }
                Some("--share-all") if !shares.all && shares.roots.is_empty() => shares.all = true,
                Some("--exclude") => {
                    let Some(path) = args.next().and_then(|v| root(v.to_str()?)) else {
                        bail!(USAGE);
                    };
                    ensure!(
                        path.len() > 2 && !path.split('\\').any(|p| p.ends_with([' ', '.'])),
                        USAGE
                    );
                    shares.excluded.insert(exclusions::key(&path));
                }
                Some("--share") if !shares.all => {
                    let Some(volume) = args.next().and_then(|v| root(v.to_str()?)) else {
                        bail!(USAGE);
                    };
                    shares.roots.insert(volume);
                }
                _ => bail!(USAGE),
            }
        }
        ensure!(
            !shares.include_elevated || shares.all || !shares.roots.is_empty(),
            USAGE
        );
        ensure!(
            shares.all
                || shares
                    .excluded
                    .iter()
                    .all(|path| shares.roots.iter().any(|volume| {
                        let parent = exclusions::key(volume);
                        path != &parent && within(&parent, path)
                    })),
            USAGE
        );
        Ok(Some(shares))
    }

    fn allows(&self, volume: &str) -> bool {
        if !self.visible(volume) {
            return false;
        }
        if self.all {
            root(volume).as_deref() == Some(volume)
        } else {
            self.roots.contains(volume)
        }
    }

    pub fn visible(&self, path: &str) -> bool {
        if self.excluded.is_empty() {
            return true;
        }
        let path = exclusions::key(path);
        !self.excluded.iter().any(|cut| within(cut, &path))
    }

    pub fn filtered(&self, volume: &str) -> bool {
        let volume = exclusions::key(volume);
        self.excluded.iter().any(|cut| within(&volume, cut))
    }

    pub fn volumes(&self) -> Result<Vec<Summary>> {
        let roots = if self.all {
            storage::roots()?
        } else {
            self.roots.iter().cloned().collect()
        };
        let mut volumes: Vec<_> = roots
            .iter()
            .filter_map(|v| self.read(v, |db, _| catalog::summary(db)).ok())
            .collect();
        volumes.sort_by_cached_key(|s| s.volume.to_uppercase());
        Ok(volumes)
    }

    pub fn read<T>(
        &self,
        volume: &str,
        query: impl FnOnce(&Connection, &[i64]) -> Result<T>,
    ) -> Result<T> {
        ensure!(self.allows(volume), "Root not shared");
        let db = storage::open(volume, false)?;
        self.read_snapshot(&db, volume, query)
    }

    fn read_snapshot<T>(
        &self,
        db: &Connection,
        volume: &str,
        query: impl FnOnce(&Connection, &[i64]) -> Result<T>,
    ) -> Result<T> {
        // Each catalog function issues its own BEGIN. Keep this SELECT positioned
        // on its first row so SQLite holds the same read snapshot across that BEGIN,
        // even if a writer replaces the standard index with an elevated one.
        let mut check = db.prepare(
            "SELECT 1 FROM meta WHERE root COLLATE BINARY = ?1
             AND (journal IS NULL OR (?2 AND usn IS NOT NULL))
             AND (SELECT count(*) FROM meta) = 1",
        )?;
        let mut rows = check.query((volume, self.include_elevated))?;
        ensure!(rows.next()?.is_some(), "Index not shared");
        let protected = if self.filtered(volume) {
            exclusions::install(db, volume, &self.excluded)?
        } else {
            Vec::new()
        };
        let result = query(db, &protected);
        drop(rows);
        result
    }
}

/// A stale or mismatched database (including historical rows) must not expose another root.
pub fn within(volume: &str, path: &str) -> bool {
    path.strip_prefix(volume).is_some_and(|suffix| {
        (suffix.is_empty() || suffix.starts_with('\\'))
            && !suffix.contains(['/', ':'])
            && !suffix.split('\\').any(|part| matches!(part, "." | ".."))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_between_authorization_and_query_is_visible_only_on_the_next_read() -> Result<()>
    {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let path = dir.path().join("index.sqlite");
        let writer = Connection::open(&path)?;
        writer.execute_batch(
            "PRAGMA journal_mode=WAL;
              CREATE TABLE meta(root TEXT, scanned INTEGER, skipped INTEGER, journal TEXT, usn INTEGER);
              INSERT INTO meta VALUES('Z:',1,0,NULL,NULL);
             CREATE TABLE nodes(id INTEGER PRIMARY KEY, bytes INTEGER, disk INTEGER, files INTEGER);
             INSERT INTO nodes VALUES(5,100,4096,1);",
        )?;
        let reader =
            Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let shares = Shares::parse(["--share", "Z:"].into_iter().map(Into::into))?.unwrap();
        let summary = shares.read_snapshot(&reader, "Z:", |db, _| {
            // Commit on another connection after the grant check, before catalog's BEGIN.
            writer.execute_batch(
                "BEGIN;
                 UPDATE meta SET journal='123';
                 UPDATE nodes SET bytes=999;
                 COMMIT;",
            )?;
            catalog::summary(db)
        })?;
        assert_eq!(summary.bytes, 100);
        assert!(!summary.journal);
        assert!(
            shares
                .read_snapshot(&reader, "Z:", |_, _| -> Result<()> {
                    panic!("elevated index should be rejected before running the query")
                })
                .is_err()
        );
        let current = catalog::summary(&reader)?;
        assert!(current.journal);
        assert_eq!(current.bytes, 999);
        Ok(())
    }

    #[test]
    fn exact_roots_only() {
        let args = ["--share", "z:/", "--share", r"c:\Work\"];
        let shares = Shares::parse(args.into_iter().map(Into::into))
            .unwrap()
            .unwrap();
        for allowed in ["Z:", r"C:\Work"] {
            assert!(shares.allows(allowed));
        }
        for denied in ["C:", r"C:\work", r"C:\Work2", r"C:\Work\Sub", r"Z:\Folder"] {
            assert!(!shares.allows(denied));
        }
        assert!(within(r"C:\Work", r"C:\Work\Sub\file"));
        assert!(within("Z:", r"Z:\"));
        for path in [
            r"C:\Work2",
            r"C:\Work\..\secret",
            r"D:\Work",
            r"C:\Work\a/../secret",
        ] {
            assert!(!within(r"C:\Work", path));
        }
    }

    #[test]
    fn elevated_opt_in_keeps_the_root_scope_in_either_order() {
        for args in [
            vec!["--include-elevated", "--share", "C:"],
            vec!["--share", "C:", "--include-elevated"],
            vec!["--include-elevated", "--share-all"],
            vec!["--share-all", "--include-elevated"],
        ] {
            let shares = Shares::parse(args.iter().map(Into::into)).unwrap().unwrap();
            assert!(shares.include_elevated);
            assert!(shares.allows("C:"));
            assert_eq!(shares.allows("D:"), args.contains(&"--share-all"));
        }
    }

    #[test]
    fn malformed_or_ambiguous_flags_fail_closed() {
        for args in [
            vec!["--share"],
            vec!["--share", "folder"],
            vec!["--share", r"\\host\folder"],
            vec!["--share", "C:relative"],
            vec!["--share", r"C:\Folder\.."],
            vec!["--share", "C:", "--share-all"],
            vec!["--share-all", "--share", "C:"],
            vec!["--share-all", "--share-all"],
            vec!["--include-elevated"],
            vec!["--exclude", r"C:\Folder"],
            vec!["--share", "C:", "--exclude", "C:"],
            vec!["--share", "C:", "--exclude", r"C:\Secret. "],
            vec!["--share", "C:", "--exclude", r"D:\Other"],
            vec!["--share-all", "--exclude", r"C:\Folder\..\Other"],
            vec!["--share-all", "--include-elevated", "--include-elevated"],
            vec!["--all"],
        ] {
            assert!(Shares::parse(args.into_iter().map(Into::into)).is_err());
        }
    }
}
