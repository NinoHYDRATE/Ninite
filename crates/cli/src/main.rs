//! Thin CLI front end for testing the core without the GUI (spec §4).
//!
//! Usage:
//!   ninite engines install [--force] | update | rollback <kind> | check | versions
//!   ninite route <url>
//!   ninite probe <url> [--auth file|firefox] [--cookies <cookies.txt>] [--extra-arg <arg>]...
//!   ninite download <url>... [--out <dir>] [--quality <height>] [--audio mp3|m4a]
//!                             [--playlist] [--limit <n>] [--auth file|firefox]
//!                             [--cookies <cookies.txt>] [--extra-arg <arg>]...
//!   media-dl queue list|run
//!   media-dl history [--search <text>] [--platform <code>]
//!   media-dl retry <job-id> | cancel <job-id>
//!
//! Global (anywhere): --bin-dir <dir> --db <path>

use media_downloader_core::db::{Db, JobState};
use media_downloader_core::engine::{AudioFormat, EngineId, Event, JobAuth, Request};
use media_downloader_core::error::{DlError, ErrorKind};
use media_downloader_core::installer::{self, EngineKind};
use media_downloader_core::paths::{data_dir, db_path, default_platform_dir};
use media_downloader_core::queue::{Queue, QueueSettings};
use media_downloader_core::routing::Platform;
use media_downloader_core::engine::engine_for;
use media_downloader_core::route;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Debug, Default)]
struct Args {
    positional: Vec<String>,
    out: Option<PathBuf>,
    quality: Option<u32>,
    audio: Option<AudioFormat>,
    playlist: bool,
    thumbnail: bool,
    items: Vec<usize>,
    limit: Option<usize>,
    auth: Option<String>,
    cookies: Option<PathBuf>,
    extra_args: Vec<String>,
    bin_dir: Option<PathBuf>,
    db: Option<PathBuf>,
    search: Option<String>,
    platform: Option<String>,
    force: bool,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].clone();
        i += 1;
        let value = |i: &mut usize| -> Result<String, String> {
            if i >= &mut argv.len() {
                return Err(format!("missing value for {arg}"));
            }
            let v = argv[*i].clone();
            *i += 1;
            Ok(v)
        };
        match arg.as_str() {
            "--out" => a.out = Some(PathBuf::from(value(&mut i)?)),
            "--quality" => {
                a.quality = Some(value(&mut i)?.parse().map_err(|_| "--quality needs a number")?)
            }
            "--audio" => {
                let v = value(&mut i)?;
                a.audio = Some(match v.as_str() {
                    "mp3" => AudioFormat::Mp3,
                    "m4a" => AudioFormat::M4a,
                    _ => return Err("--audio must be mp3 or m4a".into()),
                });
            }
            "--playlist" => a.playlist = true,
            "--thumbnail" => a.thumbnail = true,
            "--items" => {
                let v = value(&mut i)?;
                for part in v.split(',') {
                    let n: usize = part
                        .trim()
                        .parse()
                        .map_err(|_| "--items needs comma-separated item numbers")?;
                    a.items.push(n);
                }
            }
            "--limit" => {
                a.limit = Some(value(&mut i)?.parse().map_err(|_| "--limit needs a number")?)
            }
            "--auth" => a.auth = Some(value(&mut i)?),
            "--cookies" => a.cookies = Some(PathBuf::from(value(&mut i)?)),
            "--extra-arg" => a.extra_args.push(value(&mut i)?),
            "--bin-dir" => a.bin_dir = Some(PathBuf::from(value(&mut i)?)),
            "--db" => a.db = Some(PathBuf::from(value(&mut i)?)),
            "--search" => a.search = Some(value(&mut i)?),
            "--platform" => a.platform = Some(value(&mut i)?),
            "--force" => a.force = true,
            "-h" | "--help" => return Err("HELP".into()),
            other if other.starts_with("--") => return Err(format!("unknown flag {other}")),
            other => a.positional.push(other.to_string()),
        }
    }
    Ok(a)
}

