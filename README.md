# Ninite

A Windows 11 desktop app (Tauri 2 + Rust core + React) for downloading
media you can already view in your browser: YouTube videos/Shorts/playlists
and audio, Instagram posts/carousels/reels/stories/highlights, Facebook
videos and photos, X posts, TikTok, Reddit, Pinterest, Tenor GIFs,
Bluesky/Tumblr/Imgur, Twitch, Vimeo, Dailymotion, SoundCloud, Bilibili —
plus anything else yt-dlp or gallery-dl supports. No custom scrapers:
yt-dlp and gallery-dl do all extraction. Single user, own PC, no telemetry,
no DRM/paywall circumvention.

## How it works

```
URL → validate (http/https) → route by hostname → probe (preview)
    → you confirm format/quality/playlist → queue → engine process
    → progress events → history (SQLite)
```

- Engines (yt-dlp, gallery-dl, FFmpeg/ffprobe, Deno) live in
  `%LOCALAPPDATA%\Ninite\bin`, downloaded on first run from their official
  releases and **verified against published SHA-256 checksums** — a
  mismatch installs nothing. Settings can check for updates, update, and
  roll back to the previous binary.
- Downloads go to `Downloads\MediaDownloader\<Platform>\<Creator>\` by
  default (changeable in Settings).
- The queue persists in SQLite: jobs interrupted by closing/killing the
  app come back as queued. Cancelling kills the engine's whole process
  tree (Windows Job Object), including FFmpeg children.
- Threads is shown as unsupported (neither engine handles it reliably).

## Build

Prerequisites: Rust (stable), Node 20+, and a C compiler for rusqlite's
bundled SQLite — Visual Studio Build Tools (MSVC workload) is the
recommended one on Windows. WebView2 comes with Windows 11.

```powershell
# core + CLI (cargo test / clippy cover these by default at the root)
cargo test
cargo clippy --all-targets -- -D warnings   # add -p media-downloader-app for the shell

# frontend
cd app
npm install
npm run build        # tsc --noEmit + vite build

# desktop app (dev binary; release in target/release)
cargo build --release -p media-downloader-app

# or run it during development
cd app && npm run dev        # Vite on http://localhost:5173
cargo run -p media-downloader-app
```

Engine versions, requirements and every spec deviation are recorded in
`DECISIONS.md`. Dependencies are pinned by `Cargo.lock` /
`app/package-lock.json`.

## CLI (same core, handy for testing)

```powershell
cargo build -p media-downloader-cli     # produces target\debug\ninite.exe

ninite engines install                    # first run also auto-installs
ninite engines versions | check | update | rollback yt-dlp
ninite route  https://www.youtube.com/watch?v=…
ninite probe  https://www.instagram.com/reel/…
ninite download https://youtu.be/… --quality 1080            # merged video+audio
ninite download https://youtu.be/… --audio mp3               # or --audio m4a
ninite download <url> --playlist                              # confirm includes all items
ninite download <url> --cookies cookies.txt                   # import + use cookies
ninite download <url> --auth firefox                          # cookies from Firefox
ninite queue add <url>…; ninite queue list; ninite queue run
ninite history --platform youtube --search zoo
ninite retry <job-id>; ninite cancel <job-id>
```

Useful flags: `--out <dir>`, `--quality <height>` (e.g. `720`),
`--limit <n>` (gallery-dl item limit for profiles/boards),
`--extra-arg <arg>` (repeatable, your own engine flags),
`--bin-dir <dir>`, `--db <path>`.

## Cookies / logging in

Some sites only show media to logged-in accounts (usually Instagram,
often Facebook/X). Two methods, per platform, in **Settings → Site
logins**:

1. **Cookies file (default)** — export a Netscape `cookies.txt` from your
   browser with an extension such as “Get cookies.txt LOCALLY”, then
   paste the file path and choose *Import*. The file is encrypted with
   Windows DPAPI, decrypted to a temp file only while a download runs,
   then deleted.
2. **Firefox** — reads cookies directly from Firefox
   (`--cookies-from-browser firefox`). Chrome/Edge cookie reading is
   deliberately not used; their encryption commonly breaks it.

Ninite never asks for your password and never logs or sends cookies
anywhere. Authenticated Instagram downloads run one at a time with a
pause between them.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| “A download engine is not installed yet.” | Settings → **Install engines** (first run does this automatically). |
| “The download engine is out of date…” | Settings → **Update engines**, then retry. (The queue also offers one automatic update-and-retry.) |
| “This content needs you to be logged in…” | Add cookies for that platform in Settings, then retry. |
| “The site is asking us to slow down.” | Wait a few minutes and retry. |
| “A network problem interrupted…” | Check your connection; transient failures retry up to 3× automatically. |
| Nothing happens after closing the app mid-download | Reopen it: interrupted jobs return to the queue, and orphan engine processes are killed via a Job Object. |
| Garbled (non-ASCII) filenames | Filenames are forced UTF-8 (`--encoding utf-8`) and Windows-sanitized; check the file on disk rather than the log. |
| Raw engine output | Every failure has a *Details* toggle in Queue/History (cookie values redacted). |

## Project layout

```
crates/core      routing, engine adapters, installer, queue, SQLite DB, cookies (DPAPI)
crates/cli       ninite.exe — thin CLI over the core
app/src-tauri    Tauri commands/events (the webview cannot spawn processes)
app/src          React UI: Download / Queue / History / Settings
```

See `DECISIONS.md` for the full list of departures from the original
build specification and `target/release/` for local release binaries.
