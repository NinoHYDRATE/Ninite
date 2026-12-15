use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;

/// Error kinds from spec §8. Each carries one plain sentence and one next
/// action for the user; the raw (redacted) engine log goes behind "Details".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Unsupported,
    NoMedia,
    LoginRequired,
    RateLimited,
    Unavailable,
    Network,
    EngineOutdated,
    EngineMissing,
    DiskFull,
    Unknown,
}

impl ErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::NoMedia => "no_media",
            ErrorKind::LoginRequired => "login_required",
            ErrorKind::RateLimited => "rate_limited",
            ErrorKind::Unavailable => "unavailable",
            ErrorKind::Network => "network",
            ErrorKind::EngineOutdated => "engine_outdated",
            ErrorKind::EngineMissing => "engine_missing",
            ErrorKind::DiskFull => "disk_full",
            ErrorKind::Unknown => "unknown",
        }
    }

    /// One plain sentence shown to the user.
    pub fn message(self) -> &'static str {
        match self {
            ErrorKind::Unsupported => "This link isn't supported.",
            ErrorKind::NoMedia => "No downloadable media was found at this link.",
            ErrorKind::LoginRequired => {
                "This content needs you to be logged in to view it."
            }
            ErrorKind::RateLimited => {
                "The site is asking us to slow down."
            }
            ErrorKind::Unavailable => "This content is no longer available.",
            ErrorKind::Network => "A network problem interrupted the download.",
            ErrorKind::EngineOutdated => {
                "The download engine is out of date for this site."
            }
            ErrorKind::EngineMissing => "A download engine is not installed yet.",
            ErrorKind::DiskFull => "There isn't enough free disk space.",
            ErrorKind::Unknown => "Something went wrong while downloading this.",
        }
    }

    /// One next action shown to the user.
    pub fn action(self) -> &'static str {
        match self {
            ErrorKind::Unsupported => "Check the link, or try a different one.",
            ErrorKind::NoMedia => "Check that the link points at media.",
            ErrorKind::LoginRequired => {
                "Add your login cookies for this site in Settings, then retry."
            }
            ErrorKind::RateLimited => "Wait a few minutes, then retry.",
            ErrorKind::Unavailable => "Check the link still opens in your browser.",
            ErrorKind::Network => "Check your connection, then retry.",
            ErrorKind::EngineOutdated => {
                "Update the engines in Settings, then retry."
            }
            ErrorKind::EngineMissing => {
                "Open Settings and choose Install engines."
            }
            ErrorKind::DiskFull => "Free up some space, then retry.",
            ErrorKind::Unknown => "Open Details to see the engine log, then retry.",
        }
    }
}

/// Error type used across the core. `detail` holds the raw engine output
/// with secrets redacted (spec §7/§8); it is never sent anywhere.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct DlError {
    pub kind: ErrorKind,
    pub message: String,
    pub action: String,
    pub detail: Option<String>,
}

impl DlError {
    pub fn new(kind: ErrorKind) -> Self {
        DlError {
            kind,
            message: kind.message().to_string(),
            action: kind.action().to_string(),
            detail: None,
        }
    }

