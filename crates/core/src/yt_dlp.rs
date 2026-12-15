//! yt-dlp adapter (spec §5). Flags verified against yt-dlp 2026.12.06
//! `--help`: `--ignore-config`, `-J/--dump-single-json`, `--flat-playlist`,
//! `--yes-playlist/--no-playlist`, `--windows-filenames`, `--encoding`,
//! `--ffmpeg-location`, `--js-runtimes deno:<path>`, `-P/--paths`, `-o`,
//! `-f`, `-S`, `--merge-output-format`, `-x/--extract-audio`,
//! `--audio-format`, `--print`, `--progress-template`, `--newline`,
//! `--progress`, `--cookies`, `--cookies-from-browser` all exist.

use crate::engine::{AudioFormat, Engine, EngineId, Event, FormatOption, MediaInfo, Request};
use crate::error::{map_engine_output, DlError, ErrorKind};
use crate::paths::{ensure_inside, sanitize_segment};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const PROGRESS_TEMPLATE: &str = "download:PROG|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s";
pub const DEFAULT_TEMPLATE: &str = "%(uploader|unknown)s/%(title).150B [%(id)s].%(ext)s";
pub const DEFAULT_MAX_HEIGHT: u32 = 2160;

#[derive(Debug, Clone)]
pub struct YtDlp {
    pub bin: PathBuf,
    pub bin_dir: PathBuf,
}

impl YtDlp {
    pub fn new(bin_dir: &Path) -> Self {
        YtDlp {
            bin: bin_dir.join(EngineId::YtDlp.exe_name()),
            bin_dir: bin_dir.to_path_buf(),
        }
    }

    pub fn deno_path(&self) -> Option<PathBuf> {
        let p = self.bin_dir.join(if cfg!(windows) { "deno.exe" } else { "deno" });
        p.exists().then_some(p)
    }

    /// Second-stage probe argv: full (non-flat) extraction of a single
    /// item so its real `formats[]` (resolutions/audio) can be listed.
    /// Only used when the flat probe says this is not a playlist.
    pub fn formats_probe_args(&self, req: &Request) -> Vec<String> {
        let mut a = vec![
            "--ignore-config".into(),
            "-J".into(),
            "--no-playlist".into(),
        ];
        a.extend(req.auth.yt_args());
        a.extend(req.extra_args.iter().cloned());
        a.push("--".into());
        a.push(req.url.clone());
        a
    }

    /// Probe argv (spec §5), plus auth/extra args before `--`.
    pub fn probe_args(&self, req: &Request) -> Vec<String> {
        let mut a = vec![
            "--ignore-config".into(),
            "-J".into(),
            "--flat-playlist".into(),
        ];
        a.extend(req.auth.yt_args());
        a.extend(req.extra_args.iter().cloned());
        a.push("--".into());
        a.push(req.url.clone());
        a
    }

    /// Download argv (spec §5). Pure function of (req, deno path) so tests
    /// can assert the exact contract offline (§12).
    pub fn download_args(&self, req: &Request, deno: Option<&Path>) -> Vec<String> {
        download_args(req, &self.bin_dir, deno)
    }
}

pub fn download_args(req: &Request, bin_dir: &Path, deno: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "--ignore-config".into(),
        if req.playlist { "--yes-playlist".into() } else { "--no-playlist".into() },
        "--windows-filenames".into(),
        "--encoding".into(),
        "utf-8".into(),
        "--ffmpeg-location".into(),
        bin_dir.to_string_lossy().into_owned(),
    ];
    if let Some(d) = deno {
        a.push("--js-runtimes".into());
        a.push(format!("deno:{}", d.display()));
    }
    a.extend([
        "--newline".into(),
        "--progress".into(),
        "--progress-template".into(),
        PROGRESS_TEMPLATE.into(),
        "--print".into(),
        "after_move:FILE|%(filepath)s".into(),
        "-P".into(),
        req.output_dir.to_string_lossy().into_owned(),
        "-o".into(),
        req.filename_template
            .clone()
            .unwrap_or_else(|| DEFAULT_TEMPLATE.into()),
    ]);
    if let Some(fmt) = req.audio_only {
        let code = match fmt {
            AudioFormat::Mp3 => "mp3",
            AudioFormat::M4a => "m4a",
        };
        a.extend(["-x".into(), "--audio-format".into(), code.into()]);
    } else {
        a.extend([
            "-f".into(),
            "bv*+ba/b".into(),
            "-S".into(),
            format!("res:{}", req.max_height.unwrap_or(DEFAULT_MAX_HEIGHT)),
            "--merge-output-format".into(),
            "mp4/mkv".into(),
        ]);
    }
    a.extend(req.auth.yt_args());
    a.extend(req.extra_args.iter().cloned());
    a.push("--".into());
    a.push(req.url.clone());
    a
}

