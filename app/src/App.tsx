import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { writeText as clipboardWriteText } from "@tauri-apps/plugin-clipboard-manager";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  api,
  errText,
  onJobEvent,
  onQueueChanged,
  type DownloadOptions,
  type EngineVersions,
  type JobRecord,
  type ProbeResult,
} from "./tauri";

type Tab = "download" | "history" | "settings";

interface LinkRow {
  url: string;
  platform: string;
  probe: ProbeResult | null;
  probing: boolean;
  // Selected option from the probe: "video:<height>" | "video:best" |
  // "audio:mp3" | "audio:m4a". Empty until probed; gallery-dl media
  // (GIFs, photos) has no choices and just downloads.
  choice: string;
  playlist: boolean;
  // Set when the automatic probe failed, so we don't retry in a loop;
  // the row can still be downloaded.
  probeError: string | null;
  // 1-based indices of probe items the user selected to download
  // (all selected by default once probed; empty = no item list).
  selectedItems: number[];
}

/** Resolution/audio options offered after probing a yt-dlp link. */
function choicesFor(
  info: ProbeResult["info"],
  engine?: string,
): { value: string; label: string }[] {
  const heights = Array.from(
    new Set(
      (info.formats ?? [])
        .map((f) => f.height)
        .filter((h): h is number => h != null),
    ),
  ).sort((a, b) => b - a);
  const out: { value: string; label: string }[] = [];
  if (!info.is_audio) {
    if (heights.length > 0) {
      for (const h of heights) out.push({ value: `video:${h}`, label: `${h}p` });
    } else if (info.is_video) {
      out.push({ value: "video:best", label: "Best available" });
    }
  }
  if (heights.length > 0 || info.is_video || info.is_audio) {
    out.push({ value: "audio:mp3", label: "Audio only (MP3)" });
    out.push({ value: "audio:m4a", label: "Audio only (M4A)" });
  }
  // Thumbnail image as its own choice (yt-dlp videos only).
  if (engine === "yt-dlp" && info.thumbnail && info.is_video) {
    out.push({ value: "thumbnail", label: "Thumbnail" });
  }
  return out;
}

function defaultChoice(info: ProbeResult["info"], engine?: string): string {
  const choices = choicesFor(info, engine);
  const firstVideo = choices.find((c) => c.value.startsWith("video:"));
  return (firstVideo ?? choices[0])?.value ?? "";
}

const LOGIN_PLATFORMS = [
  "youtube", "instagram", "facebook", "twitter", "tiktok", "reddit", "pinterest",
] as const;

const PLATFORM_CHOICES = [
  "", "youtube", "instagram", "facebook", "twitter", "tiktok", "reddit",
  "pinterest", "tenor", "bluesky", "tumblr", "imgur", "twitch", "vimeo",
  "dailymotion", "soundcloud", "bilibili", "other",
] as const;

/** Brand-ish pill colors per platform code (YouTube red, Facebook blue,
 *  X light blue, …). Applied as inline color/border/background alpha. */
const PLATFORM_COLORS: Record<string, string> = {
  youtube: "#ef4444",
  facebook: "#3b82f6",
  twitter: "#7dd3fc",
  instagram: "#d946ef",
  tiktok: "#06b6d4",
  reddit: "#f97316",
  pinterest: "#fb7185",
  tenor: "#14b8a6",
  bluesky: "#0285ff",
  tumblr: "#94a3b8",
  imgur: "#22c55e",
  twitch: "#a855f7",
  vimeo: "#0ea5e9",
  dailymotion: "#3b82f6",
  soundcloud: "#fb923c",
  bilibili: "#f472b6",
  threads: "#d4d4d8",
};

function platformChipStyle(code: string): React.CSSProperties {
  const c = PLATFORM_COLORS[code] ?? "#fb7185";
  return { color: c, borderColor: `${c}66`, background: `${c}1f` };
}

function platformLabel(url: string): string {
  try {
    const h = new URL(url).hostname.toLowerCase();
    const known: [string, string][] = [
      ["youtube.com", "YouTube"], ["youtu.be", "YouTube"],
      ["instagram.com", "Instagram"],
      ["facebook.com", "Facebook"], ["fb.watch", "Facebook"],
      ["x.com", "X"], ["twitter.com", "X"],
      ["tiktok.com", "TikTok"],
      ["reddit.com", "Reddit"], ["redd.it", "Reddit"],
      ["pinterest.com", "Pinterest"], ["pin.it", "Pinterest"],
      ["tenor.com", "Tenor"],
      ["bsky.app", "Bluesky"],
      ["tumblr.com", "Tumblr"],
      ["imgur.com", "Imgur"],
      ["twitch.tv", "Twitch"],
      ["vimeo.com", "Vimeo"],
      ["dailymotion.com", "Dailymotion"],
      ["soundcloud.com", "SoundCloud"],
      ["bilibili.com", "Bilibili"],
      ["threads.net", "Threads"],
    ];
    for (const [d, name] of known) {
      if (h === d || h.endsWith("." + d)) return name;
    }
    return "Other";
  } catch {
    return "?";
  }
}

