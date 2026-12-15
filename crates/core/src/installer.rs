//! Engine management (spec §6): engines live in
//! `%LOCALAPPDATA%\MediaDownloader\bin`, are downloaded from their official
//! release sources, SHA-256 verified against the published checksums
//! (fail closed on mismatch), and the previous binary is kept for rollback.
//!
//! Sources: yt-dlp (GitHub `yt-dlp/yt-dlp`), gallery-dl (Codeberg
//! `mikf/gallery-dl`), Deno (GitHub `denoland/deno`), FFmpeg (GitHub
//! `yt-dlp/FFmpeg-Builds`, `gpl-shared` win64/winarm64 build — smaller
//! download than the static build; its DLLs sit next to the exes).

use crate::error::{DlError, ErrorKind};
use crate::paths::data_dir;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngineKind {
    YtDlp,
    GalleryDl,
    Deno,
    Ffmpeg,
}

impl EngineKind {
    pub fn all() -> [EngineKind; 4] {
        [EngineKind::YtDlp, EngineKind::GalleryDl, EngineKind::Deno, EngineKind::Ffmpeg]
    }
    pub fn code(self) -> &'static str {
        match self {
            EngineKind::YtDlp => "yt-dlp",
            EngineKind::GalleryDl => "gallery-dl",
            EngineKind::Deno => "deno",
            EngineKind::Ffmpeg => "ffmpeg",
        }
    }
    pub fn from_code(s: &str) -> Option<Self> {
        Self::all().into_iter().find(|k| k.code() == s)
    }
    /// Main binary file name(s) this engine installs into bin/.
    pub fn files(self) -> Vec<&'static str> {
        match self {
            EngineKind::YtDlp => vec!["yt-dlp.exe"],
            EngineKind::GalleryDl => vec!["gallery-dl.exe"],
            EngineKind::Deno => vec!["deno.exe"],
            // Filled from the manifest on update/rollback (DLL set varies).
            EngineKind::Ffmpeg => vec!["ffmpeg.exe", "ffprobe.exe"],
        }
    }
}

pub fn bin_dir() -> PathBuf {
    data_dir().join("bin")
}