/// Parse one progress line (§5). Real yt-dlp prints `PROG|…` — the
/// `download:` part of the template is the TYPES selector, not output
/// (verified against yt-dlp 2026.12.06; see DECISIONS.md). Accept both
/// forms. `NA` means unknown.
#[derive(Debug, Default, PartialEq)]
pub struct ProgLine {
    pub downloaded: Option<u64>,
    pub total: Option<u64>,
    pub estimate: Option<u64>,
    pub speed: Option<f64>,
    pub eta: Option<u64>,
}

fn parse_num(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t == "NA" {
        return None;
    }
    // Speed may arrive unit-suffixed in some yt-dlp builds; keep the
    // leading numeric part and ignore any suffix.
    let end = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .unwrap_or(t.len());
    t[..end].parse::<f64>().ok()
}

pub fn parse_prog_line(line: &str) -> Option<ProgLine> {
    let rest = line
        .strip_prefix("download:PROG|")
        .or_else(|| line.strip_prefix("PROG|"))?;
    let f: Vec<&str> = rest.split('|').collect();
    if f.len() < 5 {
        return None;
    }
    let u = |i: usize| parse_num(f[i]).map(|v| v as u64);
    Some(ProgLine {
        downloaded: u(0),
        total: u(1),
        estimate: u(2),
        speed: parse_num(f[3]),
        eta: u(4),
    })
}

pub fn parse_file_line(line: &str) -> Option<PathBuf> {
    line.strip_prefix("FILE|").map(PathBuf::from)
}

/// Extract downloadable formats from a full `-J` value. Storyboard /
/// thumbnail pseudo-formats (`ext: mhtml`, `sb*` ids, no codecs on
/// either side) are dropped.
pub fn formats_from_value(v: &serde_json::Value) -> Vec<FormatOption> {
    let Some(arr) = v.get("formats").and_then(|f| f.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for f in arr {
        let get_str = |k: &str| f.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let format_id = get_str("format_id").unwrap_or_default();
        let ext = get_str("ext");
        if format_id.starts_with("sb") || ext.as_deref() == Some("mhtml") {
            continue;
        }
        let vcodec = get_str("vcodec");
        let acodec = get_str("acodec");
        let audio_only = vcodec.as_deref() == Some("none");
        if audio_only && acodec.as_deref() == Some("none") {
            continue; // storyboard-ish: no media at all
        }
        if vcodec.is_none() && acodec.is_none() {
            continue;
        }
        let filesize = f
            .get("filesize")
            .and_then(|x| x.as_u64())
            .or_else(|| f.get("filesize_approx").and_then(|x| x.as_u64()));
        out.push(FormatOption {
            format_id,
            height: f.get("height").and_then(|x| x.as_u64()).map(|h| h as u32),
            fps: f.get("fps").and_then(|x| x.as_f64()),
            ext,
            audio_only,
            filesize,
        });
    }
    out
}

/// Parse `-J --flat-playlist` JSON into a preview (spec §9).
pub fn media_info_from_json(text: &str, fallback_url: &str) -> Result<MediaInfo, DlError> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        DlError::new(ErrorKind::EngineOutdated).with_detail(e.to_string())
    })?;
    let get_str = |keys: &[&str]| {
        keys.iter().find_map(|k| v.get(*k).and_then(|x| x.as_str()).map(str::to_string))
    };
    let entries = v.get("entries").and_then(|e| e.as_array());
    let is_playlist = entries.is_some()
        || matches!(v.get("_type").and_then(|t| t.as_str()), Some("playlist" | "multi_video"));
    // For a flat playlist the top-level title is the playlist's; keep it.
    let formats = formats_from_value(&v);
    let is_audio = !formats.is_empty() && formats.iter().all(|f| f.audio_only);
    let is_video = formats.iter().any(|f| !f.audio_only);
    Ok(MediaInfo {
        title: get_str(&["title", "playlist_title"]),
        uploader: get_str(&["uploader", "creator", "channel", "uploader_id"]),
        thumbnail: get_str(&["thumbnail"]),
        item_count: entries.map(|e| e.len()),
        is_playlist,
        url: fallback_url.to_string(),
        formats,
        is_audio,
        is_video,
        kind: if is_audio {
            Some(crate::engine::MediaKind::Audio)
        } else if is_video {
            Some(crate::engine::MediaKind::Video)
        } else {
            None
        },
        items: Vec::new(),
    })
}

