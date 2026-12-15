//! SQLite storage (spec §8): `jobs`, `files`, `settings` tables, queue
//! persistence, and restart recovery (running jobs come back as queued).

use crate::error::{DlError, ErrorKind};
use crate::paths::media_type_for;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Probing,
    Ready,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn code(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Probing => "probing",
            JobState::Ready => "ready",
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "failed",
            JobState::Cancelled => "cancelled",
        }
    }
    pub fn from_code(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => JobState::Queued,
            "probing" => JobState::Probing,
            "ready" => JobState::Ready,
            "running" => JobState::Running,
            "done" => JobState::Done,
            "failed" => JobState::Failed,
            "cancelled" => JobState::Cancelled,
            _ => return None,
        })
    }
    pub fn is_terminal(self) -> bool {
        matches!(self, JobState::Done | JobState::Failed | JobState::Cancelled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub url: String,
    /// Media title from the probe, when known (queue shows this instead
    /// of the raw URL). Older rows may have NULL until re-run.
    pub title: Option<String>,
    pub platform: String,
    pub engine: String,
    pub options_json: String,
    pub state: JobState,
    pub error_code: Option<String>,
    pub error_detail: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
    /// Downloaded files (filled by history queries).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: i64,
    pub job_id: String,
    pub path: String,
    pub size_bytes: i64,
    pub media_type: String,
}

/// Current UTC time as `YYYY-MM-DDTHH:MM:SSZ` (no chrono dependency).
pub fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso_from_unix(secs)
}

