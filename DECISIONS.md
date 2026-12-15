# Decisions — departures from the build specification

Every departure from `Media Downloader Build Specification.md`, per §0/§13.
The app was renamed **Ninite** at the user's request on 12 Dec 2026.

## UI changes (user request, 13 Dec 2026)

- **Queue is active-only; History keeps everything.** The Queue tab
  filters out terminal jobs (done/failed/cancelled live in History).
  Queue and History rows gained a low-res thumbnail column: 160px
  JPEG posters generated once per job with FFmpeg and cached in
  `%LOCALAPPDATA%\Ninite\thumbs\` (data-URI from the backend, generated
  lazily when a row scrolls into view; **Clear thumbnail cache** in
  Settings shows size and wipes it). Job titles are persisted
  (`jobs.title`, learned at probe time) and shown instead of the raw
  URL, with a chain-icon button copying the original link
  (`tauri-plugin-clipboard-manager`, write-text permission only);
  older jobs without a stored title fall back to the URL until re-run.

- **Close minimizes to the system tray** (Tauri `tray-icon` feature):
  the window Close button hides instead of quitting; tray left-click
  toggles visibility, tray menu has Open Ninite / Quit Ninite (Quit sets
  a quitting flag so the close is allowed through). While hidden, the
  frontend pauses its 4s queue polling and clipboard watcher
  (`document.hidden` guard, refreshes on return) — measured 0.000s CPU
  over 5s hidden. Tray toggling filters `button_state == Up` (Click
  fires on press *and* release; toggling on both made the window flash
  and vanish). Tray-icon automation was flaky (icon lives in the
  notification overflow and exposes no named UIA element there), so
  tray-click/Quit paths are implemented with the standard Tauri tray
  API but were not click-verified end-to-end.

- **Per-item picker for gallery-dl probes:** items are listed with
  checkboxes (filename, kind, dimensions, duration) and only the
  selected indices download (`--range 1,3` via `Request.item_indices`;
  CLI `--items 1,3`). `item_count` now counts media items only
  (message entries excluded — a single-media tweet is 1 item, not 2).
  Directory-style extractors (Imgur albums) return no media with `-j`,
  so the probe falls back to one range-capped `-J` resolve pass to
  enumerate items; media entries are identified by gallery-dl
  message-type 3 with a direct `extension` field.
- **X/Twitter GIF posts convert to real .gif:** gallery-dl metadata
  distinguishes `animated_gif` from `video` (both served as MP4);
  single-status GIF posts are converted with the bundled FFmpeg
  (palette pass, max 480px wide) and the MP4 replaced. Video posts
  stay MP4. Verified live on a GIF tweet (GIF89a out) and a video tweet.
- **Thumbnail choice** in the resolution/audio selector (yt-dlp videos
  with a probe thumbnail): downloads the thumbnail image to
  `<Output>/<Uploader>/<Title> [<id>].jpg` (sanitized, `maxresdefault`
  falling back to `hqdefault` on 404). Implemented in the yt-dlp adapter
  (`Request.thumbnail_only`); gallery-dl rejects it as Unsupported so a
  gallery-primary job can fall back to yt-dlp, but yt-dlp never falls
  back for thumbnails (that would download the whole media). CLI:
  `ninite download <url> --thumbnail`. Failed jobs also show a red
  ✗ Failed (mirroring ✓ Done) in Queue and History.

- **Queue/History tables use fixed layout** with explicit column widths
  (`<colgroup>`); only link/file-path cells wrap anywhere, short columns
  (platform/state/actions) are nowrap — an earlier blanket
  `overflow-wrap:anywhere` on all cells let long URLs squeeze them.
  Finished jobs show a green **✓ Done** instead of the word "done" plus
  a stale 100% in Progress (terminal rows show "—" there).

- **Installed at `E:\Others\Ninite\Ninite.exe`** (with `app.ico` beside
  it); Desktop + Start Menu shortcuts point there and use `app.ico` as
  their icon. The icon was regenerated to match the in-app logo
  (rose→amber gradient squircle + white download arrow) and is also the
  Tauri bundle icon. App *data* (engines/DB/cookies) stays in
  `%LOCALAPPDATA%\Ninite\` per §6 — only the executable moved. The
  in-app header logo is the same `icon.png` artwork (copied to
  `app/src/assets/logo.png`), not a CSS recreation. GNU/MinGW builds
  drop the exe icon resource (`.rsrc merge failure`), so each install
  re-embeds it with `rcedit --set-icon app.ico` (multi-size ICO); a
  plain copy of a fresh cargo build loses the taskbar icon again.
- **Theme picker is a split box in Settings** (`Light | Dark`, no header
  button). Clicking **Dark 5 times in a row** unlocks a third segment,
  **AMOLED** (pure-black background, no glow), which then stays visible
  (`localStorage amoled-unlocked`). Clicking Light also resets the
  Dark-click counter.

- **Default Quality removed.** The GUI has no default-quality setting;
  after pasting a link, *Preview* fetches the real options: yt-dlp links
  that aren't playlists get a second full probe (`-J --no-playlist`) whose
  `formats[]` become a distinct-height resolution list plus
  “Audio only (MP3/M4A)” choices; gallery-dl media (GIFs, photos, posts)
  has no format choices and shows a single per-link **Download** button.
  The top-level “Download (n)” button was removed in favour of the
  per-link button. The CLI `--quality`/`--audio` flags are unchanged.
  (Cost: two probe round-trips per yt-dlp video; playlists skip stage 2.)
- **Preview is automatic; there is no Preview button.** Pasting/dropping
  a link probes it after a 700ms debounce (rows also derive from the
  paste text, which fixed clipboard-monitor links not creating rows).
  While probing, the row shows a small indeterminate pulsing bar
  (`.looking-bar`, progressbar role) instead of text. A failed probe
  shows its error inline on the row and is not retried automatically.
- **Cleaner restyle** (Minimalism/Swiss via ui-ux-pro-max): flat
  surfaces, hairline dividers instead of panel boxes, ghost buttons
  (filled only for primary actions), underline tab bar, small-caps
  labels. CSS-only plus a shorter theme toggle label; no behaviour
  changes.
- **Beautiful restyle** (ui-ux-pro-max design system for Ninite:
  vibrant rose primary `#E11D48` + blue accent, Inter-first stack,
  balanced variance / subtle motion): deep glowing background, glassy
  cards, segmented pill tabs, gradient brand mark + primary buttons,
  tinted platform chips, gradient progress bars, SVG empty states.
  Verified visually via PrintWindow captures of the running app
  (empty state and a probed YouTube row). No behaviour changes.