/// Output path for a downloaded thumbnail:
/// `<output>/<Uploader>/<Title> [<id>].<ext>` with every segment
/// sanitized (titles are hostile input, spec §10).
pub fn thumbnail_path(
    output_dir: &Path,
    uploader: Option<&str>,
    title: Option<&str>,
    id: Option<&str>,
    ext: &str,
) -> PathBuf {
    let ext = match ext.to_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "webp" => ext.to_lowercase(),
        _ => "jpg".to_string(),
    };
    let stem = match id {
        Some(id) if !id.trim().is_empty() => {
            format!("{} [{}]", sanitize_segment(title.unwrap_or("thumbnail")), sanitize_segment(id))
        }
        _ => sanitize_segment(title.unwrap_or("thumbnail")),
    };
    output_dir
        .join(sanitize_segment(uploader.unwrap_or("unknown")))
        .join(format!("{stem}.{ext}"))
}

/// Image extension from a thumbnail URL, defaulting to jpg.
pub fn thumbnail_ext(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    match path.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "webp" => path.rsplit('.').next().unwrap().to_lowercase(),
        _ => "jpg".to_string(),
    }
}

struct ThumbInfo {
    url: String,
    title: Option<String>,
    uploader: Option<String>,
    id: Option<String>,
}

impl YtDlp {
    /// Flat-probe the page for thumbnail URL + naming fields.
    async fn fetch_thumb_info(&self, req: &Request) -> Result<ThumbInfo, DlError> {
        let out = crate::proc::capture(&self.bin, &self.probe_args(req)).await?;
        if out.exit_code != Some(0) {
            let combined = format!("{}\n{}", out.stderr, out.stdout.join("\n"));
            return Err(DlError::new(map_engine_output(&combined)).with_detail(combined));
        }
        let v: serde_json::Value = serde_json::from_str(&out.stdout.join("\n"))
            .map_err(|e| DlError::new(ErrorKind::EngineOutdated).with_detail(e.to_string()))?;
        let get = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| v.get(*k).and_then(|x| x.as_str()).map(str::to_string))
        };
        let url = get(&["thumbnail"])
            .or_else(|| req.thumbnail_url.clone())
            .ok_or_else(|| DlError::new(ErrorKind::NoMedia))?;
        Ok(ThumbInfo {
            url,
            title: get(&["title"]),
            uploader: get(&["uploader", "creator", "channel", "uploader_id"]),
            id: get(&["id"]),
        })
    }

    async fn download_thumbnail(
        &self,
        req: &Request,
        events: mpsc::Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<Vec<PathBuf>, DlError> {
        if cancel.is_cancelled() {
            return Err(DlError::cancelled());
        }
        // Naming fields come from a fresh flat probe; if that fails but
        // the UI already handed us a thumbnail URL, use it directly.
        let info = match self.fetch_thumb_info(req).await {
            Ok(i) => i,
            Err(e) => match &req.thumbnail_url {
                Some(url) => ThumbInfo {
                    url: url.clone(),
                    title: None,
                    uploader: None,
                    id: None,
                },
                None => return Err(e),
            },
        };
        // maxresdefault 404s on some older videos: try hqdefault next.
        let mut candidates = vec![info.url.clone()];
        if info.url.contains("maxresdefault") {
            candidates.push(info.url.replace("maxresdefault", "hqdefault"));
        }
        let client = reqwest::Client::builder()
            .user_agent("Ninite")
            .build()
            .map_err(|e| DlError::new(ErrorKind::Network).with_detail(e.to_string()))?;
        let mut last_err: Option<DlError> = None;
        for url in &candidates {
            if cancel.is_cancelled() {
                return Err(DlError::cancelled());
            }
            let resp = match client.get(url).send().await {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(DlError::new(ErrorKind::Network).with_detail(e.to_string()));
                    continue;
                }
            };
            if !resp.status().is_success() {
                let kind = map_engine_output(&format!("HTTP Error {}", resp.status().as_u16()));
                last_err = Some(DlError::new(kind));
                continue;
            }
            let bytes = match resp.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    last_err = Some(DlError::new(ErrorKind::Network).with_detail(e.to_string()));
                    continue;
                }
            };
            if cancel.is_cancelled() {
                return Err(DlError::cancelled());
            }
            let path = ensure_inside(
                &req.output_dir,
                &thumbnail_path(
                    &req.output_dir,
                    info.uploader.as_deref(),
                    info.title.as_deref(),
                    info.id.as_deref(),
                    &thumbnail_ext(url),
                ),
            )?;
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await.ok();
            }
            tokio::fs::write(&path, &bytes)
                .await
                .map_err(DlError::from)?;
            let _ = events.send(Event::File(path.clone())).await;
            return Ok(vec![path]);
        }
        Err(last_err.unwrap_or_else(|| DlError::new(ErrorKind::NoMedia)))
    }
}