fn bin_dir(args: &Args) -> PathBuf {
    args.bin_dir.clone().unwrap_or_else(installer::bin_dir)
}

fn prev_dir(args: &Args) -> PathBuf {
    bin_dir(args).join("../bin-prev")
}

fn open_queue(args: &Args) -> Result<Queue, DlError> {
    let db = Arc::new(Db::open(&args.db.clone().unwrap_or_else(db_path))?);
    let q = Queue::new(db, bin_dir(args), prev_dir(args));
    // Settings from the store (§8): concurrency has no upper cap.
    let mut s = QueueSettings::default();
    if let Ok(Some(v)) = q.db().get_setting("concurrency_global") {
        if let Ok(n) = v.parse() {
            s.concurrency_global = n;
        }
    }
    if let Ok(Some(v)) = q.db().get_setting("concurrency_per_platform") {
        if let Ok(n) = v.parse() {
            s.concurrency_per_platform = n;
        }
    }
    q.set_settings(s);
    Ok(q)
}

async fn ensure_engines(args: &Args) -> Result<(), DlError> {
    let bin = bin_dir(args);
    let prev = prev_dir(args);
    let missing = installer::missing_engines(&bin);
    if !missing.is_empty() {
        eprintln!("Installing download engines (first run)…");
        for kind in &missing {
            eprintln!("  {} …", kind.code());
            installer::install_engine(&bin, &prev, *kind).await?;
        }
        eprintln!("Engines installed.");
    }
    Ok(())
}

/// Apply --auth/--cookies to a request. `--cookies <file>` imports it into
/// the encrypted per-platform store (§7) and marks the job authenticated.
fn apply_auth(args: &Args, req: &mut Request, platform: Platform) -> Result<(), DlError> {
    if let Some(cookies) = &args.cookies {
        let store = media_downloader_core::cookies::CookieStore::default();
        store.store(platform, cookies)?;
        req.authenticated = true;
    }
    match args.auth.as_deref() {
        Some("firefox") => req.auth = JobAuth::Firefox,
        Some("file") => req.authenticated = true,
        Some(other) => {
            return Err(DlError::with_message(
                ErrorKind::Unsupported,
                format!("--auth must be file or firefox, got {other}"),
            ))
        }
        None => {}
    }
    Ok(())
}

fn build_request(args: &Args, url: &str, platform: Platform) -> Result<Request, DlError> {
    let out = args
        .out
        .clone()
        .unwrap_or_else(|| default_platform_dir(platform));
    let mut req = Request::new(url, out);
    req.max_height = args.quality;
    req.audio_only = args.audio;
    req.playlist = args.playlist;
    req.thumbnail_only = args.thumbnail;
    req.item_indices = args.items.clone();
    req.item_limit = args.limit;
    req.extra_args = args.extra_args.clone();
    apply_auth(args, &mut req, platform)?;
    Ok(req)
}

async fn cmd_engines(args: &Args, rest: &[String]) -> Result<(), DlError> {
    let bin = bin_dir(args);
    let prev = prev_dir(args);
    match rest.first().map(|s| s.as_str()) {
        Some("install") => {
            if args.force {
                for kind in EngineKind::all() {
                    eprintln!("Installing {}…", kind.code());
                    installer::install_engine(&bin, &prev, kind).await?;
                }
            } else {
                let done = installer::install_missing(&bin, &prev).await?;
                if done.is_empty() {
                    println!("All engines already installed.");
                }
            }
            print_versions(&bin).await;
            Ok(())
        }
        Some("update") => {
            for kind in EngineKind::all() {
                match installer::update_engine(&bin, &prev, kind).await? {
                    true => println!("{} updated", kind.code()),
                    false => println!("{} up to date", kind.code()),
                }
            }
            Ok(())
        }
        Some("check") => {
            for kind in EngineKind::all() {
                match installer::update_available(&bin, kind).await? {
                    Some(tag) => println!("{}: update available ({tag})", kind.code()),
                    None => println!("{}: up to date", kind.code()),
                }
            }
            Ok(())
        }
        Some("rollback") => {
            let kind_name = rest.get(1).cloned().unwrap_or_else(|| "yt-dlp".into());
            let kind = EngineKind::from_code(&kind_name).ok_or_else(|| {
                DlError::with_message(ErrorKind::Unsupported, format!("unknown engine {kind_name}"))
            })?;
            installer::rollback(&bin, &prev, kind)?;
            println!("{kind_name} rolled back");
            Ok(())
        }
        Some("versions") | None => {
            print_versions(&bin).await;
            Ok(())
        }
        Some(other) => Err(DlError::with_message(
            ErrorKind::Unsupported,
            format!("unknown engines subcommand {other}"),
        )),
    }
}

