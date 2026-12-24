use orbit_index::storage;
use serde::Serialize;
use std::{env, path::PathBuf, ptr};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};

// Select the item by its shell ID. The path stays data, including commas and
// whitespace, and Windows never runs a file association for the selected item.
pub fn show_in_explorer(absolute: &str) -> anyhow::Result<()> {
    use windows_sys::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::Shell::{ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName},
    };
    let name: Vec<u16> = absolute.encode_utf16().chain([0]).collect();
    let mut item = ptr::null_mut();
    // SAFETY: the caller normalized this local absolute path and rejected embedded
    // NULs. All pointers are valid for each synchronous call. Both successful COM
    // initialization and a returned shell ID have matching cleanup on this thread.
    let result = unsafe {
        let init = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        anyhow::ensure!(init >= 0, "Could not initialize Explorer integration.");
        let parsed = SHParseDisplayName(
            name.as_ptr(),
            ptr::null_mut(),
            &mut item,
            0,
            ptr::null_mut(),
        );
        let selected = if parsed >= 0 && !item.is_null() {
            let selected = SHOpenFolderAndSelectItems(item, 0, ptr::null(), 0);
            ILFree(item);
            selected >= 0
        } else {
            false
        };
        CoUninitialize();
        selected
    };
    anyhow::ensure!(result, "Explorer could not select the indexed item.");
    Ok(())
}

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

pub fn folders<R: tauri::Runtime>(
    paths: &tauri::path::PathResolver<R>,
    drives: &[Drive],
) -> Vec<Location> {
    // Windows known folders may have been redirected or moved by the user.
    let choices = [
        ("Home", paths.home_dir().ok()),
        ("Desktop", paths.desktop_dir().ok()),
        ("Documents", paths.document_dir().ok()),
        ("Downloads", paths.download_dir().ok()),
        ("Pictures", paths.picture_dir().ok()),
        ("Videos", paths.video_dir().ok()),
        ("Music", paths.audio_dir().ok()),
        (
            "Applications",
            env::var_os("ProgramFiles").map(PathBuf::from),
        ),
    ];
    choices
        .into_iter()
        .filter_map(|(name, path)| {
            let path = path?;
            let root = storage::normalize(path.to_str()?).ok()?;
            if !drives.iter().any(|d| d.volume == root[..2]) || !path.is_dir() {
                return None;
            }
            Some(Location {
                name: name.into(),
                path: root,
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
