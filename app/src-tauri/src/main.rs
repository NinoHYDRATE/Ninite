//! Ninite — Tauri 2 shell (spec §4/§9).
//!
//! The webview cannot spawn processes (spec §10): every action goes
//! through the commands below into `media-downloader-core`, and engine
//! progress comes back as `job-event` Tauri events.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use media_downloader_core::cookies::CookieStore;
use media_downloader_core::db::{Db, JobRecord};
use media_downloader_core::engine::{engine_for, AudioFormat, Event, JobAuth, Request};
use media_downloader_core::error::{DlError, ErrorKind};
use media_downloader_core::installer::{self, EngineKind};
use media_downloader_core::paths::{data_dir, db_path, default_platform_dir};
use media_downloader_core::queue::{Queue, QueueEvent, QueueSettings};
use media_downloader_core::{platform_display_name, route, Platform, Route};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::menu::{Menu, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WindowEvent};
use tokio::sync::mpsc;

#[derive(Clone, Serialize)]
struct CmdError {
    kind: String,
    message: String,
    action: String,
    detail: Option<String>,
}

impl From<DlError> for CmdError {
    fn from(e: DlError) -> Self {
        CmdError {
            kind: e.code().to_string(),
            message: e.message,
            action: e.action,
            detail: e.detail,
        }
    }
}

type CmdResult<T> = Result<T, CmdError>;

fn err(kind: ErrorKind, message: impl Into<String>) -> CmdError {
    DlError::with_message(kind, message).into()
}

#[derive(Clone)]
struct AppState {
    inner: Arc<AppStateInner>,
}

impl std::ops::Deref for AppState {
    type Target = AppStateInner;
    fn deref(&self) -> &AppStateInner {
        &self.inner
    }
}

struct AppStateInner {
    queue: Arc<Queue>,
    db: Arc<Db>,
    bin_dir: PathBuf,
    prev_dir: PathBuf,
    runner_active: AtomicBool,
    /// Set when the user quits from the tray menu: the next CloseRequested
    /// is allowed through instead of hiding to the tray.
    quitting: AtomicBool,
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn toggle_main_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

#[derive(Clone, Serialize)]
struct JobEventPayload {
    job_id: String,
    event: Event,
}

#[derive(Debug, Deserialize)]
struct DownloadItem {
    url: String,
    format: String, // video | mp3 | m4a
    quality: Option<u32>,
    playlist: bool,
    limit: Option<usize>,
    #[serde(default)]
    thumbnail: bool,
    #[serde(default)]
    thumbnail_url: Option<String>,
    #[serde(default)]
    item_indices: Vec<usize>,
    #[serde(default)]
    title: Option<String>,
}

fn setting(db: &Db, key: &str) -> Option<String> {
    db.get_setting(key).ok().flatten()
}

fn output_dir_for(db: &Db, platform: Platform) -> PathBuf {
    match setting(db, "output_root") {
        Some(root) if !root.trim().is_empty() => {
            PathBuf::from(root).join(platform_display_name(platform))
        }
        _ => default_platform_dir(platform),
    }
}

fn split_extra(raw: Option<String>) -> Vec<String> {
    // User's own flags, each its own argv item (spec §10). Whitespace
    // splitting only — quoted values with spaces are not supported here.
    raw.map(|s| s.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Build a request the way the queue will run it: output folder, template,
/// extra args (§10) and auth selection (§7) all come from settings.
fn build_request(db: &Db, item: &DownloadItem) -> Result<(Request, Platform, EngineKind), CmdError> {
    let r = route(&item.url).map_err(CmdError::from)?;
    if !r.supported {
        return Err(err(
            ErrorKind::Unsupported,
            r.note.unwrap_or_else(|| "This link isn't supported.".into()),
        ));
    }
    let mut req = Request::new(item.url.clone(), output_dir_for(db, r.platform));
    req.max_height = item.quality;
    req.playlist = item.playlist;
    req.item_limit = item.limit;
    req.thumbnail_only = item.thumbnail;
    req.thumbnail_url = item.thumbnail_url.clone();
    req.item_indices = item.item_indices.clone();
    req.title = item.title.clone();
    req.audio_only = match item.format.as_str() {
        "video" => None,
        "mp3" => Some(AudioFormat::Mp3),
        "m4a" => Some(AudioFormat::M4a),
        other => return Err(err(ErrorKind::Unsupported, format!("unknown format {other}"))),
    };
    if let Some(tpl) = setting(db, "filename_template") {
        if !tpl.trim().is_empty() {
            req.filename_template = Some(tpl);
        }
    }
    let engine_code = r.primary.map(|e| e.code()).unwrap_or("yt-dlp");
    req.extra_args = split_extra(setting(db, &format!("extra_args_{engine_code}")));

    req.authenticated = CookieStore::default().has(r.platform);
    if setting(db, &format!("auth_{}", r.platform.code())).as_deref() == Some("firefox") {
        req.auth = JobAuth::Firefox;
    }
    let kind = match r.primary {
        Some(media_downloader_core::EngineId::GalleryDl) => EngineKind::GalleryDl,
        _ => EngineKind::YtDlp,
    };
    Ok((req, r.platform, kind))
}

fn apply_queue_settings(queue: &Queue, db: &Db) {
    let mut s = QueueSettings::default();
    if let Some(v) = setting(db, "concurrency_global") {
        if let Ok(n) = v.trim().parse() {
            s.concurrency_global = n;
        }
    }
    if let Some(v) = setting(db, "concurrency_per_platform") {
        if let Ok(n) = v.trim().parse() {
            s.concurrency_per_platform = n;
        }
    }
    queue.set_settings(s);
}

fn start_background_run(app: tauri::AppHandle, state: Arc<AppStateInner>) {
    if state.runner_active.swap(true, Ordering::SeqCst) {
        return; // a run_all loop is alive and picks up newly queued jobs
    }
    tauri::async_runtime::spawn(async move {
        let (tx, mut rx) = mpsc::channel::<QueueEvent>(256);
        let app2 = app.clone();
        let fwd = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let _ = app2.emit(
                    "job-event",
                    JobEventPayload { job_id: ev.job_id, event: ev.event },
                );
            }
        });
        let _ = state.queue.run_all(tx).await;
        let _ = fwd.await;
        state.runner_active.store(false, Ordering::SeqCst);
        let _ = app.emit("queue-changed", ());
    });
}