pub fn prev_dir() -> PathBuf {
    data_dir().join("bin-prev")
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InstalledEngine {
    pub version: String,
    /// Release tag the binary came from (`"latest"` for FFmpeg-Builds,
    /// whose rolling release has no version tag — the asset SHA decides).
    pub tag: String,
    /// SHA-256 of the downloaded asset (exe/zip), as published.
    pub asset_sha256: String,
    /// Files installed into bin/ (for ffmpeg this includes the DLLs).
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Manifest {
    pub engines: BTreeMap<String, InstalledEngine>,
}

impl Manifest {
    pub fn load(bin: &Path) -> Manifest {
        let p = bin.join("versions.json");
        std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, bin: &Path) -> Result<(), DlError> {
        std::fs::create_dir_all(bin)?;
        let tmp = bin.join("versions.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap())?;
        std::fs::rename(tmp, bin.join("versions.json"))?;
        Ok(())
    }
}

/// SHA-256 hex of a byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Extract the expected SHA-256 for `asset_name` from a published checksum
/// file. Handles `<hash>  <name>` lines and Deno's PowerShell-formatted
/// files (`Hash : <hex>` on its own line, `Path : …<name>` on the next —
/// verified against the real deno 2.9.9 `.sha256sum` asset).
pub fn parse_expected_hash(text: &str, asset_name: &str) -> Option<String> {
    let hex_tokens: Vec<String> = text
        .split(|c: char| !(c.is_ascii_hexdigit()))
        .filter(|t| t.len() == 64)
        .map(|t| t.to_lowercase())
        .collect();
    for line in text.lines() {
        if line.contains(asset_name) {
            for tok in line.split(|c: char| !(c.is_ascii_hexdigit())) {
                if tok.len() == 64 {
                    return Some(tok.to_lowercase());
                }
            }
        }
    }
    // File lists exactly one asset (Deno's per-file sums): the sole hash
    // in the file is the expected one — but only when our asset is the
    // one named in the file (Deno's Path line names its zip).
    if !text.contains(asset_name) {
        return None;
    }
    let mut uniq: Vec<String> = Vec::new();
    for t in &hex_tokens {
        if !uniq.contains(t) {
            uniq.push(t.clone());
        }
    }
    if uniq.len() == 1 {
        uniq.into_iter().next()
    } else {
        None
    }
}

fn checksum_fail(detail: impl Into<String>) -> DlError {
    DlError::with_message(
        ErrorKind::Unknown,
        "An engine download failed its checksum check, so nothing was installed.",
    )
    .with_detail(detail.into())
}

/// Verify `bytes` against an expected hex digest; fail closed.
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), DlError> {
    let actual = sha256_hex(bytes);
    if actual.eq_ignore_ascii_case(expected_hex.trim()) {
        Ok(())
    } else {
        Err(checksum_fail(format!(
            "expected sha256 {expected_hex}, got {actual}"
        )))
    }
}

// ----- Release resolution ---------------------------------------------------

struct ResolvedAsset {
    tag: String,
    asset_name: String,
    download_url: String,
    checksum_url: Option<String>,
    /// Extract `dest_file` (zip entry) or all `bin/` entries (ffmpeg zip).
    zip_flatten_bin: bool,
}

fn arch() -> &'static str {
    std::env::consts::ARCH // "x86_64" | "aarch64" | "x86"
}

fn asset_for(kind: EngineKind) -> (String, String, bool) {
    // (asset name, checksum asset name, zip?)
    let a = arch();
    match kind {
        EngineKind::YtDlp => {
            let name = if a == "aarch64" { "yt-dlp_arm64.exe" } else { "yt-dlp.exe" };
            (name.into(), "SHA2-256SUMS".into(), false)
        }
        EngineKind::GalleryDl => (
            "gallery-dl.exe".into(),
            "SHA256SUMS".into(),
            false,
        ),
        EngineKind::Deno => {
            let name = match a {
                "aarch64" => "deno-aarch64-pc-windows-msvc.zip",
                _ => "deno-x86_64-pc-windows-msvc.zip",
            };
            (name.into(), format!("{name}.sha256sum"), true)
        }
        EngineKind::Ffmpeg => {
            let name = if a == "aarch64" {
                "ffmpeg-master-latest-winarm64-gpl-shared.zip"
            } else {
                "ffmpeg-master-latest-win64-gpl-shared.zip"
            };
            (name.into(), "checksums.sha256".into(), true)
        }
    }
}

async fn fetch_json(url: &str) -> Result<serde_json::Value, DlError> {
    let client = reqwest::Client::builder()
        .user_agent("MediaDownloader")
        .build()
        .map_err(|e| DlError::new(ErrorKind::Network).with_detail(e.to_string()))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| DlError::new(ErrorKind::Network).with_detail(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(DlError::new(ErrorKind::Network)
            .with_detail(format!("{url} -> {}", resp.status())));
    }
    let text = resp
        .text()
        .await
        .map_err(|e| DlError::new(ErrorKind::Network).with_detail(e.to_string()))?;
    serde_json::from_str(&text)
        .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))
}

async fn fetch_bytes(url: &str) -> Result<Vec<u8>, DlError> {
    let client = reqwest::Client::builder()
        .user_agent("MediaDownloader")
        .build()
        .map_err(|e| DlError::new(ErrorKind::Network).with_detail(e.to_string()))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| DlError::new(ErrorKind::Network).with_detail(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(DlError::new(ErrorKind::Network)
            .with_detail(format!("{url} -> {}", resp.status())));
    }
    resp.bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| DlError::new(ErrorKind::Network).with_detail(e.to_string()))
}

