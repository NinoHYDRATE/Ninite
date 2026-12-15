import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface FormatOption {
  format_id: string;
  height: number | null;
  fps: number | null;
  ext: string | null;
  audio_only: boolean;
  filesize: number | null;
}

export interface ProbeItem {
  index: number;
  label: string;
  kind: string | null;
  width: number | null;
  height: number | null;
  extension: string | null;
  thumbnail: string | null;
  duration: number | null;
}

export interface MediaInfo {
  title: string | null;
  uploader: string | null;
  thumbnail: string | null;
  item_count: number | null;
  is_playlist: boolean;
  url: string;
  formats: FormatOption[];
  is_audio: boolean;
  is_video: boolean;
  kind: "video" | "animated_gif" | "image" | "audio" | null;
  items: ProbeItem[];
}

export interface ProbeResult {
  platform: string;
  engine: string;
  info: MediaInfo;
}

export interface FileRecord {
  id: number;
  job_id: string;
  path: string;
  size_bytes: number;
  media_type: string;
}

export interface JobRecord {
  id: string;
  url: string;
  title: string | null;
  platform: string;
  engine: string;
  options_json: string;
  state: string;
  error_code: string | null;
  error_detail: string | null;
  created_at: string;
  finished_at: string | null;
  files?: FileRecord[];
}

export interface DownloadOptions {
  url: string;
  format: "video" | "mp3" | "m4a";
  quality: number | null;
  playlist: boolean;
  limit: number | null;
  thumbnail: boolean;
  thumbnail_url: string | null;
  item_indices: number[];
  title: string | null;
}

export interface EngineVersions {
  versions: Record<string, string | null>;
  manifest: Record<
    string,
    { version: string; tag: string; asset_sha256: string; files: string[] }
  >;
}

export interface JobEventPayload {
  job_id: string;
  // Engine event (serde internally-tagged "type"); shape varies by variant.
  event: Record<string, unknown>;
}

export const api = {
  route: (url: string) =>
    invoke<{ platform: string; primary: string | null; fallback: string | null; supported: boolean; note: string | null }>(
      "route_url",
      { url },
    ),
  probe: (url: string) => invoke<ProbeResult>("probe_url", { url }),
  enqueueAndRun: (items: DownloadOptions[]) =>
    invoke<string[]>("enqueue_and_run", { items }),
  queueList: () => invoke<JobRecord[]>("queue_list"),
  jobThumbnail: (jobId: string) =>
    invoke<string | null>("job_thumbnail", { jobId }),
  thumbnailCacheSize: () => invoke<number>("thumbnail_cache_size"),
  clearThumbnailCache: () => invoke<void>("clear_thumbnail_cache"),
  cancelJob: (jobId: string) => invoke<void>("cancel_job", { jobId }),
  retryJob: (jobId: string) => invoke<void>("retry_job", { jobId }),
  redownload: (jobId: string) => invoke<string>("redownload", { jobId }),
  history: (search: string | null, platform: string | null) =>
    invoke<JobRecord[]>("history", { search, platform }),
  openFile: (path: string) => invoke<void>("open_file", { path }),
  openFolder: (path: string) => invoke<void>("open_folder", { path }),
  getSettings: () => invoke<Record<string, string>>("get_settings"),
  setSetting: (key: string, value: string) =>
    invoke<void>("set_setting", { key, value }),
  engineVersions: () => invoke<EngineVersions>("engine_versions"),
  installEngines: () => invoke<string[]>("install_engines"),
  checkUpdates: () => invoke<[string, string | null][]>("check_updates"),
  updateEngines: () => invoke<string[]>("update_engines"),
  rollbackEngine: (kind: string) => invoke<void>("rollback_engine", { kind }),
  importCookies: (platform: string, path: string) =>
    invoke<void>("import_cookies", { platform, path }),
  clearCookies: (platform: string) => invoke<void>("clear_cookies", { platform }),
  hasCookies: (platform: string) => invoke<boolean>("has_cookies", { platform }),
};

export function onJobEvent(cb: (p: JobEventPayload) => void): Promise<UnlistenFn> {
  return listen<JobEventPayload>("job-event", (e) => cb(e.payload));
}

export function onQueueChanged(cb: () => void): Promise<UnlistenFn> {
  return listen("queue-changed", () => cb());
}

/** Turn a backend DlError value into a readable message. */
export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object") {
    const o = e as Record<string, unknown>;
    const msg = typeof o.message === "string" ? o.message : null;
    const act = typeof o.action === "string" ? o.action : null;
    if (msg) return act ? `${msg} ${act}` : msg;
  }
  return String(e);
}
