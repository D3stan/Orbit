#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod locations;

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![locations::pick_folder])
        .run(tauri::generate_context!())
        .expect("Unable to start Orbit");
}
