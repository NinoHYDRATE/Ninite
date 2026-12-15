//! Authentication (spec §7): per-platform Netscape `cookies.txt` import,
//! encrypted at rest with Windows DPAPI, decrypted to a temp file only for
//! the duration of a job, then deleted; leftovers are cleaned at startup.
//! Alternatively `--cookies-from-browser firefox` (Chrome/Edge cookie
//! decryption is not attempted). Never logs cookies, never sends them
//! anywhere, never asks for a password.
//!
//! DPAPI is called directly through crypt32 FFI (no extra crate).

use crate::error::{DlError, ErrorKind};
use crate::paths::data_dir;
use crate::routing::Platform;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredAuth {
    /// No cookies stored for this platform.
    None,
    /// Encrypted cookies file present (DPAPI blob on disk).
    File,
    /// Use Firefox's cookie store at job time.
    Firefox,
}

pub fn cookies_dir() -> PathBuf {
    data_dir().join("cookies")
}

/// Temp-file prefix for decrypted cookies (cleaned at startup, §7).
pub const TEMP_PREFIX: &str = "MediaDownloader-cookies-";

pub struct CookieStore {
    pub dir: PathBuf,
}

impl Default for CookieStore {
    fn default() -> Self {
        CookieStore { dir: cookies_dir() }
    }
}

impl CookieStore {
    pub fn new(dir: PathBuf) -> Self {
        CookieStore { dir }
    }

    fn path_for(&self, platform: Platform) -> PathBuf {
        self.dir.join(format!("{}.dpapi", platform.code()))
    }

    pub fn has(&self, platform: Platform) -> bool {
        self.path_for(platform).exists()
    }

    pub fn clear(&self, platform: Platform) -> Result<(), DlError> {
        let p = self.path_for(platform);
        if p.exists() {
            std::fs::remove_file(p)?;
        }
        Ok(())
    }

    /// Import a Netscape cookies.txt: read it, DPAPI-encrypt, store blob.
    pub fn store(&self, platform: Platform, src_cookies_txt: &Path) -> Result<(), DlError> {
        let plain = std::fs::read(src_cookies_txt)?;
        if plain.is_empty() {
            return Err(DlError::with_message(
                ErrorKind::Unknown,
                "That cookies file is empty.",
            ));
        }
        let blob = dpapi_encrypt(&plain)?;
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.path_for(platform), blob)?;
        Ok(())
    }

    /// Decrypt to a temp file for one job. Caller MUST delete it right
    /// after the job (the queue does); `cleanup_leftovers` runs at startup.
    pub fn materialize_temp(&self, platform: Platform) -> Result<Option<PathBuf>, DlError> {
        let p = self.path_for(platform);
        if !p.exists() {
            return Ok(None);
        }
        let blob = std::fs::read(&p)?;
        let plain = dpapi_decrypt(&blob)?;
        let uniq = format!(
            "{}{}-{}-{}.txt",
            TEMP_PREFIX,
            platform.code(),
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let tmp = std::env::temp_dir().join(uniq);
        std::fs::write(&tmp, plain)?;
        Ok(Some(tmp))
    }

    /// Delete decrypted temp files left by a crashed run (spec §7).
    pub fn cleanup_leftovers(dir: &Path) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some(rest) = name.strip_prefix(TEMP_PREFIX) {
                    let _ = rest;
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    pub fn cleanup_temp_leftovers_at_startup() {
        Self::cleanup_leftovers(&std::env::temp_dir());
    }
}

// ----- DPAPI via crypt32 FFI (Windows only) --------------------------------

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    type Bool = i32;
    type Dword = u32;
    const CRYPTPROTECT_UI_FORBIDDEN: Dword = 0x1;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            descr: *const u16,
            entropy: *const DataBlob,
            reserved: *const c_void,
            prompt: *const c_void,
            flags: Dword,
            data_out: *mut DataBlob,
        ) -> Bool;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            descr: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *const c_void,
            prompt: *const c_void,
            flags: Dword,
            data_out: *mut DataBlob,
        ) -> Bool;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    fn run(
        input: &[u8],
        protect: bool,
    ) -> Result<Vec<u8>, String> {
        unsafe {
            let mut in_blob = DataBlob {
                cb_data: input.len() as u32,
                pb_data: input.as_ptr() as *mut u8,
            };
            let mut out_blob = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
            let ok = if protect {
                CryptProtectData(
                    &in_blob,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out_blob,
                )
            } else {
                // `in_blob` must be mutable-looking for the FFI signature;
                // the call never writes through pb_data on input.
                in_blob.pb_data = input.as_ptr() as *mut u8;
                CryptUnprotectData(
                    &in_blob,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out_blob,
                )
            };
            if ok == 0 || out_blob.pb_data.is_null() {
                return Err("DPAPI call failed".into());
            }
            let out = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec();
            LocalFree(out_blob.pb_data as *mut c_void);
            Ok(out)
        }
    }

    pub fn encrypt(data: &[u8]) -> Result<Vec<u8>, String> {
        run(data, true)
    }
    pub fn decrypt(data: &[u8]) -> Result<Vec<u8>, String> {
        run(data, false)
    }
}