async fn print_versions(bin: &std::path::Path) {
    let versions = installer::installed_versions(bin).await;
    let manifest = installer::Manifest::load(bin);
    for kind in EngineKind::all() {
        let code = kind.code();
        match versions.get(code).and_then(|v| v.as_deref()) {
            Some(v) if !v.is_empty() => {
                let tag = manifest
                    .engines
                    .get(code)
                    .map(|r| r.tag.as_str())
                    .unwrap_or("");
                if tag.is_empty() {
                    println!("{code}: {v}");
                } else {
                    println!("{code}: {v} (release {tag})");
                }
            }
            _ => println!("{code}: not installed"),
        }
    }
}

async fn cmd_probe(args: &Args, url: &str) -> Result<(), DlError> {
    ensure_engines(args).await?;
    let r = route(url)?;
    if !r.supported {
        return Err(DlError::with_message(ErrorKind::Unsupported, r.note.unwrap_or_default()));
    }
    let mut req = build_request(args, url, r.platform)?;
    // Probe does not need a real output dir, but keep the contract.
    if req.output_dir.as_os_str().is_empty() {
        req.output_dir = std::env::temp_dir();
    }
    let engine = engine_for(r.primary.unwrap(), &bin_dir(args));
    let info = engine.probe(&req).await?;
    let mut heights: Vec<u32> = info.formats.iter().filter_map(|f| f.height).collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();
    println!(
        "{}",
        serde_json::json!({
            "platform": r.platform.code(),
            "engine": r.primary.unwrap().code(),
            "fallback": r.fallback.map(|f| f.code()),
            "title": info.title,
            "uploader": info.uploader,
            "thumbnail": info.thumbnail,
            "item_count": info.item_count,
            "is_playlist": info.is_playlist,
            "is_audio": info.is_audio,
            "is_video": info.is_video,
            "kind": info.kind,
            "items": info.items,
            "heights": heights,
            "formats": info.formats,
            "url": info.url,
        })
    );
    Ok(())
}

fn print_event(ev: &QueueEventPrint) {
    match &ev.event {
        Event::Progress { downloaded, total, estimate, speed, eta } => {
            let tot: Option<u64> = (*total).or(*estimate);
            let pct = match (downloaded, tot) {
                (Some(d), Some(t)) if t > 0 => format!(" {:.1}%", (*d as f64 / t as f64) * 100.0),
                _ => String::new(),
            };
            let spd = speed.map(|s| format!(" {} B/s", s as u64)).unwrap_or_default();
            let eta_s = eta.map(|e| format!(" ETA {e}s")).unwrap_or_default();
            eprintln!("[{}] downloading{pct}{spd}{eta_s}", ev.job_id_short);
        }
        Event::File(p) => eprintln!("[{}] saved {}", ev.job_id_short, p.display()),
        Event::FilesDone { count } => eprintln!("[{}] {count} file(s) done", ev.job_id_short),
        Event::Log(line) => eprintln!("[{}] {line}", ev.job_id_short),
    }
}

struct QueueEventPrint {
    job_id_short: String,
    event: Event,
}

