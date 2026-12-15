use librqbit::{
    AddTorrent, AddTorrentOptions, Session, SessionOptions, SessionPersistenceConfig,
    TorrentStatsState,
};
use serde::Serialize;
use std::{path::PathBuf, sync::Arc};
use tauri::{AppHandle, Manager, State};
use tokio::sync::Mutex;

const MAX_TORRENT_FILE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Default)]
pub struct TorrentManager {
    session: Arc<Mutex<Option<Arc<Session>>>>,
}

impl TorrentManager {
    async fn session(&self, app: &AppHandle) -> Result<Arc<Session>, String> {
        let mut slot = self.session.lock().await;
        if let Some(session) = slot.as_ref() {
            return Ok(session.clone());
        }

        let app_data = app.path().app_data_dir()
            .map_err(|error| format!("Could not locate DownBest storage: {error}"))?;
        let state_dir = app_data.join("torrent-session");
        std::fs::create_dir_all(&state_dir)
            .map_err(|error| format!("Could not create torrent session storage: {error}"))?;

        #[cfg(target_os = "android")]
        let output_dir = app_data.join("Torrent Downloads");
        #[cfg(not(target_os = "android"))]
        let output_dir = dirs::download_dir()
            .unwrap_or_else(|| app_data.join("Torrent Downloads"));

        std::fs::create_dir_all(&output_dir)
            .map_err(|error| format!("Could not create torrent download folder: {error}"))?;

        let options = SessionOptions {
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(state_dir),
            }),
            ..Default::default()
        };
        let session = Session::new_with_opts(output_dir, options).await
            .map_err(|error| format!("Could not start the torrent engine: {error}"))?;
        *slot = Some(session.clone());
        Ok(session)
    }
}

#[derive(Serialize)]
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
}

fn find_torrent(session: &Arc<Session>, id: usize) -> Result<Arc<librqbit::ManagedTorrent>, String> {
    session.with_torrents(|torrents| {
        torrents.find(|(torrent_id, _)| *torrent_id == id)
            .map(|(_, handle)| handle.clone())
    }).ok_or_else(|| "Torrent was not found in the active session.".to_string())
}

#[tauri::command]
pub async fn torrent_add(
    app: AppHandle,
    manager: State<'_, TorrentManager>,
    source: Option<String>,
    file_bytes: Option<Vec<u8>>,
    destination: Option<String>,
    keep_seeding: Option<bool>,
) -> Result<String, String> {
    let has_source = source.as_ref().map(|value| !value.trim().is_empty()).unwrap_or(false);
    let has_file = file_bytes.as_ref().map(|value| !value.is_empty()).unwrap_or(false);
    if has_source == has_file {
        return Err("Enter one magnet/.torrent URL or choose one .torrent file.".into());
    }

    let add = if has_file {
        let bytes = file_bytes.unwrap();
        if bytes.len() > MAX_TORRENT_FILE_BYTES {
            return Err("The .torrent file is too large (maximum 10 MiB).".into());
        }
        AddTorrent::from_bytes(bytes)
    } else {
        let value = source.unwrap();
        if value.len() > 8192 {
            return Err("The torrent link is too long.".into());
        }
        let trimmed = value.trim();
        if !trimmed.to_ascii_lowercase().starts_with("magnet:") {
            let parsed = url::Url::parse(trimmed)
                .map_err(|_| "Enter a valid magnet link or HTTP(S) .torrent URL.".to_string())?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err("Only magnet:, HTTP, and HTTPS torrent links are supported.".into());
            }
        }
        AddTorrent::from_url(trimmed.to_string())
    };

    let session = manager.session(&app).await?;
    let app_data = app.path().app_data_dir()
        .map_err(|error| format!("Could not locate DownBest storage: {error}"))?;

    #[cfg(target_os = "android")]
    let output_dir = app_data.join("Torrent Downloads");
    #[cfg(not(target_os = "android"))]
    let output_dir = destination.as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::download_dir().unwrap_or_else(|| app_data.join("Torrent Downloads")));

    std::fs::create_dir_all(&output_dir)
        .map_err(|error| format!("Could not create torrent download folder: {error}"))?;

    let options = AddTorrentOptions {
        // Required to verify/reuse existing pieces after restarting and to seed completed data.
        overwrite: true,
        output_folder: Some(output_dir.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let response = session.add_torrent(add, Some(options)).await
        .map_err(|error| format!("Could not add torrent: {error}"))?;
    let handle = response.into_handle()
        .ok_or_else(|| "The torrent metadata was listed but no download was started.".to_string())?;
    let id = handle.id();

    if keep_seeding == Some(false) {
        let session_for_wait = session.clone();
        let handle_for_wait = handle.clone();
        tauri::async_runtime::spawn(async move {
            if handle_for_wait.wait_until_completed().await.is_ok() {
                let _ = session_for_wait.pause(&handle_for_wait).await;
            }
        });
    }

    Ok(id.to_string())
}

#[tauri::command]
pub async fn get_torrents(
    app: AppHandle,
    manager: State<'_, TorrentManager>,
) -> Result<Vec<TorrentView>, String> {
    let session = manager.session(&app).await?;
    let mut items = session.with_torrents(|torrents| {
        torrents.map(|(_, handle)| {
            let stats = handle.stats();
            let status = match stats.state {
                TorrentStatsState::Initializing { paused: true } => "Paused",
                TorrentStatsState::Initializing { paused: false } => "Fetching metadata",
                TorrentStatsState::Live if stats.finished => "Seeding",
                TorrentStatsState::Live => "Downloading",
                TorrentStatsState::Paused => "Paused",
                TorrentStatsState::Error => "Failed",
            }.to_string();
            let progress = if stats.total_bytes > 0 {
                (stats.progress_bytes as f64 / stats.total_bytes as f64 * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            let live = stats.live.as_ref();
            TorrentView {
                id: handle.id().to_string(),
                name: handle.name().unwrap_or_else(|| format!("Torrent {}", handle.id())),
                status,
                progress,
                downloaded_bytes: stats.progress_bytes,
                total_bytes: stats.total_bytes,
                uploaded_bytes: stats.uploaded_bytes,
                download_speed: live.map(|value| value.download_speed.to_string()).unwrap_or_else(|| "0 B/s".into()),
                upload_speed: live.map(|value| value.upload_speed.to_string()).unwrap_or_else(|| "0 B/s".into()),
                output_folder: handle.output_folder().display().to_string(),
                error: stats.error,
            }
        }).collect::<Vec<_>>()
    });
    items.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(items)
}

#[tauri::command]
pub async fn pause_torrent(
    app: AppHandle,
    manager: State<'_, TorrentManager>,
    id: String,
) -> Result<(), String> {
    let torrent_id = id.parse::<usize>()
        .map_err(|_| "Invalid torrent identifier.".to_string())?;
    let session = manager.session(&app).await?;
    let handle = find_torrent(&session, torrent_id)?;
    session.pause(&handle).await
        .map_err(|error| format!("Could not pause torrent: {error}"))
}

#[tauri::command]
pub async fn resume_torrent(
    app: AppHandle,
    manager: State<'_, TorrentManager>,
    id: String,
) -> Result<(), String> {
    let torrent_id = id.parse::<usize>()
        .map_err(|_| "Invalid torrent identifier.".to_string())?;
    let session = manager.session(&app).await?;
    let handle = find_torrent(&session, torrent_id)?;
    session.unpause(&handle).await
        .map_err(|error| format!("Could not resume torrent: {error}"))
}
