use librqbit::{
    AddTorrent, AddTorrentOptions, ListenerOptions, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStatsState,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
};
use tauri::{AppHandle, Manager, State};
use tokio::sync::Mutex;
#[cfg(target_os = "android")]
use tauri_plugin_media::{MediaExt, MediaPublishTorrentRequest, MediaPublishTorrentResult};

const MAX_TORRENT_FILE_BYTES: usize = 10 * 1024 * 1024;

// Refreshed from the daily maintained public-tracker best list (2026-12-17).
// librqbit appends SessionOptions.trackers only for non-private torrents, so
// these trackers help public .torrent files with stale announces without
// leaking private torrent info-hashes to public tracker operators.
fn default_public_trackers() -> HashSet<url::Url> {
    const TRACKERS: &[&str] = &[
        "udp://tracker.opentrackr.org:1337/announce",
        "udp://open.stealth.si:80/announce",
        "udp://open.demonii.com:1337/announce",
        "udp://open.tracker.cl:1337/announce",
        "udp://tracker.skynetcloud.site:6969/announce",
        "udp://tracker.qu.ax:6969/announce",
        "udp://tracker.theoks.net:6969/announce",
        "udp://tracker-udp.gbitt.info:80/announce",
        "udp://explodie.org:6969/announce",
        "udp://tracker.ducks.party:1984/announce",
        "udp://tracker.tryhackx.org:6969/announce",
        "udp://tracker.nyaa.vc:6969/announce",
        "udp://tracker.dler.org:6969/announce",
        "udp://tracker2.dler.org:80/announce",
        "http://tracker.dler.com:6969/announce",
        "udp://tracker.gmi.gd:6969/announce",
        "http://tracker.renfei.net:8080/announce",
        "udp://tracker.peerfect.org:6969/announce",
        "udp://tracker.opentrackr.com:6969/announce",
        "udp://tracker.ilibr.org:6969/announce",
    ];

    TRACKERS.iter()
        .filter_map(|tracker| url::Url::parse(tracker).ok())
        .collect()
}

#[derive(Default)]
pub struct TorrentManager {
    session: Arc<Mutex<Option<Arc<Session>>>>,
    pending_adds: Arc<StdMutex<HashMap<String, TorrentView>>>,
    #[cfg(target_os = "android")]
    export_in_flight: Arc<StdMutex<HashSet<usize>>>,
    #[cfg(target_os = "android")]
    export_errors: Arc<StdMutex<HashMap<usize, String>>>,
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
            // Bind a TCP peer listener on an available port. Without this, the
            // client can only make outbound peer connections and advertises no
            // usable incoming port, reducing reachable peers and seeding ability.
            // UPnP is best-effort; unsupported routers simply keep outbound mode.
            listen: Some(ListenerOptions {
                enable_upnp_port_forwarding: true,
                ..Default::default()
            }),
            // Extra tracker discovery for public torrents. librqbit itself
            // suppresses these for private torrents.
            trackers: default_public_trackers(),
            ..Default::default()
        };
        let session = Session::new_with_opts(output_dir, options).await
            .map_err(|error| format!("Could not start the torrent engine: {error}"))?;
        *slot = Some(session.clone());
        drop(slot);
        #[cfg(target_os = "android")]
        start_export_monitor(
            app.clone(),
            session.clone(),
            self.export_in_flight.clone(),
            self.export_errors.clone(),
        );
        Ok(session)
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct TorrentExportReceipt {
    folder_path: String,
    file_count: u64,
    total_bytes: u64,
    is_public: bool,
}

fn export_receipt_path(folder: &Path) -> PathBuf {
    folder.join(".downbest-public-export.json")
}

fn export_error_path(folder: &Path) -> PathBuf {
    folder.join(".downbest-public-export-error.txt")
}

fn read_export_receipt(folder: &Path) -> Option<TorrentExportReceipt> {
    let contents = std::fs::read(export_receipt_path(folder)).ok()?;
    serde_json::from_slice(&contents).ok()
}

