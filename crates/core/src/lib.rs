//! Media Downloader core: routing, engine adapters (yt-dlp / gallery-dl),
//! queue, SQLite storage, engine installer and cookie handling.
//! Everything GUI-independent lives here so `crates/cli` and the tests can
//! exercise it without Tauri (spec §4).

pub mod cookies;
pub mod db;
pub mod engine;
pub mod error;
pub mod gallery_dl;
pub mod installer;
pub mod queue;
pub mod paths;
pub mod proc;
pub mod routing;
pub mod yt_dlp;

pub use engine::{
    AudioFormat, Engine, EngineId, Event, JobAuth, MediaInfo, MediaKind, ProbeItem, Request,
};
pub use error::{DlError, ErrorKind};
pub use routing::{platform_display_name, route, validate_url, Platform, Route};
