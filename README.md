# Ninite

A Windows 11 desktop app for downloading videos, Shorts, reels, photos, carousels, GIFs, stories, and audio you can already view in your browser.

Paste or drag in one or more links. Ninite detects the site, checks what media is available, and lets you choose the exact resolution, audio-only format, thumbnail, or specific items from a gallery. All downloads run locally through [yt-dlp](https://github.com/yt-dlp/yt-dlp) and [gallery-dl](https://codeberg.org/mikf/gallery-dl)—no accounts, telemetry, or paywall/DRM bypasses.

![Ninite download view](docs/screenshots/download.png?v=3)

## Features

- **Auto-probe on paste:** Drop in links (or drag them onto the window) to automatically fetch available formats and gallery items.
- **Granular selection:** Pick exact video resolutions, *Audio only (MP3/M4A)*, or *Thumbnail* for videos, or check specific files from multi-item posts and galleries.
- **Real GIFs from X/Twitter:** Automatically converts X's `animated_gif` MP4s into actual `.gif` files using FFmpeg while keeping regular videos as MP4.
- **Persistent queue:** Saves your download queue in SQLite across restarts with automatic retries, per-site concurrency limits, and one-click retry for failed jobs.
- **Custom title bar & system tray:** Borderless window with in-app caption controls; closing minimizes Ninite to the tray with near-zero idle CPU usage while active downloads finish.
- **Themes:** Includes Light, Dark, and a hidden true-black AMOLED mode (click *Dark* five times in **Settings → Theme**).
- **Managed engines:** Automatically downloads, SHA-256 verifies, updates, and rolls back `yt-dlp`, `gallery-dl`, `FFmpeg`, and `Deno` from Settings.
- **Optional cookie auth:** Import a Netscape `cookies.txt` (encrypted at rest via Windows DPAPI) or pull cookies directly from Firefox for sites that require login.
- **Full CLI:** Includes `ninite.exe` for scripting and terminal workflows.

![Ninite history view](docs/screenshots/history.png?v=3)

## Supported Sites

| Platform | Supported Media | Primary Engine | Fallback | Login Required |
| --- | --- | --- | --- | --- |
| **YouTube** | Videos, Shorts, playlists, audio | yt-dlp | — | Age/restricted only |
| **Instagram** | Posts, carousels, reels, stories, highlights, profiles | gallery-dl | yt-dlp (reels) | Usually |
| **Facebook** | Videos, reels, photos, albums | yt-dlp / gallery-dl | gallery-dl | Often |
| **X / Twitter** | Images, videos, GIFs, profile media | gallery-dl | yt-dlp | Usually |
| **TikTok** | Videos, photo posts | yt-dlp / gallery-dl | gallery-dl / yt-dlp | Sometimes |
| **Reddit** | Images, galleries, `v.redd.it` videos | gallery-dl / yt-dlp | yt-dlp / gallery-dl | Sometimes |
| **Pinterest** | Pins, boards | gallery-dl | yt-dlp | Sometimes |
| **Tenor** | GIFs | gallery-dl | — | No |
| **Bluesky, Tumblr, Imgur** | Images and media | gallery-dl | yt-dlp | Sometimes |
| **Twitch, Vimeo, Dailymotion, SoundCloud, Bilibili** | Video and audio | yt-dlp | — | Sometimes |
| **Other sites** | Anything supported by the underlying engines | yt-dlp | gallery-dl | Varies |

*Note: Threads is marked unsupported due to unreliable upstream extraction.*

## Getting Started

1. Download `Ninite.exe` from the [latest release](https://github.com/NinoHYDRATE/ninite/releases/latest) (or build from source below) and launch the app.
2. On first run, Ninite downloads and verifies its required engines into `%LOCALAPPDATA%\Ninite\bin` (~350 MB, mostly FFmpeg and Deno).
3. Files save to `Downloads\MediaDownloader\<Platform>\<Creator>\` by default (changeable in **Settings**).

### Logging into Sites (Cookies)

For platforms like Instagram, Facebook, or X that restrict media behind a login, open **Settings → Site logins**:

- **Cookies file (recommended):** Export a Netscape `cookies.txt` using a browser extension such as *Get cookies.txt LOCALLY* and import it. Ninite encrypts the file with Windows DPAPI and only decrypts it temporarily while a job runs.
- **Firefox:** Reads cookies directly from your Firefox profile. (Chrome and Edge cookie extraction are omitted due to Windows app-bound encryption issues.)

## CLI Usage

`ninite.exe` exposes the same core engine from the command line:

```powershell
# Manage engines
ninite engines install | versions | check | update | rollback yt-dlp

# Inspect a URL
ninite route https://www.youtube.com/watch?v=…
ninite probe https://www.instagram.com/reel/…

# Download media
ninite download https://youtu.be/… --quality 1080
ninite download https://youtu.be/… --audio mp3          # or m4a
ninite download https://youtu.be/… --thumbnail
ninite download https://imgur.com/gallery/… --items 1,3
ninite download <url> --playlist
ninite download <url> --cookies cookies.txt
ninite download <url> --auth firefox

# Queue & history
ninite queue add <url>…
ninite queue list
ninite queue run
ninite history --platform youtube --search zoo
ninite retry <job-id>
ninite cancel <job-id>
```

Useful flags: `--out <dir>`, `--quality <height>`, `--limit <n>` (gallery-dl item limit), `--extra-arg <arg>` (repeatable; your own engine flags, always passed as separate argv items — never via a shell), `--bin-dir <dir>`, `--db <path>`.

## Building from Source

Prerequisites: Rust (stable), Node 20+, WebView2 (preinstalled on Windows 11), and a C compiler for rusqlite's bundled SQLite — the Visual Studio Build Tools (MSVC workload) are the recommended option on Windows.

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

The release app binary appears at `target\release\media-downloader-app.exe`; copy/rename it anywhere you like — it finds its data and engines under `%LOCALAPPDATA%\Ninite` regardless of where the exe lives. For development, `npm run dev` (Vite on `http://localhost:5173`) plus `cargo run -p media-downloader-app` runs the shell against the dev server. Dependencies are pinned by `Cargo.lock` and `app/package-lock.json`.

## How It Works

```
URL → validate (http/https) → route by hostname → probe
    → you pick resolution / audio / thumbnail / items
    → queue → engine process (no shell, `--` before URL, Job Object)
    → progress events → history (SQLite)
```

- **Engines are managed, not bundled:** official-release downloads are SHA-256-verified against the publishers' checksum files (fail-closed), kept outside the install folder, and updatable/rollback-able in Settings without rebuilding the app.
- **Routing** is a single data table with a test per platform row; the fallback engine runs only after `Unsupported`/`NoMedia` — never after login or rate-limit errors.
- **Cancellation kills the whole process tree** (Windows Job Object, including FFmpeg children), so closing or quitting never leaves orphans.
- **Security:** http/https only, minimal Tauri capabilities with a strict CSP (the webview cannot spawn processes — only Rust can), remote titles and usernames are treated as hostile and path-sanitized, secrets are redacted from logs.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| “A download engine is not installed yet.” | Settings → **Install engines** (first run does this automatically). |
| “The download engine is out of date…” | Settings → **Update engines**, then retry. |
| “This content needs you to be logged in…” | Add cookies for that platform in Settings, then retry. |
| “The site is asking us to slow down.” | Wait a few minutes and retry. |
| “A network problem interrupted…” | Check your connection; transient failures retry up to 3× automatically. |
| Window “disappeared” after closing | It's in the system tray — click its icon to restore, right-click → Quit to exit fully. |
| Job stuck after closing the app mid-download | Reopen it: interrupted jobs return to the queue automatically. |
| Garbled (non-ASCII) filenames | Filenames are forced UTF-8 and Windows-sanitized; check the file on disk rather than the log. |
| Raw engine output | Every failure has a *Details* toggle in Queue/History (cookie values redacted). |

## Project Layout

```
crates/core        routing, engine adapters, installer, queue, SQLite DB, cookies (DPAPI)
crates/cli         ninite.exe — thin CLI over the core
app/src-tauri      Tauri commands/events/tray (the webview cannot spawn processes)
app/src            React UI: Download / Queue / History / Settings
docs/screenshots   README screenshots
```

## License

MIT — see [LICENSE](LICENSE). Please respect the copyrights of the content you download and each platform's terms of service; this tool is for saving media you already have access to, for personal use.