/// Resolve the latest release asset for `kind` from its official source.
async fn resolve(kind: EngineKind) -> Result<ResolvedAsset, DlError> {
    let (asset_name, checksum_name, is_zip) = asset_for(kind);
    let checksum_url_for = |base: &str| {
        base.rsplit_once('/')
            .map(|(dir, _)| format!("{dir}/{checksum_name}"))
    };
    match kind {
        EngineKind::YtDlp => {
            let v = fetch_json("https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest").await?;
            asset_from_github(v, kind, &asset_name, &checksum_name, is_zip)
        }
        EngineKind::Deno => {
            let v = fetch_json("https://api.github.com/repos/denoland/deno/releases/latest").await?;
            asset_from_github(v, kind, &asset_name, &checksum_name, is_zip)
        }
        EngineKind::Ffmpeg => {
            let v = fetch_json("https://api.github.com/repos/yt-dlp/FFmpeg-Builds/releases/latest").await?;
            asset_from_github(v, kind, &asset_name, &checksum_name, is_zip)
        }
        EngineKind::GalleryDl => {
            // Codeberg API (development moved there from GitHub, spec §6).
            let v = fetch_json("https://codeberg.org/api/v1/repos/mikf/gallery-dl/releases/latest").await?;
            let tag = v.get("tag_name").and_then(|t| t.as_str()).unwrap_or("").to_string();
            let assets = v.get("assets").and_then(|a| a.as_array()).cloned().unwrap_or_default();
            for a in &assets {
                if a.get("name").and_then(|n| n.as_str()) == Some(asset_name.as_str()) {
                    let url = a
                        .get("browser_download_url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .to_string();
                    let checksum_url = checksum_url_for(&url);
                    return Ok(ResolvedAsset {
                        tag,
                        asset_name: asset_name.clone(),
                        download_url: url,
                        checksum_url,
                        zip_flatten_bin: false,
                    });
                }
            }
            Err(DlError::new(ErrorKind::Network)
                .with_detail(format!("asset {asset_name} not in gallery-dl latest release")))
        }
    }
}

fn asset_from_github(
    v: serde_json::Value,
    kind: EngineKind,
    asset_name: &str,
    checksum_name: &str,
    is_zip: bool,
) -> Result<ResolvedAsset, DlError> {
    let tag = v.get("tag_name").and_then(|t| t.as_str()).unwrap_or("").to_string();
    let assets = v.get("assets").and_then(|a| a.as_array()).cloned().unwrap_or_default();
    // Find the checksum asset first: it may be listed after the binary.
    let checksum_url = assets.iter().find_map(|a| {
        if a.get("name").and_then(|n| n.as_str()) == Some(checksum_name) {
            a.get("browser_download_url").and_then(|u| u.as_str()).map(str::to_string)
        } else {
            None
        }
    });
    for a in &assets {
        let name = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let url = a.get("browser_download_url").and_then(|u| u.as_str()).unwrap_or("");
        if name == asset_name {
            return Ok(ResolvedAsset {
                tag: tag.clone(),
                asset_name: asset_name.to_string(),
                download_url: url.to_string(),
                checksum_url: checksum_url.clone(),
                zip_flatten_bin: kind == EngineKind::Ffmpeg && is_zip,
            });
        }
    }
    Err(DlError::new(ErrorKind::Network)
        .with_detail(format!("asset {asset_name} not in latest {} release", kind.code())))
}

// ----- Install / update / rollback ------------------------------------------

async fn version_of(bin_dir: &Path, kind: EngineKind) -> Option<String> {
    let file = match kind {
        EngineKind::YtDlp => "yt-dlp.exe",
        EngineKind::GalleryDl => "gallery-dl.exe",
        EngineKind::Deno => "deno.exe",
        EngineKind::Ffmpeg => "ffmpeg.exe",
    };
    let path = bin_dir.join(file);
    if !path.exists() {
        return None;
    }
    let args: Vec<String> = match kind {
        EngineKind::Ffmpeg => vec!["-version".into()],
        _ => vec!["--version".into()],
    };
    let out = crate::proc::capture(&path, &args).await.ok()?;
    // ffmpeg -version prints its banner to stdout.
    let line = out
        .stdout
        .first()
        .cloned()
        .or_else(|| out.stderr.lines().next().map(str::to_string))?;
    // ffmpeg first line: "ffmpeg version N-… Copyright …" — keep the banner token.
    if kind == EngineKind::Ffmpeg {
        let v = line
            .split_whitespace()
            .nth(2)
            .unwrap_or("ffmpeg")
            .to_string();
        Some(v)
    } else {
        Some(line.trim().to_string())
    }
}

/// Installed version string per engine kind (runs each binary's --version).
pub async fn installed_versions(bin: &Path) -> BTreeMap<String, Option<String>> {
    let mut m = BTreeMap::new();
    for k in EngineKind::all() {
        m.insert(k.code().to_string(), version_of(bin, k).await);
    }
    m
}

/// What is still missing in `bin` (by manifest + file presence).
pub fn missing_engines(bin: &Path) -> Vec<EngineKind> {
    let manifest = Manifest::load(bin);
    EngineKind::all()
        .into_iter()
        .filter(|k| {
            let rec = manifest.engines.get(k.code());
            match rec {
                None => true,
                Some(r) => r.files.iter().any(|f| !bin.join(f).exists()),
            }
        })
        .collect()
}

/// Download + verify + install one engine. Previous files are copied to
/// `prev/` first so `rollback` can restore them (§6).
pub async fn install_engine(bin: &Path, prev: &Path, kind: EngineKind) -> Result<InstalledEngine, DlError> {
    let asset = resolve(kind).await?;
    // Checksum first (fail closed, §6): no published hash → install nothing.
    let checksum_url = asset
        .checksum_url
        .clone()
        .ok_or_else(|| checksum_fail(format!("no checksum asset for {}", asset.asset_name)))?;
    let sum_bytes = fetch_bytes(&checksum_url).await?;
    let sum_text = String::from_utf8_lossy(&sum_bytes).into_owned();
    let expected = parse_expected_hash(&sum_text, &asset.asset_name)
        .ok_or_else(|| checksum_fail("could not find a SHA-256 for the asset"))?;

    let bytes = fetch_bytes(&asset.download_url).await?;
    verify_sha256(&bytes, &expected)?;

    std::fs::create_dir_all(bin)?;
    std::fs::create_dir_all(prev)?;

    // Stash previous files for rollback.
    let old_files: Vec<String> = {
        let manifest = Manifest::load(bin);
        manifest
            .engines
            .get(kind.code())
            .map(|r| r.files.clone())
            .unwrap_or_else(|| kind.files().iter().map(|s| s.to_string()).collect())
    };
    for f in &old_files {
        let src = bin.join(f);
        if src.exists() {
            std::fs::copy(&src, prev.join(f))?;
        }
    }
    // Pin prev manifest for rollback version bookkeeping.
    let _ = std::fs::copy(bin.join("versions.json"), prev.join("versions.json"));

    let installed_files = extract_asset(&bytes, &asset, bin)?;
    let version = version_of(bin, kind).await.unwrap_or_default();
    let rec = InstalledEngine {
        version,
        tag: asset.tag.clone(),
        asset_sha256: expected,
        files: installed_files,
    };
    let mut manifest = Manifest::load(bin);
    manifest.engines.insert(kind.code().to_string(), rec.clone());
    manifest.save(bin)?;
    Ok(rec)
}

fn extract_asset(bytes: &[u8], asset: &ResolvedAsset, bin: &Path) -> Result<Vec<String>, DlError> {
    let is_zip = asset.asset_name.ends_with(".zip");
    if !is_zip {
        // Plain .exe asset: file name from the asset name.
        let dest = bin.join(&asset.asset_name);
        let tmp = bin.join(format!("{}.tmp", asset.asset_name));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &dest)?;
        return Ok(vec![asset.asset_name.clone()]);
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(format!("bad zip: {e}")))?;
    let mut installed = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?;
        let Some(name) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let name_str = name.to_string_lossy().replace('\\', "/");
        let dest_name: Option<String> = if asset.zip_flatten_bin {
            // ffmpeg zip: */bin/<file> → bin/<file>
            if name_str.contains("/bin/") && !name_str.ends_with('/') {
                Some(name_str.rsplit('/').next().unwrap().to_string())
            } else {
                None
            }
        } else if name_str == "deno.exe" || name_str.ends_with("/deno.exe") {
            Some("deno.exe".into())
        } else {
            None
        };
        let Some(dest_name) = dest_name else { continue };
        let dest = bin.join(&dest_name);
        let tmp = bin.join(format!("{dest_name}.tmp"));
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut buf)
            .map_err(|e| DlError::new(ErrorKind::Unknown).with_detail(e.to_string()))?;
        std::fs::write(&tmp, &buf)?;
        std::fs::rename(&tmp, &dest)?;
        installed.push(dest_name);
    }
    if installed.is_empty() {
        return Err(DlError::new(ErrorKind::Unknown)
            .with_detail(format!("no engine files in {}", asset.asset_name)));
    }
    Ok(installed)
}

