use serde::Serialize;
use tauri::{AppHandle, State};

#[derive(Default)]
pub struct TorrentManager;

#[derive(Serialize)]
#[allow(dead_code)]
pub struct TorrentView {
    id: String,
    name: String,
    status: String,
    progress: f64,
    downloaded_bytes: u64,
    total_bytes: u64,
    uploaded_bytes: u64,
    download_speed: String,
    upload_speed: String,
    output_folder: String,
    error: Option<String>,
    pending_add: bool,
    public_export_required: bool,
    public_exported: bool,
    public_export_folder: Option<String>,
    public_export_is_public: bool,
    public_export_error: Option<String>,
}

#[tauri::command]
pub async fn torrent_add(
    _app: AppHandle,
    _manager: State<'_, TorrentManager>,
    _source: Option<String>,
    _file_bytes: Option<Vec<u8>>,
    _destination: Option<String>,
    _keep_seeding: Option<bool>,
) -> Result<String, String> {
    Err("Torrent downloads are not available in iOS builds.".into())
}

#[tauri::command]
pub async fn get_torrents(
    _app: AppHandle,
    _manager: State<'_, TorrentManager>,
) -> Result<Vec<TorrentView>, String> {
    Ok(Vec::new())
}

#[tauri::command]
pub async fn dismiss_pending_torrent(
    _manager: State<'_, TorrentManager>,
    _id: String,
) -> Result<(), String> {
    Err("Torrent downloads are not available in iOS builds.".into())
}

#[tauri::command]
pub async fn pause_torrent(
    _app: AppHandle,
    _manager: State<'_, TorrentManager>,
    _id: String,
) -> Result<(), String> {
    Err("Torrent downloads are not available in iOS builds.".into())
}

#[tauri::command]
pub async fn resume_torrent(
    _app: AppHandle,
    _manager: State<'_, TorrentManager>,
    _id: String,
) -> Result<(), String> {
    Err("Torrent downloads are not available in iOS builds.".into())
}

#[tauri::command]
pub async fn retry_torrent_export(
    _app: AppHandle,
    _manager: State<'_, TorrentManager>,
    _id: String,
) -> Result<(), String> {
    Err("Torrent downloads are not available in iOS builds.".into())
}