// ----- Commands --------------------------------------------------------------

#[tauri::command]
fn route_url(url: String) -> CmdResult<Route> {
    route(&url).map_err(CmdError::from)
}

#[derive(Serialize)]
struct ProbeOut {
    platform: String,
    engine: String,
    info: media_downloader_core::MediaInfo,
}

#[tauri::command]
async fn probe_url(state: tauri::State<'_, AppState>, url: String) -> CmdResult<ProbeOut> {
    let r = route(&url).map_err(CmdError::from)?;
    if !r.supported {
        return Err(err(
            ErrorKind::Unsupported,
            r.note.unwrap_or_else(|| "This link isn't supported.".into()),
        ));
    }
    let item = DownloadItem {
        url: url.clone(),
        format: "video".into(),
        quality: None,
        playlist: false,
        limit: None,
        thumbnail: false,
        thumbnail_url: None,
        item_indices: Vec::new(),
        title: None,
    };
    let (req, platform, _) = build_request(&state.db, &item)?;
    // Same auth story as downloads (§7): temp cookies file for the probe.
    let store = CookieStore::default();
    let mut req = req;
    let mut temp: Option<PathBuf> = None;
    if matches!(req.auth, JobAuth::None) && store.has(platform) {
        temp = store.materialize_temp(platform).map_err(CmdError::from)?;
        if let Some(t) = &temp {
            req.auth = JobAuth::CookiesTemp(t.clone());
        }
    }
    let engine = engine_for(r.primary.unwrap(), &state.bin_dir);
    let info = engine.probe(&req).await;
    if let Some(t) = temp {
        let _ = std::fs::remove_file(t);
    }
    Ok(ProbeOut {
        platform: r.platform.code().to_string(),
        engine: r.primary.unwrap().code().to_string(),
        info: info.map_err(CmdError::from)?,
    })
}

#[tauri::command]
fn enqueue_and_run(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    items: Vec<DownloadItem>,
) -> CmdResult<Vec<String>> {
    let mut ids = Vec::new();
    for item in &items {
        let (req, _, _) = build_request(&state.db, item)?;
        let id = state.queue.enqueue(&req).map_err(CmdError::from)?;
        ids.push(id);
    }
    start_background_run(app, state.inner.clone());
    Ok(ids)
}

#[tauri::command]
fn queue_list(state: tauri::State<'_, AppState>) -> CmdResult<Vec<JobRecord>> {
    // The Queue tab is only what's being worked on; finished jobs live
    // in History (which uses the `history` command below).
    Ok(state
        .db
        .list_jobs()
        .map_err(CmdError::from)?
        .into_iter()
        .filter(|j| !j.state.is_terminal())
        .collect())
}