/// Install every missing engine (first run, spec §6 / milestone M1).
/// Returns the kinds that were installed.
pub async fn install_missing(bin: &Path, prev: &Path) -> Result<Vec<EngineKind>, DlError> {
    let mut done = Vec::new();
    for kind in missing_engines(bin) {
        install_engine(bin, prev, kind).await?;
        done.push(kind);
    }
    Ok(done)
}

/// Check whether a newer release exists for `kind`. Compares the manifest
/// tag (and, for rolling FFmpeg releases, the asset SHA-256).
pub async fn update_available(bin: &Path, kind: EngineKind) -> Result<Option<String>, DlError> {
    let asset = resolve(kind).await?;
    let manifest = Manifest::load(bin);
    let rec = manifest.engines.get(kind.code());
    let Some(rec) = rec else {
        return Ok(Some("not installed".into()));
    };
    if kind == EngineKind::Ffmpeg {
        // Rolling "latest" release: tag never changes; compare checksums.
        let checksum_url = asset.checksum_url.clone().unwrap_or_default();
        let sum = fetch_bytes(&checksum_url).await?;
        let text = String::from_utf8_lossy(&sum).into_owned();
        let expected = parse_expected_hash(&text, &asset.asset_name).unwrap_or_default();
        if !expected.is_empty() && !expected.eq_ignore_ascii_case(&rec.asset_sha256) {
            return Ok(Some(asset.tag));
        }
        return Ok(None);
    }
    if asset.tag != rec.tag {
        return Ok(Some(asset.tag));
    }
    Ok(None)
}

