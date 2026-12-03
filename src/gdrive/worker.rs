//! Pure-Rust Google Drive backup workflow helpers for background threads.
//!
//! This module has no GUI dependencies. The GUI spawns threads that call these helpers and
//! forwards [`GDriveWorkerEvent`] values over a channel.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::gdrive::api::{ApiError, GDriveClient, RemoteFile, APP_PROP_SHA256};
use crate::gdrive::oauth::{
    client_secret_path, load_client_config, load_token, parse_client_config_json,
    refresh_access_token, scope_grants_drive_file, AccountStatus, InstalledClientConfig,
    StoredToken,
};
use crate::gdrive::plan::{
    build_backup_plan, BackupPlan, BackupPlanRequest, PlanProgressCallback, PlannedFile,
    PlannedFileStatus,
};

/// Refresh the access token when it expires within this many seconds.
const TOKEN_REFRESH_SKEW_SECS: u64 = 60;
/// Folder kind of the backup root folder.
const KIND_ROOT: &str = "root";
/// Folder kind of year folders.
const KIND_YEAR: &str = "year";
/// Folder kind of day folders (also used for `unknown-date`).
const KIND_DAY: &str = "day";
/// `appProperties` key holding the capture date (`YYYY-MM-DD`, or empty).
const APP_PROP_CAPTURE_DATE: &str = "rp_capture_date";
/// `appProperties` key holding the source file name.
const APP_PROP_SOURCE_NAME: &str = "rp_source_name";
/// `appProperties` key holding the source size in bytes.
const APP_PROP_SIZE: &str = "rp_size";
/// Base URL of a Drive folder in the web UI.
const DRIVE_FOLDER_URL_BASE: &str = "https://drive.google.com/drive/folders/";
/// Message used when the saved token has no `drive.file` scope.
const REAUTH_MESSAGE: &str =
    "The saved Google sign-in does not grant Drive access (drive.file). Please sign in again.";

/// Events sent from background threads to the GUI.
#[derive(Debug, Clone)]
pub enum GDriveWorkerEvent {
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
///
/// `uploaded` counts files that were transferred and accepted (`verified + unverified`).
/// A transferred file whose checksum or size does not match is counted only in `failed`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupRunSummary {
    pub root_name: String,
    /// `https://drive.google.com/drive/folders/<id>`.
    pub root_folder_url: Option<String>,
    pub uploaded: usize,
    /// Files skipped because Drive already holds the same SHA-256 (plan time or upload time).
    pub skipped_already_backed_up: usize,
    /// Uploads whose Drive `sha256Checksum` equals the local SHA-256.
    pub verified: usize,
    /// Uploads where Drive returned no checksum but the size matches.
    pub unverified: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub errors: Vec<String>,
}

/// Result of comparing an uploaded Drive file with the local source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyOutcome {
    /// Drive reported the same SHA-256.
    Verified,
    /// Drive reported no SHA-256 but the size is equal.
    Unverified,
    /// Checksum or size differs (or cannot be compared). Holds a message.
    Mismatch(String),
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
/// `gdrive_data_dir()/client_secret.json`.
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
            return Err(format!(
                "Failed to set permissions on client config file: {e}"
            ));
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
    client: &GDriveClient,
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
    client: &'a GDriveClient,
    config: &'a InstalledClientConfig,
    token: StoredToken,
}