// ----- Thumbnail cache -----------------------------------------------------
// Low-resolution posters (160px wide JPEGs) generated once per job with
// FFmpeg into %LOCALAPPDATA%\Ninite\thumbs\<job_id>.jpg, so Queue and
// History rows can show a thumbnail without loading full-size media.

fn thumbs_dir() -> PathBuf {
    data_dir().join("thumbs")
}

fn thumb_cache_bytes() -> u64 {
    let dir = thumbs_dir();
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    total += m.len();
                }
            }
        }
    }
    total
}

async fn ensure_thumbnail(state: &AppState, job_id: &str) -> Option<PathBuf> {
    let dir = thumbs_dir();
    let cached = dir.join(format!("{job_id}.jpg"));
    if cached.exists() {
        return Some(cached);
    }
    let job = state.db.get_job(job_id).ok().flatten()?;
    let src = job.files.first()?.path.clone();
    let src_path = PathBuf::from(&src);
    if !src_path.exists() {
        return None;
    }
    let ffmpeg = state
        .bin_dir
        .join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
    if !ffmpeg.exists() {
        return None;
    }
    std::fs::create_dir_all(&dir).ok()?;
    let tmp = dir.join(format!("{job_id}.tmp.jpg"));
    let ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let is_video = matches!(ext.as_str(), "mp4" | "mkv" | "webm" | "mov");
    let attempts: Vec<Vec<String>> = if is_video {
        vec![
            vec![
                "-y".into(), "-ss".into(), "1".into(),
                "-i".into(), src.clone(),
                "-frames:v".into(), "1".into(),
                "-vf".into(), "scale=160:-1".into(),
                "-q:v".into(), "5".into(),
                tmp.to_string_lossy().into_owned(),
            ],
            vec![
                "-y".into(),
                "-i".into(), src.clone(),
                "-frames:v".into(), "1".into(),
                "-vf".into(), "scale=160:-1".into(),
                "-q:v".into(), "5".into(),
                tmp.to_string_lossy().into_owned(),
            ],
        ]
    } else {
        vec![vec![
            "-y".into(),
            "-i".into(), src.clone(),
            "-frames:v".into(), "1".into(),
            "-vf".into(), "scale=160:-1".into(),
            "-q:v".into(), "5".into(),
            tmp.to_string_lossy().into_owned(),
        ]]
    };
    for args in attempts {
        if let Ok(out) =
            media_downloader_core::proc::capture(&ffmpeg, &args).await
        {
            if out.exit_code == Some(0) && tmp.exists() {
                std::fs::rename(&tmp, &cached).ok()?;
                return Some(cached);
            }
        }
        let _ = std::fs::remove_file(&tmp);
    }
    None
}

#[tauri::command]
async fn job_thumbnail(
    state: tauri::State<'_, AppState>,
    job_id: String,
) -> CmdResult<Option<String>> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let Some(path) = ensure_thumbnail(&state, &job_id).await else {
        return Ok(None);
    };
    let bytes = std::fs::read(&path).map_err(|e| CmdError::from(DlError::from(e)))?;
    Ok(Some(format!(
        "data:image/jpeg;base64,{}",
        STANDARD.encode(bytes)
    )))
}

#[tauri::command]
fn thumbnail_cache_size() -> CmdResult<u64> {
    Ok(thumb_cache_bytes())
}

#[tauri::command]
fn clear_thumbnail_cache() -> CmdResult<()> {
    let dir = thumbs_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| CmdError::from(DlError::from(e)))?;
    }
    std::fs::create_dir_all(&dir).map_err(|e| CmdError::from(DlError::from(e)))?;
    Ok(())
}

#[tauri::command]
async fn cancel_job(state: tauri::State<'_, AppState>, job_id: String) -> CmdResult<()> {
    state.queue.cancel(&job_id).await.map_err(CmdError::from)
}

#[tauri::command]
fn retry_job(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    job_id: String,
) -> CmdResult<()> {
    state.queue.retry(&job_id).map_err(CmdError::from)?;
    start_background_run(app, state.inner.clone());
    Ok(())
}