/// Update one engine if a newer release exists; returns true if installed.
pub async fn update_engine(bin: &Path, prev: &Path, kind: EngineKind) -> Result<bool, DlError> {
    match update_available(bin, kind).await? {
        Some(_) => {
            install_engine(bin, prev, kind).await?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Roll back one engine to the previously installed files (§6).
pub fn rollback(bin: &Path, prev: &Path, kind: EngineKind) -> Result<(), DlError> {
    let mut manifest = Manifest::load(bin);
    let files: Vec<String> = manifest
        .engines
        .get(kind.code())
        .map(|r| r.files.clone())
        .unwrap_or_else(|| kind.files().iter().map(|s| s.to_string()).collect());
    let mut restored = 0;
    for f in &files {
        let src = prev.join(f);
        if src.exists() {
            std::fs::copy(&src, bin.join(f))?;
            restored += 1;
        }
    }
    if restored == 0 {
        return Err(DlError::with_message(
            ErrorKind::EngineMissing,
            "There is no previous engine version to roll back to.",
        ));
    }
    // Restore the previous manifest record if we saved one.
    if let Ok(prev_manifest) = std::fs::read_to_string(prev.join("versions.json")) {
        if let Ok(pm) = serde_json::from_str::<Manifest>(&prev_manifest) {
            if let Some(old) = pm.engines.get(kind.code()) {
                manifest.engines.insert(kind.code().to_string(), old.clone());
                manifest.save(bin)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_standard_sum_files() {
        let sums = "ac8abef21e2c2a6a341cff7969b05497aad40390b22beb5ab1bd1cdcf8792df5  yt-dlp.exe\n";
        assert_eq!(
            parse_expected_hash(sums, "yt-dlp.exe").as_deref(),
            Some("ac8abef21e2c2a6a341cff7969b05497aad40390b22beb5ab1bd1cdcf8792df5")
        );
        // Wrong asset in a multi-asset file must not match.
        assert_eq!(parse_expected_hash(sums, "deno.zip"), None);
    }

    #[test]
    fn parses_deno_powershell_format() {
        // Real deno 2.9.9 .sha256sum asset format (verified by download).
        let text = "\r\nAlgorithm : SHA256\r\nHash      : EFDEB5D780FABA02B4AF2DDDAAAE6B360C188F97F0E43774DF56E0240B7AEADE\r\nPath      : C:\\a\\deno\\deno\\target\\release\\deno-x86_64-pc-windows-msvc.zip\r\n\r\n";
        assert_eq!(
            parse_expected_hash(text, "deno-x86_64-pc-windows-msvc.zip").as_deref(),
            Some("efdeb5d780faba02b4af2dddaaae6b360c188f97f0e43774df56e0240b7aeade")
        );
    }

    #[test]
    fn verify_fails_on_mismatch() {
        assert!(verify_sha256(b"abc", &sha256_hex(b"abc")).is_ok());
        assert!(verify_sha256(b"abc", &sha256_hex(b"abd")).is_err());
    }

    #[test]
    fn asset_names_per_arch() {
        let (n, c, z) = asset_for(EngineKind::Deno);
        assert!(n.ends_with(".zip") && z);
        assert_eq!(c, format!("{n}.sha256sum"));
        assert_eq!(asset_for(EngineKind::YtDlp).1, "SHA2-256SUMS");
        assert_eq!(asset_for(EngineKind::GalleryDl).1, "SHA256SUMS");
        assert_eq!(asset_for(EngineKind::Ffmpeg).1, "checksums.sha256");
    }
}
