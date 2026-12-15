//! gallery-dl adapter (spec §5). Flags verified against gallery-dl
//! 1.32.22 `--help`: `--config-ignore`, `-j/--dump-json`,
//! `--range`, `-d/--destination`, `--download-archive`,
//! `--cookies`/`-C`, `--cookies-from-browser` all exist.
//! Progress is "files completed", not a percentage (§5).

use crate::engine::{Engine, EngineId, Event, MediaInfo, MediaKind, ProbeItem, Request};
use crate::error::{map_engine_output, DlError, ErrorKind};
use crate::paths::ensure_inside;
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Skipped files are printed prefixed with ` #  ` (spec §5).
pub const SKIPPED_PREFIX: &str = " #  ";
/// Probe cap so large profiles do not hang (§5).
pub const PROBE_RANGE: &str = "1-20";

#[derive(Debug, Clone)]
pub struct GalleryDl {
    pub bin: PathBuf,
    pub bin_dir: PathBuf,
}

impl GalleryDl {
    pub fn new(bin_dir: &Path) -> Self {
        GalleryDl {
            bin: bin_dir.join(EngineId::GalleryDl.exe_name()),
            bin_dir: bin_dir.to_path_buf(),
        }
    }

    /// Resolve-probe argv (`-J`): expands directory/gallery extractors
    /// (e.g. Imgur albums) whose `-j` output has no media entries, so
    /// their items can still be listed. Range-capped like the probe.
    pub fn resolve_probe_args(&self, req: &Request) -> Vec<String> {
        let mut a = vec![
            "--config-ignore".into(),
            "-J".into(),
            "--range".into(),
            PROBE_RANGE.into(),
        ];
        a.extend(req.auth.gallery_args());
        a.extend(req.extra_args.iter().cloned());
        a.push("--".into());
        a.push(req.url.clone());
        a
    }

    pub fn probe_args(&self, req: &Request) -> Vec<String> {
        let mut a = vec![
            "--config-ignore".into(),
            "-j".into(),
            "--range".into(),
            PROBE_RANGE.into(),
        ];
        a.extend(req.auth.gallery_args());
        a.extend(req.extra_args.iter().cloned());
        a.push("--".into());
        a.push(req.url.clone());
        a
    }

    pub fn download_args(&self, req: &Request, archive: &Path) -> Vec<String> {
        download_args(req, archive)
    }

    /// Convert a downloaded GIF-post MP4 (X serves GIFs as MP4) to a
    /// real animated .gif next to it, using a palette pass for quality.
    async fn convert_mp4_to_gif(
        &self,
        mp4: &Path,
        cancel: CancellationToken,
    ) -> Result<PathBuf, DlError> {
        let ffmpeg = self.bin_dir.join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
        if !ffmpeg.exists() {
            return Err(DlError::new(crate::error::ErrorKind::EngineMissing));
        }
        let gif = mp4.with_extension("gif");
        let args: Vec<String> = vec![
            "-y".into(),
            "-i".into(),
            mp4.to_string_lossy().into_owned(),
            "-filter_complex".into(),
            "[0:v] fps=20,scale='min(480,iw)':-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=3[outv]".into(),
            "-map".into(),
            "[outv]".into(),
            "-loop".into(),
            "0".into(),
            gif.to_string_lossy().into_owned(),
        ];
        let out = crate::proc::run_process(&ffmpeg, &args, cancel, |_, _| {}).await?;
        if out.exit_code != Some(0) {
            return Err(DlError::new(crate::error::ErrorKind::Unknown)
                .with_detail(out.stderr.chars().take(2000).collect::<String>()));
        }
        Ok(gif)
    }
}

