#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod locations;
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
}

type Reply<T> = std::result::Result<T, String>;

async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Result<T> + Send + 'static) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|_| "The background operation stopped unexpectedly".to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn locations(access: tauri::State<'_, Access>) -> Reply<Locations> {
    let access = access.inner().clone();
    blocking(move || {
        let drives = locations::drives();
        let folders = locations::folders();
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
    volume: String,
    job: impl FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static,
) -> Reply<T> {
    blocking(move || {
        let db = storage::open(&volume, false).context("Open this location and scan it first.")?;
        job(&db)
    })
    .await
}

#[tauri::command]
async fn get(volume: String, id: String) -> Reply<Item> {
    query_index(volume, move |db| catalog::get(db, parse_id(&id)?)).await
}

#[tauri::command]
async fn tree(volume: String, parent: String) -> Reply<Vec<Item>> {
    query_index(volume, move |db| {
        catalog::tree(db, parse_id(&parent)?, 5, 1500)
    })
    .await
}

#[tauri::command]
async fn search(volume: String, query: Search) -> Reply<Vec<Item>> {
    query_index(volume, move |db| {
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
async fn growth(volume: String, days: i64) -> Reply<Comparison> {
    query_index(volume, move |db| {
        catalog::growth(db, days.clamp(1, 35), 500)
    })
    .await
}

#[tauri::command]
async fn reveal(volume: String, id: String) -> Reply<()> {
    let root = storage::normalize(&volume).map_err(|e| e.to_string())?;
    query_index(volume, move |db| {
        let item = catalog::get(db, parse_id(&id)?)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_locations_are_granted() -> Result<()> {
        let access = Access::default();
        assert!(access.check("Z:").is_err());
        access.grant(r"Z:\Photos");
        access.clone().check(r"Z:\Photos")?;
        for other in ["Z:", r"Z:\photos", r"Z:\Photos\Other", r"Z:\Photos.old"] {
            assert!(access.check(other).is_err());
        }
        Ok(())
    }

    #[test]
    fn item_ids_are_exact_canonical_strings() {
        for id in [0, 5, (1_i64 << 62) + 1, i64::MAX] {
            assert_eq!(parse_id(&id.to_string()).unwrap(), id);
        }
        for bad in ["", "-1", "0005", "5.0", "+6", "9223372036854775808"] {
            assert!(parse_id(bad).is_err());
        }
    }
}

fn main() {
    tauri::Builder::default()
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
            get,
            tree,
            search,
            growth,
            reveal,
            scans::scan,
            scans::stop
        ])
        .run(tauri::generate_context!())
        .expect("Unable to start Orbit");
}
