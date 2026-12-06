//! Google Drive backup support (OAuth, Drive v3 REST client, and backup planner).

pub mod api;
pub mod hash_cache;
pub mod oauth;
pub mod plan;
pub mod worker;

pub use api::{ApiError, GDriveClient, RemoteFile, StorageQuota};
pub use hash_cache::{CacheKey, CacheValue, DateSource, FileDigest, HashCache, LoadReport};
pub use oauth::{
    account_status_from_paths, client_secret_path, delete_token, ensure_valid_token,
    load_client_config, load_saved_account_status, load_token, open_browser, parse_id_token_claims,
    pkce_s256_challenge, refresh_access_token, run_installed_app_oauth, save_token,
    scope_grants_drive_file, token_path, AccountStatus, IdTokenClaims, InstalledClientConfig,
    StoredToken, DRIVE_FILE_SCOPE, GDRIVE_SCOPES,
};
pub use plan::{
    build_backup_plan, classify_file, filter_files_by_scope, remote_folder_for,
    storage_warning_for, summarize_plan, BackupPlan, BackupPlanRequest, BackupScope,
    PlanProgressCallback, PlannedFile, PlannedFileStatus, UNKNOWN_DATE_FOLDER,
};
pub use worker::{
    classify_verification, execute_backup_plan, import_client_secret_file, run_preflight,
    BackupRunSummary, GDriveWorkerEvent, VerifyOutcome,
};

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

const SHA256_BUF_SIZE: usize = 1024 * 1024;

/// Returns the external application data directory for Google Drive config, tokens, and caches.
///
/// Never points inside photo folders.
pub fn gdrive_data_dir() -> Result<PathBuf, String> {
    let base = crate::triage::data_base_dir()
        .ok_or_else(|| "Unable to determine application data directory".to_string())?;
    Ok(base.join("rawpicker").join("gdrive"))
}

/// Computes the streaming SHA-256 digest (lowercase 64-char hex) and byte length of `path`.
pub fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    let mut file =
        File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; SHA256_BUF_SIZE];
    let mut total_bytes: u64 = 0;

    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(chunk) = buf.get(..n) {
                    hasher.update(chunk);
                }
                total_bytes = total_bytes.saturating_add(n as u64);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("Failed to read {}: {e}", path.display())),
        }
    }

    let digest = hasher.finalize();
    Ok((bytes_to_hex_lower(&digest), total_bytes))
}

fn bytes_to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_test_file(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "rawpicker_gdrive_mod_{name}_{}_{}.bin",
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn test_sha256_file_known_vector_and_large_stream() {
        let path = temp_test_file("abc");
        {
            let mut f = File::create(&path).expect("create temp file");
            f.write_all(b"abc").expect("write abc");
        }
        let (hex, len) = sha256_file(&path).expect("hash abc");
        assert_eq!(len, 3);
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(&path);

        // Multi-chunk (> 1 MiB) streaming test
        let large_path = temp_test_file("large");
        let payload = vec![0x42u8; SHA256_BUF_SIZE + 12345];
        {
            let mut f = File::create(&large_path).expect("create large temp file");
            f.write_all(&payload).expect("write payload");
        }
        let expected = bytes_to_hex_lower(&Sha256::digest(&payload));
        let (large_hex, large_len) = sha256_file(&large_path).expect("hash large file");
        assert_eq!(large_len, payload.len() as u64);
        assert_eq!(large_hex, expected);
        let _ = std::fs::remove_file(&large_path);
    }
}