async fn cmd_download(args: &Args, urls: &[String]) -> Result<(), DlError> {
    ensure_engines(args).await?;
    media_downloader_core::cookies::CookieStore::cleanup_temp_leftovers_at_startup();
    let queue = Arc::new(open_queue(args)?);
    let mut job_ids = Vec::new();
    for url in urls {
        let r = route(url)?;
        if !r.supported {
            return Err(DlError::with_message(
                ErrorKind::Unsupported,
                r.note.unwrap_or_else(|| "This link isn't supported.".into()),
            ));
        }
        let req = build_request(args, url, r.platform)?;
        let id = queue.enqueue(&req)?;
        job_ids.push(id);
    }
    let (tx, mut rx) =
        mpsc::channel::<media_downloader_core::queue::QueueEvent>(256);
    let printer = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            print_event(&QueueEventPrint {
                job_id_short: ev.job_id.chars().take(8).collect(),
                event: ev.event,
            });
        }
    });
    let res = queue.run_all(tx).await;
    let _ = printer.await;
    res?;
    // Summarize like a testing harness would (§12 smoke table source).
    let mut summary = Vec::new();
    let mut any_failed = false;
    for id in &job_ids {
        match queue.db().get_job(id)? {
            Some(job) => {
                if job.state != JobState::Done {
                    any_failed = true;
                }
                summary.push(serde_json::json!({
                    "job_id": job.id,
                    "url": job.url,
                    "platform": job.platform,
                    "engine": job.engine,
                    "state": job.state.code(),
                    "error": job.error_code,
                    "files": job.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
                }));
            }
            None => any_failed = true,
        }
    }
    println!("{}", serde_json::json!({ "jobs": summary }));
    if any_failed {
        return Err(DlError::new(ErrorKind::Unknown)
            .with_detail("one or more downloads failed; see the summary above"));
    }
    Ok(())
}

async fn cmd_queue(args: &Args, rest: &[String]) -> Result<(), DlError> {
    let queue = open_queue(args)?;
    match rest.first().map(|s| s.as_str()) {
        Some("list") | None => {
            for j in queue.db().list_jobs()? {
                println!(
                    "{} {:?} {} {} {}",
                    j.id.chars().take(8).collect::<String>(),
                    j.state,
                    j.platform,
                    j.engine,
                    j.url
                );
            }
            Ok(())
        }
        Some("add") => {
            if rest.len() < 2 {
                return Err(DlError::with_message(
                    ErrorKind::Unsupported,
                    "queue add needs at least one URL",
                ));
            }
            for url in &rest[1..] {
                let r = route(url)?;
                if !r.supported {
                    return Err(DlError::with_message(
                        ErrorKind::Unsupported,
                        r.note.unwrap_or_else(|| "This link isn't supported.".into()),
                    ));
                }
                let req = build_request(args, url, r.platform)?;
                let id = queue.enqueue(&req)?;
                println!("{id} queued {url}");
            }
            Ok(())
        }
        Some("run") => {
            ensure_engines(args).await?;
            let queue = Arc::new(queue);
            let (tx, mut rx) =
                mpsc::channel::<media_downloader_core::queue::QueueEvent>(256);
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    print_event(&QueueEventPrint {
                        job_id_short: ev.job_id.chars().take(8).collect(),
                        event: ev.event,
                    });
                }
            });
            let res = queue.run_all(tx).await;
            let _ = printer.await;
            res
        }
        Some(other) => Err(DlError::with_message(
            ErrorKind::Unsupported,
            format!("unknown queue subcommand {other}"),
        )),
    }
}