fn read_export_error(folder: &Path) -> Option<String> {
    std::fs::read_to_string(export_error_path(folder)).ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn torrent_data_is_complete(handle: &librqbit::ManagedTorrent) -> bool {
    let stats = handle.stats();
    stats.finished || (stats.total_bytes > 0 && stats.progress_bytes >= stats.total_bytes)
}

#[cfg(target_os = "android")]
fn start_export_monitor(
    app: AppHandle,
    session: Arc<Session>,
    export_in_flight: Arc<StdMutex<HashSet<usize>>>,
    export_errors: Arc<StdMutex<HashMap<usize, String>>>,
) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
        loop {
            interval.tick().await;
            let handles = session.with_torrents(|torrents| {
                torrents.map(|(id, handle)| (id, handle.clone())).collect::<Vec<_>>()
            });
            for (id, handle) in handles {
                if !torrent_data_is_complete(&handle) {
                    continue;
                }
                let folder = handle.output_folder().to_path_buf();
                if read_export_receipt(&folder).is_some() || read_export_error(&folder).is_some() {
                    continue;
                }
                schedule_torrent_export(
                    app.clone(),
                    id,
                    handle,
                    export_in_flight.clone(),
                    export_errors.clone(),
                );
            }
        }
    });
}

#[cfg(target_os = "android")]
fn schedule_torrent_export(
    app: AppHandle,
    id: usize,
    handle: Arc<librqbit::ManagedTorrent>,
    export_in_flight: Arc<StdMutex<HashSet<usize>>>,
    export_errors: Arc<StdMutex<HashMap<usize, String>>>,
) {
    if !torrent_data_is_complete(&handle) {
        return;
    }
    let folder = handle.output_folder().to_path_buf();
    if read_export_receipt(&folder).is_some() {
        return;
    }
    if let Ok(mut active) = export_in_flight.lock() {
        if !active.insert(id) {
            return;
        }
    } else {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let torrent_name = format!("{id} - {}", handle.name().unwrap_or_else(|| "Torrent".to_string()));
        let folder_for_plugin = folder.to_string_lossy().into_owned();
        let result = tokio::task::spawn_blocking(move || {
            app.media().publish_torrent_folder(MediaPublishTorrentRequest {
                folder_path: folder_for_plugin,
                torrent_name,
            })
        }).await;

        let export_result: Result<MediaPublishTorrentResult, String> = match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(format!("Android Downloads export failed: {error}")),
            Err(error) => Err(format!("Torrent export worker failed: {error}")),
        };

        match export_result {
            Ok(value) => {
                let receipt = TorrentExportReceipt {
                    folder_path: value.folder_path,
                    file_count: value.file_count,
                    total_bytes: value.total_bytes,
                    is_public: value.is_public,
                };
                if let Ok(bytes) = serde_json::to_vec(&receipt) {
                    let target = export_receipt_path(&folder);
                    let temporary = target.with_extension("json.tmp");
                    if std::fs::write(&temporary, bytes).is_ok() {
                        let _ = std::fs::rename(&temporary, &target);
                    }
                }
                let _ = std::fs::remove_file(export_error_path(&folder));
                if let Ok(mut errors) = export_errors.lock() {
                    errors.remove(&id);
                }
            }
            Err(error) => {
                let _ = std::fs::write(export_error_path(&folder), &error);
                if let Ok(mut errors) = export_errors.lock() {
                    errors.insert(id, error);
                }
            }
        }
        if let Ok(mut active) = export_in_flight.lock() {
            active.remove(&id);
        }
    });
}

#[derive(Serialize, Clone)]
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