impl<'a> AuthSession<'a> {
    fn new(
        client: &'a GDriveClient,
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

    fn access_token(&self) -> &str {
        &self.token.access_token
    }

    fn call<T, Op>(&mut self, mut op: Op) -> Result<T, ApiError>
    where
        Op: FnMut(&GDriveClient, &str) -> Result<T, ApiError>,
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

/// Fails when the saved token lacks the `drive.file` scope.
fn ensure_drive_scope(token: &StoredToken) -> Result<(), String> {
    if scope_grants_drive_file(token.scope.as_deref()) {
        Ok(())
    } else {
        Err(REAUTH_MESSAGE.to_string())
    }
}

/// Loads the OAuth client config and saved token, and checks account and scope.
fn load_session_inputs(account_sub: &str) -> Result<(InstalledClientConfig, StoredToken), String> {
    let config = load_client_config(None)?;
    let token = load_token()?.ok_or_else(|| "Not signed in to Google".to_string())?;
    if token.account_sub != account_sub {
        return Err("Signed-in Google account changed; re-run the pre-flight scan".to_string());
    }
    ensure_drive_scope(&token)?;
    Ok((config, token))
}

/// Hashes the selected files, checks Drive for duplicates, and builds a [`BackupPlan`].
///
/// `progress` receives `(files_hashed, total_files)`.
pub fn run_preflight<F>(
    req: &BackupPlanRequest<'_>,
    account_sub: &str,
    cancel: &AtomicBool,
    mut progress: F,
) -> Result<BackupPlan, String>
where
    F: FnMut(usize, usize),
{
    let (config, token) = load_session_inputs(account_sub)?;
    let client = GDriveClient::new();
    let auth = AuthSession::new(&client, &config, token)?;
    let mut on_hashed = |hashed: usize, total: usize, _path: &Path| progress(hashed, total);
    let callback: PlanProgressCallback<'_> = &mut on_hashed;
    build_backup_plan(req, &client, auth.access_token(), cancel, Some(callback))
}

/// Cache key of a folder: the parent key plus `segment`, separated by `/`.
///
/// The root folder has the empty key.
fn folder_cache_key(parent_key: &str, segment: &str) -> String {
    if parent_key.is_empty() {
        segment.to_string()
    } else {
        format!("{parent_key}/{segment}")
    }
}

/// Folder kind for the segment at `index` of a path with `len` segments.
///
/// `["2026", "2026-07-31"]` -> `year`, `day`. `["unknown-date"]` -> `day`.
fn folder_kind_for(index: usize, len: usize) -> &'static str {
    if len >= 2 && index == 0 {
        KIND_YEAR
    } else {
        KIND_DAY
    }
}

/// Finds or creates every folder of `segments` below `root_id`, using `cache`.
///
/// Returns the id of the deepest folder.
fn ensure_folder_path(
    auth: &mut AuthSession<'_>,
    cancel: &AtomicBool,
    root_id: &str,
    segments: &[String],
    cache: &mut HashMap<String, String>,
) -> Result<String, ApiError> {
    let mut parent_id = root_id.to_string();
    let mut key = String::new();
    for (index, segment) in segments.iter().enumerate() {
        key = folder_cache_key(&key, segment);
        if let Some(id) = cache.get(&key) {
            parent_id.clone_from(id);
            continue;
        }
        let kind = folder_kind_for(index, segments.len());
        let existing = auth
            .call(|c, t| c.find_child_folder(t, Some(parent_id.as_str()), segment, kind, cancel))?;
        let id = match existing {
            Some(id) => id,
            None => auth
                .call(|c, t| c.create_folder(t, Some(parent_id.as_str()), segment, kind, cancel))?,
        };
        cache.insert(key.clone(), id.clone());
        parent_id = id;
    }
    Ok(parent_id)
}

/// `appProperties` stored on every uploaded file.
fn build_app_properties(entry: &PlannedFile) -> BTreeMap<String, String> {
    let mut props = BTreeMap::new();
    props.insert(APP_PROP_SHA256.to_string(), entry.source_sha256.clone());
    props.insert(
        APP_PROP_CAPTURE_DATE.to_string(),
        entry.capture_date.clone().unwrap_or_default(),
    );
    props.insert(APP_PROP_SOURCE_NAME.to_string(), entry.filename.clone());
    props.insert(APP_PROP_SIZE.to_string(), entry.size_bytes.to_string());
    props
}

/// Compares the Drive response of an upload with the local SHA-256 and size.
///
/// A present checksum decides. Without a checksum, the size decides (`Unverified`).
pub fn classify_verification(
    local_sha256: &str,
    local_size: u64,
    remote: &RemoteFile,
) -> VerifyOutcome {
    match remote.sha256.as_deref().filter(|s| !s.is_empty()) {
        Some(remote_sha) if remote_sha.eq_ignore_ascii_case(local_sha256) => {
            VerifyOutcome::Verified
        }
        Some(_) => VerifyOutcome::Mismatch(
            "Drive SHA-256 differs from the local file; the remote copy was kept".to_string(),
        ),
        None => match remote.size {
            Some(size) if size == local_size => VerifyOutcome::Unverified,
            Some(size) => VerifyOutcome::Mismatch(format!(
                "Drive size {size} differs from local size {local_size}; the remote copy was kept"
            )),
            None => VerifyOutcome::Mismatch(
                "Drive returned no checksum and no size; cannot verify".to_string(),
            ),
        },
    }
}

/// Records a failed API call in `summary`. Returns `true` when the run must stop.
fn record_api_failure(summary: &mut BackupRunSummary, filename: &str, err: &ApiError) -> bool {
    match err {
        ApiError::Cancelled => {
            summary.cancelled = true;
            true
        }
        ApiError::StorageQuotaExceeded => {
            summary.failed += 1;
            summary.errors.push(format!(
                "{filename}: Google Drive storage is full. Free up space and run the backup again."
            ));
            true
        }
        other => {
            summary.failed += 1;
            summary.errors.push(format!("{filename}: {other}"));
            false
        }
    }
}

/// Uploads all `ToUpload` files of `plan` to Google Drive and verifies each upload.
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
        .filter(|e| e.status == PlannedFileStatus::ToUpload)
        .collect();
    let skipped_in_plan = plan
        .entries
        .iter()
        .filter(|e| matches!(e.status, PlannedFileStatus::AlreadyBackedUp { .. }))
        .count();
    if work.is_empty() {
        return Err("No files to upload".to_string());
    }
    let root_name = plan.root_name.trim();
    if root_name.is_empty() {
        return Err("Backup folder name must not be empty".to_string());
    }
    let total = work.len();