#[async_trait]
impl Engine for YtDlp {
    fn id(&self) -> EngineId {
        EngineId::YtDlp
    }

    async fn probe(&self, req: &Request) -> Result<MediaInfo, DlError> {
        if !self.bin.exists() {
            return Err(DlError::new(ErrorKind::EngineMissing));
        }
        let out = crate::proc::capture(&self.bin, &self.probe_args(req)).await?;
        if out.exit_code != Some(0) {
            let combined = format!("{}\n{}", out.stderr, out.stdout.join("\n"));
            return Err(DlError::new(map_engine_output(&combined)).with_detail(combined));
        }
        let mut info = media_info_from_json(&out.stdout.join("\n"), &req.url)?;
        // Single (non-playlist) items: fetch real formats so the UI can
        // offer the actual resolution list + audio-only choices. A
        // failure here is not fatal — the flat preview still stands.
        if !info.is_playlist && info.formats.is_empty() {
            if let Ok(out2) = crate::proc::capture(&self.bin, &self.formats_probe_args(req)).await {
                if out2.exit_code == Some(0) {
                    if let Ok(full) = media_info_from_json(&out2.stdout.join("\n"), &req.url) {
                        info.formats = full.formats;
                        info.is_audio = full.is_audio;
                        info.is_video = full.is_video;
                    }
                }
            }
        }
        Ok(info)
    }