fn find_torrent(session: &Arc<Session>, id: usize) -> Result<Arc<librqbit::ManagedTorrent>, String> {
    session.with_torrents(|torrents| {
        // with_torrents exposes a trait-object iterator, whose extension
        // methods requiring Sized (including Iterator::find) are unavailable.
        // Advance it directly and clone the matching managed handle.
        loop {
            match torrents.next() {
                Some((torrent_id, handle)) if torrent_id == id => break Some(handle.clone()),
                Some(_) => continue,
                None => break None,
            }
        }
    })
    .ok_or_else(|| "Torrent was not found in the active session.".to_string())
}

#[tauri::command]
pub async fn initialize_torrent_engine(
    app: AppHandle,
    manager: State<'_, TorrentManager>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = manager.session(&app).await?;
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, manager);
    }
    Ok(())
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
    let pending_name = if has_file {
        "Torrent file".to_string()
    } else if source.as_deref().unwrap_or_default().trim_start().to_ascii_lowercase().starts_with("magnet:") {
        "Magnet torrent".to_string()
    } else {
        "Torrent URL".to_string()
    };

    let add: AddTorrent<'static> = if has_file {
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
    let output_dir = app_data.join("Torrent Downloads").join(format!("torrent-{}", uuid::Uuid::new_v4().simple()));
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

    // Keep magnet metadata discovery outside the UI command. librqbit resolves a
    // magnet by waiting for a peer to provide metadata before it returns a handle.
    // That wait may otherwise leave the Add button in "Adding…" indefinitely.
    let pending_id = format!("pending-{}", uuid::Uuid::new_v4().simple());
    let pending_view = TorrentView {
        id: pending_id.clone(),
        name: pending_name,
        status: "Fetching metadata".to_string(),
        progress: 0.0,
        downloaded_bytes: 0,
        total_bytes: 0,
        uploaded_bytes: 0,
        download_speed: "0 B/s".into(),
        upload_speed: "0 B/s".into(),
        output_folder: output_dir.display().to_string(),
        error: None,
        pending_add: true,
        public_export_required: false,
        public_exported: false,
        public_export_folder: None,
        public_export_is_public: false,
        public_export_error: None,
    };
    manager.pending_adds.lock()
        .map_err(|_| "Torrent queue is unavailable.".to_string())?
        .insert(pending_id.clone(), pending_view);

    let pending_adds = manager.pending_adds.clone();
    #[cfg(target_os = "android")]
    let export_in_flight = manager.export_in_flight.clone();
    #[cfg(target_os = "android")]
    let export_errors = manager.export_errors.clone();
    let pending_id_for_task = pending_id.clone();

    tauri::async_runtime::spawn(async move {
        const METADATA_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
        let add_result = tokio::time::timeout(
            METADATA_TIMEOUT,
            session.add_torrent(add, Some(options)),
        ).await;

        match add_result {
            Ok(Ok(response)) => {
                if let Some(handle) = response.into_handle() {
                    if let Ok(mut pending) = pending_adds.lock() {
                        pending.remove(&pending_id_for_task);
                    }

                    if keep_seeding == Some(false) {
                        let session_for_wait = session.clone();
                        let handle_for_wait = handle.clone();
                        #[cfg(target_os = "android")]
                        let export_context = (
                            app.clone(),
                            export_in_flight.clone(),
                            export_errors.clone(),
                        );
                        tauri::async_runtime::spawn(async move {
                            if handle_for_wait.wait_until_completed().await.is_ok() {
                                #[cfg(target_os = "android")]
                                schedule_torrent_export(
                                    export_context.0,
                                    handle_for_wait.clone().id(),
                                    handle_for_wait.clone(),
                                    export_context.1,
                                    export_context.2,
                                );
                                let _ = session_for_wait.pause(&handle_for_wait).await;
                            }
                        });
                    }
                } else if let Ok(mut pending) = pending_adds.lock() {
                    if let Some(item) = pending.get_mut(&pending_id_for_task) {
                        item.status = "Failed".to_string();
                        item.error = Some("Torrent metadata was received, but the engine did not create a download handle.".to_string());
                    }
                }
            }
            Ok(Err(error)) => {
                if let Ok(mut pending) = pending_adds.lock() {
                    if let Some(item) = pending.get_mut(&pending_id_for_task) {
                        item.status = "Failed".to_string();
                        item.error = Some(format!("Could not add torrent: {error}"));
                    }
                }
            }
            Err(_) => {
                if let Ok(mut pending) = pending_adds.lock() {
                    if let Some(item) = pending.get_mut(&pending_id_for_task) {
                        item.status = "Failed".to_string();
                        item.error = Some(
                            "No peer supplied torrent metadata within 90 seconds. The torrent may have no active peers, or your network/router may block BitTorrent tracker or peer traffic. Try another source or network.".to_string()
                        );
                    }
                }
            }
        }
    });

    Ok(pending_id)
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
                TorrentStatsState::Live
                    if stats.live.as_ref()
                        .map(|live| live.download_speed.as_bytes() == 0)
                        .unwrap_or(true) => "Finding peers",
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
                pending_add: false,
                #[cfg(target_os = "android")]
                public_export_required: true,
                #[cfg(not(target_os = "android"))]
                public_export_required: false,
                public_exported: read_export_receipt(handle.output_folder()).is_some(),
                public_export_folder: read_export_receipt(handle.output_folder()).map(|receipt| receipt.folder_path),
                public_export_is_public: read_export_receipt(handle.output_folder()).map(|receipt| receipt.is_public).unwrap_or(false),
                public_export_error: read_export_error(handle.output_folder()),
            }
        }).collect::<Vec<_>>()
    });
    if let Ok(pending) = manager.pending_adds.lock() {
        items.extend(pending.values().cloned());
    }
    items.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(items)
}