function parseLinks(text: string): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const tok of text.split(/[\s]+/)) {
    const t = tok.trim().replace(/^[("'<]+|[)"',>]+$/g, "");
    if (/^https?:\/\//i.test(t) && !seen.has(t)) {
      seen.add(t);
      out.push(t);
    }
  }
  return out;
}

interface Progress {
  pct: number | null;
  downloaded: number | null;
  total: number | null;
  speed: number | null;
  eta: number | null;
  filesDone: number | null;
  lastLog: string | null;
}

function fmtBytes(n: number): string {
  if (n < 1024) return `${Math.round(n)} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function etaText(eta: number): string {
  if (eta < 60) return eta === 1 ? "1 second left" : `${eta} seconds left`;
  const mins = Math.round(eta / 60);
  return mins === 1 ? "1 minute left" : `${mins} minutes left`;
}

/** App-styled dropdown (native <select> popups can't be themed beyond
 *  colors, so every picker uses this: aligned chevron, surface panel,
 *  rounded items, accent-tinted selection). */
function Dropdown({
  value,
  onChange,
  options,
  ariaLabel,
}: {
  value: string;
  onChange: (v: string) => void;
  options: { value: string; label: string }[];
  ariaLabel: string;
}) {
  const [open, setOpen] = useState(false);
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node;
      if (
        ref.current &&
        !ref.current.contains(t) &&
        !(menuRef.current && menuRef.current.contains(t))
      ) {
        setOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    const onScroll = () => setOpen(false);
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onScroll);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onScroll);
    };
  }, [open]);

  const selected = options.find((o) => o.value === value);
  return (
    <div ref={ref} className="dropdown">
      <button
        type="button"
        className="dropdown-btn"
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={(e) => {
          if (!open) {
            setAnchor(e.currentTarget.getBoundingClientRect());
          }
          setOpen((v) => !v);
        }}
      >
        <span className="dropdown-label">{selected?.label ?? value}</span>
        <svg
          className={`dropdown-chevron${open ? " open" : ""}`}
          width="14"
          height="14"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.4"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <path d="m6 9 6 6 6-6" />
        </svg>
      </button>
      {open &&
        anchor &&
        createPortal(
        <div
          ref={menuRef}
          className="dropdown-menu"
          role="listbox"
          aria-label={ariaLabel}
          style={{
            position: "fixed",
            left: anchor.left,
            ...(anchor.bottom + 340 > window.innerHeight
              ? { bottom: window.innerHeight - anchor.top + 6 }
              : { top: anchor.bottom + 6 }),
            minWidth: anchor.width,
          }}
        >
          {options.map((o) => (
            <button
              key={o.value || "__all"}
              type="button"
              role="option"
              aria-selected={o.value === value}
              className={`dropdown-item${o.value === value ? " selected" : ""}`}
              onClick={() => {
                onChange(o.value);
                setOpen(false);
              }}
            >
              <span className="grow">{o.label}</span>
              {o.value === value && (
                <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                  <path d="M4 12.5 9.5 18 20 6.5" />
                </svg>
              )}
            </button>
          ))}
        </div>,
        document.body,
        )}
    </div>
  );
}

/** Low-res poster for a job, generated+cached by the backend on first
 *  sight (lazy: only once the row scrolls near the viewport). */
function JobThumb({ jobId }: { jobId: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  const [src, setSrc] = useState<string | null>(null);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const io = new IntersectionObserver(
      (es) => {
        if (es[0].isIntersecting) {
          setVisible(true);
          io.disconnect();
        }
      },
      { rootMargin: "200px" },
    );
    io.observe(el);
    return () => io.disconnect();
  }, []);

  useEffect(() => {
    if (!visible) return;
    let live = true;
    api
      .jobThumbnail(jobId)
      .then((u) => {
        if (live && u) setSrc(u);
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [visible, jobId]);

  return (
    <div ref={ref} className="job-thumb" aria-hidden="true">
      {src ? (
        <img src={src} alt="" />
      ) : (
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
          <rect x="3" y="5" width="18" height="14" rx="2" />
          <circle cx="8.5" cy="10" r="1.5" />
          <path d="m21 15-4.5-4.5L6 21" />
        </svg>
      )}
    </div>
  );
}

export default function App() {
  const [tab, setTab] = useState<Tab>("download");
  const [paste, setPaste] = useState("");
  const [rows, setRows] = useState<LinkRow[]>([]);
  const [jobs, setJobs] = useState<JobRecord[]>([]);
  const [progress, setProgress] = useState<Record<string, Progress>>({});
  const [history, setHistory] = useState<JobRecord[]>([]);
  const [historySearch, setHistorySearch] = useState("");
  const [historyPlatform, setHistoryPlatform] = useState("");
  const [settings, setSettings] = useState<Record<string, string>>({});
  const [engines, setEngines] = useState<EngineVersions | null>(null);
  const [updates, setUpdates] = useState<[string, string | null][]>([]);
  const [cookiesPath, setCookiesPath] = useState<Record<string, string>>({});
  const [hasCookies, setHasCookies] = useState<Record<string, boolean>>({});
  const [theme, setTheme] = useState(
    () => document.documentElement.dataset.theme || "dark",
  );
  // AMOLED is hidden until Dark is clicked 5 times in a row (then it
  // stays unlocked). Easter egg, per user request.
  const [amoledUnlocked, setAmoledUnlocked] = useState(
    () => localStorage.getItem("amoled-unlocked") === "1",
  );
  const darkClicks = useRef(0);
  // Progress smoothing: engine events stream in far faster than the
  // eye can track (and reset per-file for merged streams). Buffer the
  // latest values and flush an eased value every 300ms instead.
  const pendingProgress = useRef<Record<string, Progress>>({});
  const flushTimer = useRef<number | null>(null);

  function flushProgress() {
    flushTimer.current = null;
    const pending = pendingProgress.current;
    pendingProgress.current = {};
    setProgress((prev) => {
      const next = { ...prev };
      for (const [jid, target] of Object.entries(pending)) {
        const cur: Progress = next[jid] ?? {
          pct: null, downloaded: null, total: null, speed: null, eta: null, filesDone: null, lastLog: null,
        };
        const pct =
          target.pct == null
            ? cur.pct
            : cur.pct == null
              ? target.pct
              : target.pct < cur.pct * 0.5
                ? target.pct // new stream after a reset: accept at once
                : cur.pct + (target.pct - cur.pct) * 0.5;
        const speed =
          target.speed == null
            ? cur.speed
            : cur.speed == null
              ? target.speed
              : cur.speed * 0.65 + target.speed * 0.35;
        next[jid] = {
          ...cur,
          pct,
          downloaded: target.downloaded ?? cur.downloaded,
          total: target.total ?? cur.total,
          speed,
          eta: target.eta ?? cur.eta,
        };
      }
      return next;
    });
  }

  function scheduleProgressFlush() {
    if (flushTimer.current == null) {
      flushTimer.current = window.setTimeout(flushProgress, 300);
    }
  }
  const [clipboardOn, setClipboardOn] = useState(false);
  const [dragOver, setDragOver] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const seenClip = useRef<Set<string>>(new Set());
  const pasteRef = useRef<HTMLTextAreaElement>(null);

  // Paste box shrinks to its content (1 link = 1 line) and only
  // expands as more links/lines are added (capped, then scrolls).
  useEffect(() => {
    const el = pasteRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 192)}px`;
  }, [paste]);
  const [rollbackKind, setRollbackKind] = useState("yt-dlp");
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [isMax, setIsMax] = useState(false);

  useEffect(() => {
    let dead = false;
    let unlisten: (() => void) | undefined;
    const win = getCurrentWindow();
    win
      .isMaximized()
      .then((v) => {
        if (!dead) setIsMax(v);
      })
      .catch(() => undefined);
    win
      .onResized(() => {
        win
          .isMaximized()
          .then((v) => {
            if (!dead) setIsMax(v);
          })
          .catch(() => undefined);
      })
      .then((u) => {
        if (dead) u();
        else unlisten = u;
      })
      .catch(() => undefined);
    return () => {
      dead = true;
      unlisten?.();
    };
  }, []);
  const [thumbCacheBytes, setThumbCacheBytes] = useState(0);

  async function copyJobLink(job: JobRecord) {
    try {
      await clipboardWriteText(job.url);
    } catch {
      await navigator.clipboard.writeText(job.url).catch(() => undefined);
    }
    setCopiedId(job.id);
    window.setTimeout(
      () => setCopiedId((cur) => (cur === job.id ? null : cur)),
      1500,
    );
  }

  const fail = useCallback((e: unknown) => {
    setError(errText(e));
    setBusy(null);
  }, []);

  const refreshJobs = useCallback(async () => {
    try {
      setJobs(await api.queueList());
    } catch {
      /* backend may not be up in browser preview */
    }
  }, []);

  const refreshHistory = useCallback(async () => {
    try {
      setHistory(
        await api.history(
          historySearch.trim() ? historySearch.trim() : null,
          historyPlatform ? historyPlatform : null,
        ),
      );
    } catch {
      /* ignore in preview */
    }
  }, [historySearch, historyPlatform]);

  const refreshEngines = useCallback(async () => {
    try {
      setEngines(await api.engineVersions());
    } catch {
      /* ignore in preview */
    }
  }, []);

  const refreshSettings = useCallback(async () => {
    try {
      setThumbCacheBytes(await api.thumbnailCacheSize());
    } catch {
      /* ignore in preview */
    }
    try {
      const s = await api.getSettings();
      setSettings(s);
      const flags: Record<string, boolean> = {};
      for (const p of LOGIN_PLATFORMS) {
        flags[p] = await api.hasCookies(p).catch(() => false);
      }
      setHasCookies(flags);
    } catch {
      /* ignore in preview */
    }
  }, []);

  useEffect(() => {
    void refreshJobs();
    void refreshEngines();
    void refreshSettings();
    let dead = false;
    const unsubs: Array<() => void> = [];
    onJobEvent((p) => {
      const ev = p.event;
      const type = typeof ev.type === "string" ? ev.type : "";
      if (type === "progress") {
        // Buffer + ease (see flushProgress): raw events arrive many
        // times a second and reset per stream when merging.
        const d = ev.downloaded as number | null;
        const t = (ev.total as number | null) ?? (ev.estimate as number | null);
        pendingProgress.current[p.job_id] = {
          pct: d != null && t != null && t > 0 ? (d / t) * 100 : null,
          downloaded: d ?? null,
          total: t ?? null,
          speed: (ev.speed as number) ?? null,
          eta: (ev.eta as number) ?? null,
          filesDone: null,
          lastLog: null,
        };
        scheduleProgressFlush();
        return;
      }
      setProgress((prev) => {
        const cur: Progress = prev[p.job_id] ?? {
          pct: null, downloaded: null, total: null, speed: null, eta: null, filesDone: null, lastLog: null,
        };
        const next = { ...cur };
        if (type === "files_done" || type === "filesdone") {
          next.filesDone = (ev.count as number) ?? null;
        } else if (type === "log") {
          next.lastLog = String(ev.message ?? ev["0"] ?? "");
        }
        return { ...prev, [p.job_id]: next };
      });
      void refreshJobs();
    })
      .then((u: () => void) => { if (dead) u(); else unsubs.push(u); })
      .catch(() => {});
    onQueueChanged(() => { void refreshJobs(); void refreshHistory(); })
      .then((u: () => void) => { if (dead) u(); else unsubs.push(u); })
      .catch(() => {});
    // Idle in the tray (window hidden): don't poll — wake on return.
    const onVisible = () => {
      if (!document.hidden) void refreshJobs();
    };
    document.addEventListener("visibilitychange", onVisible);
    const t = window.setInterval(() => {
      if (!document.hidden) void refreshJobs();
    }, 4000);
    return () => {
      dead = true;
      document.removeEventListener("visibilitychange", onVisible);
      if (flushTimer.current != null) window.clearTimeout(flushTimer.current);
      window.clearInterval(t);
      unsubs.forEach((u) => u());
    };
  }, [refreshJobs, refreshHistory, refreshEngines, refreshSettings]);

  useEffect(() => {
    if (tab === "history") void refreshHistory();
    if (tab === "settings") { void refreshSettings(); void refreshEngines(); }
  }, [tab, refreshHistory, refreshJobs, refreshSettings, refreshEngines]);

  // Clipboard monitoring: only when the user turns it on (§9).
  useEffect(() => {
    if (!clipboardOn) return;
    const t = window.setInterval(async () => {
      if (document.hidden) return;
      try {
        const text = await navigator.clipboard.readText();
        for (const url of parseLinks(text)) {
          if (!seenClip.current.has(url)) {
            seenClip.current.add(url);
            setPaste((p) => (p.trim() ? p.replace(/\s*$/, "\n") + url : url));
          }
        }
      } catch {
        /* clipboard permission denied — stay quiet */
      }
    }, 2000);
    return () => window.clearInterval(t);
  }, [clipboardOn]);

  const enginesMissing =
    engines !== null &&
    Object.values(engines.versions).some((v) => v === null);

  function syncRows(text: string) {
    const urls = parseLinks(text);
    setRows((prev) => {
      const byUrl = new Map(prev.map((r) => [r.url, r]));
      return urls.map(
        (url) =>
          byUrl.get(url) ?? {
            url,
            platform: platformLabel(url),
            probe: null,
            probing: false,
            choice: "",
            playlist: false,
            probeError: null,
            selectedItems: [],
          },
      );
    });
  }

  async function probeRow(url: string) {
    setRows((prev) => prev.map((r) => (r.url === url ? { ...r, probing: true } : r)));
    try {
      const res = await api.probe(url);
      setRows((prev) =>
        prev.map((r) =>
          r.url === url
            ? {
                ...r,
                probing: false,
                probe: res,
                probeError: null,
                platform: res.platform,
                choice: r.choice && choicesFor(res.info, res.engine).some((c) => c.value === r.choice)
                  ? r.choice
                  : defaultChoice(res.info, res.engine),
                playlist: res.info.is_playlist ? r.playlist : false,
                selectedItems:
                  res.info.items && res.info.items.length > 0
                    ? res.info.items.map((it) => it.index)
                    : r.selectedItems,
              }
            : r,
        ),
      );
    } catch (e) {
      const msg = errText(e);
      setRows((prev) =>
        prev.map((r) => (r.url === url ? { ...r, probing: false, probeError: msg } : r)),
      );
    }
  }

  // Rows derive from the paste box text (typing, drag-drop, clipboard).
  useEffect(() => {
    syncRows(paste);
  }, [paste]);

  // Automatic preview: probe each newly pasted link shortly after the
  // text settles (700ms debounce so typing a URL doesn't probe per
  // keystroke). Failed probes are marked and not retried automatically.
  useEffect(() => {
    const pending = rows.filter((r) => !r.probe && !r.probing && !r.probeError);
    if (pending.length === 0) return;
    const t = window.setTimeout(() => {
      pending.forEach((r) => void probeRow(r.url));
    }, 700);
    return () => window.clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [rows]);

  function toOptions(r: LinkRow): DownloadOptions {
    const [kind, val] = r.choice.split(":");
    if (r.choice === "thumbnail") {
      return {
        url: r.url,
        format: "video",
        quality: null,
        playlist: false,
        limit: null,
        thumbnail: true,
        thumbnail_url: r.probe?.info.thumbnail ?? null,
        item_indices: [],
        title: r.probe?.info.title ?? null,
      };
    }
    if (kind === "audio") {
      return {
        url: r.url,
        format: val === "m4a" ? "m4a" : "mp3",
        quality: null,
        playlist: r.playlist,
        limit: null,
        thumbnail: false,
        thumbnail_url: null,
        item_indices: r.selectedItems,
        title: r.probe?.info.title ?? null,
      };
    }
    return {
      url: r.url,
      format: "video",
      quality: kind === "video" && val && val !== "best" ? Number(val) : null,
      playlist: r.playlist,
      limit: null,
      thumbnail: false,
      thumbnail_url: null,
      item_indices: r.selectedItems,
      title: r.probe?.info.title ?? null,
    };
  }

  async function startDownloads(toDownload: LinkRow[]) {
    setError(null);
    setNotice(null);
    if (toDownload.length === 0) {
      setError("Paste at least one link first.");
      return;
    }
    setBusy("Starting downloads…");
    try {
      const ids = await api.enqueueAndRun(toDownload.map(toOptions));
      setNotice(`Queued ${ids.length} download(s).`);
      await refreshJobs();
    } catch (e) {
      fail(e);
      return;
    }
    setBusy(null);
  }

  async function act(label: string, fn: () => Promise<unknown>) {
    setError(null);
    setBusy(label);
    try {
      await fn();
    } catch (e) {
      fail(e);
      return;
    }
    setBusy(null);
  }

  function pickTheme(t: string) {
    if (t !== "dark") darkClicks.current = 0;
    setTheme(t);
    document.documentElement.dataset.theme = t;
    localStorage.setItem("theme", t);
  }

  function onDarkClick() {
    pickTheme("dark");
    darkClicks.current += 1;
    if (darkClicks.current >= 5 && !amoledUnlocked) {
      setAmoledUnlocked(true);
      localStorage.setItem("amoled-unlocked", "1");
    }
  }

  async function saveSettings(patch: Record<string, string>) {
    const next = { ...settings, ...patch };
    setSettings(next);
    for (const [k, v] of Object.entries(patch)) {
      await api.setSetting(k, v).catch((e) => setError(errText(e)));
    }
  }

  const missingEnginesList = engines
    ? Object.entries(engines.versions).filter(([, v]) => v === null).map(([k]) => k)
    : [];

  return (
    <>
      <div
        className="titlebar"
        data-tauri-drag-region="true"
        onDoubleClick={(e) => {
          if (e.target === e.currentTarget) {
            void getCurrentWindow().toggleMaximize().catch(() => undefined);
          }
        }}
      >
        <span className="titlebar-title">Ninite</span>
        <span className="titlebar-status" role="status" aria-live="polite">
          {busy ?? notice ?? ""}
        </span>
        <div className="win-controls">
          <button
            type="button"
            className="win-btn"
            aria-label="Minimize"
            onMouseDown={(e) => e.stopPropagation()}
            onDoubleClick={(e) => e.stopPropagation()}
            onClick={() => void getCurrentWindow().minimize().catch(() => undefined)}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" aria-hidden="true"><path d="M6 12h12" /></svg>
          </button>
          <button
            type="button"
            className="win-btn"
            aria-label={isMax ? "Restore" : "Maximize"}
            onMouseDown={(e) => e.stopPropagation()}
            onDoubleClick={(e) => e.stopPropagation()}
            onClick={() => void getCurrentWindow().toggleMaximize().catch(() => undefined)}
          >
            {isMax ? (
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M9.5 4.5H18a1.5 1.5 0 0 1 1.5 1.5v8.5" /><rect x="4.5" y="8.5" width="11" height="11" rx="2.5" /></svg>
            ) : (
              <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><rect x="6.5" y="6.5" width="11" height="11" rx="2.5" /></svg>
            )}
          </button>
          <button
            type="button"
            className="win-btn close"
            aria-label="Close"
            onMouseDown={(e) => e.stopPropagation()}
            onDoubleClick={(e) => e.stopPropagation()}
            onClick={() => void getCurrentWindow().close().catch(() => undefined)}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" aria-hidden="true"><path d="M6.5 6.5l11 11" /><path d="M17.5 6.5l-11 11" /></svg>
          </button>
        </div>
      </div>
    <div className="app">

      {enginesMissing && (
        <div className="panel" role="alert">
          <strong>Download engines are not installed yet</strong> (
          {missingEnginesList.join(", ")}). The first run downloads them from
          their official releases and verifies their checksums.
          <div className="row" style={{ marginTop: 8 }}>
            <button
              className="primary"
              type="button"
              disabled={busy !== null}
              onClick={() =>
                void act("Installing engines…", async () => {
                  await api.installEngines();
                  await refreshEngines();
                })
              }
            >
              Install engines
            </button>
          </div>
        </div>
      )}

      {error && (
        <div className="panel" role="alert">
          <span className="error">{error}</span>
        </div>
      )}

      <nav className="tabs" aria-label="Sections">
        {(
          [
            ["download", "Download"],
            ["history", "History"],
            ["settings", "Settings"],
          ] as [Tab, string][]
        ).map(([t, label]) => (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={tab === t}
            onClick={() => setTab(t)}
          >
            {label}
          </button>
        ))}
      </nav>

      {tab === "download" && (
        <main>
          <div
            className={`panel paste-panel${dragOver ? " drop-active" : ""}`}
            onDragOver={(e) => { e.preventDefault(); setDragOver(true); }}
            onDragLeave={() => setDragOver(false)}
            onDrop={(e) => {
              e.preventDefault();
              setDragOver(false);
              const text =
                e.dataTransfer.getData("text/uri-list") ||
                e.dataTransfer.getData("text/plain");
              if (text) {
                const next = paste.trim() ? `${paste}\n${text}` : text;
                setPaste(next);
              }
            }}
          >
            <label htmlFor="paste-box">
              <strong>Paste one or more links</strong>
            </label>
            <textarea
              id="paste-box"
              ref={pasteRef}
              className="paste-input"
              rows={1}
              value={paste}
              placeholder="https://www.youtube.com/watch?v=…"
              onChange={(e) => setPaste(e.target.value)}
            />
          </div>

          {rows.map((r) => (
            <div className={r.probing ? "link-row probing" : "link-row"} key={r.url}>
              {r.probe?.info.thumbnail ? (
                <img className="thumb" src={r.probe.info.thumbnail} alt="" />
              ) : (
                <div className="thumb" aria-hidden="true" />
              )}
              <div className="grow">
                <div className="row">
                  <span className="muted">{r.url}</span>
                </div>
                {r.probeError && (
                  <div className="error" style={{ marginTop: 4 }}>
                    {r.probeError}
                  </div>
                )}
                {r.probe && (
                  <div
                    className="row-title"
                    style={{ marginTop: 4 }}
                    title={r.probe.info.title ?? undefined}
                  >
                    <strong>{r.probe.info.title ?? "Media"}</strong>
                    {r.probe.info.uploader ? (
                      <span className="muted"> · {r.probe.info.uploader}</span>
                    ) : null}
                    {r.probe.info.item_count != null ? (
                      <span className="muted"> · {r.probe.info.item_count} item(s)</span>
                    ) : null}
                    <span
                      className="chip platform-chip"
                      style={platformChipStyle(r.probe?.platform ?? "")}
                    >
                      {platformLabel(r.url)}
                    </span>
                  </div>
                )}
                {r.probe?.engine === "yt-dlp" && r.probe?.info.is_playlist && (
                  <label className="row" style={{ marginTop: 4 }}>
                    <input
                      type="checkbox"
                      checked={r.playlist}
                      onChange={(e) =>
                        setRows((prev) =>
                          prev.map((x) => (x.url === r.url ? { ...x, playlist: e.target.checked } : x)),
                        )
                      }
                    />
                    Download the whole playlist/profile
                    {r.probe?.info.item_count != null
                      ? ` (${r.probe.info.item_count} items)`
                      : ""}
                  </label>
                )}
                {r.probe && (r.probe.info.items?.length ?? 0) > 0 && (
                  <div className="item-list" aria-label="Items to download">
                    {r.probe.info.items.map((it) => (
                      <label className="item-row" key={it.index}>
                        <input
                          type="checkbox"
                          checked={r.selectedItems.includes(it.index)}
                          onChange={(e) =>
                            setRows((prev) =>
                              prev.map((x) =>
                                x.url === r.url
                                  ? {
                                      ...x,
                                      selectedItems: e.target.checked
                                        ? [...x.selectedItems, it.index].sort((a, b) => a - b)
                                        : x.selectedItems.filter((i) => i !== it.index),
                                    }
                                  : x,
                              ),
                            )
                          }
                        />
                        {it.thumbnail ? (
                          <img className="item-thumb" src={it.thumbnail} alt="" />
                        ) : null}
                        <span className="muted">#{it.index}</span>
                        <span className="item-label" title={it.label}>
                          {it.label}
                        </span>
                        <span className="muted">
                          {it.kind === "animated_gif"
                            ? "GIF"
                            : it.kind === "video"
                              ? "Video"
                              : it.kind === "image"
                                ? "Photo"
                                : it.kind === "audio"
                                  ? "Audio"
                                  : (it.extension ?? "").toUpperCase()}
                          {it.width && it.height ? ` · ${it.width}×${it.height}` : ""}
                          {it.duration ? ` · ${it.duration.toFixed(1)}s` : ""}
                        </span>
                      </label>
                    ))}
                  </div>
                )}
              </div>
              {r.probe && choicesFor(r.probe.info, r.probe.engine).length > 0 && (
                <Dropdown
                  ariaLabel={`Resolution or audio for ${r.url}`}
                  value={r.choice}
                  options={choicesFor(r.probe.info, r.probe.engine)}
                  onChange={(v) =>
                    setRows((prev) =>
                      prev.map((x) => (x.url === r.url ? { ...x, choice: v } : x)),
                    )
                  }
                />
              )}
              <button
                type="button"
                className="primary"
                disabled={
                  busy !== null ||
                  ((r.probe?.info.items?.length ?? 0) > 0 && r.selectedItems.length === 0)
                }
                onClick={() => void startDownloads([r])}
              >
                Download
              </button>
              <button
                type="button"
                aria-label={`Remove ${r.url}`}
                onClick={() => {
                  const next = rows.filter((x) => x.url !== r.url);
                  setRows(next);
                  setPaste(next.map((x) => x.url).join("\n"));
                }}
              >
                Remove
              </button>
            </div>
          ))}

          <section className="panel queue-section" aria-labelledby="queue-heading">
          <div className="row spread">
            <h2 id="queue-heading" style={{ margin: 0 }}>Queue</h2>
            <button type="button" onClick={() => void refreshJobs()}>
              Refresh
            </button>
          </div>
          {jobs.length === 0 ? (
            <div className="empty-state">
              <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M12 3v12" />
                <path d="m7 11 5 5 5-5" />
                <path d="M4 21h16" />
              </svg>
              <p>Nothing queued yet.</p>
            </div>
          ) : (
            <table>
              <colgroup>
                <col style={{ width: 76 }} />
                <col />
                <col style={{ width: 112 }} />
                <col style={{ width: 300 }} />
                <col style={{ width: 104 }} />
              </colgroup>
              <thead>
                <tr>
                  <th></th>
                  <th>Name</th>
                  <th>Platform</th>
                  <th>Progress</th>
                  <th>Actions</th>
                </tr>
              </thead>
              <tbody>
                {jobs.map((j) => {
                  const p = progress[j.id];
                  return (
                    <tr key={j.id}>
                      <td>
                        <JobThumb jobId={j.id} />
                      </td>
                      <td className="cell-wrap">
                        <div className="name-cell">
                          <div className="row-title grow" title={j.title ?? j.url}>
                            {j.title ?? j.url}
                          </div>
                          <button
                            type="button"
                            className="copy-link"
                            aria-label={`Copy link for ${j.title ?? j.url}`}
                            title="Copy link"
                            onClick={() => void copyJobLink(j)}
                          >
                            {copiedId === j.id ? (
                              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                                <path d="M4 12.5 9.5 18 20 6.5" />
                              </svg>
                            ) : (
                              <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                                <path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7" />
                                <path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7" />
                              </svg>
                            )}
                          </button>
                        </div>
                        {j.error_code && (
                          <div className="error">
                            {j.error_code}
                            {j.error_detail ? (
                              <details>
                                <summary>Details</summary>
                                <pre className="log">{j.error_detail}</pre>
                              </details>
                            ) : null}
                          </div>
                        )}
                        {p?.lastLog ? <div className="muted">{p.lastLog}</div> : null}
                      </td>
                      <td className="nowrap">
                        <span className="chip platform-chip" style={{ marginLeft: 0, ...platformChipStyle(j.platform) }}>{j.platform}</span>
                      </td>
                      <td>
                        {j.state === "done" ? (
                          <span className="state-done">
                            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                              <path d="M4 12.5 9.5 18 20 6.5" />
                            </svg>
                            Done
                          </span>
                        ) : j.state === "failed" ? (
                          <span className="state-failed">
                            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" aria-hidden="true">
                              <path d="M6 6l12 12" />
                              <path d="M18 6 6 18" />
                            </svg>
                            Failed
                          </span>
                        ) : j.state === "cancelled" ? (
                          <span className="state-cancelled">
                            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" aria-hidden="true">
                              <circle cx="12" cy="12" r="8.5" />
                              <path d="M6.2 6.2l11.6 11.6" />
                            </svg>
                            Cancelled
                          </span>
                        ) : p?.pct != null ? (
                          <div className="progress-cell">
                            <progress value={p.pct} max={100} />
                            <div className="progress-meta">
                              <span>{p.pct.toFixed(1)}%</span>
                              {p.downloaded != null && p.total != null ? (
                                <span> · {fmtBytes(p.downloaded)} / {fmtBytes(p.total)}</span>
                              ) : p.downloaded != null ? (
                                <span> · {fmtBytes(p.downloaded)}</span>
                              ) : null}
                              {p.speed != null ? <span> · {fmtBytes(p.speed)}/s</span> : null}
                              {p.eta != null ? (
                                <span className="progress-eta">{etaText(p.eta)}</span>
                              ) : null}
                            </div>
                          </div>
                        ) : p?.filesDone != null ? (
                          <span>{p.filesDone} file(s) done</span>
                        ) : (
                          <span className="muted">
                            {j.state.charAt(0).toUpperCase() + j.state.slice(1)}
                          </span>
                        )}
                      </td>
                      <td>
                        <div className="actions-cell">
                          {(j.state === "queued" || j.state === "running" || j.state === "probing") && (
                            <button
                              type="button"
                              className="action-btn danger"
                              onClick={() =>
                                void act("Cancelling…", async () => {
                                  await api.cancelJob(j.id);
                                  await refreshJobs();
                                })
                              }
                            >
                              Cancel
                            </button>
                          )}
                          {(j.state === "failed" || j.state === "cancelled") && (
                            <button
                              type="button"
                              className="action-btn"
                              onClick={() =>
                                void act("Retrying…", async () => {
                                  await api.retryJob(j.id);
                                  await refreshJobs();
                                })
                              }
                            >
                              Retry
                            </button>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
          </section>
        </main>
      )}

      {tab === "history" && (
        <main className="panel history-panel">
          <h2 style={{ marginTop: 0 }}>History</h2>
          <div className="row">
            <input
              aria-label="Search history"
              placeholder="Search"
              value={historySearch}
              onChange={(e) => setHistorySearch(e.target.value)}
            />
            <Dropdown
              ariaLabel="Filter by platform"
              value={historyPlatform}
              options={PLATFORM_CHOICES.map((p) => ({
                value: p,
                label: p || "All platforms",
              }))}
              onChange={setHistoryPlatform}
            />
            <button type="button" onClick={() => void refreshHistory()}>
              Search
            </button>
          </div>
          {history.length === 0 ? (
            <div className="empty-state">
              <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M3 12a9 9 0 1 0 2.6-6.4" />
                <path d="M3 4v5h5" />
                <path d="M12 7v5l3.5 2" />
              </svg>
              <p>No finished downloads yet.</p>
            </div>
          ) : (
            <div className="history-scroll">
            <table>
              <colgroup>
                <col style={{ width: 76 }} />
                <col />
                <col style={{ width: 112 }} />
                <col style={{ width: 110 }} />
                <col />
                <col style={{ width: 150 }} />
              </colgroup>
              <thead>
                <tr>
                  <th></th>
                  <th>Name</th>
                  <th>Platform</th>
                  <th>Result</th>
                  <th>Location</th>
                  <th>Actions</th>
                </tr>
              </thead>
              <tbody>
                {history.map((j) => (
                  <tr key={j.id}>
                    <td>
                      <JobThumb jobId={j.id} />
                    </td>
                    <td className="cell-wrap">
                      <div className="name-cell">
                        <div className="row-title grow" title={j.title ?? j.url}>
                          {j.title ?? j.url}
                        </div>
                        <button
                          type="button"
                          className="copy-link"
                          aria-label={`Copy link for ${j.title ?? j.url}`}
                          title="Copy link"
                          onClick={() => void copyJobLink(j)}
                        >
                          {copiedId === j.id ? (
                            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                              <path d="M4 12.5 9.5 18 20 6.5" />
                            </svg>
                          ) : (
                            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                              <path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7" />
                              <path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7" />
                            </svg>
                          )}
                        </button>
                      </div>
                    </td>
                    <td className="nowrap">
                      <span className="chip platform-chip" style={{ marginLeft: 0, ...platformChipStyle(j.platform) }}>{j.platform}</span>
                    </td>
                    <td className="nowrap">
                      {j.state === "done" ? (
                        <span className="state-done">
                          <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                            <path d="M4 12.5 9.5 18 20 6.5" />
                          </svg>
                          Done
                        </span>
                      ) : j.state === "failed" ? (
                        <span className="state-failed">
                          <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3" strokeLinecap="round" aria-hidden="true">
                            <path d="M6 6l12 12" />
                            <path d="M18 6 6 18" />
                          </svg>
                          Failed
                        </span>
                      ) : j.state === "cancelled" ? (
                        <span className="state-cancelled">
                          <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" aria-hidden="true">
                            <circle cx="12" cy="12" r="8.5" />
                            <path d="M6.2 6.2l11.6 11.6" />
                          </svg>
                          Cancelled
                        </span>
                      ) : (
                        j.state
                      )}
                      {j.error_code ? (
                        <div className="error">
                          {j.error_code}
                          {j.error_detail ? (
                            <details>
                              <summary>Details</summary>
                              <pre className="log">{j.error_detail}</pre>
                            </details>
                          ) : null}
                        </div>
                      ) : null}
                    </td>
                    <td className="cell-wrap">
                      {(j.files ?? []).map((f) => (
                        <div key={f.id}>{f.path}</div>
                      ))}
                    </td>
                    <td>
                      <div className="actions-cell">
                        {(j.files ?? []).map((f) => (
                          <span key={f.id} className="actions-cell">
                            <button
                              type="button"
                              className="action-btn"
                              onClick={() =>
                                void act("Opening…", async () => { await api.openFile(f.path); })
                              }
                            >
                              Open file
                            </button>
                            <button
                              type="button"
                              className="action-btn"
                              onClick={() =>
                                void act("Opening…", async () => { await api.openFolder(f.path); })
                              }
                            >
                              Open folder
                            </button>
                          </span>
                        ))}
                        <button
                          type="button"
                          className="action-btn"
                          onClick={() =>
                            void act("Re-downloading…", async () => {
                              await api.redownload(j.id);
                              setTab("download");
                            })
                          }
                        >
                          Redownload
                        </button>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            </div>
          )}
        </main>
      )}

      {tab === "settings" && (
        <main>
          <section className="panel" aria-labelledby="settings-downloads">
            <h2 id="settings-downloads" style={{ marginTop: 0 }}>Downloads</h2>
            <label className="field">
              <span>Theme</span>
              <span className="theme-split" role="group" aria-label="Theme">
                <button
                  type="button"
                  className={theme === "light" ? "active" : ""}
                  aria-pressed={theme === "light"}
                  onClick={() => pickTheme("light")}
                >
                  Light
                </button>
                <button
                  type="button"
                  className={theme === "dark" ? "active" : ""}
                  aria-pressed={theme === "dark"}
                  onClick={onDarkClick}
                >
                  Dark
                </button>
                {amoledUnlocked && (
                  <button
                    type="button"
                    className={theme === "amoled" ? "active" : ""}
                    aria-pressed={theme === "amoled"}
                    onClick={() => pickTheme("amoled")}
                  >
                    AMOLED
                  </button>
                )}
              </span>
            </label>
            <div className="field">
              <span>Thumbnail cache</span>
              <div className="row">
                <span className="muted">
                  {thumbCacheBytes === 0
                    ? "Empty"
                    : thumbCacheBytes < 1024 * 1024
                      ? `${Math.round(thumbCacheBytes / 1024)} KB`
                      : `${(thumbCacheBytes / 1048576).toFixed(1)} MB`}
                </span>
                <button
                  type="button"
                  disabled={thumbCacheBytes === 0 || busy !== null}
                  onClick={() =>
                    void act("Clearing thumbnail cache…", async () => {
                      await api.clearThumbnailCache();
                      setThumbCacheBytes(0);
                    })
                  }
                >
                  Clear thumbnail cache
                </button>
              </div>
            </div>
            <label className="field">
              <span>Output folder (leave empty for Downloads\MediaDownloader)</span>
              <span className="row">
                <input
                  className="grow"
                  value={settings["output_root"] ?? ""}
                  placeholder="Downloads\MediaDownloader"
                  onChange={(e) => setSettings({ ...settings, output_root: e.target.value })}
                  onBlur={(e) => void saveSettings({ output_root: e.target.value })}
                />
                <button
                  type="button"
                  onClick={() =>
                    void act("Choosing folder…", async () => {
                      const picked = await openDialog({
                        directory: true,
                        multiple: false,
                        title: "Choose download folder",
                      });
                      if (typeof picked === "string" && picked) {
                        setSettings((s) => ({ ...s, output_root: picked }));
                        await saveSettings({ output_root: picked });
                      }
                    })
                  }
                >
                  Browse…
                </button>
              </span>
            </label>
            <label className="field">
              <span>Filename template (yt-dlp)</span>
              <input
                value={settings["filename_template"] ?? ""}
                placeholder={"%(uploader|unknown)s/%(title).150B.%(ext)s"}
                onChange={(e) => setSettings({ ...settings, filename_template: e.target.value })}
                onBlur={(e) => void saveSettings({ filename_template: e.target.value })}
              />
            </label>
            <div className="grid2">
              <label className="field">
                <span>Concurrency overall</span>
                <input
                  type="number"
                  min={1}
                  value={settings["concurrency_global"] ?? "3"}
                  onChange={(e) => setSettings({ ...settings, concurrency_global: e.target.value })}
                  onBlur={(e) => void saveSettings({ concurrency_global: e.target.value })}
                />
              </label>
              <label className="field">
                <span>Concurrency per platform</span>
                <input
                  type="number"
                  min={1}
                  value={settings["concurrency_per_platform"] ?? "1"}
                  onChange={(e) => setSettings({ ...settings, concurrency_per_platform: e.target.value })}
                  onBlur={(e) => void saveSettings({ concurrency_per_platform: e.target.value })}
                />
              </label>
            </div>
            <label className="row">
              <input
                type="checkbox"
                checked={clipboardOn}
                onChange={(e) => setClipboardOn(e.target.checked)}
              />
              Watch the clipboard for links (off by default)
            </label>
          </section>

          <section className="panel" aria-labelledby="settings-logins">
            <h2 id="settings-logins" style={{ marginTop: 0 }}>Site logins (cookies)</h2>
            <p className="muted">
              Import a Netscape <code>cookies.txt</code> exported from your
              browser, or read cookies from Firefox. Cookies are encrypted
              with Windows DPAPI and only decrypted while a download runs.
              We never ask for your password.
            </p>
            {LOGIN_PLATFORMS.map((p) => (
              <div className="link-row" key={p}>
                <span className="chip">{p}</span>
                <span className="muted">
                  {hasCookies[p] ? "cookies saved" : "no cookies saved"}
                </span>
                <Dropdown
                  ariaLabel={`Login method for ${p}`}
                  value={settings[`auth_${p}`] ?? "file"}
                  options={[
                    { value: "file", label: "Cookies file" },
                    { value: "firefox", label: "Firefox" },
                  ]}
                  onChange={(v) =>
                    void act("Saving…", async () => {
                      await saveSettings({ [`auth_${p}`]: v });
                    })
                  }
                />
                <input
                  className="grow"
                  aria-label={`Cookies file path for ${p}`}
                  placeholder="C:\\path\\to\\cookies.txt"
                  value={cookiesPath[p] ?? ""}
                  onChange={(e) =>
                    setCookiesPath({ ...cookiesPath, [p]: e.target.value })
                  }
                />
                <button
                  type="button"
                  disabled={!(cookiesPath[p] ?? "").trim()}
                  onClick={() =>
                    void act("Importing cookies…", async () => {
                      await api.importCookies(p, cookiesPath[p]);
                      await refreshSettings();
                    })
                  }
                >
                  Import
                </button>
                <button
                  type="button"
                  disabled={!hasCookies[p]}
                  onClick={() =>
                    void act("Clearing cookies…", async () => {
                      await api.clearCookies(p);
                      await refreshSettings();
                    })
                  }
                >
                  Clear
                </button>
              </div>
            ))}
          </section>

          <section className="panel" aria-labelledby="settings-engines">
            <h2 id="settings-engines" style={{ marginTop: 0 }}>Download engines</h2>
            {engines ? (
              <table>
                <colgroup>
                  <col style={{ width: 140 }} />
                  <col />
                  <col style={{ width: 160 }} />
                </colgroup>
                <thead>
                  <tr><th>Engine</th><th>Installed</th><th>Release</th></tr>
                </thead>
                <tbody>
                  {Object.entries(engines.versions).map(([k, v]) => (
                    <tr key={k}>
                      <td className="nowrap">{k}</td>
                      <td className="cell-wrap">{v ?? <span className="error">not installed</span>}</td>
                      <td className="nowrap">{engines.manifest[k]?.tag ?? ""}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <p className="muted">Engine status unavailable.</p>
            )}
            <div className="row" style={{ marginTop: 10 }}>
              <button
                type="button"
                disabled={busy !== null}
                onClick={() =>
                  void act("Installing engines…", async () => {
                    await api.installEngines();
                    await refreshEngines();
                  })
                }
              >
                Install engines
              </button>
              <button
                type="button"
                disabled={busy !== null}
                onClick={() =>
                  void act("Checking for updates…", async () => {
                    setUpdates(await api.checkUpdates());
                  })
                }
              >
                Check for updates
              </button>
              <button
                type="button"
                disabled={busy !== null}
                onClick={() =>
                  void act("Updating engines…", async () => {
                    await api.updateEngines();
                    await refreshEngines();
                  })
                }
              >
                Update engines
              </button>
              <Dropdown
                ariaLabel="Engine to roll back"
                value={rollbackKind}
                options={["yt-dlp", "gallery-dl", "deno", "ffmpeg"].map((k) => ({
                  value: k,
                  label: k,
                }))}
                onChange={setRollbackKind}
              />
              <button
                type="button"
                disabled={busy !== null}
                onClick={() =>
                  void act("Rolling back…", async () => {
                    await api.rollbackEngine(rollbackKind);
                    await refreshEngines();
                  })
                }
              >
                Roll back
              </button>
            </div>
            {updates.length > 0 && (
              <ul>
                {updates.map(([k, tag]) => (
                  <li key={k}>
                    {k}: {tag ? `update available (${tag})` : "up to date"}
                  </li>
                ))}
              </ul>
            )}
            <div className="grid2" style={{ marginTop: 12 }}>
              <label className="field">
                <span>yt-dlp extra arguments (space-separated)</span>
                <input
                  value={settings["extra_args_yt-dlp"] ?? ""}
                  onChange={(e) => setSettings({ ...settings, "extra_args_yt-dlp": e.target.value })}
                  onBlur={(e) => void saveSettings({ "extra_args_yt-dlp": e.target.value })}
                />
              </label>
              <label className="field">
                <span>gallery-dl extra arguments (space-separated)</span>
                <input
                  value={settings["extra_args_gallery-dl"] ?? ""}
                  onChange={(e) => setSettings({ ...settings, "extra_args_gallery-dl": e.target.value })}
                  onBlur={(e) => void saveSettings({ "extra_args_gallery-dl": e.target.value })}
                />
              </label>
            </div>
          </section>
        </main>
      )}
    </div>
    </>
  );
}
