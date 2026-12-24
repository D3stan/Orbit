use super::categories::{self, Kind};
use crate::access;
use anyhow::{Result, ensure};
use orbit_core::ROOT;
use rusqlite::{Connection, Statement};
use std::collections::{HashMap, HashSet};

const MAX_PATH: usize = 32767;
const CACHE_SIZE: usize = 32768;

pub(super) fn validate(name: &str) -> Result<()> {
    ensure!(
        !matches!(name, "" | "." | "..")
            && !name.contains(['\\', '/', ':', '\0'])
            && name.encode_utf16().count() <= 255,
        "Invalid indexed path component"
    );
    Ok(())
}

// NTFS can hold names that ordinary Windows path handling would reinterpret.
// Keep them in aggregate totals, but never suggest them or their parent trees.
pub(super) fn ambiguous(name: &str) -> bool {
    name.ends_with(['.', ' ']) || name.chars().any(|c| {
        c.is_control() || matches!(c, '*' | '?' | '"' | '<' | '>' | '|'
            | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

struct Folder {
    name: String,
    visible: bool,
    protected: bool,
    covered: bool,
    length: usize,
}

impl Folder {
    fn child(&self, name: &str, allowed: bool) -> Option<Kind> {
        if self.visible && !self.protected && !self.covered && allowed {
            categories::directory(&self.name, name)
        } else {
            None
        }
    }
}

/// Resolve only indexed ancestors, with a bounded cache even on very wide trees.
/// The caller holds one read snapshot; `nodes` can be a filtered temporary view.
pub(super) struct Scope<'db> {
    volume: String,
    within: i64,
    lookup: Statement<'db>,
    root: Folder,
    cache: HashMap<i64, Folder>,
    unsafe_folders: HashSet<i64>,
}

impl<'db> Scope<'db> {
    pub(super) fn new(db: &'db Connection, within: i64, protected: &[i64]) -> Result<Self> {
        let volume: String = db.query_row(
            "SELECT root FROM meta WHERE EXISTS(SELECT 1 FROM nodes WHERE id=5 AND parent=0 AND dir=1 AND reparse=0)",
            [], |r| r.get(0),
        )?;
        ensure!(
            access::root(&volume).as_deref() == Some(&volume),
            "Invalid index root"
        );
        let mut root = Folder {
            name: String::new(),
            visible: within == ROOT,
            protected: false,
            covered: false,
            length: volume.encode_utf16().count(),
        };
        for component in volume.split('\\').skip(1) {
            validate(component)?;
            root.name = component.to_ascii_lowercase();
            root.protected |= ambiguous(component) || categories::protected_dir(&root.name);
        }
        let mut scope = Self {
            volume,
            within,
            root,
            lookup: db.prepare("SELECT parent,name,reparse FROM nodes WHERE id=? AND dir=1")?,
            cache: HashMap::new(),
            unsafe_folders: protected.iter().copied().collect(),
        };
        scope.folder(within)?;
        Ok(scope)
    }

    fn read(&mut self, id: i64) -> Result<(i64, String, bool)> {
        Ok(self
            .lookup
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    }

    fn cached(&self, id: i64) -> Option<&Folder> {
        if id == ROOT {
            Some(&self.root)
        } else {
            self.cache.get(&id)
        }
    }

    fn folder(&mut self, id: i64) -> Result<&Folder> {
        if self.cached(id).is_none() {
            if self.cache.len() >= CACHE_SIZE {
                self.cache.clear();
            }
            let mut chain = Vec::new();
            let mut next = id;
            let mut seen = HashSet::new();
            while self.cached(next).is_none() {
                ensure!(
                    chain.len() < MAX_PATH / 2 && seen.insert(next),
                    "Invalid parent chain"
                );
                let (parent, name, reparse) = self.read(next)?;
                validate(&name)?;
                chain.push((next, name, reparse));
                next = parent;
            }
            for (child, mut name, reparse) in chain.into_iter().rev() {
                let parent = self.cached(next).unwrap();
                let length = parent.length + 1 + name.encode_utf16().count();
                ensure!(length <= MAX_PATH, "Indexed path too long");
                name.make_ascii_lowercase();
                let covered = parent.covered
                    || parent
                        .child(&name, !self.unsafe_folders.contains(&child))
                        .is_some();
                let folder = Folder {
                    visible: parent.visible || child == self.within,
                    protected: parent.protected
                        || reparse
                        || ambiguous(&name)
                        || categories::protected_dir(&name),
                    covered,
                    length,
                    name,
                };
                self.cache.insert(child, folder);
                next = child;
            }
        }
        Ok(self.cached(id).unwrap())
    }

    pub(super) fn visible(&mut self, parent: i64) -> Result<bool> {
        Ok(self.folder(parent)?.visible)
    }

    pub(super) fn eligible(&mut self, parent: i64) -> Result<bool> {
        let folder = self.folder(parent)?;
        Ok(folder.visible && !folder.protected && !folder.covered)
    }

    pub(super) fn directory(&mut self, id: i64, parent: i64, name: &str) -> Result<Option<Kind>> {
        let allowed = id != self.within && !self.unsafe_folders.contains(&id);
        Ok(self
            .folder(parent)?
            .child(&categories::lower(name), allowed))
    }

    /// If a sensitive entry sits inside a matching folder, omit that folder
    /// and all enclosing suggestions. Its eligible siblings remain independent.
    pub(super) fn protect(&mut self, mut parent: i64) -> Result<()> {
        if self.folder(parent)?.covered {
            while parent != self.within && self.unsafe_folders.insert(parent) {
                ensure!(
                    self.unsafe_folders.len() <= 262144,
                    "Too many sensitive folders"
                );
                parent = self.read(parent)?.0;
            }
        }
        Ok(())
    }

    pub(super) fn finish_protection(&mut self, initially_protected: usize) -> bool {
        if self.unsafe_folders.len() > initially_protected {
            self.cache.clear();
            return true;
        }
        false
    }

    pub(super) fn path(&mut self, mut parent: i64, name: &str) -> Result<String> {
        validate(name)?;
        let folder = self.folder(parent)?;
        ensure!(
            folder.visible && folder.length + 1 + name.encode_utf16().count() <= MAX_PATH,
            "Invalid item path"
        );
        // `folder` validated this chain, including cycles. Only reconstruct
        // original-case names for the requested page, never all the matches.
        let mut parts = Vec::new();
        while parent != ROOT {
            let (next, part, _) = self.read(parent)?;
            parts.push(part);
            parent = next;
        }
        let mut path = self.volume.clone();
        for part in parts.iter().rev().map(String::as_str).chain([name]) {
            path.push('\\');
            path.push_str(part);
        }
        ensure!(access::within(&self.volume, &path), "Invalid item path");
        Ok(path)
    }
}