pub fn download_args(req: &Request, archive: &Path) -> Vec<String> {
    let mut a = vec![
        "--config-ignore".into(),
        "-d".into(),
        req.output_dir.to_string_lossy().into_owned(),
        "--download-archive".into(),
        archive.to_string_lossy().into_owned(),
    ];
    if !req.item_indices.is_empty() {
        // User-picked items: indices become a --range list ("1,3").
        // Zeroes are dropped and the list is sorted/deduped so the
        // argument is always well-formed.
        let mut idx: Vec<usize> = req
            .item_indices
            .iter()
            .copied()
            .filter(|i| *i >= 1)
            .collect();
        idx.sort_unstable();
        idx.dedup();
        if !idx.is_empty() {
            a.push("--range".into());
            a.push(
                idx.iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
    } else if let Some(n) = req.item_limit {
        a.push("--range".into());
        a.push(format!("1-{n}"));
    }
    a.extend(req.auth.gallery_args());
    a.extend(req.extra_args.iter().cloned());
    a.push("--".into());
    a.push(req.url.clone());
    a
}

/// Per-output-folder download archive: re-running a profile/board resumes
/// instead of re-downloading, and different folders stay independent.
pub fn archive_path(output_dir: &Path) -> PathBuf {
    output_dir.join(".gallery-dl-archive.sqlite3")
}

/// Classify probe metadata: X/Twitter reports `type: "animated_gif"`
/// for GIF posts and `type: "video"` for videos (both served as MP4).
pub fn media_kind_from_value(v: &serde_json::Value) -> Option<MediaKind> {
    fn find_type(v: &serde_json::Value, want: &str) -> bool {
        match v {
            serde_json::Value::Object(m) => m.iter().any(|(k, val)| {
                (k == "type" && val.as_str() == Some(want)) || find_type(val, want)
            }),
            serde_json::Value::Array(a) => a.iter().any(|c| find_type(c, want)),
            _ => false,
        }
    }
    if find_type(v, "animated_gif") {
        Some(MediaKind::AnimatedGif)
    } else if find_type(v, "video") {
        Some(MediaKind::Video)
    } else if v.as_array().is_some_and(|a| !a.is_empty()) {
        Some(MediaKind::Image)
    } else {
        None
    }
}

pub fn media_kind_from_json(text: &str) -> Option<MediaKind> {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| media_kind_from_value(&v))
}

/// True for a single-post URL like `x.com/<user>/status/<id>` (optional
/// `/photo/1`, `/video/1`, query). Profile/board URLs return false so
/// GIF conversion only applies to individual posts.
pub fn is_single_status_url(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    let segs: Vec<&str> = u.path().trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    // [<user>, "status", <digits>, ...]
    segs.len() >= 3
        && segs[1].eq_ignore_ascii_case("status")
        && !segs[2].is_empty()
        && segs[2].chars().all(|c| c.is_ascii_digit())
}

/// Build the per-item list from `-j` output. Media entries carry an
/// `extension` (+ usually `filename`, `type`, width/height) in their
/// metadata object; message/post entries don't and are skipped — so a
/// single-media tweet yields 1 item, not 2.
pub fn items_from_value(v: &serde_json::Value) -> Vec<ProbeItem> {
    // Media entries are `[type, url, metadata]` where metadata (the last
    // element) carries `extension` directly. Message/post entries are
    // shorter (or lack it) — checking only the direct metadata object
    // avoids false positives from nested album data in `-J` output.
    fn direct_meta(
        entry: &serde_json::Value,
        require_url_code: bool,
    ) -> Option<&serde_json::Map<String, serde_json::Value>> {
        let arr = entry.as_array()?;
        if require_url_code && arr.first().and_then(|c| c.as_u64()) != Some(3) {
            return None;
        }
        let meta = arr.last()?.as_object()?;
        meta.contains_key("extension").then_some(meta)
    }
    let Some(entries) = v.as_array() else { return Vec::new() };
    // gallery-dl media entries carry message-type 3 (Message.Url) in
    // both -j and -J output; message/post entries (type 2, or queue
    // entries) can also contain a direct `extension` (e.g. Imgur album
    // metadata) and must not double-count. Prefer type-3 entries; fall
    // back to any direct-metadata entry for extractors without them.
    let has_url_entries = entries
        .iter()
        .any(|e| direct_meta(e, true).is_some());
    let mut out = Vec::new();
    for entry in entries {
        let Some(meta) = direct_meta(entry, has_url_entries) else {
            continue;
        };
        let get_str = |k: &str| meta.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let extension = get_str("extension");
        let filename = get_str("filename");
        let label = match (&filename, &extension) {
            (Some(f), Some(e)) => format!("{f}.{e}"),
            (Some(f), None) => f.clone(),
            (None, Some(e)) => format!("item.{}", e.to_lowercase()),
            (None, None) => get_str("title").unwrap_or_else(|| "item".into()),
        };
        let kind = match get_str("type").as_deref() {
            Some("animated_gif") => Some(MediaKind::AnimatedGif),
            Some("video") => Some(MediaKind::Video),
            Some("audio") => Some(MediaKind::Audio),
            Some(_) => Some(MediaKind::Image),
            None => None,
        };
        out.push(ProbeItem {
            index: out.len() + 1,
            label,
            kind,
            width: meta.get("width").and_then(|x| x.as_u64()),
            height: meta.get("height").and_then(|x| x.as_u64()),
            extension,
            thumbnail: get_str("thumbnail"),
            duration: meta.get("duration").and_then(|x| x.as_f64()).filter(|d| *d > 0.0),
        });
    }
    out
}

/// Parse `-j` output: a JSON array whose entries are
/// `[type, metadata, …]` (or `[type, url, metadata]`); count entries and
/// lift title/category from the first metadata object found.
pub fn media_info_from_json(text: &str, fallback_url: &str) -> Result<MediaInfo, DlError> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| {
        DlError::new(ErrorKind::EngineOutdated).with_detail(e.to_string())
    })?;
    let entries = v.as_array().cloned().unwrap_or_default();
    let mut title = None;
    let mut uploader = None;
    let mut thumbnail = None;
    fn walk(v: &serde_json::Value, title: &mut Option<String>, up: &mut Option<String>, th: &mut Option<String>) {
        if title.is_some() && up.is_some() && th.is_some() {
            return;
        }
        match v {
            serde_json::Value::Object(m) => {
                if title.is_none() {
                    *title = m.get("title").and_then(|x| x.as_str()).map(str::to_string);
                }
                if up.is_none() {
                    *up = m
                        .get("uploader")
                        .or_else(|| m.get("user"))
                        .or_else(|| m.get("author"))
                        .or_else(|| m.get("category"))
                        .and_then(|x| x.as_str())
                        .map(str::to_string);
                }
                if th.is_none() {
                    *th = m.get("thumbnail").and_then(|x| x.as_str()).map(str::to_string);
                }
                for child in m.values() {
                    walk(child, title, up, th);
                }
            }
            serde_json::Value::Array(a) => {
                for child in a {
                    walk(child, title, up, th);
                }
            }
            _ => {}
        }
    }
    for e in &entries {
        walk(e, &mut title, &mut uploader, &mut thumbnail);
        if title.is_some() {
            break;
        }
    }
    let items = items_from_value(&v);
    let count = if items.is_empty() { entries.len() } else { items.len() };
    Ok(MediaInfo {
        title,
        uploader,
        thumbnail,
        item_count: Some(count),
        is_playlist: count > 1,
        url: fallback_url.to_string(),
        // gallery-dl media (GIFs/photos/posts) has no format choices:
        // the UI shows a single Download button for it.
        formats: Vec::new(),
        is_audio: false,
        is_video: false,
        kind: media_kind_from_value(&v),
        items,
    })
}

