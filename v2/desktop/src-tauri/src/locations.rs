use orbit_index::storage;

#[tauri::command]
pub async fn pick_folder() -> Result<Option<String>, String> {
    let Some(handle) = rfd::AsyncFileDialog::new().set_title("Choose a local folder to scan").pick_folder().await else {
        return Ok(None);
    };
    let path = handle.path().to_str().ok_or("This path cannot be represented in UTF-8.")?;
    storage::normalize(path).map(Some).map_err(|e| e.to_string())
}
