//! Heuristics based solely on indexed names and timestamps.

use std::borrow::Cow;

pub(super) fn lower(s: &str) -> Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

fn extension(name: &str) -> Cow<'_, str> {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => lower(ext),
        _ => Cow::Borrowed(""),
    }
}

fn virtual_disk(ext: &str) -> bool {
    matches!(
        ext,
        "vhd"
            | "vhdx"
            | "avhd"
            | "avhdx"
            | "vmdk"
            | "vdi"
            | "qcow"
            | "qcow2"
            | "vhdset"
            | "vhds"
            | "hdd"
    )
}

pub(super) fn file_type(name: &str) -> &'static str {
    match extension(name).as_ref() {
        ext if virtual_disk(ext) => "virtualDisks",
        "mp4" | "m4v" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "flv" | "mpg" | "mpeg"
        | "m2ts" | "mts" | "3gp" | "vob" | "ogv" => "video",
        "mp3" | "m4a" | "aac" | "flac" | "wav" | "wma" | "opus" | "ogg" | "aiff" | "mid" => "audio",
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "ico" | "heic" | "heif"
        | "avif" | "tiff" | "tif" | "psd" | "dng" | "cr2" | "nef" | "arw" | "raw" => "images",
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "lz4" => {
            "archives"
        }
        "iso" | "img" | "dmg" | "wim" | "esd" => "diskImages",
        "pdf" | "doc" | "docx" | "docm" | "odt" | "txt" | "rtf" | "md" | "epub" | "mobi"
        | "xls" | "xlsx" | "xlsm" | "csv" | "ods" | "ppt" | "pptx" | "odp" | "one" => "documents",
        "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" | "mdf" | "ldf" | "parquet" => "databases",
        "rs" | "go" | "java" | "kt" | "c" | "h" | "cpp" | "hpp" | "cs" | "js" | "jsx" | "ts"
        | "tsx" | "mjs" | "css" | "html" | "py" | "rb" | "php" | "swift" | "ps1" | "sh" | "sql" => {
            "sourceCode"
        }
        "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "apk" | "pkg" | "deb" | "rpm" => {
            "installers"
        }
        "exe" | "dll" | "sys" | "so" | "dylib" | "pdb" | "lib" | "obj" | "jar" | "class"
        | "wasm" => "programs",
        "log" | "etl" | "dmp" | "evtx" => "logs",
        "tmp" | "temp" | "part" | "partial" | "crdownload" => "temporary",
        _ => "other",
    }
}

pub(super) fn protected_dir(name: &str) -> bool {
    name.starts_with('$')
        || matches!(
            name,
            "windows"
                | "windows.old"
                | "windowsapps"
                | "winsxs"
                | "system32"
                | "syswow64"
                | "system volume information"
                | "recovery"
                | "boot"
                | "efi"
                | "config.msi"
                | "program files"
                | "program files (x86)"
                | "package cache"
                | "msocache"
        )
}

pub(super) fn protected_file(name: &str) -> bool {
    name.starts_with('$')
        || name.eq_ignore_ascii_case("pagefile.sys")
        || name.eq_ignore_ascii_case("swapfile.sys")
        || name.eq_ignore_ascii_case("hiberfil.sys")
        || name.eq_ignore_ascii_case("bootmgr")
        || name.eq_ignore_ascii_case("ntuser.dat")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Modules,
    Build,
    Cache,
    Temporary,
    Installer,
    VirtualDisk,
}

use Kind::*;

impl Kind {
    pub(super) fn category(self) -> &'static str {
        match self {
            Modules => "node_modules",
            Build => "build",
            Cache => "packageCache",
            Temporary => "temporary",
            Installer => "oldInstaller",
            VirtualDisk => "virtualDisk",
        }
    }

    pub(super) fn advice(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Modules => (
                "Node.js dependency directory",
                "high",
                "Check for local changes and confirm the project can reinstall from its lockfile.",
            ),
            Build => (
                "Common build output directory name",
                "medium",
                "Verify the contents are generated and the project can rebuild them.",
            ),
            Cache => (
                "Known package manager cache location",
                "medium",
                "Review offline dependencies and use the package manager's cache controls.",
            ),
            Temporary => (
                "Temporary file, incomplete download or temporary directory name",
                "medium",
                "Check for active applications, resumable downloads and work in progress.",
            ),
            Installer => (
                "Installer name last modified at least 90 days ago",
                "medium",
                "Confirm it is a replaceable download and is not needed for repair or rollback.",
            ),
            VirtualDisk => (
                "Virtual disk or snapshot may contain a complete VM, WSL distribution or container data",
                "low",
                "Review only. Check ownership, attached disks, snapshot chains and backups in the managing application.",
            ),
        }
    }
}

/// Both names are ASCII-folded. Match whole components, especially for generic
/// names like `packages` and `cache` that also occur in source trees.
pub(super) fn directory(parent: &str, name: &str) -> Option<Kind> {
    match (parent, name) {
        (_, "node_modules") => Some(Modules),
        (
            _,
            "build"
            | "dist"
            | "target"
            | ".next"
            | ".nuxt"
            | ".svelte-kit"
            | "__pycache__"
            | "cmake-build-debug"
            | "cmake-build-release"
            | ".parcel-cache"
            | ".turbo",
        ) => Some(Build),
        (_, "npm-cache" | ".npm" | "_cacache" | "pnpm-store" | ".pnpm-store")
        | (".nuget", "packages")
        | (".gradle", "caches")
        | (".cargo", "registry")
        | (".m2", "repository")
        | (".cache", "pip" | "yarn" | "pnpm" | "uv")
        | ("pip" | "yarn" | ".yarn" | "nuget" | "uv" | "pnpm" | ".angular", "cache")
        | ("nuget", "v3-cache")
        | ("pnpm", "store") => Some(Cache),
        (_, "temp" | "tmp") => Some(Temporary),
        _ => None,
    }
}

pub(super) fn age(now: i64, modified: i64) -> Option<i64> {
    if modified > 0 && modified <= now {
        Some((now - modified) / 86400)
    } else {
        None
    }
}

pub(super) fn file(name: &str, now: i64, modified: i64) -> Option<Kind> {
    match extension(name).as_ref() {
        ext if virtual_disk(ext) => Some(VirtualDisk),
        "tmp" | "temp" | "part" | "partial" | "crdownload" => Some(Temporary),
        "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "exe"
            if age(now, modified).is_some_and(|days| days >= 90) =>
        {
            let name = lower(name);
            (!name.ends_with(".exe")
                || (name.contains("setup") || name.contains("installer"))
                    && !name.contains("uninst"))
            .then_some(Installer)
        }
        _ => None,
    }
}
