//! Pure-Rust Google Photos backup workflow helpers for background threads.
//!
//! This module has no GUI dependencies. The GUI spawns threads that call these helpers and
//! forwards [`GPhotosWorkerEvent`] values over a channel.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::gphotos::api::{
    ApiError, BatchCreateItemResult, GPhotosClient, NewUploadItem, MAX_BATCH_CREATE_ITEMS,
};
use crate::gphotos::gphotos_data_dir;
use crate::gphotos::ledger::{Ledger, LedgerEntry, RecordState};
use crate::gphotos::oauth::{
    client_secret_path, load_client_config, load_token, parse_client_config_json,
    refresh_access_token, AccountStatus, InstalledClientConfig, StoredToken,
};
use crate::gphotos::plan::{BackupPlan, PlannedFile, PlannedFileStatus};

/// MIME type sent in `X-Goog-Upload-Content-Type` for Nikon NEF files.
const NEF_CONTENT_TYPE: &str = "image/x-nikon-nef";
/// Refresh the access token when it expires within this many seconds.
const TOKEN_REFRESH_SKEW_SECS: u64 = 60;

/// Events sent from background threads to the GUI.
#[derive(Debug, Clone)]
pub enum GPhotosWorkerEvent {
    AccountUpdated(Result<AccountStatus, String>),
    PreflightProgress {
        hashed: usize,
        total: usize,
    },
    PreflightFinished(Result<BackupPlan, String>),
    UploadProgress {
        completed: usize,
        total: usize,
        current_file: String,
        phase: String,
    },
    UploadFinished(Result<BackupRunSummary, String>),
}

/// Outcome of a backup run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupRunSummary {
    pub album_name: String,
    pub album_id: String,
    pub album_product_url: Option<String>,
    pub uploaded: usize,
    pub skipped_already_in_album: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub errors: Vec<String>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Returns `true` when an access token expiring at `expires_at_unix` needs a refresh at `now_unix`.
fn token_needs_refresh(now_unix: u64, expires_at_unix: u64) -> bool {
    now_unix.saturating_add(TOKEN_REFRESH_SKEW_SECS) >= expires_at_unix
}

fn remove_tmp_best_effort(path: &Path) {
    if fs::remove_file(path).is_err() {
        // Best-effort cleanup of a temporary file.
    }
}

/// Validates `src` as an installed OAuth client config and copies it to
/// `gphotos_data_dir()/client_secret.json`.
///
/// The copy is atomic (`.tmp` + rename) and uses mode `0o600` on Unix.
pub fn import_client_secret_file(src: &Path) -> Result<PathBuf, String> {
    let dest = client_secret_path()?;
    import_client_secret_to(src, &dest)?;
    Ok(dest)
}

fn import_client_secret_to(src: &Path, dest: &Path) -> Result<(), String> {
    // Validate through the same loader the OAuth flow uses.
    load_client_config(Some(src))?;
    let text = fs::read_to_string(src)
        .map_err(|e| format!("Failed to read client config {}: {e}", src.display()))?;
    // Re-validate the exact bytes that will be written.
    parse_client_config_json(&text)?;

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }

    let tmp_path = dest.with_extension("json.tmp");
    {
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("Failed to create temporary client config file: {e}"))?;
        if let Err(e) = file
            .write_all(text.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all())
        {
            remove_tmp_best_effort(&tmp_path);
            return Err(format!("Failed to write temporary client config file: {e}"));
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)) {
            remove_tmp_best_effort(&tmp_path);
            return Err(format!("Failed to set permissions on client config file: {e}"));
        }
    }

    fs::rename(&tmp_path, dest).map_err(|e| {
        remove_tmp_best_effort(&tmp_path);
        format!("Failed to finalize client config {}: {e}", dest.display())
    })
}

/// Returns a valid access token, refreshing and saving `token` atomically when needed.
///
/// With `force` set, the token refreshes even if it has not expired (used after a 401).
fn ensure_valid_access_token(
    client: &GPhotosClient,
    config: &InstalledClientConfig,
    token: &mut StoredToken,
    force: bool,
) -> Result<String, String> {
    if force || token_needs_refresh(now_unix_secs(), token.expires_at_unix) {
        let refreshed = refresh_access_token(client.agent(), config, token)?;
        *token = refreshed;
    }
    Ok(token.access_token.clone())
}

/// API caller that retries once after a forced token refresh on `ApiError::Unauthorized`.
struct AuthSession<'a> {
    client: &'a GPhotosClient,
    config: &'a InstalledClientConfig,
    token: StoredToken,
}

