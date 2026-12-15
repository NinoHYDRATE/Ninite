use crate::error::DlError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Which external engine handles a job (spec §3/§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngineId {
    YtDlp,
    GalleryDl,
}

impl EngineId {
    pub fn code(self) -> &'static str {
        match self {
            EngineId::YtDlp => "yt-dlp",
            EngineId::GalleryDl => "gallery-dl",
        }
    }
    pub fn from_code(s: &str) -> Option<Self> {
        match s {
            "yt-dlp" => Some(EngineId::YtDlp),
            "gallery-dl" => Some(EngineId::GalleryDl),
            _ => None,
        }
    }
    /// Binary file name inside the engine bin dir.
    pub fn exe_name(self) -> &'static str {
        match self {
            EngineId::YtDlp => {
                if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" }
            }
            EngineId::GalleryDl => {
                if cfg!(windows) { "gallery-dl.exe" } else { "gallery-dl" }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    Mp3,
    M4a,
}

impl AudioFormat {
    pub fn code(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => "mp3",
            AudioFormat::M4a => "m4a",
        }
    }
}

/// How a job authenticates (spec §7): a decrypted temp cookies file that
/// exists only for the job's duration, or Firefox's cookie store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum JobAuth {
    #[default]
    None,
    CookiesTemp(PathBuf),
    Firefox,
}

impl JobAuth {
    /// yt-dlp flags (verified against yt-dlp 2026.12.06 `--help`).
    pub fn yt_args(&self) -> Vec<String> {
        match self {
            JobAuth::None => vec![],
            JobAuth::Firefox => vec!["--cookies-from-browser".into(), "firefox".into()],
            JobAuth::CookiesTemp(p) => vec!["--cookies".into(), p.to_string_lossy().into_owned()],
        }
    }
    /// gallery-dl flags (verified against gallery-dl 1.32.22 `--help`).
    pub fn gallery_args(&self) -> Vec<String> {
        match self {
            JobAuth::None => vec![],
            JobAuth::Firefox => vec!["--cookies-from-browser".into(), "firefox".into()],
            JobAuth::CookiesTemp(p) => vec!["--cookies".into(), p.to_string_lossy().into_owned()],
        }
    }
}

/// One download request. Persisted as `jobs.options_json` (spec §8).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub url: String,
    pub output_dir: PathBuf,
    /// Cap vertical resolution (`-S res:<n>`); `None` means 2160 (adapter default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_only: Option<AudioFormat>,
    #[serde(default)]
    pub playlist: bool,
    /// gallery-dl `--range 1-<n>` item limit (profiles/boards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_limit: Option<usize>,
    /// Explicit 1-based item indices to download (user-picked from the
    /// probe list). Takes precedence over `item_limit`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_indices: Vec<usize>,
    /// yt-dlp `-o` template; `None` uses the spec §5 template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename_template: Option<String>,
    /// User's own flags, each passed as its own argv item before `--` (§10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub auth: JobAuth,
    /// True when the user imported cookies for this platform; the queue
    /// swaps `auth` for a temp file at run time (spec §7).
    #[serde(default, skip_serializing_if = "is_false")]
    pub authenticated: bool,
    /// Download only the video thumbnail image (yt-dlp videos).
    #[serde(default, skip_serializing_if = "is_false")]
    pub thumbnail_only: bool,
    /// Thumbnail URL learned from the probe, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    /// Media title learned from the probe (shown in the queue instead
    /// of the raw URL). Filled by the queue after probing when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Request {
    pub fn new(url: impl Into<String>, output_dir: PathBuf) -> Self {
        Request {
            url: url.into(),
            output_dir,
            max_height: None,
            audio_only: None,
            playlist: false,
            item_limit: None,
            item_indices: Vec::new(),
            filename_template: None,
            extra_args: Vec::new(),
            auth: JobAuth::None,
            authenticated: false,
            thumbnail_only: false,
            thumbnail_url: None,
            title: None,
        }
    }
}

/// One downloadable format from a probe (yt-dlp `formats[]`).
/// The UI turns these into a resolution list (distinct heights) plus
/// audio-only choices; gallery-dl media has no formats and gets a plain
/// Download button instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatOption {
    pub format_id: String,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub ext: Option<String>,
    /// `vcodec` was `none` (audio-only track).
    pub audio_only: bool,
    pub filesize: Option<u64>,
}

/// Kind of media a probe found. Gallery-dl reports X/Twitter animated
/// GIFs as `animated_gif` (served as MP4); the gallery adapter converts
/// those to real .gif files so a GIF post downloads as a GIF and a
/// video post as a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    AnimatedGif,
    Image,
    Audio,
}

/// One downloadable item from a probe (gallery-dl media entries; the
/// 1-based `index` is its `--range` position). The UI lists these with
/// checkboxes so the user picks exactly what to download.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeItem {
    pub index: usize,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MediaKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
}

/// What a probe learned about the target (spec §9 preview).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaInfo {
    pub title: Option<String>,
    pub uploader: Option<String>,
    pub thumbnail: Option<String>,
    pub item_count: Option<usize>,
    pub is_playlist: bool,
    pub url: String,
    /// Real formats (yt-dlp only; empty for playlists and gallery-dl).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<FormatOption>,
    /// All formats are audio-only (e.g. SoundCloud track).
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_audio: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_video: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MediaKind>,
    /// Individual downloadable items (gallery-dl probes; empty for
    /// single-video yt-dlp probes, which use formats instead).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ProbeItem>,
}

/// Progress/file events streamed from an engine process to the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Event {
    Progress {
        downloaded: Option<u64>,
        total: Option<u64>,
        estimate: Option<u64>,
        speed: Option<f64>,
        eta: Option<u64>,
    },
    File(PathBuf),
    /// gallery-dl has no byte progress: running count of completed files.
    FilesDone {
        count: usize,
    },
    Log(String),
}

/// Engine contract from spec §4. Implementations spawn real processes with
/// `tokio::process::Command`, an argument array, `--` before the URL.
#[async_trait]
pub trait Engine: Send + Sync {
    fn id(&self) -> EngineId;
    async fn probe(&self, req: &Request) -> Result<MediaInfo, DlError>;
    async fn download(
        &self,
        req: &Request,
        events: mpsc::Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<Vec<PathBuf>, DlError>;
}

/// Build the concrete engine for `id` from the managed bin dir.
pub fn engine_for(id: EngineId, bin_dir: &Path) -> std::sync::Arc<dyn Engine> {
    match id {
        EngineId::YtDlp => std::sync::Arc::new(crate::yt_dlp::YtDlp::new(bin_dir)),
        EngineId::GalleryDl => std::sync::Arc::new(crate::gallery_dl::GalleryDl::new(bin_dir)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_json_round_trip() {
        let r = Request::new("https://youtu.be/x", PathBuf::from(r"C:\out"))
            .with_max_height(720);
        let s = serde_json::to_string(&r).unwrap();
        let back: Request = serde_json::from_str(&s).unwrap();
        assert_eq!(back.max_height, Some(720));
        assert_eq!(back.url, "https://youtu.be/x");
    }

    impl Request {
        fn with_max_height(mut self, h: u32) -> Self {
            self.max_height = Some(h);
            self
        }
    }
}