async fn run() -> Result<(), DlError> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&argv).map_err(|e| {
        DlError::with_message(ErrorKind::Unsupported, format!("{e}\n{USAGE}"))
    })?;
    let Some(cmd) = args.positional.first() else {
        return Err(DlError::with_message(ErrorKind::Unsupported, USAGE));
    };
    match cmd.as_str() {
        "engines" => cmd_engines(&args, &args.positional[1..]).await,
        "route" => {
            let url = args.positional.get(1).cloned().ok_or_else(|| {
                DlError::with_message(ErrorKind::Unsupported, "route needs a URL")
            })?;
            let r = route(&url)?;
            println!(
                "{}",
                serde_json::json!({
                    "platform": r.platform.code(),
                    "primary": r.primary.map(|e| e.code()),
                    "fallback": r.fallback.map(|e| e.code()),
                    "supported": r.supported,
                    "note": r.note,
                })
            );
            if !r.supported {
                return Err(DlError::with_message(ErrorKind::Unsupported, r.note.unwrap_or_default()));
            }
            Ok(())
        }
        "probe" => {
            let url = args.positional.get(1).cloned().ok_or_else(|| {
                DlError::with_message(ErrorKind::Unsupported, "probe needs a URL")
            })?;
            cmd_probe(&args, &url).await
        }
        "download" => {
            if args.positional.len() < 2 {
                return Err(DlError::with_message(ErrorKind::Unsupported, "download needs at least one URL"));
            }
            cmd_download(&args, &args.positional[1..]).await
        }
        "queue" => cmd_queue(&args, &args.positional[1..]).await,
        "history" => {
            let queue = open_queue(&args)?;
            let jobs = queue
                .db()
                .history(args.search.as_deref(), args.platform.as_deref())?;
            let mut map: HashMap<String, String> = HashMap::new();
            let _ = &mut map;
            println!(
                "{}",
                serde_json::to_string_pretty(&jobs).unwrap_or_default()
            );
            Ok(())
        }
        "retry" | "cancel" => {
            let queue = open_queue(&args)?;
            let id = args.positional.get(1).cloned().ok_or_else(|| {
                DlError::with_message(ErrorKind::Unsupported, format!("{cmd} needs a job id"))
            })?;
            // Resolve the short (8-char) ids printed by `queue list`.
            let full = resolve_job_id(queue.db(), &id).ok_or_else(|| {
                DlError::with_message(ErrorKind::Unknown, format!("no job matching {id}"))
            })?;
            if cmd == "retry" {
                queue.retry(&full)?;
                println!("{full} queued");
            } else {
                // CLI cancel affects queued jobs persisted in the DB; a job
                // running in another process is stopped by its own
                // CancellationToken via the GUI/queue API (§5).
                queue.cancel(&full).await?;
                println!("{full} cancelled (if queued)");
            }
            Ok(())
        }
        other => Err(DlError::with_message(
            ErrorKind::Unsupported,
            format!("unknown command {other}\n{USAGE}"),
        )),
    }
}

fn resolve_job_id(db: &Db, prefix_or_full: &str) -> Option<String> {
    if db.get_job(prefix_or_full).ok().flatten().is_some() {
        return Some(prefix_or_full.to_string());
    }
    db.list_jobs()
        .ok()?
        .into_iter()
        .find(|j| j.id.starts_with(prefix_or_full))
        .map(|j| j.id)
}

const USAGE: &str = "Commands: engines install|update|check|rollback|versions | route <url> | probe <url> | \
download <url>... [--out DIR] [--quality N] [--audio mp3|m4a] [--playlist] [--thumbnail] [--items 1,3] [--limit N] \
[--auth file|firefox] [--cookies FILE] [--extra-arg ARG]... | queue add <url>...|list|run | \
history [--search TEXT] [--platform CODE] | retry <job-id> | cancel <job-id>   \
Global: --bin-dir DIR --db PATH";

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("{}\nNext: {}", e.message, e.action);
        if let Some(d) = &e.detail {
            if !d.is_empty() {
                eprintln!("Details:\n{d}");
            }
        }
        std::process::exit(1);
    }
    // Silence unused-import noise tied to re-exports used in docs text.
    let _ = EngineId::YtDlp;
    let _ = data_dir();
}