impl<'a> AuthSession<'a> {
    fn new(
        client: &'a GPhotosClient,
        config: &'a InstalledClientConfig,
        mut token: StoredToken,
    ) -> Result<Self, String> {
        ensure_valid_access_token(client, config, &mut token, false)?;
        Ok(Self {
            client,
            config,
            token,
        })
    }

    fn call<T, Op>(&mut self, mut op: Op) -> Result<T, ApiError>
    where
        Op: FnMut(&GPhotosClient, &str) -> Result<T, ApiError>,
    {
        match op(self.client, &self.token.access_token) {
            Err(ApiError::Unauthorized(_)) => {
                ensure_valid_access_token(self.client, self.config, &mut self.token, true)
                    .map_err(ApiError::Unauthorized)?;
                op(self.client, &self.token.access_token)
            }
            other => other,
        }
    }
}

fn batch_result_succeeded(result: &BatchCreateItemResult) -> bool {
    result.status_code == 0 && result.media_item_id.is_some()
}

fn batch_result_error(result: &BatchCreateItemResult) -> String {
    match result.status_message.as_deref().filter(|m| !m.is_empty()) {
        Some(msg) => format!("batchCreate status {}: {msg}", result.status_code),
        None => format!("batchCreate status {}", result.status_code),
    }
}

fn media_record(
    account_sub: &str,
    album_id: &str,
    entry: &PlannedFile,
    media_item_id: Option<String>,
    state: RecordState,
) -> LedgerEntry {
    LedgerEntry::MediaRecord {
        account_sub: account_sub.to_string(),
        album_id: album_id.to_string(),
        source_sha256: entry.source_sha256.clone(),
        filename: entry.filename.clone(),
        size_bytes: entry.size_bytes,
        capture_date: None,
        media_item_id,
        state,
        updated_at_unix: now_unix_secs(),
    }
}

