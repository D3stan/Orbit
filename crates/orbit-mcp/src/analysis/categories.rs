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
            ".git"
                | ".hg"
                | ".svn"
                | ".bzr"
                | ".jj"
                | "_darcs"
                | "windows"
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
                | "programdata"
                | "programs"
                | "installer"
                | "installer cache"
                | "installshield installation information"
                | "package cache"
                | "msocache"
        )
}

pub(super) fn protected_file(name: &str) -> bool {
    name.starts_with('$')
        // Linked worktrees and submodules use a file in place of the directory.
        || name.eq_ignore_ascii_case(".git")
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

fn installer_exe(stem: &str) -> bool {
    let stem = lower(stem);
    if stem.contains("unins") || stem.contains("repair") {
        return false;
    }
    // Require a whole installer token, allowing trailing versions and architectures.
    // This excludes helpers such as SetupHost.exe and installer-service.exe.
    for token in stem.rsplit([' ', '-', '_', '.', '(', ')']) {
        match token {
            "setup" | "installer" => return true,
            "" | "x86" | "x64" | "arm64" | "win32" | "win64" => continue,
            _ => {
                let version = token.strip_prefix('v').unwrap_or(token);
                if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) {
                    return false;
                }
            }
        }
    }
    false
}

pub(super) fn file(name: &str, now: i64, modified: i64) -> Option<Kind> {
    match extension(name).as_ref() {
        ext if virtual_disk(ext) => Some(VirtualDisk),
        "tmp" | "temp" | "part" | "partial" | "crdownload" => Some(Temporary),
        "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "exe"
            if age(now, modified).is_some_and(|days| days >= 90) =>
        {
            let (stem, ext) = name.rsplit_once('.')?;
            (!ext.eq_ignore_ascii_case("exe") || installer_exe(stem)).then_some(Installer)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_metadata_includes_git_pointer_files() {
        for name in [".Git", ".hg", ".svn", ".bzr", ".jj", "_darcs"] {
            assert!(protected_dir(&lower(name)), "{name}");
        }
        assert!(protected_file(".GIT"));
        assert!(!protected_file(".gitignore"));
        assert!(!protected_dir(".github"));
    }

    #[test]
    fn application_and_repair_dirs_leave_development_caches_eligible() {
        for name in [
            "ProgramData",
            "Programs",
            "Installer",
            "Installer Cache",
            "InstallShield Installation Information",
            "Package Cache",
        ] {
            assert!(protected_dir(&lower(name)), "{name}");
        }
        for (parent, name) in [
            ("local", "npm-cache"),
            (".nuget", "packages"),
            ("pip", "cache"),
            (".cargo", "registry"),
        ] {
            assert!(!protected_dir(parent) && !protected_dir(name));
            assert!(directory(parent, name) == Some(Cache));
        }
    }

    #[test]
    fn old_installers_require_a_likely_name_and_ninety_full_days() {
        let now = 1_800_000_000;
        let cutoff = now - 90 * 86400;
        for name in [
            "Setup.EXE",
            "App-Setup-x64-1.2.exe",
            "Tool Installer (1).exe",
            "App.MSI",
        ] {
            assert!(file(name, now, cutoff) == Some(Installer), "{name}");
            for modified in [cutoff + 1, 0, now + 1] {
                assert!(file(name, now, modified).is_none(), "{name}");
            }
        }
        for name in [
            "SetupHost.exe",
            "installer-service.exe",
            "MySetupHelper.exe",
            "uninstaller.exe",
            "Uninstall-Setup.exe",
            "Repair_Installer.exe",
        ] {
            assert!(file(name, now, cutoff).is_none(), "{name}");
        }
    }
}