pub fn dpapi_encrypt(data: &[u8]) -> Result<Vec<u8>, DlError> {
    #[cfg(windows)]
    {
        dpapi::encrypt(data).map_err(|e| {
            DlError::with_message(
                ErrorKind::Unknown,
                "Encrypting the cookies file failed.",
            )
            .with_detail(e)
        })
    }
    #[cfg(not(windows))]
    {
        let _ = data;
        Err(DlError::with_message(
            ErrorKind::Unsupported,
            "Cookie encryption needs Windows (DPAPI).",
        ))
    }
}

pub fn dpapi_decrypt(data: &[u8]) -> Result<Vec<u8>, DlError> {
    #[cfg(windows)]
    {
        dpapi::decrypt(data).map_err(|e| {
            DlError::with_message(
                ErrorKind::Unknown,
                "Decrypting the stored cookies failed.",
            )
            .with_detail(e)
        })
    }
    #[cfg(not(windows))]
    {
        let _ = data;
        Err(DlError::with_message(
            ErrorKind::Unsupported,
            "Cookie decryption needs Windows (DPAPI).",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn dpapi_round_trip() {
        let blob = dpapi_encrypt(b"example.com\tTRUE\t/\tFALSE\tn\tv\t1").unwrap();
        assert_ne!(blob, b"example.com\tTRUE\t/\tFALSE\tn\tv\t1");
        let back = dpapi_decrypt(&blob).unwrap();
        assert_eq!(back, b"example.com\tTRUE\t/\tFALSE\tn\tv\t1");
    }

    #[test]
    fn store_materialize_cleanup_cycle() {
        // On non-Windows DPAPI is unavailable; the cycle is Windows-only.
        #[cfg(windows)]
        {
            let dir = std::env::temp_dir().join(format!(
                "md-cookies-test-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let store = CookieStore::new(dir.clone());
            let src = dir.join("src.txt");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&src, b"# Netscape HTTP Cookie File\n").unwrap();
            store.store(Platform::Instagram, &src).unwrap();
            assert!(store.has(Platform::Instagram));
            // Stored blob must not contain the plaintext.
            let blob = std::fs::read(store.path_for(Platform::Instagram)).unwrap();
            assert!(!blob.windows(8).any(|w| w == b"Netscape"));
            let tmp = store.materialize_temp(Platform::Instagram).unwrap().unwrap();
            assert_eq!(std::fs::read(&tmp).unwrap(), b"# Netscape HTTP Cookie File\n");
            std::fs::remove_file(&tmp).unwrap();
            store.clear(Platform::Instagram).unwrap();
            assert!(!store.has(Platform::Instagram));
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn cleanup_removes_our_temp_files_only() {
        let dir = std::env::temp_dir().join(format!(
            "md-cookies-clean-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mine = dir.join(format!("{TEMP_PREFIX}instagram-1-2.txt"));
        let other = dir.join("keep-me.txt");
        std::fs::write(&mine, b"x").unwrap();
        std::fs::write(&other, b"y").unwrap();
        CookieStore::cleanup_leftovers(&dir);
        assert!(!mine.exists());
        assert!(other.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
