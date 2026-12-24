#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod locations;
mod pairing;
mod scans;

use anyhow::{Context, Result, ensure};
use orbit_core::{Comparison, Item, Search, Summary};
use orbit_index::{catalog, storage};
use serde::Serialize;
use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex},
};
use tauri::Manager;

#[derive(Default, Clone)]
struct Access(Arc<Mutex<HashSet<String>>>);

impl Access {
    fn grant(&self, volume: &str) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(volume.into());
    }
    fn check(&self, volume: &str) -> Result<()> {
        ensure!(
            self.0
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(volume),
            "Choose this location first."
        );
        Ok(())
    }
}

#[derive(Serialize)]
struct Locations {
    drives: Vec<locations::Drive>,
    folders: Vec<locations::Location>,
    scans: Vec<Summary>,
    #[serde(rename = "readerError")]
    reader_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct McpSetup {
    executable: std::path::PathBuf,
    available: bool,
    index_dir: Option<std::path::PathBuf>,
}

// Only describe this package. The webview cannot choose a program to look up,
// run a command, change a client configuration or grant access to an index.
fn describe_mcp(host: &Path, index_dir: Option<std::path::PathBuf>) -> Result<McpSetup> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let executable = host.with_file_name("orbit-mcp.exe");
    ensure!(
        executable.is_absolute() && executable.to_str().is_some(),
        "Orbit needs an absolute Unicode installation path for MCP setup."
    );
    let available = executable.symlink_metadata().is_ok_and(|file| {
        file.is_file() && file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    });
    Ok(McpSetup {
        executable,
        available,
        index_dir,
    })
}

#[tauri::command]
async fn mcp_setup() -> Reply<McpSetup> {
    blocking(|| {
        let index_dir = std::env::var_os("ORBIT_V2_INDEX_DIR")
            .map(|_| storage::location())
            .transpose()?;
        describe_mcp(&std::env::current_exe()?, index_dir)
    })
    .await
}

type Reply<T> = std::result::Result<T, String>;

async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Result<T> + Send + 'static) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|_| "The background operation stopped unexpectedly".to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn locations<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    access: tauri::State<'_, Access>,
) -> Reply<Locations> {
    let access = access.inner().clone();
    blocking(move || {
        let drives = locations::drives();
        let folders = locations::folders(app.path(), &drives);
        let scans = catalog::volumes()?;
        for d in &drives {
            access.grant(&d.volume);
        }
        for f in &folders {
            access.grant(&f.path);
        }
        for s in &scans {
            access.grant(&s.volume);
        }
        Ok(Locations {
            drives,
            folders,
            scans,
            reader_error: pairing::verify_reader().err().map(|e| e.to_string()),
        })
    })
    .await
}

fn parse_id(s: &str) -> Result<i64> {
    let id: i64 = s.parse().context("Invalid file identifier")?;
    ensure!(id >= 0 && id.to_string() == s, "Invalid file identifier");
    Ok(id)
}

async fn query_index<T: Send + 'static>(
    access: tauri::State<'_, Access>,
    volume: String,
    job: impl FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static,
) -> Reply<T> {
    access.check(&volume).map_err(|e| e.to_string())?;
    blocking(move || {
        let db = storage::open(&volume, false).context("Open this location and scan it first.")?;
        job(&db)
    })
    .await
}

#[tauri::command]
async fn get(access: tauri::State<'_, Access>, volume: String, id: String) -> Reply<Item> {
    query_index(access, volume, move |db| catalog::get(db, parse_id(&id)?)).await
}

#[tauri::command]
async fn folder_view(
    access: tauri::State<'_, Access>,
    volume: String,
    id: String,
) -> Reply<(Vec<Item>, Vec<Item>)> {
    query_index(access, volume, move |db| {
        catalog::folder(db, parse_id(&id)?, 5, 1500)
    })
    .await
}

#[tauri::command]
async fn tree(
    access: tauri::State<'_, Access>,
    volume: String,
    parent: String,
) -> Reply<Vec<Item>> {
    query_index(access, volume, move |db| {
        catalog::tree(db, parse_id(&parent)?, 5, 1500)
    })
    .await
}

#[tauri::command]
async fn search(
    access: tauri::State<'_, Access>,
    volume: String,
    query: Search,
) -> Reply<Vec<Item>> {
    query_index(access, volume, move |db| {
        ensure!(
            query.query.len() <= 4096 && query.limit <= 500 && query.offset <= i32::MAX as usize,
            "Search exceeds the result limits"
        );
        if let Some(ref id) = query.parent {
            parse_id(id)?;
        }
        catalog::search(db, &query)
    })
    .await
}

#[tauri::command]
async fn growth(access: tauri::State<'_, Access>, volume: String, days: i64) -> Reply<Comparison> {
    query_index(access, volume, move |db| {
        catalog::growth(db, days.clamp(1, 35), 500)
    })
    .await
}

#[tauri::command]
async fn reveal(
    access: tauri::State<'_, Access>,
    volume: String,
    id: String,
    expected_path: String,
) -> Reply<()> {
    let root = storage::normalize(&volume).map_err(|e| e.to_string())?;
    query_index(access, volume, move |db| {
        let item = catalog::get(db, parse_id(&id)?)?;
        ensure!(
            item.path == expected_path,
            "The indexed item changed. Refresh before revealing it."
        );
        ensure!(
            !item.path.contains(char::REPLACEMENT_CHARACTER),
            "Explorer cannot safely select a path with an ambiguous name."
        );
        let path = storage::normalize(&item.path)?;
        ensure!(
            path == root || path.starts_with(&format!("{root}\\")),
            "Item outside the indexed root"
        );
        let absolute = if path.len() == 2 {
            format!("{path}\\")
        } else {
            path
        };
        ensure!(
            Path::new(&absolute).try_exists()?,
            "This item is missing or inaccessible."
        );
        locations::show_in_explorer(&absolute)
    })
    .await
}

fn configure<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder
        .manage(Access::default())
        .manage(scans::Job::default())
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                window.state::<scans::Job>().cancel();
            }
        })
        .invoke_handler(tauri::generate_handler![
            locations::pick_folder,
            locations,
            mcp_setup,
            get,
            folder_view,
            tree,
            search,
            growth,
            reveal,
            scans::scan,
            scans::stop
        ])
}

fn main() {
    // Package diagnostics must not start WebView2, open an index or invoke UAC.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--verify-reader")
    {
        let result = orbit_reader::require_unprivileged().and_then(|_| pairing::verify_reader());
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    if let Err(error) = orbit_reader::require_unprivileged() {
        rfd::MessageDialog::new()
            .set_title("Orbit v2")
            .set_description(error.to_string())
            .set_level(rfd::MessageLevel::Error)
            .show();
        return;
    }
    configure(tauri::Builder::default())
        .run(tauri::generate_context!())
        .expect("Unable to start Orbit");
}

#[cfg(test)]
mod tests;
