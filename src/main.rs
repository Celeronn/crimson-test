#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{fs, path::Path};

#[derive(serde::Serialize)]
struct Track {
    path: String,
    title: String,
    album: String,
}

fn is_mp3(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp3"))
}

fn walk(dir: &Path, root: &Path, out: &mut Vec<Track>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            walk(&path, root, out);
        } else if is_mp3(&path) {
            // Each subfolder becomes its own group
            let album = path
                .parent()
                .and_then(|p| p.strip_prefix(root).ok())
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Loose tracks".into());
            out.push(Track {
                title: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                path: path.to_string_lossy().into_owned(),
                album,
            });
        }
    }
}

#[tauri::command]
async fn pick_folder() -> Option<String> {
    rfd::AsyncFileDialog::new()
        .pick_folder()
        .await
        .map(|f| f.path().to_string_lossy().into_owned())
}

#[tauri::command]
async fn scan(folder: String) -> Vec<Track> {
    let root = Path::new(&folder);
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by_key(|t| (t.album.to_lowercase(), t.title.to_lowercase()));
    out
}

#[tauri::command]
async fn read_track(path: String) -> Result<tauri::ipc::Response, String> {
    if !is_mp3(Path::new(&path)) {
        return Err("Not an MP3 file".into());
    }
    fs::read(&path)
        .map(tauri::ipc::Response::new)
        .map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![pick_folder, scan, read_track])
        .run(tauri::generate_context!())
        .expect("could not start the app");
}
