//! Queue (spec §8): persisted jobs, states
//! `queued → probing → ready → running → done|failed|cancelled`,
//! default concurrency 3 overall / 1 per platform (both configurable, no
//! upper cap), transient-network retries (3×, exponential backoff),
//! fallback engine only after `Unsupported`/`NoMedia` (§4), one
//! update-and-retry on `EngineOutdated` (§6), and authenticated-Instagram
//! pacing (§7). Cancel kills the whole engine process tree via the
//! adapters' Job Object (§5).

use crate::cookies::CookieStore;
use crate::db::{new_job_id, Db, JobRecord, JobState};
use crate::engine::{engine_for, Engine, EngineId, Event, JobAuth, Request};
use crate::error::{DlError, ErrorKind};
use crate::installer;
use crate::routing::{route, Platform};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct QueueSettings {
    pub concurrency_global: usize,
    pub concurrency_per_platform: usize,
    /// Pause between authenticated Instagram jobs (spec §7).
    pub instagram_delay: Duration,
    /// Update an outdated engine and retry once (spec §6).
    pub update_on_outdated: bool,
    /// Base for exponential retry backoff; doubled per attempt.
    pub backoff_base: Duration,
}

impl Default for QueueSettings {
    fn default() -> Self {
        QueueSettings {
            concurrency_global: 3,
            concurrency_per_platform: 1,
            instagram_delay: Duration::from_secs(2),
            update_on_outdated: true,
            backoff_base: Duration::from_secs(1),
        }
    }
}

/// Events sent to the UI/CLI: engine event tagged with its job.
#[derive(Debug, Clone)]
pub struct QueueEvent {
    pub job_id: String,
    pub event: Event,
}

type EngineFactory = Arc<dyn Fn(EngineId) -> Arc<dyn Engine> + Send + Sync>;

pub struct Queue {
    db: Arc<Db>,
    bin_dir: PathBuf,
    prev_dir: PathBuf,
    settings: Arc<std::sync::RwLock<QueueSettings>>,
    factory: EngineFactory,
    cookies: CookieStore,
    /// platform → auth method override from settings (`file`/`firefox`).
    active: Arc<Mutex<HashMap<String, CancellationToken>>>,
    last_instagram_finish: Arc<Mutex<Option<tokio::time::Instant>>>,
}

