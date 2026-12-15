# Ninite

A Windows 11 desktop app for downloading media you can already view in your
browser — videos, Shorts, reels, photos, carousels, GIFs, stories and audio —
to an organized folder on your own PC.

Paste one or more links and Ninite detects the platform, probes what’s
actually there, and lets you pick the exact resolution, audio-only, a
thumbnail, or individual items from a gallery. No custom scrapers: all
extraction goes through [yt-dlp](https://github.com/yt-dlp/yt-dlp) and
[gallery-dl](https://codeberg.org/mikf/gallery-dl), running as managed
subprocesses. No telemetry, no accounts, no DRM or paywall circumvention.

![Ninite download view](docs/screenshots/download.png)

## Features

- **Auto-probe on paste** — drop in links (or drag them onto the window) and
  each one is probed automatically, with a small pulsing activity bar while
  it works.
- **Real choices, not guesses** — YouTube-style videos offer the actual
  resolution list from the source, plus *Audio only (MP3/M4A)* and
  *Thumbnail* options. Galleries and posts list every item (filename, kind,
  dimensions, duration) with checkboxes — download only what you pick.
- **GIF posts become real GIFs** — X/Twitter serves GIFs as MP4; Ninite
  detects `animated_gif` posts and converts them to animated `.gif` files
  with the bundled FFmpeg. Video posts stay high-quality MP4.
- **Batch queue that survives restarts** — persisted in SQLite with
  per-platform concurrency limits, transient-error retries with backoff,
  and one-click retry. ✓ Done / ✗ Failed states at a glance.
- **Tray-resident** — closing the window minimizes to the system tray
  (zero CPU while idle); tray menu opens or quits for real.
- **Three themes** — Dark, Light, and a hidden true-black AMOLED theme
  (click *Dark* five times in Settings → Theme to reveal it).
- **Verified engine management** — yt-dlp, gallery-dl, FFmpeg and Deno are
  downloaded on first run from their official releases, SHA-256-verified
  before anything runs, and can be updated/rolled back from Settings.
- **Cookie-based login** — import a Netscape `cookies.txt` (stored DPAPI-
  encrypted, decrypted only during a job) or read cookies from Firefox, per
  platform. Never asks for a password.
- **CLI included** — the same core as `ninite.exe` for scripting and testing.

![Ninite queue view](docs/screenshots/queue.png)

## Supported platforms

Routing is by parsed hostname (exact/subdomain only, never substrings),
with engine fallback where sensible:

| Platform | Content | Primary engine | Fallback | Login |
|---|---|---|---|---|
| YouTube | Videos, Shorts, playlists, audio | yt-dlp | — | Restricted only |
| Instagram | Posts, carousels, reels, stories, highlights, profiles | gallery-dl | yt-dlp (reels) | Usually |
| Facebook | Videos, reels | yt-dlp | gallery-dl | Often |
| Facebook | Photos, albums | gallery-dl | — | Often |
| X / Twitter | Images, videos, GIFs, profile media | gallery-dl | yt-dlp | Usually |
| TikTok | Videos | yt-dlp | gallery-dl | Sometimes |
| TikTok | Photo posts | gallery-dl | — | Sometimes |
| Reddit | Images, galleries | gallery-dl | yt-dlp | Sometimes |
| Reddit | `v.redd.it` video | yt-dlp | — | Sometimes |
| Pinterest | Pins, boards | gallery-dl | yt-dlp | Sometimes |
| Tenor | GIFs | gallery-dl | — | No |
| Bluesky, Tumblr, Imgur | Images and media | gallery-dl | yt-dlp | Sometimes |
| Twitch, Vimeo, Dailymotion, SoundCloud, Bilibili | Video/audio | yt-dlp | — | Sometimes |
| Anything else | Whatever the engines support | yt-dlp | gallery-dl | Varies |

Verified live during development: YouTube (merged audio+video, resolutions,
audio-only, thumbnails), X (video and GIF posts), Tenor GIFs, Imgur galleries
(incl. item picking). Threads has no reliable engine support and is shown as
unsupported.

## Quick start

Build from source (see below), run the app, and on first launch it downloads
and checksum-verifies its engines into `%LOCALAPPDATA%\Ninite\bin`
(~350 MB — mostly FFmpeg’s libraries and Deno, needed for YouTube’s JS
challenges and audio merging). Downloads land in
`Downloads\MediaDownloader\<Platform>\<Creator>\` by default; change the
folder in Settings with the folder picker.

> Only download content you have the right to save, and respect each
> platform’s terms and creators’ copyrights.

## Build

Prerequisites: Rust (stable), Node 20+, WebView2 (preinstalled on Windows
11), and a C compiler for rusqlite’s bundled SQLite — the Visual Studio
Build Tools (MSVC workload) are the recommended option on Windows.

```powershell
git clone https://github.com/NinoHYDRATE/ninite.git
cd ninite

cargo test                                        # core test suite
cargo clippy --all-targets -- -D warnings         # lint everything

cd app
npm install
npm run build                                     # typecheck + Vite build

cd ..
cargo build --release -p media-downloader-app     # desktop app
cargo build --release -p media-downloader-cli     # CLI (ninite.exe)
```

The release app binary appears at `target\release\media-downloader-app.exe`;
copy/rename it anywhere you like — it finds its data and engines under
`%LOCALAPPDATA%\Ninite` regardless of where the exe lives. For development,
`npm run dev` (Vite on `http://localhost:5173`) plus
`cargo run -p media-downloader-app` runs the shell against the dev server.

Dependencies are pinned by `Cargo.lock` and `app/package-lock.json`.

## Usage

1. Paste one or more links (drag-and-drop onto the window works too).
2. Each link probes automatically: videos show a resolution/audio/thumbnail
   selector; galleries and posts show an item checklist.
3. Pick what you want, hit **Download**, and follow progress in the Queue.
   Closing the window parks it in the tray; downloads already running
   continue, the queue survives restarts.

### CLI

```powershell
ninite engines install | versions | check | update | rollback yt-dlp
ninite route    https://www.youtube.com/watch?v=…
ninite probe    https://www.instagram.com/reel/…       # formats, kind, items as JSON
ninite download https://youtu.be/… --quality 1080      # merged video+audio
ninite download https://youtu.be/… --audio mp3         # or --audio m4a
ninite download https://youtu.be/… --thumbnail         # just the thumbnail image
ninite download https://imgur.com/gallery/… --items 1,3
ninite download <url> --playlist
ninite download <url> --cookies cookies.txt            # import + use cookies
ninite download <url> --auth firefox                   # cookies from Firefox
ninite queue add <url>… ; ninite queue list ; ninite queue run
ninite history --platform youtube --search zoo
ninite retry <job-id> ; ninite cancel <job-id>
```

Useful flags: `--out <dir>`, `--quality <height>`, `--limit <n>`
(gallery-dl item limit), `--extra-arg <arg>` (repeatable; your own engine
flags, always passed as separate argv items — never via a shell),
`--bin-dir <dir>`, `--db <path>`.

## Cookies / logging in

Some sites only show media to logged-in accounts (usually Instagram, often
Facebook/X). Per platform, in **Settings → Site logins**:

1. **Cookies file (default)** — export a Netscape `cookies.txt` from your
   browser with an extension such as “Get cookies.txt LOCALLY”, paste the
   file path and choose *Import*. It is encrypted with Windows DPAPI at
   rest, decrypted to a temp file only while a download runs, then deleted
   (leftovers are cleaned at startup).
2. **Firefox** — reads cookies directly from Firefox
   (`--cookies-from-browser firefox`). Chrome/Edge cookie reading is
   deliberately not used; their cookie encryption commonly breaks it.

Ninite never asks for your password and never logs or sends cookies
anywhere. Authenticated Instagram downloads run one at a time with a pause
between them.

## How it works

```
URL → validate (http/https) → route by hostname → probe
    → you pick resolution / audio / thumbnail / items
    → queue → engine process (no shell, `--` before URL, Job Object)
    → progress events → history (SQLite)
```

- **Engines are managed, not bundled:** official-release downloads are
  SHA-256-verified against the publishers’ checksum files (fail-closed),
  kept outside the install folder, and updatable/rollback-able in Settings
  without rebuilding the app.
- **Routing** is a single data table with a test per platform row; the
  fallback engine runs only after `Unsupported`/`NoMedia` — never after
  login or rate-limit errors.
- **Cancellation kills the whole process tree** (Windows Job Object,
  including FFmpeg children), so closing or quitting never leaves orphans.
- **Security:** http/https only, minimal Tauri capabilities with a strict
  CSP (the webview cannot spawn processes — only Rust can), remote titles
  and usernames are treated as hostile and path-sanitized, secrets are
  redacted from logs.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| “A download engine is not installed yet.” | Settings → **Install engines** (first run does this automatically). |
| “The download engine is out of date…” | Settings → **Update engines**, then retry. |
| “This content needs you to be logged in…” | Add cookies for that platform in Settings, then retry. |
| “The site is asking us to slow down.” | Wait a few minutes and retry. |
| “A network problem interrupted…” | Check your connection; transient failures retry up to 3× automatically. |
| Window “disappeared” after closing | It’s in the system tray — click its icon to restore, right-click → Quit to exit fully. |
| Job stuck after closing the app mid-download | Reopen it: interrupted jobs return to the queue automatically. |
| Garbled (non-ASCII) filenames | Filenames are forced UTF-8 and Windows-sanitized; check the file on disk rather than the log. |
| Raw engine output | Every failure has a *Details* toggle in Queue/History (cookie values redacted). |

## Project layout

```
crates/core        routing, engine adapters, installer, queue, SQLite DB, cookies (DPAPI)
crates/cli         ninite.exe — thin CLI over the core
app/src-tauri      Tauri commands/events/tray (the webview cannot spawn processes)
app/src            React UI: Download / Queue / History / Settings
docs/screenshots   README screenshots
```

Design decisions, spec deviations and verification notes are recorded in
[DECISIONS.md](DECISIONS.md).

## License

MIT — see [LICENSE](LICENSE). Please respect the copyrights of the content
you download and each platform’s terms of service; this tool is for saving
media you already have access to, for personal use.
