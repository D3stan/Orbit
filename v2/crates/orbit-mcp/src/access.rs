use anyhow::{Result, bail, ensure};
use orbit_index::storage;
use std::{collections::HashSet, ffi::OsString};

pub const USAGE: &str = r"Usage: orbit-mcp [--share <drive-or-absolute-folder>]... | --share-all
No indexes are shared by default. Repeat --share for exact indexed roots (e.g. C: or C:\Work).
Use --share-all only with trusted clients: it exposes metadata from all current and future indexes.";

pub enum Shares {
    Selected(HashSet<String>),
    All,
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
        let mut roots = HashSet::new();
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--help" | "-h") => return Ok(None),
                Some("--share-all") => {
                    ensure!(roots.is_empty() && args.next().is_none(), USAGE);
                    return Ok(Some(Self::All));
                }
                Some("--share") => {
                    let Some(volume) = args.next().and_then(|v| root(v.to_str()?)) else {
                        bail!(USAGE);
                    };
                    roots.insert(volume);
                }
                _ => bail!(USAGE),
            }
        }
        Ok(Some(Self::Selected(roots)))
    }

    pub fn empty(&self) -> bool {
        matches!(self, Self::Selected(roots) if roots.is_empty())
    }

    pub fn allows(&self, normalized: &str) -> bool {
        match self {
            Self::Selected(roots) => roots.contains(normalized),
            Self::All => true,
        }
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
    fn malformed_or_ambiguous_flags_fail_closed() {
        for args in [
            vec!["--share"],
            vec!["--share", "folder"],
            vec!["--share", r"\\host\folder"],
            vec!["--share", "C:relative"],
            vec!["--share", r"C:\Folder\.."],
            vec!["--share", "C:", "--share-all"],
            vec!["--share-all", "--share", "C:"],
            vec!["--all"],
        ] {
            assert!(Shares::parse(args.into_iter().map(Into::into)).is_err());
        }
    }
}