#[tauri::command]
fn redownload(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    job_id: String,
) -> CmdResult<String> {
    let job = state
        .db
        .get_job(&job_id)
        .map_err(CmdError::from)?
        .ok_or_else(|| err(ErrorKind::Unknown, "That history entry no longer exists."))?;
    let req: Request = serde_json::from_str(&job.options_json)
        .map_err(|e| err(ErrorKind::Unknown, format!("stored options unreadable: {e}")))?;
    // Re-run with stored options, but refresh auth/output from settings.
    let mut req = req;
    let r = route(&req.url).map_err(CmdError::from)?;
    req.output_dir = output_dir_for(&state.db, r.platform);
    let id = state.queue.enqueue(&req).map_err(CmdError::from)?;
    start_background_run(app, state.inner.clone());
    Ok(id)
}

#[tauri::command]
fn history(
    state: tauri::State<'_, AppState>,
    search: Option<String>,
    platform: Option<String>,
) -> CmdResult<Vec<JobRecord>> {
    state
        .db
        .history(search.as_deref(), platform.as_deref())
        .map_err(CmdError::from)
}

fn open_with_explorer(arg: String) -> CmdResult<()> {
    std::process::Command::new("explorer.exe")
        .arg(arg)
        .spawn()
        .map_err(|e| CmdError::from(DlError::from(e)))?;
    Ok(())
}

#[tauri::command]
fn open_file(state: tauri::State<'_, AppState>, path: String) -> CmdResult<()> {
    // Only recorded downloads may be opened (§10).
    if !state.db.path_is_recorded(Path::new(&path)) {
        return Err(err(ErrorKind::Unknown, "That file isn't in your download history."));
    }
    open_with_explorer(format!("/select,{path}"))
}

