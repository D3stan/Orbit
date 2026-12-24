use orbit_index::storage;
use serde::Serialize;
use std::{env, path::PathBuf, ptr};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

#[derive(Serialize)]
pub struct Drive {
    pub volume: String,
    name: String,
    total: u64,
    free: u64,
    pub ntfs: bool,
}

#[derive(Serialize)]
pub struct Location {
    name: String,
    pub path: String,
}

fn text(buffer: &[u16]) -> String {
    String::from_utf16_lossy(&buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())])
}

pub fn drives() -> Vec<Drive> {
    // SAFETY: GetLogicalDrives takes no arguments and returns a logical drive mask.
    let mask = unsafe { GetLogicalDrives() };
    let mut list = Vec::new();
    for letter in b'A'..=b'Z' {
        if mask & (1 << (letter - b'A')) == 0 {
            continue;
        }
        let path = [letter as u16, 58, 92, 0];
        let mut label = [0u16; 261];
        let mut fs = [0u16; 64];
        let (mut total, mut free) = (0, 0);
        // SAFETY: path is a NUL-terminated drive root, output pointers refer to
        // live non-overlapping buffers and the supplied lengths count UTF-16 units.
        unsafe {
            if !matches!(GetDriveTypeW(path.as_ptr()), 2 | 3) {
                continue;
            }
            if GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, ptr::null_mut()) == 0 {
                continue;
            }
            GetVolumeInformationW(
                path.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            );
        }
        let name = text(&label);
        list.push(Drive {
            volume: format!("{}:", letter as char),
            name: if name.is_empty() {
                "Local Disk".into()
            } else {
                name
            },
            total,
            free,
            ntfs: text(&fs).eq_ignore_ascii_case("NTFS"),
        });
    }
    list
}

pub fn folders() -> Vec<Location> {
    let Some(home) = env::var_os("USERPROFILE").map(PathBuf::from) else {
        return vec![];
    };
    let mut choices = vec![("Home", home.clone())];
    for name in [
        "Desktop",
        "Documents",
        "Downloads",
        "Pictures",
        "Videos",
        "Music",
    ] {
        choices.push((name, home.join(name)));
    }
    if let Some(apps) = env::var_os("ProgramFiles") {
        choices.push(("Applications", apps.into()));
    }
    choices
        .into_iter()
        .filter_map(|(name, path)| {
            if !path.is_dir() {
                return None;
            }
            Some(Location {
                name: name.into(),
                path: storage::normalize(path.to_str()?).ok()?,
            })
        })
        .collect()
}

#[tauri::command]
pub async fn pick_folder(state: tauri::State<'_, super::Access>) -> Result<Option<String>, String> {
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title("Choose a local folder to scan")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let path = handle
        .path()
        .to_str()
        .ok_or("This path cannot be represented in UTF-8.")?;
    let root = storage::normalize(path).map_err(|e| e.to_string())?;
    state.grant(&root);
    Ok(Some(root))
}
