use crate::engine::EngineId;
use crate::error::{DlError, ErrorKind};
use serde::{Deserialize, Serialize};
use url::Url;

/// Platforms from spec §3. `Other` covers everything else both engines know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    YouTube,
    Instagram,
    Facebook,
    Twitter,
    TikTok,
    Reddit,
    Pinterest,
    Tenor,
    Bluesky,
    Tumblr,
    Imgur,
    Twitch,
    Vimeo,
    Dailymotion,
    SoundCloud,
    Bilibili,
    Threads,
    Other,
}

impl Platform {
    pub fn code(self) -> &'static str {
        match self {
            Platform::YouTube => "youtube",
            Platform::Instagram => "instagram",
            Platform::Facebook => "facebook",
            Platform::Twitter => "twitter",
            Platform::TikTok => "tiktok",
            Platform::Reddit => "reddit",
            Platform::Pinterest => "pinterest",
            Platform::Tenor => "tenor",
            Platform::Bluesky => "bluesky",
            Platform::Tumblr => "tumblr",
            Platform::Imgur => "imgur",
            Platform::Twitch => "twitch",
            Platform::Vimeo => "vimeo",
            Platform::Dailymotion => "dailymotion",
            Platform::SoundCloud => "soundcloud",
            Platform::Bilibili => "bilibili",
            Platform::Threads => "threads",
            Platform::Other => "other",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "youtube" => Platform::YouTube,
            "instagram" => Platform::Instagram,
            "facebook" => Platform::Facebook,
            "twitter" | "x" => Platform::Twitter,
            "tiktok" => Platform::TikTok,
            "reddit" => Platform::Reddit,
            "pinterest" => Platform::Pinterest,
            "tenor" => Platform::Tenor,
            "bluesky" => Platform::Bluesky,
            "tumblr" => Platform::Tumblr,
            "imgur" => Platform::Imgur,
            "twitch" => Platform::Twitch,
            "vimeo" => Platform::Vimeo,
            "dailymotion" => Platform::Dailymotion,
            "soundcloud" => Platform::SoundCloud,
            "bilibili" => Platform::Bilibili,
            "threads" => Platform::Threads,
            "other" => Platform::Other,
            _ => return None,
        })
    }
}

/// Folder/display name used under the default output root (spec §9).
pub fn platform_display_name(p: Platform) -> &'static str {
    match p {
        Platform::YouTube => "YouTube",
        Platform::Instagram => "Instagram",
        Platform::Facebook => "Facebook",
        Platform::Twitter => "X",
        Platform::TikTok => "TikTok",
        Platform::Reddit => "Reddit",
        Platform::Pinterest => "Pinterest",
        Platform::Tenor => "Tenor",
        Platform::Bluesky => "Bluesky",
        Platform::Tumblr => "Tumblr",
        Platform::Imgur => "Imgur",
        Platform::Twitch => "Twitch",
        Platform::Vimeo => "Vimeo",
        Platform::Dailymotion => "Dailymotion",
        Platform::SoundCloud => "SoundCloud",
        Platform::Bilibili => "Bilibili",
        Platform::Threads => "Threads",
        Platform::Other => "Other",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub platform: Platform,
    pub primary: Option<EngineId>,
    pub fallback: Option<EngineId>,
    /// False only for Threads (spec §3: no reliable engine support).
    pub supported: bool,
    pub note: Option<String>,
}