/// Uploads all `ToUpload` and `PendingRecovery` files of `plan` to Google Photos.
///
/// `on_progress` receives `(completed, total, current_file, phase)`.
pub fn execute_backup_plan<F>(
    plan: &BackupPlan,
    account_sub: &str,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<BackupRunSummary, String>
where
    F: FnMut(usize, usize, String, String),
{
    let work: Vec<&PlannedFile> = plan
        .entries
        .iter()
        .filter(|e| {
            matches!(
                e.status,
                PlannedFileStatus::ToUpload | PlannedFileStatus::PendingRecovery
            )
        })
        .collect();
    let skipped = plan
        .entries
        .iter()
        .filter(|e| e.status == PlannedFileStatus::AlreadyInAlbum)
        .count();
    if work.is_empty() {
        return Err("No files to upload".to_string());
    }
    let total = work.len();

    // 1. OAuth client config and saved token.
    let config = load_client_config(None)?;
    let token = load_token()?.ok_or_else(|| "Not signed in to Google".to_string())?;
    if token.account_sub != account_sub {
        return Err("Signed-in Google account changed; re-run the pre-flight scan".to_string());
    }
    let client = GPhotosClient::new();
    let mut auth = AuthSession::new(&client, &config, token)?;

    // 2. Ledger.
    let ledger_path = gphotos_data_dir()?.join("ledger.jsonl");
    let (mut ledger, _report) = Ledger::load_from_path(&ledger_path)?;

    // 3. Resolve or create the album.
    on_progress(0, total, String::new(), "Preparing album".to_string());
    let (album_id, album_product_url) = match plan.existing_album_id.as_deref() {
        Some(id) => {
            // Best effort: the product URL is only used for display.
            let url = auth
                .call(|c, t| c.get_album_with_cancel(t, id, cancel))
                .ok()
                .and_then(|a| a.product_url);
            (id.to_string(), url)
        }
        None => {
            let album = auth
                .call(|c, t| c.create_album_with_cancel(t, &plan.album_name, cancel))
                .map_err(|e| match e {
                    ApiError::Cancelled => "Backup cancelled before album creation".to_string(),
                    other => format!("Failed to create album: {other}"),
                })?;
            ledger.append_entry(&LedgerEntry::AlbumMapping {
                account_sub: account_sub.to_string(),
                album_name: plan.album_name.clone(),
                album_id: album.id.clone(),
                created_at_unix: now_unix_secs(),
            })?;
            (album.id, album.product_url)
        }
    };

    let mut summary = BackupRunSummary {
        album_name: plan.album_name.clone(),
        album_id: album_id.clone(),
        album_product_url,
        skipped_already_in_album: skipped,
        ..BackupRunSummary::default()
    };

    // 5. Sequential chunks.
    let mut completed = 0usize;
    'chunks: for chunk in work.chunks(MAX_BATCH_CREATE_ITEMS) {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        let mut uploaded: Vec<(&PlannedFile, String)> = Vec::with_capacity(chunk.len());
        let mut handled = 0usize;
        for &entry in chunk {
            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break;
            }
            on_progress(
                completed + handled,
                total,
                entry.filename.clone(),
                "Uploading".to_string(),
            );
            let res = auth.call(|c, t| {
                c.upload_raw_bytes_with_cancel(t, &entry.path, NEF_CONTENT_TYPE, cancel)
            });
            match res {
                Ok(upload_token) => uploaded.push((entry, upload_token)),
                Err(ApiError::Cancelled) => {
                    summary.cancelled = true;
                    break;
                }
                Err(e) => {
                    summary.failed += 1;
                    summary.errors.push(format!("{}: {e}", entry.filename));
                }
            }
            handled += 1;
            on_progress(
                completed + handled,
                total,
                entry.filename.clone(),
                "Uploaded".to_string(),
            );
        }

        if !uploaded.is_empty() {
            // Durable Pending records BEFORE batchCreate.
            for (entry, _) in &uploaded {
                let rec = media_record(account_sub, &album_id, entry, None, RecordState::Pending);
                if let Err(e) = ledger.append_entry(&rec) {
                    summary.failed += uploaded.len();
                    summary
                        .errors
                        .push(format!("Ledger write failed; stopping backup: {e}"));
                    break 'chunks;
                }
            }

            let items: Vec<NewUploadItem> = uploaded
                .iter()
                .map(|(entry, token)| NewUploadItem {
                    upload_token: token.clone(),
                    file_name: entry.filename.clone(),
                })
                .collect();
            let last_name = uploaded
                .last()
                .map(|(entry, _)| entry.filename.clone())
                .unwrap_or_default();
            on_progress(
                completed + handled,
                total,
                last_name.clone(),
                "Adding to album".to_string(),
            );

            match auth.call(|c, t| c.batch_create_with_cancel(t, &album_id, &items, cancel)) {
                Ok(results) => {
                    let by_token: HashMap<&str, &BatchCreateItemResult> = results
                        .iter()
                        .map(|r| (r.upload_token.as_str(), r))
                        .collect();
                    let mut ledger_failed = false;
                    for (entry, upload_token) in &uploaded {
                        let (rec, ok) = match by_token.get(upload_token.as_str()) {
                            Some(r) if batch_result_succeeded(r) => (
                                Some(media_record(
                                    account_sub,
                                    &album_id,
                                    entry,
                                    r.media_item_id.clone(),
                                    RecordState::Done,
                                )),
                                true,
                            ),
                            Some(r) => {
                                summary
                                    .errors
                                    .push(format!("{}: {}", entry.filename, batch_result_error(r)));
                                (
                                    Some(media_record(
                                        account_sub,
                                        &album_id,
                                        entry,
                                        None,
                                        RecordState::Failed,
                                    )),
                                    false,
                                )
                            }
                            None => {
                                // Unknown outcome: keep the Pending record for later recovery.
                                summary.errors.push(format!(
                                    "{}: no batchCreate result returned (left pending)",
                                    entry.filename
                                ));
                                (None, false)
                            }
                        };
                        if ok {
                            summary.uploaded += 1;
                        } else {
                            summary.failed += 1;
                        }
                        if let Some(rec) = rec {
                            if let Err(e) = ledger.append_entry(&rec) {
                                summary
                                    .errors
                                    .push(format!("Ledger write failed; stopping backup: {e}"));
                                ledger_failed = true;
                                break;
                            }
                        }
                    }
                    completed += handled;
                    on_progress(completed, total, last_name, "Batch committed".to_string());
                    if ledger_failed {
                        break 'chunks;
                    }
                }
                Err(ApiError::Cancelled) => {
                    // Pending records remain for recovery on the next run.
                    summary.cancelled = true;
                    summary
                        .errors
                        .push("Cancelled during batchCreate; items left pending".to_string());
                    break 'chunks;
                }
                Err(e) => {
                    // Pending records remain: the server outcome is unknown.
                    summary.failed += uploaded.len();
                    summary
                        .errors
                        .push(format!("batchCreate failed (items left pending): {e}"));
                    break 'chunks;
                }
            }
        } else {
            completed += handled;
        }

        if summary.cancelled {
            break;
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_CLIENT_JSON: &str = r#"{
        "installed": {
            "client_id": "id.apps.googleusercontent.com",
            "client_secret": "test-secret",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": "https://oauth2.googleapis.com/token"
        }
    }"#;

    fn temp_dir_for_test(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_worker_test_{name}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn test_import_client_secret_valid_json() {
        let dir = temp_dir_for_test("import_ok");
        let src = dir.join("src.json");
        let dest = dir.join("nested").join("client_secret.json");
        fs::write(&src, VALID_CLIENT_JSON).expect("write src");

        import_client_secret_to(&src, &dest).expect("import valid json");
        let copied = fs::read_to_string(&dest).expect("read dest");
        assert_eq!(copied, VALID_CLIENT_JSON);
        assert!(!dest.with_extension("json.tmp").exists());
        assert!(load_client_config(Some(&dest)).is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&dest).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Re-import overwrites atomically.
        import_client_secret_to(&src, &dest).expect("re-import");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn test_import_client_secret_invalid_json() {
        let dir = temp_dir_for_test("import_bad");
        let dest = dir.join("client_secret.json");

        let not_json = dir.join("not_json.json");
        fs::write(&not_json, "this is not json").expect("write");
        assert!(import_client_secret_to(&not_json, &dest).is_err());

        let wrong_shape = dir.join("web.json");
        fs::write(&wrong_shape, r#"{"web":{"client_id":"x"}}"#).expect("write");
        assert!(import_client_secret_to(&wrong_shape, &dest).is_err());

        let empty_fields = dir.join("empty.json");
        fs::write(
            &empty_fields,
            r#"{"installed":{"client_id":"","client_secret":"s","auth_uri":"a","token_uri":"t"}}"#,
        )
        .expect("write");
        assert!(import_client_secret_to(&empty_fields, &dest).is_err());

        let missing = dir.join("missing.json");
        assert!(import_client_secret_to(&missing, &dest).is_err());

        assert!(!dest.exists());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn test_token_needs_refresh() {
        assert!(token_needs_refresh(1_000, 1_000));
        assert!(token_needs_refresh(1_000, 1_059));
        assert!(!token_needs_refresh(1_000, 1_061));
        assert!(token_needs_refresh(u64::MAX, u64::MAX));
    }

    fn result(code: i32, id: Option<&str>, msg: Option<&str>) -> BatchCreateItemResult {
        BatchCreateItemResult {
            upload_token: "tok".to_string(),
            status_code: code,
            status_message: msg.map(str::to_string),
            media_item_id: id.map(str::to_string),
            product_url: None,
        }
    }

    #[test]
    fn test_batch_result_classification() {
        assert!(batch_result_succeeded(&result(0, Some("m1"), Some("Success"))));
        assert!(!batch_result_succeeded(&result(0, None, None)));
        assert!(!batch_result_succeeded(&result(3, None, Some("Invalid image"))));
        assert!(!batch_result_succeeded(&result(3, Some("m1"), None)));

        assert_eq!(
            batch_result_error(&result(3, None, Some("Invalid image"))),
            "batchCreate status 3: Invalid image"
        );
        assert_eq!(
            batch_result_error(&result(13, None, Some(""))),
            "batchCreate status 13"
        );
    }

    #[test]
    fn test_media_record_fields() {
        let entry = PlannedFile {
            path: PathBuf::from("/photos/a.NEF"),
            filename: "a.NEF".to_string(),
            source_sha256: "abc".to_string(),
            size_bytes: 42,
            status: PlannedFileStatus::ToUpload,
        };
        let rec = media_record("sub", "album", &entry, Some("m1".to_string()), RecordState::Done);
        assert!(matches!(rec, LedgerEntry::MediaRecord { .. }));
        if let LedgerEntry::MediaRecord {
            account_sub,
            album_id,
            source_sha256,
            filename,
            size_bytes,
            media_item_id,
            state,
            ..
        } = rec
        {
            assert_eq!(account_sub, "sub");
            assert_eq!(album_id, "album");
            assert_eq!(source_sha256, "abc");
            assert_eq!(filename, "a.NEF");
            assert_eq!(size_bytes, 42);
            assert_eq!(media_item_id.as_deref(), Some("m1"));
            assert_eq!(state, RecordState::Done);
        }
    }

    #[test]
    fn test_execute_backup_plan_rejects_empty_work() {
        let plan = BackupPlan {
            album_name: "Album".to_string(),
            existing_album_id: None,
            entries: Vec::new(),
            total_selected: 0,
            already_in_album: 0,
            pending_recovery: 0,
            to_upload: 0,
            estimated_api_requests: 0,
            album_limit_warning: false,
            total_upload_bytes: 0,
        };
        let cancel = AtomicBool::new(false);
        let res = execute_backup_plan(&plan, "sub", &cancel, |_, _, _, _| {});
        assert!(res.is_err());
    }
}