    pub fn with_message(kind: ErrorKind, message: impl Into<String>) -> Self {
        DlError {
            message: message.into(),
            action: kind.action().to_string(),
            kind,
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(redact_secrets(&detail.into()));
        self
    }

    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    pub fn is_cancelled(&self) -> bool {
        self.message.contains("cancelled")
    }

    pub fn cancelled() -> Self {
        DlError::with_message(ErrorKind::Unknown, "Download cancelled.")
    }
}

impl From<io::Error> for DlError {
    fn from(e: io::Error) -> Self {
        let kind = if e.kind() == io::ErrorKind::NotFound {
            ErrorKind::EngineMissing
        } else {
            ErrorKind::Network
        };
        DlError::new(kind).with_detail(e.to_string())
    }
}

/// Map engine stderr/stdout text (+ exit status) to an error kind.
/// Order matters: specific kinds win over generic extraction failures.
pub fn map_engine_output(text: &str) -> ErrorKind {
    let t = text.to_lowercase();
    let has = |p: &str| t.contains(p);
    if has("no space left") || has("not enough space") || has("errno 28") {
        ErrorKind::DiskFull
    } else if has("http error 429") || has("too many requests") || has("rate limit") {
        ErrorKind::RateLimited
    } else if has("sign in to confirm") || has("login required") || has("requires login")
        || has("please log in") || has("log in to") || has("private video")
        || has("this account is private") || has("account is private")
    {
        ErrorKind::LoginRequired
    } else if has("no media found") || has("no videos found") || has("no images found")
        || has("no downloadable") || has("empty media") || has("no files found")
    {
        ErrorKind::NoMedia
    } else if has("unsupported url") || has("no extractor") || has("unsupported extractor")
        || has("is not supported") || has("site not supported")
    {
        ErrorKind::Unsupported
    } else if has("video unavailable") || has("has been removed") || has("been deleted")
        || has("account suspended") || has("content not found") || has("http error 404")
        || has("this video is no longer available")
    {
        ErrorKind::Unavailable
    } else if has("please update") || has("outdated") || has("deprecated")
        || has("unable to extract") || has("extraction failed")
    {
        // Generic extraction failures are most often a stale engine (spec §6
        // offers an update + one retry for these).
        ErrorKind::EngineOutdated
    } else if has("timed out") || has("timeout")
        || has("connection reset") || has("connection refused")
        || has("connection aborted") || has("temporary failure in name resolution")
        || has("name or service not known") || has("network is unreachable")
        || has("ssl connect error") || has("certificate verify failed")
        || has("http error 5") || has("eof occurred")
    {
        ErrorKind::Network
    } else {
        ErrorKind::Unknown
    }
}

/// Redact cookie/password/token values from a log line before it is stored
/// or shown. Paths on their own are not secret; values after `=`/`:` on a
/// cookie-ish line are.
pub fn redact_secrets(text: &str) -> String {
    text.lines()
        .map(|line| {
            let lower = line.to_lowercase();
            let sensitive = ["cookie", "password", "passwd", "token=", "authorization"]
                .iter()
                .any(|k| lower.contains(k));
            if !sensitive {
                return line.to_string();
            }
            // Cut everything after the first '=' or ':' following the marker.
            if let Some(pos) = line.find(['=', ':']) {
                format!("{}=***", &line[..pos])
            } else {
                "***".to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_each_kind() {
        assert_eq!(map_engine_output("ERROR: [Errno 28] No space left on device"), ErrorKind::DiskFull);
        assert_eq!(map_engine_output("HTTP Error 429: Too Many Requests"), ErrorKind::RateLimited);
        assert_eq!(map_engine_output("Sign in to confirm you're not a bot"), ErrorKind::LoginRequired);
        assert_eq!(map_engine_output("This account is private"), ErrorKind::LoginRequired);
        assert_eq!(map_engine_output("No media found for this URL"), ErrorKind::NoMedia);
        assert_eq!(map_engine_output("ERROR: Unsupported URL: https://example.com"), ErrorKind::Unsupported);
        assert_eq!(map_engine_output("Video unavailable. This video has been removed"), ErrorKind::Unavailable);
        assert_eq!(map_engine_output("Please update yt-dlp to the latest version"), ErrorKind::EngineOutdated);
        assert_eq!(map_engine_output("Connection reset by peer"), ErrorKind::Network);
        assert_eq!(map_engine_output("HTTP Error 503: Service Unavailable"), ErrorKind::Network);
        assert_eq!(map_engine_output("something entirely different"), ErrorKind::Unknown);
    }

    #[test]
    fn specific_kinds_beat_extraction_failure() {
        // "unable to extract" must not hide a login wall.
        assert_eq!(
            map_engine_output("Unable to extract; sign in to confirm"),
            ErrorKind::LoginRequired
        );
        assert_eq!(
            map_engine_output("ERROR: Unsupported URL"),
            ErrorKind::Unsupported
        );
    }

    #[test]
    fn redacts_cookie_values_but_keeps_other_lines() {
        let out = redact_secrets("Cookie: session=abc123secret\nordinary log line\ntoken=xyz");
        assert!(out.contains("Cookie=***"), "got: {out}");
        assert!(out.contains("ordinary log line"));
        assert!(!out.contains("abc123secret"));
        assert!(!out.contains("xyz"));
    }
}