#[tauri::command]
fn open_folder(state: tauri::State<'_, AppState>, path: String) -> CmdResult<()> {
    if !state.db.path_is_recorded(Path::new(&path)) {
        return Err(err(ErrorKind::Unknown, "That file isn't in your download history."));
    }
    let dir = Path::new(&path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    open_with_explorer(dir)
}

const SETTING_KEYS: &[&str] = &[
    "output_root",
    "filename_template",
    "concurrency_global",
    "concurrency_per_platform",
    "extra_args_yt-dlp",
    "extra_args_gallery-dl",
];

fn setting_key_allowed(key: &str) -> bool {
    if SETTING_KEYS.contains(&key) {
        return true;
    }
    if let Some(p) = key.strip_prefix("auth_") {
        return Platform::from_code(p).is_some();
    }
    false
}

#[tauri::command]
fn get_settings(state: tauri::State<'_, AppState>) -> CmdResult<BTreeMap<String, String>> {
    Ok(state
        .db
        .all_settings()
        .map_err(CmdError::from)?
        .into_iter()
        .collect())
}

#[tauri::command]
fn set_setting(
    state: tauri::State<'_, AppState>,
    key: String,
    value: String,
) -> CmdResult<()> {
    if !setting_key_allowed(&key) {
        return Err(err(ErrorKind::Unsupported, format!("unknown setting {key}")));
    }
    state.db.set_setting(&key, &value).map_err(CmdError::from)?;
    apply_queue_settings(&state.queue, &state.db);
    Ok(())
}

#[derive(Serialize)]
struct EngineVersionsOut {
    versions: BTreeMap<String, Option<String>>,
    manifest: BTreeMap<String, installer::InstalledEngine>,
}

#[tauri::command]
async fn engine_versions(state: tauri::State<'_, AppState>) -> CmdResult<EngineVersionsOut> {
    let versions = installer::installed_versions(&state.bin_dir).await;
    let manifest = installer::Manifest::load(&state.bin_dir).engines;
    Ok(EngineVersionsOut { versions, manifest })
}

#[tauri::command]
async fn install_engines(state: tauri::State<'_, AppState>) -> CmdResult<Vec<String>> {
    let done = installer::install_missing(&state.bin_dir, &state.prev_dir)
        .await
        .map_err(CmdError::from)?;
    Ok(done.iter().map(|k| k.code().to_string()).collect())
}

#[tauri::command]
async fn check_updates(state: tauri::State<'_, AppState>) -> CmdResult<Vec<(String, Option<String>)>> {
    let mut out = Vec::new();
    for kind in EngineKind::all() {
        let tag = installer::update_available(&state.bin_dir, kind)
            .await
            .map_err(CmdError::from)?;
        out.push((kind.code().to_string(), tag));
    }
    Ok(out)
}

#[tauri::command]
async fn update_engines(state: tauri::State<'_, AppState>) -> CmdResult<Vec<String>> {
    let mut updated = Vec::new();
    for kind in EngineKind::all() {
        if installer::update_engine(&state.bin_dir, &state.prev_dir, kind)
            .await
            .map_err(CmdError::from)?
        {
            updated.push(kind.code().to_string());
        }
    }
    Ok(updated)
}

#[tauri::command]
fn rollback_engine(state: tauri::State<'_, AppState>, kind: String) -> CmdResult<()> {
    let kind = EngineKind::from_code(&kind)
        .ok_or_else(|| err(ErrorKind::Unsupported, format!("unknown engine {kind}")))?;
    installer::rollback(&state.bin_dir, &state.prev_dir, kind).map_err(CmdError::from)
}

fn platform_from(code: &str) -> CmdResult<Platform> {
    Platform::from_code(code)
        .ok_or_else(|| err(ErrorKind::Unsupported, format!("unknown platform {code}")))
}

#[tauri::command]
fn import_cookies(
    state: tauri::State<'_, AppState>,
    platform: String,
    path: String,
) -> CmdResult<()> {
    let p = platform_from(&platform)?;
    CookieStore::default()
        .store(p, Path::new(&path))
        .map_err(CmdError::from)?;
    state
        .db
        .set_setting(&format!("auth_{}", p.code()), "file")
        .map_err(CmdError::from)
}

#[tauri::command]
fn clear_cookies(_state: tauri::State<'_, AppState>, platform: String) -> CmdResult<()> {
    let p = platform_from(&platform)?;
    CookieStore::default().clear(p).map_err(CmdError::from)
}

#[tauri::command]
fn has_cookies(platform: String) -> CmdResult<bool> {
    Ok(CookieStore::default().has(platform_from(&platform)?))
}

fn main() {
    // Startup hygiene (§7): remove decrypted-cookie temp leftovers.
    CookieStore::cleanup_temp_leftovers_at_startup();

    let bin = installer::bin_dir();
    let prev = installer::prev_dir();
    let db = Arc::new(Db::open(&db_path()).expect("open database"));
    let queue = Queue::new(db.clone(), bin.clone(), prev.clone());
    apply_queue_settings(&queue, &db);
    let state = AppState {
        inner: Arc::new(AppStateInner {
            queue: Arc::new(queue),
            db,
            bin_dir: bin,
            prev_dir: prev,
            runner_active: AtomicBool::new(false),
            quitting: AtomicBool::new(false),
        }),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .manage(state)
        .on_window_event(|window, event| {
            // Close button hides to the tray instead of quitting; the
            // tray menu's Quit sets `quitting` and exits for real.
            if let WindowEvent::CloseRequested { api, .. } = event {
                let quitting = window
                    .app_handle()
                    .try_state::<AppState>()
                    .map(|s| s.inner.quitting.load(Ordering::SeqCst))
                    .unwrap_or(false);
                if !quitting {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .setup(move |app| {
            // System tray: click toggles the window, menu opens/quits.
            let show_item = MenuItemBuilder::with_id("show", "Open Ninite").build(app)?;
            let quit_item = MenuItemBuilder::with_id("quit", "Quit Ninite").build(app)?;
            let menu = Menu::with_items(app, &[&show_item, &quit_item])?;
            let _tray = TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().unwrap().clone())
                .menu(&menu)
                .tooltip("Ninite")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    "quit" => {
                        if let Some(st) = app.try_state::<AppState>() {
                            st.inner.quitting.store(true, Ordering::SeqCst);
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    // Click fires on BOTH press and release: toggle only
                    // on release, otherwise one click shows then hides.
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_main_window(tray.app_handle());
                    }
                })
                .build(app)?;
            // First run: install missing engines in the background (§6/M1).
            let st = app.state::<AppState>().inner.clone();
            let app2 = app.app_handle().clone();
            tauri::async_runtime::spawn(async move {
                if installer::missing_engines(&st.bin_dir).is_empty() {
                    return;
                }
                let _ = installer::install_missing(&st.bin_dir, &st.prev_dir).await;
                let _ = app2.emit("queue-changed", ());
            });
            let _ = data_dir();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            route_url,
            probe_url,
            enqueue_and_run,
            queue_list,
            job_thumbnail,
            thumbnail_cache_size,
            clear_thumbnail_cache,
            cancel_job,
            retry_job,
            redownload,
            history,
            open_file,
            open_folder,
            get_settings,
            set_setting,
            engine_versions,
            install_engines,
            check_updates,
            update_engines,
            rollback_engine,
            import_cookies,
            clear_cookies,
            has_cookies,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ninite");
}