fn iso_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (h, mi, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // Civil-from-days algorithm (Howard Hinnant).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

pub struct Db {
    conn: Mutex<Connection>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    platform TEXT NOT NULL,
    engine TEXT NOT NULL,
    options_json TEXT NOT NULL,
    state TEXT NOT NULL,
    error_code TEXT,
    error_detail TEXT,
    created_at TEXT NOT NULL,
    finished_at TEXT,
    title TEXT
);
CREATE TABLE IF NOT EXISTS files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    media_type TEXT NOT NULL DEFAULT 'file'
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_jobs_state ON jobs(state);
CREATE INDEX IF NOT EXISTS idx_files_job ON files(job_id);
";

impl Db {
    pub fn open(path: &Path) -> Result<Db, DlError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?;
        Self::migrate(&conn)?;
        Ok(Db { conn: Mutex::new(conn) })
    }

    /// In-memory database (tests).
    pub fn open_in_memory() -> Result<Db, DlError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?;
        Self::migrate(&conn)?;
        Ok(Db { conn: Mutex::new(conn) })
    }

    /// Add columns introduced after a database was created (title).
    fn migrate(conn: &Connection) -> Result<(), DlError> {
        let has_title: bool = conn
            .prepare("PRAGMA table_info(jobs)")
            .and_then(|mut stmt| {
                let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
                let mut found = false;
                for c in cols {
                    if c? == "title" {
                        found = true;
                    }
                }
                Ok(found)
            })
            .map_err(db_err)?;
        if !has_title {
            conn.execute("ALTER TABLE jobs ADD COLUMN title TEXT", [])
                .map_err(db_err)?;
        }
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, DlError> {
        self.conn
            .lock()
            .map_err(|_| DlError::new(ErrorKind::Unknown))
    }

    pub fn insert_job(&self, job: &JobRecord) -> Result<(), DlError> {
        let c = self.lock()?;
        c.execute(
            "INSERT INTO jobs (id,url,platform,engine,options_json,state,error_code,error_detail,created_at,finished_at,title)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                job.id, job.url, job.platform, job.engine, job.options_json,
                job.state.code(), job.error_code, job.error_detail,
                job.created_at, job.finished_at, job.title
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn update_job(
        &self,
        id: &str,
        state: JobState,
        error_code: Option<&str>,
        error_detail: Option<&str>,
        finished: bool,
    ) -> Result<(), DlError> {
        let c = self.lock()?;
        let finished_at = if finished { Some(now_iso()) } else { None };
        c.execute(
            "UPDATE jobs SET state=?2, error_code=?3, error_detail=?4, finished_at=?5 WHERE id=?1",
            params![id, state.code(), error_code, error_detail, finished_at],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn set_title(&self, id: &str, title: &str) -> Result<(), DlError> {
        let c = self.lock()?;
        c.execute(
            "UPDATE jobs SET title=?2 WHERE id=?1 AND (title IS NULL OR title='')",
            params![id, title],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn set_engine(&self, id: &str, engine: &str) -> Result<(), DlError> {
        let c = self.lock()?;
        c.execute("UPDATE jobs SET engine=?2 WHERE id=?1", params![id, engine])
            .map_err(db_err)?;
        Ok(())
    }

    fn row_to_job(r: &rusqlite::Row<'_>) -> Result<JobRecord, rusqlite::Error> {
        Ok(JobRecord {
            id: r.get(0)?,
            url: r.get(1)?,
            platform: r.get(2)?,
            engine: r.get(3)?,
            options_json: r.get(4)?,
            state: JobState::from_code(&r.get::<_, String>(5)?).unwrap_or(JobState::Queued),
            error_code: r.get(6)?,
            error_detail: r.get(7)?,
            created_at: r.get(8)?,
            finished_at: r.get(9)?,
            title: r.get(10)?,
            files: Vec::new(),
        })
    }

    const JOB_COLS: &'static str =
        "id,url,platform,engine,options_json,state,error_code,error_detail,created_at,finished_at,title";

    pub fn get_job(&self, id: &str) -> Result<Option<JobRecord>, DlError> {
        let c = self.lock()?;
        let mut job = c
            .query_row(
                &format!("SELECT {cols} FROM jobs WHERE id=?1", cols = Self::JOB_COLS),
                params![id],
                Self::row_to_job,
            )
            .optional()
            .map_err(db_err)?;
        if let Some(j) = &mut job {
            j.files = self.files_for_locked(&c, id)?;
        }
        Ok(job)
    }

    fn files_for_locked(
        &self,
        c: &Connection,
        job_id: &str,
    ) -> Result<Vec<FileRecord>, DlError> {
        let mut stmt = c
            .prepare("SELECT id,job_id,path,size_bytes,media_type FROM files WHERE job_id=?1 ORDER BY id")
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![job_id], |r| {
                Ok(FileRecord {
                    id: r.get(0)?,
                    job_id: r.get(1)?,
                    path: r.get(2)?,
                    size_bytes: r.get(3)?,
                    media_type: r.get(4)?,
                })
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn files_for(&self, job_id: &str) -> Result<Vec<FileRecord>, DlError> {
        let c = self.lock()?;
        self.files_for_locked(&c, job_id)
    }

    pub fn add_file(&self, job_id: &str, path: &Path) -> Result<(), DlError> {
        let size = std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0);
        let mt = media_type_for(path);
        let c = self.lock()?;
        c.execute(
            "INSERT INTO files (job_id,path,size_bytes,media_type) VALUES (?1,?2,?3,?4)",
            params![job_id, path.to_string_lossy(), size, mt],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Is this exact path a recorded download? (Open-file safety, §10.)
    pub fn path_is_recorded(&self, path: &Path) -> bool {
        let p = path.to_string_lossy().to_string();
        let Ok(c) = self.lock() else { return false };
        c.query_row(
            "SELECT COUNT(*) FROM files WHERE path=?1",
            params![p],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    /// Jobs in creation order (queue view).
    pub fn list_jobs(&self) -> Result<Vec<JobRecord>, DlError> {
        let c = self.lock()?;
        let mut stmt = c
            .prepare(&format!(
                "SELECT {cols} FROM jobs ORDER BY created_at ASC, id ASC",
                cols = Self::JOB_COLS
            ))
            .map_err(db_err)?;
        let rows = stmt.query_map([], Self::row_to_job).map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    /// History: finished jobs, newest first, optional text/platform filter (§9).
    pub fn history(
        &self,
        search: Option<&str>,
        platform: Option<&str>,
    ) -> Result<Vec<JobRecord>, DlError> {
        let c = self.lock()?;
        let mut stmt = c
            .prepare(&format!(
                "SELECT {cols} FROM jobs
                 WHERE state IN ('done','failed','cancelled')
                   AND (?1 IS NULL OR url LIKE '%' || ?1 || '%' OR id LIKE '%' || ?1 || '%')
                   AND (?2 IS NULL OR platform=?2)
                 ORDER BY finished_at DESC, created_at DESC",
                cols = Self::JOB_COLS
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![search, platform], Self::row_to_job)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let mut j = row.map_err(db_err)?;
            j.files = self.files_for_locked(&c, &j.id)?;
            out.push(j);
        }
        Ok(out)
    }

    pub fn queued_ids(&self) -> Result<Vec<String>, DlError> {
        let c = self.lock()?;
        let mut stmt = c
            .prepare("SELECT id FROM jobs WHERE state='queued' ORDER BY created_at ASC, id ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    /// Jobs interrupted mid-flight come back as queued (§8).
    pub fn reset_interrupted_to_queued(&self) -> Result<usize, DlError> {
        let c = self.lock()?;
        let n = c
            .execute(
                "UPDATE jobs SET state='queued', finished_at=NULL
                 WHERE state IN ('probing','ready','running')",
                [],
            )
            .map_err(db_err)?;
        Ok(n)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), DlError> {
        let c = self.lock()?;
        c.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, DlError> {
        let c = self.lock()?;
        c.query_row("SELECT value FROM settings WHERE key=?1", params![key], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(db_err)
    }

    pub fn all_settings(&self) -> Result<Vec<(String, String)>, DlError> {
        let c = self.lock()?;
        let mut stmt = c.prepare("SELECT key,value FROM settings ORDER BY key").map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }
}

fn db_err(e: rusqlite::Error) -> DlError {
    DlError::new(ErrorKind::Unknown).with_detail(e.to_string())
}

/// Unique job id without a uuid dependency: time + pid + counter.
pub fn new_job_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{}-{}", nanos, std::process::id(), n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_job(id: &str) -> JobRecord {
        JobRecord {
            id: id.into(),
            url: "https://youtu.be/x".into(),
            title: Some("A title".into()),
            platform: "youtube".into(),
            engine: "yt-dlp".into(),
            options_json: "{}".into(),
            state: JobState::Queued,
            error_code: None,
            error_detail: None,
            created_at: now_iso(),
            finished_at: None,
            files: vec![],
        }
    }

    #[test]
    fn iso_conversion_known_values() {
        assert_eq!(iso_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_from_unix(951_782_400), "2000-02-29T00:00:00Z"); // leap day
        assert_eq!(iso_from_unix(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn job_lifecycle_and_restart_recovery() {
        let db = Db::open_in_memory().unwrap();
        db.insert_job(&sample_job("j1")).unwrap();
        db.insert_job(&sample_job("j2")).unwrap();
        db.update_job("j1", JobState::Running, None, None, false).unwrap();
        db.update_job("j2", JobState::Probing, None, None, false).unwrap();
        // Simulate app restart: interrupted jobs return to queued (§8).
        assert_eq!(db.reset_interrupted_to_queued().unwrap(), 2);
        assert_eq!(db.get_job("j1").unwrap().unwrap().state, JobState::Queued);
        assert_eq!(db.queued_ids().unwrap().len(), 2);

        db.update_job("j1", JobState::Done, None, None, true).unwrap();
        db.update_job("j2", JobState::Failed, Some("network"), Some("log"), true).unwrap();
        let hist = db.history(None, None).unwrap();
        assert_eq!(hist.len(), 2);
        assert_eq!(db.history(Some("youtu"), None).unwrap().len(), 2);
        assert_eq!(db.history(None, Some("youtube")).unwrap().len(), 2);
        assert_eq!(db.history(None, Some("tiktok")).unwrap().len(), 0);
        let failed = hist.iter().find(|j| j.id == "j2").unwrap();
        assert_eq!(failed.error_code.as_deref(), Some("network"));
    }

    #[test]
    fn files_and_settings_round_trip() {
        let db = Db::open_in_memory().unwrap();
        db.insert_job(&sample_job("j1")).unwrap();
        let f = std::env::temp_dir().join("md-db-test-file.mp4");
        std::fs::write(&f, b"12345").unwrap();
        db.add_file("j1", &f).unwrap();
        let job = db.get_job("j1").unwrap().unwrap();
        assert_eq!(job.files.len(), 1);
        assert_eq!(job.files[0].size_bytes, 5);
        assert_eq!(job.files[0].media_type, "video");
        assert!(db.path_is_recorded(&f));
        assert!(!db.path_is_recorded(Path::new(r"C:\nope.mp4")));
        std::fs::remove_file(&f).ok();

        db.set_setting("concurrency_global", "3").unwrap();
        db.set_setting("concurrency_global", "5").unwrap();
        assert_eq!(db.get_setting("concurrency_global").unwrap().as_deref(), Some("5"));
        assert_eq!(db.get_setting("missing").unwrap(), None);
    }
}
