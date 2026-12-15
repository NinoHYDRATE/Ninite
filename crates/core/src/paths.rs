use crate::error::{DlError, ErrorKind};
use crate::routing::{platform_display_name, Platform};
use std::path::{Component, Path, PathBuf};

const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Sanitize one path segment (title/username from a remote site is hostile
/// input, spec §10): strip Windows-forbidden characters and controls,
/// trailing dots/spaces, and prefix reserved device names.
pub fn sanitize_segment(input: &str) -> String {
    let mut out: String = input
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    out = out.trim().trim_end_matches(['.', ' ']).trim_start_matches('.').to_string();
    // Collapse whitespace runs left by stripped separators.
    while out.contains("  ") {
        out = out.replace("  ", " ");
    }
    if out.is_empty() || out == "." || out == ".." {
        return "_".to_string();
    }
    let base = out.split('.').next().unwrap_or("").to_lowercase();
    if RESERVED.contains(&base.as_str()) {
        out = format!("_{out}");
    }
    // Truncate on a char boundary.
    if out.chars().count() > 100 {
        out = out.chars().take(100).collect();
        out = out.trim_end_matches(['.', ' ']).to_string();
    }
    if out.is_empty() {
        "_".to_string()
    } else {
        out
    }
}

/// Lexically absolutize without touching the filesystem: resolve `.`/`..`
/// components textually and anchor relative paths at the current directory.
fn absolutize(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Confirm `candidate` stays inside `base` after normalization (spec §10).
/// Returns the normalized absolute candidate.
pub fn ensure_inside(base: &Path, candidate: &Path) -> Result<PathBuf, DlError> {
    let b = absolutize(base);
    let c = absolutize(candidate);
    if c.starts_with(&b) {
        Ok(c)
    } else {
        Err(DlError::with_message(
            ErrorKind::Unknown,
            "A downloaded file would land outside the chosen folder, so it was skipped.",
        )
        .with_detail(format!(
            "refused path {} outside {}",
            c.display(),
            b.display()
        )))
    }
}

/// `%LOCALAPPDATA%\Ninite`, falling back to
/// `%USERPROFILE%\AppData\Local\Ninite`, then `./Ninite`.
/// (App renamed from "Media Downloader" to Ninite at the user's request;
/// the `Downloads\MediaDownloader\…` output folder is unchanged — see
/// DECISIONS.md.)
pub fn data_dir() -> PathBuf {
    if let Ok(v) = std::env::var("LOCALAPPDATA") {
        if !v.is_empty() {
            return PathBuf::from(v).join("Ninite");
        }
    }
    if let Ok(v) = std::env::var("USERPROFILE") {
        if !v.is_empty() {
            return PathBuf::from(v).join("AppData").join("Local").join("Ninite");
        }
    }
    PathBuf::from("Ninite")
}

pub fn db_path() -> PathBuf {
    data_dir().join("media.db")
}

/// Spec §9 default: `Downloads\MediaDownloader\<Platform>\<Creator>\`.
/// The creator segment is added by the engine's own template (yt-dlp) or
/// category folders (gallery-dl); this returns `<root>\<Platform>`.
pub fn default_platform_dir(platform: Platform) -> PathBuf {
    let downloads = std::env::var("USERPROFILE")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Downloads");
    downloads
        .join("MediaDownloader")
        .join(platform_display_name(platform))
}

/// Rough media type from extension, for the `files.media_type` column.
pub fn media_type_for(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "gif" => "video",
        "mp3" | "m4a" | "opus" | "ogg" | "flac" | "wav" => "audio",
        "jpg" | "jpeg" | "png" | "webp" | "avif" => "image",
        _ => "file",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_hostile_segments() {
        assert_eq!(sanitize_segment("../../evil"), "_.._evil");
        assert_eq!(sanitize_segment(""), "_");
        assert_eq!(sanitize_segment(".."), "_");
        assert_eq!(sanitize_segment("a<b>:\"c/d\\e|f?g*h"), "a_b___c_d_e_f_g_h");
        assert_eq!(sanitize_segment("CON"), "_CON");
        assert_eq!(sanitize_segment("lpt1.txt"), "_lpt1.txt");
        assert_eq!(sanitize_segment("name...   "), "name");
        assert_eq!(sanitize_segment("  hello   world  "), "hello world");
        assert!(sanitize_segment(&"x".repeat(200)).chars().count() <= 100);
        // Vietnamese filenames must survive (spec §5 UTF-8).
        assert_eq!(sanitize_segment("Xin chào thế giới"), "Xin chào thế giới");
    }

    #[test]
    fn ensure_inside_accepts_inside_rejects_escape() {
        let base = Path::new(r"C:\Users\me\Downloads\MediaDownloader\YouTube");
        assert!(ensure_inside(base, &base.join("creator").join("video.mp4")).is_ok());
        assert!(ensure_inside(base, &base.join("a").join("..").join("v.mp4")).is_ok());
        assert!(ensure_inside(base, &base.join("..").join("v.mp4")).is_err());
        assert!(ensure_inside(base, Path::new(r"C:\Windows\evil.mp4")).is_err());
        assert!(ensure_inside(base, &base.join("..").join("..").join("evil.mp4")).is_err());
    }

    #[test]
    fn media_types() {
        assert_eq!(media_type_for(Path::new("a.mp4")), "video");
        assert_eq!(media_type_for(Path::new("a.MP3")), "audio");
        assert_eq!(media_type_for(Path::new("a.webp")), "image");
        assert_eq!(media_type_for(Path::new("a.bin")), "file");
    }
}