- **Output folder is a native Windows folder picker** (`Browse…` in
  Settings) via `tauri-plugin-dialog` (`dialog:allow-open` capability —
  the only plugin permission granted). The text field remains for
  direct typing.

## Renaming (user request, after the spec was written)

- Product name, window title, page title, UI heading and CLI binary are
  **Ninite** (`ninite.exe`). Internal crate names stay
  `media-downloader-*` (invisible; renaming them would churn imports and
  the Tauri dev binary would collide with the CLI binary name).
- Data directory is `%LOCALAPPDATA%\Ninite\` (engines, DB, cookies) instead
  of `%LOCALAPPDATA%\MediaDownloader\` (§6). The existing folder on this PC
  was moved, so installed engines/DB were preserved.
- The default download folder stays `Downloads\MediaDownloader\<Platform>\`
  (§9) so previously downloaded files/history paths remain valid.

## Engine contracts (§0: follow the binary, record the change)

- **yt-dlp progress lines start with `PROG|…`, not `download:PROG|…`.**
  In `--progress-template "download:PROG|…"`, `download` is the template
  TYPE selector and is not printed. Verified with a live yt-dlp 2026.12.06
  download. The parser accepts both forms.
- **Deno's `.sha256sum` assets are PowerShell `Get-FileHash` output**
  (`Hash : <hex>` / `Path : …zip`), not `<hash> <name>`. Verified against
  deno v2.9.9. The checksum parser handles that format (sole-hash file
  whose text names the asset).
- FFmpeg uses the **`gpl-shared`** win64/winarm64 build from
  `yt-dlp/FFmpeg-Builds` (its DLLs are installed next to the exes in
  `bin/`); the spec didn't name a variant. Checksums come from its
  `checksums.sha256`.
- gallery-dl on aarch64 has no published ARM64 `.exe` asset in the
  releases checked, so the x86_64 `gallery-dl.exe` is used there as a
  `shortcut:` — revisit when Codeberg publishes an arm64 build. This PC
  is x86_64; all other engines do get their arm64 assets.

## Behaviour choices the spec left open

- gallery-dl's `--download-archive` lives **per output folder**
  (`.gallery-dl-archive.sqlite3` inside the platform folder) so profiles
  resume per folder instead of a single global archive interfering across
  folders.
- The **filename template setting applies to yt-dlp only**; gallery-dl
  keeps its own category naming (changing it needs a gallery-dl config,
  out of scope).
- GUI cookie import is a **path text field**, not a native file dialog
  (no dialog plugin — keeps Tauri capabilities minimal, §10). Paste the
  path of your exported `cookies.txt`, or use the CLI `--cookies <file>`.
- **Extra arguments are split on whitespace** in the GUI settings field;
  quoted values containing spaces are not supported (the core `Request`
  itself always passes an argv array, never a shell string).
- Authenticated Instagram pacing (§7): one IG job at a time (per-platform
  concurrency) plus a short in-process delay after the previous IG job
  finished (`instagram_delay`, default 2s, not exposed in the UI).
- CLI `cancel` stops queued jobs and jobs running in the same process
  (via the queue API, as the GUI uses). A job running in a *different*
  process is recovered to `queued` on next launch instead (§8).
- `cargo tauri build` (MSI/NSIS installer bundling) was **not** run;
  `cargo build --release -p media-downloader-app` was built and launched
  on this PC instead (M6). `shortcut:` run `cargo tauri build` (and
  preferably the MSVC toolchain) when an installer is actually wanted.
- Cargo workspace `default-members` are the core + CLI so root-level
  `cargo test` / `cargo clippy` don't require the GUI toolchain; the app
  builds explicitly with `-p media-downloader-app`.
- The `tauri` dependency enables the **`custom-protocol` feature** so a
  plain `cargo build --release` embeds and serves the frontend. Without
  it the crate is compiled as “dev” (`DEP_TAURI_DEV=true`, tauri-build
  `src/lib.rs`) and the window loads `devUrl` (localhost:5173), showing
  `ERR_CONNECTION_REFUSED` — found via a user screenshot and fixed.
  Trade-off: `cargo run -p media-downloader-app` now also serves the
  embedded `app/dist` build instead of the Vite dev server; run
  `npm run build` after UI changes (or use `cargo tauri dev` if the CLI
  is installed, which manages this itself).

## Build environment on this PC (not code departures)

- No MSVC/C compiler was installed, so a portable MinGW-w64 GCC was used
  for rusqlite's bundled C build and the GNU linker. The Tauri app
  compiles and runs under it, with one linker warning (`.rsrc merge
  failure: multiple non-default manifests`) that can affect embedded
  icon/manifest on GNU builds. On a normal dev machine install Visual
  Studio Build Tools (MSVC) instead — that's the recommended path.
- `clippy` component was added via rustup for the GNU toolchain.
- There is **no git binary on this PC**, so nothing is committed yet.
  `Cargo.lock` and `app/package-lock.json` are generated and pinned in
  the tree (§0); commit them when the repo is initialised (`git init`).

## Verified-flag notes (§0)

`--help` was run on the downloaded yt-dlp 2026.12.06, gallery-dl 1.32.22,
deno 2.9.9 and FFmpeg (rolling `latest`) binaries before writing the
adapters. Every flag in §5 exists as specified, except the progress-line
output form above. yt-dlp confirms `--cookies-from-browser firefox`;
gallery-dl confirms `-C/--cookies` and `--cookies-from-browser`.