    async fn download(
        &self,
        req: &Request,
        events: mpsc::Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<Vec<PathBuf>, DlError> {
        if req.thumbnail_only {
            return self.download_thumbnail(req, events, cancel).await;
        }
        if !self.bin.exists() {
            return Err(DlError::new(ErrorKind::EngineMissing));
        }
        let deno = self.deno_path();
        let args = self.download_args(req, deno.as_deref());
        let out_dir = req.output_dir.clone();
        let mut files: Vec<PathBuf> = Vec::new();
        let mut log_buf: Vec<String> = Vec::new();
        // Events are produced inside the streaming callback; keep a
        // blocking-free hand-off via a std channel drained by the async
        // task below is overkill — callback pushes into a Mutex<Vec> and
        // we forward after each line batch through try_send on an
        // unbounded channel created here.
        let (tx, mut rx) = mpsc::unbounded_channel::<Event>();
        let forwarder = {
            let ev = events.clone();
            tokio::spawn(async move {
                while let Some(e) = rx.recv().await {
                    let _ = ev.send(e).await;
                }
            })
        };
        let result = crate::proc::run_process(&self.bin, &args, cancel, |is_stdout, line| {
            if is_stdout {
                if let Some(p) = parse_prog_line(line) {
                    let _ = tx.send(Event::Progress {
                        downloaded: p.downloaded,
                        total: p.total,
                        estimate: p.estimate,
                        speed: p.speed,
                        eta: p.eta,
                    });
                    return;
                }
                if let Some(f) = parse_file_line(line) {
                    match ensure_inside(&out_dir, &f) {
                        Ok(ok) => {
                            files.push(ok.clone());
                            let _ = tx.send(Event::File(ok));
                        }
                        Err(e) => {
                            let _ = tx.send(Event::Log(e.detail.unwrap_or_default()));
                        }
                    }
                    return;
                }
            }
            log_buf.push(line.to_string());
            let _ = tx.send(Event::Log(line.to_string()));
        })
        .await;
        drop(tx);
        let _ = forwarder.await;
        let out = result?;
        if out.exit_code != Some(0) {
            let combined = format!("{}\n{}", out.stderr, log_buf.join("\n"));
            return Err(DlError::new(map_engine_output(&combined)).with_detail(combined));
        }
        if files.is_empty() {
            // Engine claimed success but printed no FILE lines (e.g. all
            // formats already existed as .part leftovers) — surface as
            // NoMedia rather than a false success.
            return Err(DlError::new(ErrorKind::NoMedia)
                .with_detail(log_buf.join("\n")));
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::JobAuth;

    fn req() -> Request {
        Request::new("https://youtu.be/abc", PathBuf::from(r"C:\out\YouTube"))
    }

    #[test]
    fn download_args_match_spec() {
        let deno = Path::new(r"C:\bin\deno.exe");
        let a = download_args(&req(), Path::new(r"C:\bin"), Some(deno));
        let joined = a.join("\u{1}");
        for expect in [
            "--ignore-config", "--no-playlist", "--windows-filenames",
            "--encoding", "utf-8", "--ffmpeg-location", r"C:\bin",
            "--js-runtimes", r"deno:C:\bin\deno.exe", "--newline", "--progress",
            "--progress-template", PROGRESS_TEMPLATE, "--print",
            "after_move:FILE|%(filepath)s", "-P", r"C:\out\YouTube", "-o",
            DEFAULT_TEMPLATE, "-f", "bv*+ba/b", "-S", "res:2160",
            "--merge-output-format", "mp4/mkv", "--",
            "https://youtu.be/abc",
        ] {
            assert!(joined.contains(expect), "missing {expect} in {a:?}");
        }
        // URL is last and immediately after `--`.
        assert_eq!(a[a.len() - 2], "--");
        assert_eq!(a.last().unwrap(), "https://youtu.be/abc");
    }

    #[test]
    fn audio_only_replaces_format_options() {
        let mut r = req();
        r.audio_only = Some(AudioFormat::Mp3);
        let a = download_args(&r, Path::new(r"C:\bin"), None);
        assert!(a.contains(&"-x".to_string()));
        assert!(a.contains(&"--audio-format".to_string()));
        assert!(!a.contains(&"-f".to_string()));
        assert!(!a.iter().any(|x| x.starts_with("deno:")));
    }

    #[test]
    fn playlist_and_quality_and_extras() {
        let mut r = req();
        r.playlist = true;
        r.max_height = Some(720);
        r.extra_args = vec!["--write-thumbnail".into()];
        r.auth = JobAuth::Firefox;
        let a = download_args(&r, Path::new(r"C:\bin"), None);
        assert!(a.contains(&"--yes-playlist".to_string()));
        assert!(a.contains(&"res:720".to_string()));
        assert!(a.contains(&"--write-thumbnail".to_string()));
        assert!(a.contains(&"--cookies-from-browser".to_string()));
        // extras/auth all before `--`
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert!(a[..dd].contains(&"--cookies-from-browser".to_string()));
        assert!(a[..dd].contains(&"--write-thumbnail".to_string()));
    }

    #[test]
    fn probe_args_match_spec() {
        let e = YtDlp::new(Path::new(r"C:\bin"));
        let a = e.probe_args(&req());
        assert_eq!(a, vec!["--ignore-config", "-J", "--flat-playlist", "--", "https://youtu.be/abc"]);
    }

    #[test]
    fn parses_prog_and_file_lines() {
        // Real yt-dlp 2026.12.06 output format (verified by a live download):
        let p = parse_prog_line("PROG|1048576|2097152|NA|524288.0|3").unwrap();
        assert_eq!(p.downloaded, Some(1048576));
        let p = parse_prog_line("download:PROG|1048576|2097152|NA|524288.0|3").unwrap();
        assert_eq!(p.downloaded, Some(1048576));
        assert_eq!(p.total, Some(2097152));
        assert_eq!(p.estimate, None);
        assert_eq!(p.speed, Some(524288.0));
        assert_eq!(p.eta, Some(3));
        assert!(parse_prog_line("download:PROG|NA|NA|NA|NA|NA").is_some());
        assert_eq!(parse_prog_line("download:PROG|NA|NA|NA|NA|NA").unwrap().total, None);
        assert!(parse_prog_line("[download] 50%").is_none());
        assert_eq!(
            parse_file_line(r"FILE|C:\out\a b [id].mp4"),
            Some(PathBuf::from(r"C:\out\a b [id].mp4"))
        );
    }

    #[test]
    fn parses_probe_json_single_and_playlist() {
        let single = r#"{"title":"Me at the zoo","uploader":"jawed","thumbnail":"https://i/0.jpg","id":"jNQXAC9IVRw"}"#;
        let m = media_info_from_json(single, "https://youtu.be/x").unwrap();
        assert_eq!(m.title.as_deref(), Some("Me at the zoo"));
        assert_eq!(m.uploader.as_deref(), Some("jawed"));
        assert!(!m.is_playlist);

        let pl = r#"{"_type":"playlist","title":"Mix","entries":[{"id":"a"},{"id":"b"},{"id":"c"}]}"#;
        let m = media_info_from_json(pl, "https://youtube.com/playlist?list=x").unwrap();
        assert!(m.is_playlist);
        assert_eq!(m.item_count, Some(3));
    }

    #[test]
    fn parses_formats_dropping_storyboards() {
        let j = r#"{"title":"v","formats":[
            {"format_id":"sb0","ext":"mhtml","vcodec":"none","acodec":"none"},
            {"format_id":"137","ext":"mp4","height":1080,"fps":30,"vcodec":"avc1","acodec":"none","filesize_approx":999},
            {"format_id":"22","ext":"mp4","height":720,"vcodec":"avc1","acodec":"mp4a"},
            {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a","filesize":123}
        ]}"#;
        let m = media_info_from_json(j, "u").unwrap();
        assert_eq!(m.formats.len(), 3);
        assert!(m.is_video);
        assert!(!m.is_audio);
        let audios: Vec<_> = m.formats.iter().filter(|f| f.audio_only).collect();
        assert_eq!(audios.len(), 1);
        assert_eq!(audios[0].format_id, "140");

        let audio_only = r#"{"title":"t","formats":[{"format_id":"0","ext":"opus","vcodec":"none","acodec":"opus"}]}"#;
        let m2 = media_info_from_json(audio_only, "u").unwrap();
        assert!(m2.is_audio);
        assert!(!m2.is_video);
    }

    #[test]
    fn thumbnail_path_sanitizes_and_stays_inside() {
        let p = thumbnail_path(
            Path::new(r"C:\out\YouTube"),
            Some("../../evil"),
            Some("a/b: c?*d"),
            Some("jNQXAC9IVRw"),
            "JPG",
        );
        assert!(ensure_inside(Path::new(r"C:\out\YouTube"), &p).is_ok());
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.ends_with("[jNQXAC9IVRw].jpg"), "got {name}");
        assert!(!name.contains('/') && !name.contains('\\') && !name.contains(':'));
        assert_eq!(thumbnail_ext("https://i.ytimg.com/vi/x/maxresdefault.jpg?sqp=abc"), "jpg");
        assert_eq!(thumbnail_ext("https://i.ytimg.com/vi/x/hqdefault"), "jpg");
        assert_eq!(thumbnail_ext("https://e/x.webp"), "webp");
    }

    #[test]
    fn formats_probe_args_are_full_extraction() {
        let e = YtDlp::new(Path::new(r"C:\bin"));
        let a = e.formats_probe_args(&req());
        assert_eq!(
            a,
            vec!["--ignore-config", "-J", "--no-playlist", "--", "https://youtu.be/abc"]
        );
    }
}