    // 1. OAuth client config and saved token.
    let (config, token) = load_session_inputs(account_sub)?;
    let client = GDriveClient::new();
    let mut auth = AuthSession::new(&client, &config, token)?;

    // 2. Root folder.
    on_progress(0, total, String::new(), "Preparing folders".to_string());
    let mut folder_cache: HashMap<String, String> = HashMap::new();
    let existing_root = auth
        .call(|c, t| c.find_child_folder(t, None, root_name, KIND_ROOT, cancel))
        .map_err(|e| format!("Failed to look up the backup folder: {e}"))?;
    let root_id = match existing_root {
        Some(id) => id,
        None => auth
            .call(|c, t| c.create_folder(t, None, root_name, KIND_ROOT, cancel))
            .map_err(|e| match e {
                ApiError::Cancelled => "Backup cancelled before folder creation".to_string(),
                other => format!("Failed to create the backup folder: {other}"),
            })?,
    };

    let mut summary = BackupRunSummary {
        root_name: root_name.to_string(),
        root_folder_url: Some(format!("{DRIVE_FOLDER_URL_BASE}{root_id}")),
        skipped_already_backed_up: skipped_in_plan,
        ..BackupRunSummary::default()
    };

    // 3. Upload files in plan order.
    let mut completed = 0usize;
    for entry in work {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        let name = entry.filename.clone();

        // Dedup again right before the upload (another run may have uploaded the file).
        on_progress(completed, total, name.clone(), "Checking Drive".to_string());
        let hashes = [entry.source_sha256.clone()];
        match auth.call(|c, t| c.find_files_by_sha256(t, &hashes, cancel)) {
            Ok(found) if found.contains_key(&entry.source_sha256) => {
                summary.skipped_already_backed_up += 1;
                completed += 1;
                on_progress(
                    completed,
                    total,
                    name,
                    "Skipped (already on Drive)".to_string(),
                );
                continue;
            }
            Ok(_) => {}
            Err(e) => {
                if record_api_failure(&mut summary, &name, &e) {
                    break;
                }
                completed += 1;
                on_progress(completed, total, name, "Failed".to_string());
                continue;
            }
        }

        on_progress(
            completed,
            total,
            name.clone(),
            "Preparing folders".to_string(),
        );
        let parent_id = match ensure_folder_path(
            &mut auth,
            cancel,
            &root_id,
            &entry.remote_folder,
            &mut folder_cache,
        ) {
            Ok(id) => id,
            Err(e) => {
                if record_api_failure(&mut summary, &name, &e) {
                    break;
                }
                completed += 1;
                on_progress(completed, total, name, "Failed".to_string());
                continue;
            }
        };

        on_progress(completed, total, name.clone(), "Uploading".to_string());
        let props = build_app_properties(entry);
        let uploaded = auth.call(|c, t| {
            c.upload_file_resumable(t, &entry.path, &parent_id, &entry.filename, &props, cancel)
        });
        let remote = match uploaded {
            Ok(remote) => remote,
            Err(e) => {
                if record_api_failure(&mut summary, &name, &e) {
                    break;
                }
                completed += 1;
                on_progress(completed, total, name, "Failed".to_string());
                continue;
            }
        };

        // 4. Verify the upload.
        let phase = match classify_verification(&entry.source_sha256, entry.size_bytes, &remote) {
            VerifyOutcome::Verified => {
                summary.uploaded += 1;
                summary.verified += 1;
                "Verified"
            }
            VerifyOutcome::Unverified => {
                summary.uploaded += 1;
                summary.unverified += 1;
                "Uploaded (size only)"
            }
            VerifyOutcome::Mismatch(msg) => {
                summary.failed += 1;
                summary.errors.push(format!("{name}: {msg}"));
                "Verification failed"
            }
        };
        completed += 1;
        on_progress(completed, total, name, phase.to_string());
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gdrive::hash_cache::DateSource;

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

    fn remote(sha: Option<&str>, size: Option<u64>) -> RemoteFile {
        RemoteFile {
            id: "id1".to_string(),
            name: "a.NEF".to_string(),
            size,
            sha256: sha.map(str::to_string),
            md5: None,
            app_properties: BTreeMap::new(),
            parents: Vec::new(),
        }
    }

    fn planned(status: PlannedFileStatus) -> PlannedFile {
        PlannedFile {
            path: PathBuf::from("/photos/a.NEF"),
            filename: "a.NEF".to_string(),
            size_bytes: 42,
            source_sha256: "abc".to_string(),
            capture_date: Some("2026-07-31".to_string()),
            date_source: DateSource::Exif,
            remote_folder: vec!["2026".to_string(), "2026-07-31".to_string()],
            status,
        }
    }

    fn stored_token(scope: Option<&str>) -> StoredToken {
        StoredToken {
            access_token: "a".to_string(),
            refresh_token: Some("r".to_string()),
            expires_at_unix: 0,
            token_type: "Bearer".to_string(),
            scope: scope.map(str::to_string),
            account_sub: "sub".to_string(),
            account_email: None,
        }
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

    #[test]
    fn test_verification_classification() {
        // Same checksum -> verified, even if size is absent.
        assert_eq!(
            classify_verification("abc", 42, &remote(Some("abc"), None)),
            VerifyOutcome::Verified
        );
        assert_eq!(
            classify_verification("abc", 42, &remote(Some("ABC"), Some(1))),
            VerifyOutcome::Verified
        );
        // Different checksum -> mismatch, even if size is equal.
        assert!(matches!(
            classify_verification("abc", 42, &remote(Some("def"), Some(42))),
            VerifyOutcome::Mismatch(_)
        ));
        // No checksum: size decides.
        assert_eq!(
            classify_verification("abc", 42, &remote(None, Some(42))),
            VerifyOutcome::Unverified
        );
        assert_eq!(
            classify_verification("abc", 42, &remote(Some(""), Some(42))),
            VerifyOutcome::Unverified
        );
        assert!(matches!(
            classify_verification("abc", 42, &remote(None, Some(41))),
            VerifyOutcome::Mismatch(_)
        ));
        assert!(matches!(
            classify_verification("abc", 42, &remote(None, None)),
            VerifyOutcome::Mismatch(_)
        ));
    }

    #[test]
    fn test_folder_cache_keys_and_kinds() {
        assert_eq!(folder_cache_key("", "2026"), "2026");
        assert_eq!(folder_cache_key("2026", "2026-07-31"), "2026/2026-07-31");
        assert_eq!(folder_cache_key("", "unknown-date"), "unknown-date");

        assert_eq!(folder_kind_for(0, 2), KIND_YEAR);
        assert_eq!(folder_kind_for(1, 2), KIND_DAY);
        assert_eq!(folder_kind_for(0, 1), KIND_DAY);
    }

    #[test]
    fn test_build_app_properties() {
        let props = build_app_properties(&planned(PlannedFileStatus::ToUpload));
        assert_eq!(props.get("rp_sha256").map(String::as_str), Some("abc"));
        assert_eq!(
            props.get("rp_capture_date").map(String::as_str),
            Some("2026-07-31")
        );
        assert_eq!(
            props.get("rp_source_name").map(String::as_str),
            Some("a.NEF")
        );
        assert_eq!(props.get("rp_size").map(String::as_str), Some("42"));

        let mut undated = planned(PlannedFileStatus::ToUpload);
        undated.capture_date = None;
        let props = build_app_properties(&undated);
        assert_eq!(props.get("rp_capture_date").map(String::as_str), Some(""));
    }

    #[test]
    fn test_ensure_drive_scope() {
        assert!(ensure_drive_scope(&stored_token(Some(
            "openid email https://www.googleapis.com/auth/drive.file"
        )))
        .is_ok());
        let err = ensure_drive_scope(&stored_token(Some("openid email"))).unwrap_err();
        assert!(err.contains("sign in again"));
    }

    #[test]
    fn test_record_api_failure() {
        let mut summary = BackupRunSummary::default();
        assert!(record_api_failure(&mut summary, "a", &ApiError::Cancelled));
        assert!(summary.cancelled);
        assert_eq!(summary.failed, 0);

        let mut summary = BackupRunSummary::default();
        assert!(record_api_failure(
            &mut summary,
            "a",
            &ApiError::StorageQuotaExceeded
        ));
        assert_eq!(summary.failed, 1);
        assert!(summary.errors.iter().any(|e| e.contains("storage is full")));

        let mut summary = BackupRunSummary::default();
        assert!(!record_api_failure(
            &mut summary,
            "a",
            &ApiError::Transport("boom".to_string())
        ));
        assert_eq!(summary.failed, 1);
        assert!(!summary.cancelled);
    }

    #[test]
    fn test_execute_backup_plan_rejects_empty_work() {
        let plan = BackupPlan {
            root_name: "rawpicker-backup".to_string(),
            entries: vec![planned(PlannedFileStatus::AlreadyBackedUp {
                remote_file_id: "r1".to_string(),
                remote_name: "a.NEF".to_string(),
            })],
            total_selected: 1,
            already_backed_up: 1,
            to_upload: 0,
            total_upload_bytes: 0,
            date_folder_count: 0,
            fallback_date_count: 0,
            storage_free_bytes: None,
            storage_warning: false,
        };
        let cancel = AtomicBool::new(false);
        let res = execute_backup_plan(&plan, "sub", &cancel, |_, _, _, _| {});
        assert!(res.is_err());
    }
}