/// Accept only http/https URLs (spec §10).
pub fn validate_url(raw: &str) -> Result<Url, DlError> {
    let url = Url::parse(raw.trim()).map_err(|_| {
        DlError::with_message(ErrorKind::Unsupported, "That doesn't look like a link.")
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(DlError::with_message(
            ErrorKind::Unsupported,
            "Only http and https links are supported.",
        ));
    }
    Ok(url)
}

/// True when `host` is exactly `domain` or a true subdomain of it.
/// Never substring matching (spec §4): `youtube.com.evil.com` is not YouTube.
fn host_is(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn any_host(host: &str, domains: &[&str]) -> bool {
    domains.iter().any(|d| host_is(host, d))
}

fn mk_route(
    platform: Platform,
    primary: Option<EngineId>,
    fallback: Option<EngineId>,
) -> Route {
    Route {
        platform,
        primary,
        fallback,
        supported: primary.is_some(),
        note: None,
    }
}

/// The routing table (spec §3), kept in one place with a test per row.
pub fn route(raw_url: &str) -> Result<Route, DlError> {
    let url = validate_url(raw_url)?;
    let host = url.host_str().unwrap_or("").to_lowercase();
    let path = url.path().to_lowercase();
    let yt = EngineId::YtDlp;
    let gd = EngineId::GalleryDl;

    if any_host(&host, &["youtube.com", "youtu.be", "youtube-nocookie.com"]) {
        Ok(mk_route(Platform::YouTube, Some(yt), None))
    } else if any_host(&host, &["instagram.com"]) {
        Ok(mk_route(Platform::Instagram, Some(gd), Some(yt)))
    } else if any_host(&host, &["facebook.com", "fb.watch", "fb.com"]) {
        // Photo posts/albums go to gallery-dl; videos/reels to yt-dlp (§3).
        let is_photo = path.contains("/photo") || path.contains("/photos") || path.contains("/album");
        if is_photo {
            Ok(mk_route(Platform::Facebook, Some(gd), None))
        } else {
            Ok(mk_route(Platform::Facebook, Some(yt), Some(gd)))
        }
    } else if any_host(&host, &["x.com", "twitter.com"]) {
        Ok(mk_route(Platform::Twitter, Some(gd), Some(yt)))
    } else if any_host(&host, &["tiktok.com"]) {
        // vm.tiktok.com short links redirect to a video or a photo post;
        // gallery-dl primary copes with both, yt-dlp fallback covers video (>=§3 spirit).
        let is_photo = path.contains("/photo");
        if is_photo {
            Ok(mk_route(Platform::TikTok, Some(gd), None))
        } else if host_is(&host, "vm.tiktok.com") || host_is(&host, "vt.tiktok.com") {
            Ok(mk_route(Platform::TikTok, Some(gd), Some(yt)))
        } else {
            Ok(mk_route(Platform::TikTok, Some(yt), Some(gd)))
        }
    } else if any_host(&host, &["reddit.com", "redd.it"]) {
        if host_is(&host, "v.redd.it") {
            Ok(mk_route(Platform::Reddit, Some(yt), None))
        } else {
            Ok(mk_route(Platform::Reddit, Some(gd), Some(yt)))
        }
    } else if any_host(&host, &["pinterest.com", "pin.it"]) {
        Ok(mk_route(Platform::Pinterest, Some(gd), Some(yt)))
    } else if any_host(&host, &["tenor.com"]) {
        Ok(mk_route(Platform::Tenor, Some(gd), None))
    } else if any_host(&host, &["bsky.app"]) {
        Ok(mk_route(Platform::Bluesky, Some(gd), Some(yt)))
    } else if any_host(&host, &["tumblr.com"]) {
        Ok(mk_route(Platform::Tumblr, Some(gd), Some(yt)))
    } else if any_host(&host, &["imgur.com"]) {
        Ok(mk_route(Platform::Imgur, Some(gd), Some(yt)))
    } else if any_host(&host, &["twitch.tv"]) {
        Ok(mk_route(Platform::Twitch, Some(yt), None))
    } else if any_host(&host, &["vimeo.com"]) {
        Ok(mk_route(Platform::Vimeo, Some(yt), None))
    } else if any_host(&host, &["dailymotion.com", "dai.ly"]) {
        Ok(mk_route(Platform::Dailymotion, Some(yt), None))
    } else if any_host(&host, &["soundcloud.com"]) {
        Ok(mk_route(Platform::SoundCloud, Some(yt), None))
    } else if any_host(&host, &["bilibili.com"]) {
        Ok(mk_route(Platform::Bilibili, Some(yt), None))
    } else if any_host(&host, &["threads.net", "threads.com"]) {
        // §3: no reliable engine support — shown as unsupported.
        let mut r = mk_route(Platform::Threads, None, None);
        r.note = Some("Threads isn't supported by the download engines yet.".into());
        Ok(r)
    } else {
        Ok(mk_route(Platform::Other, Some(yt), Some(gd)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(url: &str, platform: Platform, primary: Option<EngineId>, fallback: Option<EngineId>) {
        let r = route(url).unwrap_or_else(|e| panic!("{url}: {e:?}"));
        assert_eq!(r.platform, platform, "{url}");
        assert_eq!(r.primary, primary, "{url}");
        assert_eq!(r.fallback, fallback, "{url}");
        assert_eq!(r.supported, primary.is_some(), "{url}");
    }

    #[test]
    fn every_spec_row() {
        let yt = Some(EngineId::YtDlp);
        let gd = Some(EngineId::GalleryDl);
        // YouTube + aliases
        check("https://www.youtube.com/watch?v=abc", Platform::YouTube, yt, None);
        check("https://youtu.be/abc", Platform::YouTube, yt, None);
        check("https://m.youtube.com/watch?v=abc", Platform::YouTube, yt, None);
        check("https://music.youtube.com/watch?v=abc", Platform::YouTube, yt, None);
        // Instagram
        check("https://www.instagram.com/p/xyz/", Platform::Instagram, gd, yt);
        check("https://www.instagram.com/reel/xyz/", Platform::Instagram, gd, yt);
        // Facebook video vs photos
        check("https://www.facebook.com/watch/?v=123", Platform::Facebook, yt, gd);
        check("https://fb.watch/abc123/", Platform::Facebook, yt, gd);
        check("https://www.facebook.com/photo/?fbid=1", Platform::Facebook, gd, None);
        check("https://www.facebook.com/user/albums/1/", Platform::Facebook, gd, None);
        // X
        check("https://x.com/user/status/1", Platform::Twitter, gd, yt);
        check("https://twitter.com/user/status/1", Platform::Twitter, gd, yt);
        // TikTok video vs photo
        check("https://www.tiktok.com/@u/video/1", Platform::TikTok, yt, gd);
        check("https://www.tiktok.com/@u/photo/1", Platform::TikTok, gd, None);
        check("https://vm.tiktok.com/abc/", Platform::TikTok, gd, yt);
        // Reddit
        check("https://www.reddit.com/r/x/comments/1/t/", Platform::Reddit, gd, yt);
        check("https://redd.it/abc", Platform::Reddit, gd, yt);
        check("https://v.redd.it/abc", Platform::Reddit, yt, None);
        // Pinterest + alias
        check("https://www.pinterest.com/pin/1/", Platform::Pinterest, gd, yt);
        check("https://pin.it/abc", Platform::Pinterest, gd, yt);
        // Tenor, Bluesky, Tumblr, Imgur
        check("https://tenor.com/view/cat-123", Platform::Tenor, gd, None);
        check("https://bsky.app/profile/u.bsky.social/post/1", Platform::Bluesky, gd, yt);
        check("https://u.tumblr.com/post/1", Platform::Tumblr, gd, yt);
        check("https://imgur.com/gallery/abc", Platform::Imgur, gd, yt);
        // yt-dlp-only video/audio sites
        check("https://www.twitch.tv/videos/1", Platform::Twitch, yt, None);
        check("https://vimeo.com/123", Platform::Vimeo, yt, None);
        check("https://www.dailymotion.com/video/x1", Platform::Dailymotion, yt, None);
        check("https://soundcloud.com/u/track", Platform::SoundCloud, yt, None);
        check("https://www.bilibili.com/video/BV1", Platform::Bilibili, yt, None);
        // Unknown site
        check("https://example.com/file", Platform::Other, yt, gd);
    }

    #[test]
    fn threads_is_unsupported() {
        let r = route("https://www.threads.net/t/abc").unwrap();
        assert_eq!(r.platform, Platform::Threads);
        assert!(!r.supported);
        assert!(r.note.is_some());
    }

    #[test]
    fn lookalike_hostnames_are_not_matched() {
        check("https://youtube.com.evil.com/watch?v=1", Platform::Other, Some(EngineId::YtDlp), Some(EngineId::GalleryDl));
        check("https://notyoutube.com/watch?v=1", Platform::Other, Some(EngineId::YtDlp), Some(EngineId::GalleryDl));
        check("https://evil-youtube.com/", Platform::Other, Some(EngineId::YtDlp), Some(EngineId::GalleryDl));
    }

    #[test]
    fn rejects_non_http_and_garbage() {
        assert!(route("ftp://youtube.com/watch?v=1").is_err());
        assert!(route("file:///C:/secret").is_err());
        assert!(route("not a url").is_err());
        assert!(route("").is_err());
        assert!(route("javascript:alert(1)").is_err());
    }

    #[test]
    fn platform_codes_round_trip() {
        for p in [
            Platform::YouTube, Platform::Instagram, Platform::Facebook, Platform::Twitter,
            Platform::TikTok, Platform::Reddit, Platform::Pinterest, Platform::Tenor,
            Platform::Bluesky, Platform::Tumblr, Platform::Imgur, Platform::Twitch,
            Platform::Vimeo, Platform::Dailymotion, Platform::SoundCloud,
            Platform::Bilibili, Platform::Threads, Platform::Other,
        ] {
            assert_eq!(Platform::from_code(p.code()), Some(p));
        }
    }
}