impl Queue {
    pub fn new(db: Arc<Db>, bin_dir: PathBuf, prev_dir: PathBuf) -> Self {
        // Restart recovery (§8): interrupted jobs come back as queued.
        let _ = db.reset_interrupted_to_queued();
        let factory: EngineFactory = {
            let bin = bin_dir.clone();
            Arc::new(move |id| engine_for(id, &bin))
        };
        Queue {
            db,
            bin_dir,
            prev_dir,
            settings: Arc::new(std::sync::RwLock::new(QueueSettings::default())),
            factory,
            cookies: CookieStore::default(),
            active: Arc::new(Mutex::new(HashMap::new())),
            last_instagram_finish: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_factory(
        db: Arc<Db>,
        bin_dir: PathBuf,
        prev_dir: PathBuf,
        factory: EngineFactory,
    ) -> Self {
        let _ = db.reset_interrupted_to_queued();
        Queue {
            db,
            bin_dir,
            prev_dir,
            settings: Arc::new(std::sync::RwLock::new(QueueSettings::default())),
            factory,
            cookies: CookieStore::default(),
            active: Arc::new(Mutex::new(HashMap::new())),
            last_instagram_finish: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_settings(&self, settings: QueueSettings) {
        if let Ok(mut g) = self.settings.write() {
            *g = settings;
        }
    }

    pub fn settings(&self) -> QueueSettings {
        self.settings.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    /// Persist a new job in `queued` state; returns its id.
    pub fn enqueue(&self, req: &Request) -> Result<String, DlError> {
        let r = route(&req.url)?;
        if !r.supported {
            return Err(DlError::with_message(
                ErrorKind::Unsupported,
                r.note.unwrap_or_else(|| "This link isn't supported.".into()),
            ));
        }
        let id = new_job_id();
        let job = JobRecord {
            id: id.clone(),
            url: req.url.clone(),
            title: req.title.clone(),
            platform: r.platform.code().to_string(),
            engine: r
                .primary
                .map(|e| e.code().to_string())
                .unwrap_or_default(),
            options_json: serde_json::to_string(req)
                .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?,
            state: JobState::Queued,
            error_code: None,
            error_detail: None,
            created_at: crate::db::now_iso(),
            finished_at: None,
            files: vec![],
        };
        self.db.insert_job(&job)?;
        Ok(id)
    }

    /// Cancel a queued job outright, or signal a running one (§5/§8).
    pub async fn cancel(&self, job_id: &str) -> Result<(), DlError> {
        let token = {
            let active = self.active.lock().await;
            active.get(job_id).cloned()
        };
        if let Some(t) = token {
            t.cancel();
            return Ok(());
        }
        if let Some(job) = self.db.get_job(job_id)? {
            if !job.state.is_terminal() {
                self.db
                    .update_job(job_id, JobState::Cancelled, None, None, true)?;
            }
        }
        Ok(())
    }

    /// Reset a failed/cancelled/done job to queued for another run (§9 retry).
    pub fn retry(&self, job_id: &str) -> Result<(), DlError> {
        self.db
            .update_job(job_id, JobState::Queued, None, None, false)?;
        // update_job writes finished_at=None when finished=false; clear any
        // stale finished marker explicitly via state row above is enough.
        Ok(())
    }

    /// Auth for a job: settings decide per platform (§7). Stored cookies
    /// file wins when the user imported one; `auth_<platform>=firefox`
    /// setting selects Firefox (unless a cookies file was imported and
    /// the setting says `file`).
    fn resolve_auth(&self, platform: Platform, req: &Request) -> Result<(JobAuth, Option<PathBuf>), DlError> {
        if matches!(req.auth, JobAuth::Firefox) {
            return Ok((JobAuth::Firefox, None));
        }
        if let JobAuth::CookiesTemp(_) = req.auth {
            return Ok((req.auth.clone(), None));
        }
        let setting = self
            .db
            .get_setting(&format!("auth_{}", platform.code()))
            .unwrap_or(None);
        if setting.as_deref() == Some("firefox") && !self.cookies.has(platform) {
            return Ok((JobAuth::Firefox, None));
        }
        if req.authenticated || self.cookies.has(platform) {
            if let Some(tmp) = self.cookies.materialize_temp(platform)? {
                let auth = JobAuth::CookiesTemp(tmp.clone());
                return Ok((auth, Some(tmp)));
            }
        }
        Ok((JobAuth::None, None))
    }

    async fn maybe_instagram_delay(&self, platform: Platform, authenticated: bool) {
        if platform != Platform::Instagram || !authenticated {
            return;
        }
        let last = *self.last_instagram_finish.lock().await;
        if let Some(t) = last {
            let elapsed = t.elapsed();
            let delay = self.settings().instagram_delay;
            if elapsed < delay {
                tokio::time::sleep(delay - elapsed).await;
            }
        }
    }

    /// Run one job end-to-end (probe → ready → download with retries).
    /// Used by the CLI directly; `run_all` adds concurrency control.
    pub async fn run_job(
        &self,
        job_id: &str,
        events: mpsc::Sender<QueueEvent>,
    ) -> Result<JobState, DlError> {
        let job = self
            .db
            .get_job(job_id)?
            .ok_or_else(|| DlError::new(ErrorKind::Unknown).with_detail("job not found"))?;
        let mut req: Request = serde_json::from_str(&job.options_json)
            .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?;
        let r = route(&req.url)?;
        let platform = r.platform;

        let cancel = CancellationToken::new();
        {
            let mut active = self.active.lock().await;
            active.insert(job_id.to_string(), cancel.clone());
        }
        let result = self.run_job_inner(job_id, &mut req, &r, platform, &events, cancel.clone()).await;
        {
            let mut active = self.active.lock().await;
            active.remove(job_id);
        }
        let state = match &result {
            Ok(()) => JobState::Done,
            Err(e) if cancel.is_cancelled() || e.is_cancelled() => JobState::Cancelled,
            Err(_) => JobState::Failed,
        };
        match &result {
            Ok(()) => {
                let _ = self.db.update_job(job_id, JobState::Done, None, None, true);
            }
            Err(e) => {
                let _ = self.db.update_job(
                    job_id,
                    state,
                    Some(e.code()),
                    e.detail.as_deref(),
                    true,
                );
            }
        }
        if platform == Platform::Instagram && req.authenticated {
            *self.last_instagram_finish.lock().await = Some(tokio::time::Instant::now());
        }
        // The terminal state (incl. the error code) is persisted above;
        // Ok(state) is the normal return — Err is only for failures
        // before the job could run at all (DB/parse errors via `?`).
        let _ = result;
        Ok(state)
    }

    async fn run_job_inner(
        &self,
        job_id: &str,
        req: &mut Request,
        r: &crate::routing::Route,
        platform: Platform,
        events: &mpsc::Sender<QueueEvent>,
        cancel: CancellationToken,
    ) -> Result<(), DlError> {
        // Auth temp file lives only for this job (§7).
        let (auth, temp_path) = self.resolve_auth(platform, req)?;
        req.auth = auth;

        let outcome = async {
            // ---- probe (with one fallback on Unsupported/NoMedia, §4) ----
            self.db.update_job(job_id, JobState::Probing, None, None, false)?;
            let mut engine_id = r.primary.unwrap_or(EngineId::YtDlp);
            let probe = (self.factory)(engine_id).probe(req).await;
            let info = match probe {
                Ok(info) => info,
                Err(e) if can_fallback(&e) => {
                    if let Some(fb) = r.fallback {
                        engine_id = fb;
                        let _ = self.db.set_engine(job_id, fb.code());
                        (self.factory)(fb).probe(req).await?
                    } else {
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            };
            if let Some(t) = &info.title {
                let _ = self.db.set_title(job_id, t);
            }
            let _ = events
                .send(QueueEvent {
                    job_id: job_id.into(),
                    event: Event::Log(format!(
                        "Found: {}{}",
                        info.title.clone().unwrap_or_else(|| req.url.clone()),
                        info.item_count
                            .map(|n| format!(" ({n} item{})", if n == 1 { "" } else { "s" }))
                            .unwrap_or_default()
                    )),
                })
                .await;

            // ---- download -------------------------------------------------
            self.db.update_job(job_id, JobState::Ready, None, None, false)?;
            self.maybe_instagram_delay(platform, had_auth(req)).await;
            self.db.update_job(job_id, JobState::Running, None, None, false)?;

            let mut attempt = 0usize;
            let mut retried_update = false;
            let mut used_fallback = false;
            loop {
                let engine = (self.factory)(engine_id);
                // Per-job event channel → tag with job id → forward.
                let (tx, mut rx) = mpsc::channel::<Event>(64);
                let ev = events.clone();
                let jid = job_id.to_string();
                let fwd = tokio::spawn(async move {
                    while let Some(e) = rx.recv().await {
                        let _ = ev.send(QueueEvent { job_id: jid.clone(), event: e }).await;
                    }
                });
                let res = engine.download(req, tx, cancel.clone()).await;
                let _ = fwd.await;
                match res {
                    Ok(files) => {
                        for f in &files {
                            let _ = self.db.add_file(job_id, f);
                        }
                        return Ok(());
                    }
                    Err(e) => {
                        if cancel.is_cancelled() || e.is_cancelled() {
                            return Err(e);
                        }
                        // One update-and-retry on EngineOutdated (§6).
                        if e.kind == ErrorKind::EngineOutdated
                            && self.settings().update_on_outdated
                            && !retried_update
                        {
                            retried_update = true;
                            let kind = match engine_id {
                                EngineId::YtDlp => installer::EngineKind::YtDlp,
                                EngineId::GalleryDl => installer::EngineKind::GalleryDl,
                            };
                            let _ = installer::update_engine(
                                &self.bin_dir,
                                &self.prev_dir,
                                kind,
                            )
                            .await;
                            continue;
                        }
                        // Fallback only after Unsupported/NoMedia (§4);
                        // never after login/rate-limit errors. For a
                        // thumbnail-only job, gallery-dl may fall back to
                        // yt-dlp, but yt-dlp must never fall back (that
                        // would download the whole media instead).
                        let thumb_blocks_fallback =
                            req.thumbnail_only && engine_id == EngineId::YtDlp;
                        if can_fallback(&e) && !used_fallback && !thumb_blocks_fallback {
                            if let Some(fb) = r.fallback.filter(|f| *f != engine_id) {
                                used_fallback = true;
                                engine_id = fb;
                                let _ = self.db.set_engine(job_id, fb.code());
                                continue;
                            }
                        }
                        // Transient network retry with backoff (§8).
                        if e.kind == ErrorKind::Network && attempt < 3 {
                            attempt += 1;
                            let wait = self.settings().backoff_base * (1u32 << (attempt - 1));
                            tokio::select! {
                                _ = cancel.cancelled() => return Err(DlError::cancelled()),
                                _ = tokio::time::sleep(wait) => {}
                            }
                            continue;
                        }
                        return Err(e);
                    }
                }
            }
        }
        .await;

        if let Some(tmp) = &temp_path {
            let _ = std::fs::remove_file(tmp);
        }
        outcome
    }

    /// Run every queued job with the configured concurrency (§8).
    /// Returns when the queue is drained (or all remaining jobs are
    /// blocked by per-platform limits and in flight).
    pub async fn run_all(&self, events: mpsc::Sender<QueueEvent>) -> Result<(), DlError> {
        let s = self.settings();
        let global = s.concurrency_global.max(1);
        let per_platform = s.concurrency_per_platform.max(1);
        let mut running: HashMap<String, usize> = HashMap::new(); // platform -> count
        let mut in_flight: std::collections::HashSet<String> = std::collections::HashSet::new();
        let (done_tx, mut done_rx) = mpsc::channel::<String>(64);

        loop {
            // Fill free slots with eligible queued jobs.
            let queued = self.db.queued_ids()?;
            let mut spawned_any = false;
            for job_id in &queued {
                if in_flight.contains(job_id) || running.values().sum::<usize>() >= global {
                    continue;
                }
                let Some(job) = self.db.get_job(job_id)? else { continue };
                let platform = job.platform.clone();
                let count = running.get(&platform).copied().unwrap_or(0);
                if count >= per_platform {
                    continue;
                }
                *running.entry(platform).or_default() += 1;
                in_flight.insert(job_id.clone());
                spawned_any = true;
                let ev = events.clone();
                let done = done_tx.clone();
                // Rebuild a Queue handle sharing the same state.
                let q = self.share();
                let jid = job_id.clone();
                tokio::spawn(async move {
                    let _ = q.run_job(&jid, ev).await;
                    let _ = done.send(jid).await;
                });
            }
            if in_flight.is_empty() {
                if queued.is_empty() || !spawned_any {
                    break;
                }
                break;
            }
            // Wait for at least one job to finish, then refill slots.
            match done_rx.recv().await {
                Some(finished_id) => {
                    in_flight.remove(&finished_id);
                    if let Some(job) = self.db.get_job(&finished_id)? {
                        if let Some(c) = running.get_mut(&job.platform) {
                            *c = c.saturating_sub(1);
                        }
                    }
                }
                None => break,
            }
        }
        Ok(())
    }

    /// A second handle to the same queue state (for spawned workers).
    fn share(&self) -> Arc<Queue> {
        // Queue is constructed once and shared via Arc by callers; this
        // helper exists for the spawn site in run_all where `self` may be
        // a bare reference. We rebuild a lightweight view sharing the Db,
        // tokens and factory.
        Arc::new(Queue {
            db: self.db.clone(),
            bin_dir: self.bin_dir.clone(),
            prev_dir: self.prev_dir.clone(),
            settings: self.settings.clone(),
            factory: self.factory.clone(),
            cookies: CookieStore::new(self.cookies.dir.clone()),
            active: self.active.clone(),
            last_instagram_finish: self.last_instagram_finish.clone(),
        })
    }
}

pub fn can_fallback(e: &DlError) -> bool {
    matches!(e.kind, ErrorKind::Unsupported | ErrorKind::NoMedia)
}

fn had_auth(req: &Request) -> bool {
    req.authenticated || !matches!(req.auth, JobAuth::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Event as EngineEvent, MediaInfo};
    use std::path::Path;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Scriptable fake engine: fails with `fail_kind` the first
    /// `fail_times` downloads, then succeeds creating one file.
    struct FakeEngine {
        id: EngineId,
        calls: Arc<AtomicUsize>,
        fail_times: usize,
        fail_kind: ErrorKind,
        out_dir: PathBuf,
        wait_for_cancel: bool,
    }

    #[async_trait]
    impl Engine for FakeEngine {
        fn id(&self) -> EngineId {
            self.id
        }
        async fn probe(&self, _req: &Request) -> Result<MediaInfo, DlError> {
            Ok(MediaInfo {
                title: Some("Fake".into()),
                item_count: Some(1),
                ..Default::default()
            })
        }
        async fn download(
            &self,
            req: &Request,
            events: mpsc::Sender<EngineEvent>,
            cancel: CancellationToken,
        ) -> Result<Vec<PathBuf>, DlError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.wait_for_cancel {
                cancel.cancelled().await;
                return Err(DlError::cancelled());
            }
            if n < self.fail_times {
                return Err(DlError::new(self.fail_kind));
            }
            let dir = if self.out_dir.as_os_str().is_empty() {
                req.output_dir.clone()
            } else {
                self.out_dir.clone()
            };
            tokio::fs::create_dir_all(&dir).await.ok();
            let file = dir.join("fake.mp4");
            tokio::fs::write(&file, b"data").await.ok();
            let _ = events.send(EngineEvent::File(file.clone())).await;
            Ok(vec![file])
        }
    }

    fn test_queue(factory: EngineFactory, dir: &Path) -> (Queue, Arc<Db>) {
        let db = Arc::new(Db::open_in_memory().unwrap());
        let q = Queue::with_factory(
            db.clone(),
            dir.join("bin"),
            dir.join("bin-prev"),
            factory,
        );
        q.set_settings(QueueSettings {
            backoff_base: Duration::from_millis(1),
            instagram_delay: Duration::from_millis(1),
            ..Default::default()
        });
        (q, db)
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "md-queue-{tag}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test]
    async fn network_errors_retry_then_succeed() {
        let dir = tmpdir("retry");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls2 = calls.clone();
        let out = dir.clone();
        let factory: EngineFactory = Arc::new(move |id| {
            Arc::new(FakeEngine {
                id,
                calls: calls2.clone(),
                fail_times: 2,
                fail_kind: ErrorKind::Network,
                out_dir: out.clone(),
                wait_for_cancel: false,
            }) as Arc<dyn Engine>
        });
        let (q, db) = test_queue(factory, &dir);
        let req = Request::new("https://youtu.be/x", dir.join("out"));
        let job_id = q.enqueue(&req).unwrap();
        let (tx, _rx) = mpsc::channel(64);
        let state = q.run_job(&job_id, tx).await.unwrap();
        assert_eq!(state, JobState::Done);
        assert_eq!(calls.load(Ordering::SeqCst), 3); // 2 failures + success
        let job = db.get_job(&job_id).unwrap().unwrap();
        assert_eq!(job.files.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn login_error_does_not_fallback_or_retry() {
        let dir = tmpdir("login");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls2 = calls.clone();
        let factory: EngineFactory = Arc::new(move |id| {
            Arc::new(FakeEngine {
                id,
                calls: calls2.clone(),
                fail_times: 99,
                fail_kind: ErrorKind::LoginRequired,
                out_dir: PathBuf::new(),
                wait_for_cancel: false,
            }) as Arc<dyn Engine>
        });
        let (q, db) = test_queue(factory, &dir);
        // Instagram: primary gallery-dl, fallback yt-dlp — login must NOT fall back.
        let req = Request::new("https://www.instagram.com/p/x/", dir.join("out"));
        let job_id = q.enqueue(&req).unwrap();
        let (tx, _rx) = mpsc::channel(64);
        let state = q.run_job(&job_id, tx).await.unwrap();
        assert_eq!(state, JobState::Failed);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let job = db.get_job(&job_id).unwrap().unwrap();
        assert_eq!(job.error_code.as_deref(), Some("login_required"));
        assert_eq!(job.engine, "gallery-dl");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn unsupported_falls_back_once() {
        let dir = tmpdir("fallback");
        let yt_calls = Arc::new(AtomicUsize::new(0));
        let yt2 = yt_calls.clone();
        let out = dir.clone();
        let factory: EngineFactory = Arc::new(move |id| match id {
            EngineId::GalleryDl => Arc::new(FakeEngine {
                id,
                calls: Arc::new(AtomicUsize::new(0)),
                fail_times: 99,
                fail_kind: ErrorKind::Unsupported,
                out_dir: PathBuf::new(),
                wait_for_cancel: false,
            }) as Arc<dyn Engine>,
            EngineId::YtDlp => Arc::new(FakeEngine {
                id,
                calls: yt2.clone(),
                fail_times: 0,
                fail_kind: ErrorKind::Unknown,
                out_dir: out.clone(),
                wait_for_cancel: false,
            }) as Arc<dyn Engine>,
        });
        let (q, db) = test_queue(factory, &dir);
        let req = Request::new("https://www.instagram.com/reel/x/", dir.join("out"));
        let job_id = q.enqueue(&req).unwrap();
        let (tx, _rx) = mpsc::channel(64);
        let state = q.run_job(&job_id, tx).await.unwrap();
        assert_eq!(state, JobState::Done);
        let job = db.get_job(&job_id).unwrap().unwrap();
        assert_eq!(job.engine, "yt-dlp");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn cancel_stops_running_job() {
        let dir = tmpdir("cancel");
        let factory: EngineFactory = Arc::new(move |id| {
            Arc::new(FakeEngine {
                id,
                calls: Arc::new(AtomicUsize::new(0)),
                fail_times: 0,
                fail_kind: ErrorKind::Unknown,
                out_dir: PathBuf::new(),
                wait_for_cancel: true,
            }) as Arc<dyn Engine>
        });
        let (q, db) = test_queue(factory, &dir);
        let q = Arc::new(q);
        let req = Request::new("https://youtu.be/x", dir.join("out"));
        let job_id = q.enqueue(&req).unwrap();
        let (tx, _rx) = mpsc::channel(64);
        let q2 = q.clone();
        let jid = job_id.clone();
        let handle = tokio::spawn(async move { q2.run_job(&jid, tx).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        q.cancel(&job_id).await.unwrap();
        let state = handle.await.unwrap().unwrap();
        assert_eq!(state, JobState::Cancelled);
        assert_eq!(
            db.get_job(&job_id).unwrap().unwrap().state,
            JobState::Cancelled
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_all_drains_mixed_queue() {
        let dir = tmpdir("runall");
        let out = dir.clone();
        let factory: EngineFactory = Arc::new(move |id| {
            Arc::new(FakeEngine {
                id,
                calls: Arc::new(AtomicUsize::new(0)),
                fail_times: 0,
                fail_kind: ErrorKind::Unknown,
                out_dir: out.clone(),
                wait_for_cancel: false,
            }) as Arc<dyn Engine>
        });
        let (q, db) = test_queue(factory, &dir);
        let q = Arc::new(q);
        for url in [
            "https://youtu.be/a",
            "https://www.instagram.com/p/b/",
            "https://tenor.com/view/c-1",
        ] {
            q.enqueue(&Request::new(url, dir.join("out"))).unwrap();
        }
        let (tx, _rx) = mpsc::channel(256);
        q.run_all(tx).await.unwrap();
        let jobs = db.list_jobs().unwrap();
        assert_eq!(jobs.len(), 3);
        assert!(jobs.iter().all(|j| j.state == JobState::Done));
        std::fs::remove_dir_all(&dir).ok();
    }
}