#[tauri::command]
pub async fn dismiss_pending_torrent(
    manager: State<'_, TorrentManager>,
    id: String,
) -> Result<(), String> {
    let mut pending = manager.pending_adds.lock()
        .map_err(|_| "Torrent queue is unavailable.".to_string())?;
    let can_dismiss = pending.get(&id)
        .map(|item| item.pending_add && item.status == "Failed")
        .unwrap_or(false);
    if can_dismiss {
        pending.remove(&id);
        Ok(())
    } else if pending.contains_key(&id) {
        Err("Wait for metadata lookup to finish before dismissing this item.".into())
    } else {
        Err("Pending torrent item was not found.".into())
    }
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
pub async fn retry_torrent_export(
    app: AppHandle,
    manager: State<'_, TorrentManager>,
    id: String,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let torrent_id = id.parse::<usize>()
            .map_err(|_| "Invalid torrent identifier.".to_string())?;
        let session = manager.session(&app).await?;
        let handle = find_torrent(&session, torrent_id)?;
        if !torrent_data_is_complete(&handle) {
            return Err("Torrent export becomes available after the download finishes.".into());
        }
        let folder = handle.output_folder().to_path_buf();
        if read_export_receipt(&folder).is_some() {
            return Ok(());
        }
        let _ = std::fs::remove_file(export_error_path(&folder));
        if let Ok(mut errors) = manager.export_errors.lock() {
            errors.remove(&torrent_id);
        }
        schedule_torrent_export(
            app,
            torrent_id,
            handle,
            manager.export_in_flight.clone(),
            manager.export_errors.clone(),
        );
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, manager, id);
        Err("Public Downloads export is only used by Android builds.".into())
    }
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
#[cfg(test)]
mod tests {
    use super::default_public_trackers;

    #[test]
    fn public_tracker_fallback_contains_current_discovery_endpoints() {
        let trackers = default_public_trackers();
        assert!(trackers.len() >= 15);
        assert!(trackers.contains(
            &url::Url::parse("udp://open.demonii.com:1337/announce").unwrap()
        ));
        assert!(trackers.contains(
            &url::Url::parse("udp://tracker.opentrackr.org:1337/announce").unwrap()
        ));
    }
}
