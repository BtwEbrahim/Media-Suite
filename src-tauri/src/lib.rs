pub mod engine;
pub mod modules;

use engine::runner::{job_cancel, job_list, job_submit, Runner};

// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(Runner::with_default_modules())
        .invoke_handler(tauri::generate_handler![
            greet,
            job_submit,
            job_cancel,
            job_list
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
mod exiftool;