/// Classify one stdout line from a gallery-dl download:
/// `Downloaded(path)`, `Skipped`, or `Other(log)`.
#[derive(Debug, PartialEq)]
pub enum GalleryLine {
    Downloaded(PathBuf),
    Skipped,
    Other,
}

pub fn classify_line(line: &str) -> GalleryLine {
    if let Some(rest) = line.strip_prefix(SKIPPED_PREFIX) {
        let _ = rest;
        return GalleryLine::Skipped;
    }
    let t = line.trim();
    // gallery-dl prints each downloaded file's path on its own line.
    // Accept lines that look like paths (separator + known media-ish shape
    // or an existing-file-looking name with an extension).
    let looks_path = (t.contains('\\') || t.contains('/')) && !t.contains("://")
        && Path::new(t).extension().is_some();
    if looks_path {
        GalleryLine::Downloaded(PathBuf::from(t))
    } else {
        GalleryLine::Other
    }
}

#[async_trait]
impl Engine for GalleryDl {
    fn id(&self) -> EngineId {
        EngineId::GalleryDl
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
        let text = out.stdout.join("\n");
        let mut info = media_info_from_json(&text, &req.url)?;
        if info.item_count == Some(0) {
            return Err(DlError::new(ErrorKind::NoMedia));
        }
        // Directory-style extractors (Imgur albums/profiles) return no
        // media entries with -j. Resolve once to enumerate items for
        // the picker; failures leave the stage-1 preview untouched.
        if info.items.is_empty() {
            if let Ok(out2) = crate::proc::capture(&self.bin, &self.resolve_probe_args(req)).await {
                if out2.exit_code == Some(0) {
                    if let Ok(full) = media_info_from_json(&out2.stdout.join("\n"), &req.url) {
                        if !full.items.is_empty() {
                            info.items = full.items;
                            info.item_count = full.item_count;
                            if info.kind.is_none() {
                                info.kind = full.kind;
                            }
                            if info.title.is_none() {
                                info.title = full.title;
                            }
                        }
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
            return Err(DlError::with_message(
                ErrorKind::Unsupported,
                "Thumbnails are only available for yt-dlp videos.",
            ));
        }
        if !self.bin.exists() {
            return Err(DlError::new(ErrorKind::EngineMissing));
        }
        let _ = tokio::fs::create_dir_all(&req.output_dir).await;
        let archive = archive_path(&req.output_dir);
        let args = self.download_args(req, &archive);
        // Single-post GIF detection (X serves GIFs as MP4): probe the
        // metadata so we can convert those to real .gif files below.
        let convert_gifs = is_single_status_url(&req.url)
            && matches!(
                crate::proc::capture(&self.bin, &self.probe_args(req)).await,
                Ok(out) if out.exit_code == Some(0)
                    && media_kind_from_json(&out.stdout.join("\n")) == Some(MediaKind::AnimatedGif)
            );
        let cancel_for_convert = cancel.clone();
        let out_dir = req.output_dir.clone();
        let mut files: Vec<PathBuf> = Vec::new();
        let mut log_buf: Vec<String> = Vec::new();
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
                match classify_line(line) {
                    GalleryLine::Downloaded(p) => {
                        match ensure_inside(&out_dir, &p) {
                            Ok(ok) => {
                                files.push(ok.clone());
                                let n = files.len();
                                let _ = tx.send(Event::File(ok));
                                let _ = tx.send(Event::FilesDone { count: n });
                            }
                            Err(e) => {
                                let _ = tx.send(Event::Log(e.detail.unwrap_or_default()));
                            }
                        }
                        return;
                    }
                    GalleryLine::Skipped => return,
                    GalleryLine::Other => {}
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
            // Everything was already in the download archive (skipped
            // lines) or nothing matched: report NoMedia so the queue can
            // try the fallback engine where one exists (§4).
            return Err(DlError::new(ErrorKind::NoMedia).with_detail(log_buf.join("\n")));
        }
        if convert_gifs {
            let mut converted: Vec<PathBuf> = Vec::new();
            for f in files {
                let is_video_file = matches!(
                    f.extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref(),
                    Some("mp4") | Some("mov") | Some("webm")
                );
                if is_video_file {
                    match self.convert_mp4_to_gif(&f, cancel_for_convert.clone()).await {
                        Ok(gif) => {
                            let _ = tokio::fs::remove_file(&f).await;
                            let _ = events
                                .send(Event::Log(format!("Converted GIF: {}", gif.display())))
                                .await;
                            converted.push(gif);
                        }
                        Err(e) => {
                            let _ = events
                                .send(Event::Log(format!(
                                    "GIF conversion failed, keeping MP4: {}",
                                    e.message
                                )))
                                .await;
                            converted.push(f);
                        }
                    }
                } else {
                    converted.push(f);
                }
            }
            files = converted;
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> Request {
        Request::new("https://tenor.com/view/cat-1", PathBuf::from(r"C:\out\Tenor"))
    }

    #[test]
    fn probe_and_download_args_match_spec() {
        let e = GalleryDl::new(Path::new(r"C:\bin"));
        assert_eq!(
            e.probe_args(&req()),
            vec!["--config-ignore", "-j", "--range", "1-20", "--", "https://tenor.com/view/cat-1"]
        );
        let a = e.download_args(&req(), Path::new(r"C:\out\.gallery-dl-archive.sqlite3"));
        assert_eq!(a[0], "--config-ignore");
        assert!(a.contains(&"-d".to_string()));
        assert!(a.contains(&"--download-archive".to_string()));
        assert_eq!(a[a.len() - 2], "--");

        let mut r = req();
        r.item_limit = Some(5);
        let a = e.download_args(&r, Path::new("x.sqlite3"));
        assert!(a.contains(&"--range".to_string()));
        assert!(a.contains(&"1-5".to_string()));

        // Explicit picked indices win over the limit, sorted/deduped.
        r.item_indices = vec![3, 1, 1, 0];
        let a = e.download_args(&r, Path::new("x.sqlite3"));
        assert!(a.contains(&"1,3".to_string()), "got {a:?}");
        assert!(!a.contains(&"1-5".to_string()));
    }

    #[test]
    fn parses_items_skipping_message_entries() {
        // Real X shape: [message entry, media entry] -> exactly 1 item.
        let j = r#"[[2,{"tweet_id":1}],[3,"https://video.twimg.com/x.mp4",{"filename":"CtZx","extension":"mp4","type":"animated_gif","width":400,"height":274}]]"#;
        let items = items_from_value(&serde_json::from_str(j).unwrap());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].index, 1);
        assert_eq!(items[0].label, "CtZx.mp4");
        assert_eq!(items[0].kind, Some(MediaKind::AnimatedGif));
        assert_eq!(items[0].width, Some(400));

        let m = media_info_from_json(j, "u").unwrap();
        assert_eq!(m.item_count, Some(1));
        assert!(!m.is_playlist);

        // Imgur -J shape: message entries (type 2) whose metadata also
        // has a direct `extension` must not double-count the media.
        let j2 = r#"[[2,{"extension":"png","filename":"Gi43jQs"}],[3,"https://i.imgur.com/Gi43jQs.png",{"filename":"Gi43jQs","extension":"png","type":"image"}],[2,{"extension":"png","filename":"oxyL63w"}],[3,"https://i.imgur.com/oxyL63w.png",{"filename":"oxyL63w","extension":"png","type":"image"}]]"#;
        let items2 = items_from_value(&serde_json::from_str(j2).unwrap());
        assert_eq!(items2.len(), 2);
        assert_eq!(items2[1].label, "oxyL63w.png");
    }

    #[test]
    fn classifies_stdout_lines() {
        assert_eq!(
            classify_line(r"C:\out\Tenor\cat\cat.gif"),
            GalleryLine::Downloaded(PathBuf::from(r"C:\out\Tenor\cat\cat.gif"))
        );
        assert_eq!(classify_line(r" #  C:\out\old.gif"), GalleryLine::Skipped);
        assert_eq!(classify_line("[tenor][info] downloading"), GalleryLine::Other);
        assert_eq!(classify_line("https://example.com/x.gif"), GalleryLine::Other);
    }

    #[test]
    fn classifies_gif_vs_video_vs_photo() {
        // Shape of real gallery-dl -j output for X posts (verified live).
        let gif = r#"[["twitter","tweet",{"extension":"mp4","type":"animated_gif"}]]"#;
        assert_eq!(media_kind_from_json(gif), Some(MediaKind::AnimatedGif));
        let vid = r#"[["twitter","tweet",{"extension":"mp4","type":"video"}]]"#;
        assert_eq!(media_kind_from_json(vid), Some(MediaKind::Video));
        let photo = r#"[["twitter","tweet",{"extension":"jpg","type":"photo"}]]"#;
        assert_eq!(media_kind_from_json(photo), Some(MediaKind::Image));
        assert_eq!(media_kind_from_json("[]"), None);
        assert_eq!(media_kind_from_json("not json"), None);
    }

    #[test]
    fn single_status_url_detection() {
        assert!(is_single_status_url("https://x.com/NASA/status/2123798314843787300"));
        assert!(is_single_status_url("https://twitter.com/takke/status/780936369677832192?s=20"));
        assert!(is_single_status_url("https://x.com/NASA/status/2123798314843787300/video/1"));
        assert!(!is_single_status_url("https://x.com/NASA"));
        assert!(!is_single_status_url("https://x.com/NASA/status/"));
        assert!(!is_single_status_url("https://x.com/search?q=x"));
        assert!(!is_single_status_url("not a url"));
    }

    #[test]
    fn parses_dump_json() {
        let j = r#"[["image",{"title":"cat","category":"tenor","thumbnail":"https://t/x.jpg"}]]"#;
        let m = media_info_from_json(j, "https://tenor.com/view/cat-1").unwrap();
        assert_eq!(m.item_count, Some(1));
        assert_eq!(m.title.as_deref(), Some("cat"));

        let j2 = r#"[["image",{"title":"a"}],["image",{"title":"b"}]]"#;
        let m2 = media_info_from_json(j2, "u").unwrap();
        assert_eq!(m2.item_count, Some(2));
        assert!(m2.is_playlist);

        let m0 = media_info_from_json("[]", "u").unwrap();
        assert_eq!(m0.item_count, Some(0));
    }
}
