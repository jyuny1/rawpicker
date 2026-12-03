//! Blocking Google Drive v3 REST client (folders, SHA-256 lookup, resumable upload, quota).
//!
//! Only the `drive.file` scope is assumed. Access tokens are passed per call and are never
//! logged or included in error messages.

use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const API_BASE: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";

/// MIME type that marks a Drive folder.
pub const FOLDER_MIME_TYPE: &str = "application/vnd.google-apps.folder";
/// `appProperties` key that stores the local SHA-256 (lowercase hex) of an uploaded file.
pub const APP_PROP_SHA256: &str = "rp_sha256";
/// `appProperties` key that marks the kind of a folder (`root`, `year`, `day`).
pub const APP_PROP_KIND: &str = "rp_kind";
/// Maximum number of hashes combined into one `files.list` query.
pub const SHA256_QUERY_CHUNK: usize = 25;
/// Maximum number of retries after the first attempt.
pub const MAX_RETRIES: usize = 5;
/// Backoff delays in seconds before retry 1 to 5.
const BACKOFF_SECS: [u64; MAX_RETRIES] = [1, 2, 4, 8, 16];

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SOCKET_TIMEOUT: Duration = Duration::from_secs(60);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(200);
const MAX_ERROR_MESSAGE_CHARS: usize = 300;

const FILE_FIELDS: &str = "id,name,size,md5Checksum,sha256Checksum,appProperties";
const LIST_FIELDS: &str = "nextPageToken,files(id,name,size,sha256Checksum,appProperties,parents)";

/// Errors returned by [`GDriveClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    Unauthorized(String),
    Cancelled,
    StorageQuotaExceeded,
    RateLimited { attempts: u32, message: String },
    Http { status: u16, message: String },
    Transport(String),
    InvalidResponse(String),
    InvalidInput(String),
    Io(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized(msg) => write!(f, "Unauthorized (401): {msg}"),
            Self::Cancelled => write!(f, "Google Drive API operation cancelled"),
            Self::StorageQuotaExceeded => write!(f, "Google Drive storage quota exceeded"),
            Self::RateLimited { attempts, message } => {
                write!(f, "Rate limited after {attempts} attempts: {message}")
            }
            Self::Http { status, message } => write!(f, "HTTP {status}: {message}"),
            Self::Transport(msg) => write!(f, "Network transport error: {msg}"),
            Self::InvalidResponse(msg) => write!(f, "Invalid API response: {msg}"),
            Self::InvalidInput(msg) => write!(f, "Invalid API input: {msg}"),
            Self::Io(msg) => write!(f, "File I/O error: {msg}"),
        }
    }
}

impl std::error::Error for ApiError {}

/// Metadata of a Drive file as returned by `files.get`, `files.list`, or an upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub id: String,
    pub name: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub md5: Option<String>,
    pub app_properties: BTreeMap<String, String>,
    pub parents: Vec<String>,
}

/// Drive storage quota. `limit` is `None` when the account has unlimited storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageQuota {
    pub limit: Option<u64>,
    pub usage: u64,
}

impl StorageQuota {
    /// Returns free bytes, or `None` when storage is unlimited.
    pub fn free_bytes(&self) -> Option<u64> {
        self.limit.map(|l| l.saturating_sub(self.usage))
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    id: String,
    #[serde(default)]
    name: String,
    size: Option<serde_json::Value>,
    sha256_checksum: Option<String>,
    md5_checksum: Option<String>,
    #[serde(default)]
    app_properties: BTreeMap<String, String>,
    #[serde(default)]
    parents: Vec<String>,
}

impl From<RawFile> for RemoteFile {
    fn from(raw: RawFile) -> Self {
        Self {
            id: raw.id,
            name: raw.name,
            size: raw.size.as_ref().and_then(value_to_u64),
            sha256: raw
                .sha256_checksum
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase()),
            md5: raw.md5_checksum.filter(|s| !s.is_empty()),
            app_properties: raw.app_properties,
            parents: raw.parents,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<RawFile>,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AboutResponse {
    storage_quota: Option<RawQuota>,
}

#[derive(Deserialize)]
struct RawQuota {
    limit: Option<serde_json::Value>,
    usage: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: Option<ErrorBody>,
}

#[derive(Deserialize)]
struct ErrorBody {
    message: Option<String>,
    #[serde(default)]
    errors: Vec<ErrorItem>,
}

#[derive(Deserialize)]
struct ErrorItem {
    reason: Option<String>,
}

fn value_to_u64(v: &serde_json::Value) -> Option<u64> {
    match v {
        serde_json::Value::String(s) => s.trim().parse().ok(),
        serde_json::Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

/// Escapes `\` and `'` for use inside a single-quoted Drive query string.
pub fn escape_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch == '\\' || ch == '\'' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Builds the `q` expression that finds app-created folders by name, parent, and kind.
///
/// `parent_id` of `None` means the My Drive root.
pub fn build_folder_query(parent_id: Option<&str>, name: &str, kind: &str) -> String {
    let parent = escape_query_value(parent_id.unwrap_or("root"));
    format!(
        "name='{}' and mimeType='{FOLDER_MIME_TYPE}' and trashed=false and '{parent}' in parents \
         and appProperties has {{ key='{APP_PROP_KIND}' and value='{}' }}",
        escape_query_value(name),
        escape_query_value(kind),
    )
}

/// Builds one `q` expression that ORs all `hashes` and excludes trashed files.
pub fn build_sha256_or_query(hashes: &[String]) -> String {
    let clauses: Vec<String> = hashes
        .iter()
        .map(|h| {
            format!(
                "appProperties has {{ key='{APP_PROP_SHA256}' and value='{}' }}",
                escape_query_value(h)
            )
        })
        .collect();
    format!("({}) and trashed=false", clauses.join(" or "))
}

/// Returns the MIME type used for uploads of `path`.
pub fn content_type_for(path: &Path) -> &'static str {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return "application/octet-stream";
    };
    if ext.eq_ignore_ascii_case("nef") {
        "image/x-nikon-nef"
    } else if ext.eq_ignore_ascii_case("arw") {
        "image/x-sony-arw"
    } else {
        "application/octet-stream"
    }
}

/// How the client reacts to an HTTP error response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Disposition {
    Retry,
    Unauthorized,
    StorageQuota,
    Fatal,
}

fn is_rate_limit_reason(reason: Option<&str>) -> bool {
    matches!(reason, Some("rateLimitExceeded" | "userRateLimitExceeded"))
}

fn classify_error(status: u16, reason: Option<&str>) -> Disposition {
    match status {
        401 => Disposition::Unauthorized,
        403 if is_rate_limit_reason(reason) => Disposition::Retry,
        403 if reason == Some("storageQuotaExceeded") => Disposition::StorageQuota,
        429 | 500..=599 => Disposition::Retry,
        _ => Disposition::Fatal,
    }
}

/// Extracts the first error `reason` and a short message from a Google API error body.
fn parse_error_body(status: u16, body: &str) -> (Option<String>, String) {
    let parsed = serde_json::from_str::<ErrorEnvelope>(body)
        .ok()
        .and_then(|env| env.error);
    let (reason, message) = match parsed {
        Some(err) => (
            err.errors.into_iter().find_map(|item| item.reason),
            err.message,
        ),
        None => (None, None),
    };
    let message = message
        .filter(|m| !m.trim().is_empty())
        .map(|m| m.chars().take(MAX_ERROR_MESSAGE_CHARS).collect::<String>())
        .unwrap_or_else(|| format!("HTTP {status}"));
    (reason, message)
}

fn backoff_delay(retry_index: usize) -> Duration {
    let secs = BACKOFF_SECS
        .get(retry_index)
        .copied()
        .unwrap_or(BACKOFF_SECS[MAX_RETRIES - 1]);
    Duration::from_secs(secs)
}

/// Parses one Drive file JSON object.
pub fn parse_remote_file(json: &str) -> Result<RemoteFile, ApiError> {
    let raw: RawFile = serde_json::from_str(json)
        .map_err(|e| ApiError::InvalidResponse(format!("Failed to parse file JSON: {e}")))?;
    Ok(raw.into())
}

/// Parses an `about?fields=storageQuota` response. String numbers are accepted.
pub fn parse_storage_quota(json: &str) -> Result<StorageQuota, ApiError> {
    let about: AboutResponse = serde_json::from_str(json)
        .map_err(|e| ApiError::InvalidResponse(format!("Failed to parse about JSON: {e}")))?;
    let quota = about
        .storage_quota
        .ok_or_else(|| ApiError::InvalidResponse("Missing storageQuota".to_string()))?;
    let limit = match quota.limit {
        Some(v) => Some(value_to_u64(&v).ok_or_else(|| {
            ApiError::InvalidResponse("storageQuota.limit is not a number".to_string())
        })?),
        None => None,
    };
    let usage = match quota.usage {
        Some(v) => value_to_u64(&v).ok_or_else(|| {
            ApiError::InvalidResponse("storageQuota.usage is not a number".to_string())
        })?,
        None => 0,
    };
    Ok(StorageQuota { limit, usage })
}

// ---------------------------------------------------------------------------
// Internal request plumbing
// ---------------------------------------------------------------------------

/// Error of a single HTTP attempt. Holds plain data, never a `ureq::Error`.
enum AttemptError {
    Status { status: u16, body: String },
    Transport(String),
    Local(ApiError),
}

fn map_ureq(result: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response, AttemptError> {
    match result {
        Ok(resp) => Ok(resp),
        Err(ureq::Error::Status(status, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(AttemptError::Status { status, body })
        }
        Err(ureq::Error::Transport(t)) => Err(AttemptError::Transport(t.to_string())),
    }
}

fn read_body(resp: ureq::Response) -> Result<String, AttemptError> {
    resp.into_string()
        .map_err(|e| AttemptError::Transport(format!("Failed to read response body: {e}")))
}

fn read_json<T: DeserializeOwned>(resp: ureq::Response) -> Result<T, AttemptError> {
    let body = read_body(resp)?;
    serde_json::from_str(&body).map_err(|e| {
        AttemptError::Local(ApiError::InvalidResponse(format!(
            "Failed to parse response JSON: {e}"
        )))
    })
}

fn local_io(msg: String) -> AttemptError {
    AttemptError::Local(ApiError::Io(msg))
}

fn sleep_cancellable(total: Duration, cancel: &AtomicBool) -> Result<(), ApiError> {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ApiError::Cancelled);
        }
        let elapsed = start.elapsed();
        if elapsed >= total {
            return Ok(());
        }
        thread::sleep(CANCEL_POLL_INTERVAL.min(total - elapsed));
    }
}

/// File reader that fails when `cancel` is set so an upload stops promptly.
struct CancelReader<'a> {
    inner: File,
    cancel: &'a AtomicBool,
}

impl Read for CancelReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("upload cancelled"));
        }
        self.inner.read(buf)
    }
}

/// Blocking Google Drive v3 client.
#[derive(Debug, Clone)]
pub struct GDriveClient {
    agent: ureq::Agent,
}

impl Default for GDriveClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GDriveClient {
    /// Creates a client for `https://www.googleapis.com`.
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(CONNECT_TIMEOUT)
            .timeout_read(SOCKET_TIMEOUT)
            .timeout_write(SOCKET_TIMEOUT)
            .build();
        Self { agent }
    }

    /// Returns the underlying `ureq::Agent`.
    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// Runs `op` with retry and backoff according to the Drive error policy.
    fn with_retries<T>(
        &self,
        cancel: &AtomicBool,
        mut op: impl FnMut() -> Result<T, AttemptError>,
    ) -> Result<T, ApiError> {
        let mut retries_used: usize = 0;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(ApiError::Cancelled);
            }
            let err = match op() {
                Ok(v) => return Ok(v),
                Err(e) => e,
            };
            if cancel.load(Ordering::Relaxed) {
                return Err(ApiError::Cancelled);
            }
            match err {
                AttemptError::Local(e) => return Err(e),
                AttemptError::Transport(msg) => {
                    if retries_used >= MAX_RETRIES {
                        return Err(ApiError::Transport(msg));
                    }
                }
                AttemptError::Status { status, body } => {
                    let (reason, message) = parse_error_body(status, &body);
                    match classify_error(status, reason.as_deref()) {
                        Disposition::Unauthorized => return Err(ApiError::Unauthorized(message)),
                        Disposition::StorageQuota => return Err(ApiError::StorageQuotaExceeded),
                        Disposition::Fatal => return Err(ApiError::Http { status, message }),
                        Disposition::Retry => {
                            if retries_used >= MAX_RETRIES {
                                let rate_limited =
                                    status == 429 || is_rate_limit_reason(reason.as_deref());
                                return Err(if rate_limited {
                                    ApiError::RateLimited {
                                        attempts: (retries_used as u32).saturating_add(1),
                                        message,
                                    }
                                } else {
                                    ApiError::Http { status, message }
                                });
                            }
                        }
                    }
                }
            }
            sleep_cancellable(backoff_delay(retries_used), cancel)?;
            retries_used += 1;
        }
    }

    fn get_json<T: DeserializeOwned>(
        &self,
        token: &str,
        path: &str,
        params: &[(&str, &str)],
        cancel: &AtomicBool,
    ) -> Result<T, ApiError> {
        let url = format!("{API_BASE}{path}");
        let auth = format!("Bearer {token}");
        self.with_retries(cancel, || {
            let mut req = self.agent.get(&url).set("Authorization", &auth);
            for (k, v) in params {
                req = req.query(k, v);
            }
            read_json(map_ureq(req.call())?)
        })
    }

    /// Finds the oldest app-created folder `name` of `kind` under `parent_id` (`None` = My Drive root).
    pub fn find_child_folder(
        &self,
        token: &str,
        parent_id: Option<&str>,
        name: &str,
        kind: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, ApiError> {
        let q = build_folder_query(parent_id, name, kind);
        let list: FileList = self.get_json(
            token,
            "/files",
            &[
                ("q", q.as_str()),
                ("orderBy", "createdTime"),
                ("fields", "files(id,name)"),
                ("pageSize", "10"),
            ],
            cancel,
        )?;
        Ok(list.files.into_iter().next().map(|f| f.id))
    }

    /// Creates a folder tagged with `appProperties.rp_kind = kind` and returns its id.
    pub fn create_folder(
        &self,
        token: &str,
        parent_id: Option<&str>,
        name: &str,
        kind: &str,
        cancel: &AtomicBool,
    ) -> Result<String, ApiError> {
        if name.trim().is_empty() {
            return Err(ApiError::InvalidInput(
                "Folder name must not be empty".to_string(),
            ));
        }
        let body = serde_json::json!({
            "name": name,
            "mimeType": FOLDER_MIME_TYPE,
            "parents": [parent_id.unwrap_or("root")],
            "appProperties": { APP_PROP_KIND: kind },
        })
        .to_string();
        let url = format!("{API_BASE}/files");
        let auth = format!("Bearer {token}");
        let created: IdOnly = self.with_retries(cancel, || {
            let req = self
                .agent
                .post(&url)
                .query("fields", "id")
                .set("Authorization", &auth)
                .set("Content-Type", "application/json; charset=UTF-8");
            read_json(map_ureq(req.send_string(&body))?)
        })?;
        Ok(created.id)
    }

    /// Looks up non-trashed files by `rp_sha256`. The map key is the `rp_sha256` value.
    pub fn find_files_by_sha256(
        &self,
        token: &str,
        hashes: &[String],
        cancel: &AtomicBool,
    ) -> Result<HashMap<String, RemoteFile>, ApiError> {
        let mut found: HashMap<String, RemoteFile> = HashMap::new();
        for chunk in hashes.chunks(SHA256_QUERY_CHUNK) {
            let q = build_sha256_or_query(chunk);
            let mut page_token: Option<String> = None;
            loop {
                let mut params: Vec<(&str, &str)> = vec![
                    ("q", q.as_str()),
                    ("fields", LIST_FIELDS),
                    ("pageSize", "100"),
                ];
                if let Some(t) = page_token.as_deref() {
                    params.push(("pageToken", t));
                }
                let list: FileList = self.get_json(token, "/files", &params, cancel)?;
                for raw in list.files {
                    let file = RemoteFile::from(raw);
                    if let Some(key) = file.app_properties.get(APP_PROP_SHA256).cloned() {
                        found.entry(key).or_insert(file);
                    }
                }
                match list.next_page_token.filter(|t| !t.is_empty()) {
                    Some(t) => page_token = Some(t),
                    None => break,
                }
            }
        }
        Ok(found)
    }

    /// Uploads `path` into `parent_id` with a resumable session, streaming from disk.
    ///
    /// Every retry starts a new resumable session.
    pub fn upload_file_resumable(
        &self,
        token: &str,
        path: &Path,
        parent_id: &str,
        file_name: &str,
        app_properties: &BTreeMap<String, String>,
        cancel: &AtomicBool,
    ) -> Result<RemoteFile, ApiError> {
        if file_name.trim().is_empty() {
            return Err(ApiError::InvalidInput(
                "Upload file name must not be empty".to_string(),
            ));
        }
        let content_type = content_type_for(path);
        let metadata = serde_json::json!({
            "name": file_name,
            "parents": [parent_id],
            "appProperties": app_properties,
        })
        .to_string();
        let init_url = format!("{UPLOAD_BASE}/files");
        let auth = format!("Bearer {token}");

        self.with_retries(cancel, || {
            let file = File::open(path)
                .map_err(|e| local_io(format!("Failed to open {}: {e}", path.display())))?;
            let len = file
                .metadata()
                .map_err(|e| local_io(format!("Failed to stat {}: {e}", path.display())))?
                .len();
            let len_text = len.to_string();

            let init = self
                .agent
                .post(&init_url)
                .query("uploadType", "resumable")
                .query("fields", FILE_FIELDS)
                .set("Authorization", &auth)
                .set("Content-Type", "application/json; charset=UTF-8")
                .set("X-Upload-Content-Type", content_type)
                .set("X-Upload-Content-Length", &len_text)
                .send_string(&metadata);
            let init_resp = map_ureq(init)?;
            let location = init_resp
                .header("Location")
                .map(str::to_string)
                .filter(|l| l.starts_with("https://"))
                .ok_or_else(|| {
                    AttemptError::Local(ApiError::InvalidResponse(
                        "Resumable session response has no https Location header".to_string(),
                    ))
                })?;

            // The session URI is self-authorizing; the token is not sent to it.
            let reader = CancelReader {
                inner: file,
                cancel,
            };
            let put = self
                .agent
                .put(&location)
                .set("Content-Type", content_type)
                .set("Content-Length", &len_text)
                .send(reader);
            let body = read_body(map_ureq(put)?)?;
            parse_remote_file(&body).map_err(AttemptError::Local)
        })
    }

    /// Reads the Drive storage quota (`GET /about?fields=storageQuota`).
    pub fn about_storage_quota(
        &self,
        token: &str,
        cancel: &AtomicBool,
    ) -> Result<StorageQuota, ApiError> {
        let url = format!("{API_BASE}/about");
        let auth = format!("Bearer {token}");
        let body = self.with_retries(cancel, || {
            let req = self
                .agent
                .get(&url)
                .query("fields", "storageQuota")
                .set("Authorization", &auth);
            read_body(map_ureq(req.call())?)
        })?;
        parse_storage_quota(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escape_query_value() {
        assert_eq!(escape_query_value("plain"), "plain");
        assert_eq!(escape_query_value("it's"), "it\\'s");
        assert_eq!(escape_query_value("a\\b"), "a\\\\b");
        assert_eq!(escape_query_value("\\'"), "\\\\\\'");
    }

    #[test]
    fn test_build_folder_query() {
        let q = build_folder_query(None, "O'Brien", "root");
        assert!(q.starts_with("name='O\\'Brien' and mimeType='application/vnd.google-apps.folder'"));
        assert!(q.contains("and trashed=false and 'root' in parents"));
        assert!(q.ends_with("appProperties has { key='rp_kind' and value='root' }"));

        let q2 = build_folder_query(Some("abc123"), "2026", "year");
        assert!(q2.contains("'abc123' in parents"));
        assert!(q2.contains("value='year'"));
    }

    #[test]
    fn test_build_sha256_or_query() {
        let one = build_sha256_or_query(&["aa".to_string()]);
        assert_eq!(
            one,
            "(appProperties has { key='rp_sha256' and value='aa' }) and trashed=false"
        );
        let two = build_sha256_or_query(&["aa".to_string(), "bb".to_string()]);
        assert_eq!(
            two,
            "(appProperties has { key='rp_sha256' and value='aa' } or \
             appProperties has { key='rp_sha256' and value='bb' }) and trashed=false"
        );
        let evil = build_sha256_or_query(&["x' or name='y".to_string()]);
        assert!(evil.contains("value='x\\' or name=\\'y'"));
    }

    #[test]
    fn test_classify_error() {
        assert_eq!(classify_error(401, None), Disposition::Unauthorized);
        assert_eq!(classify_error(429, None), Disposition::Retry);
        assert_eq!(classify_error(500, None), Disposition::Retry);
        assert_eq!(classify_error(503, None), Disposition::Retry);
        assert_eq!(
            classify_error(403, Some("rateLimitExceeded")),
            Disposition::Retry
        );
        assert_eq!(
            classify_error(403, Some("userRateLimitExceeded")),
            Disposition::Retry
        );
        assert_eq!(
            classify_error(403, Some("storageQuotaExceeded")),
            Disposition::StorageQuota
        );
        assert_eq!(classify_error(403, Some("forbidden")), Disposition::Fatal);
        assert_eq!(classify_error(403, None), Disposition::Fatal);
        assert_eq!(classify_error(404, None), Disposition::Fatal);
        assert_eq!(classify_error(400, None), Disposition::Fatal);
    }

    #[test]
    fn test_parse_error_body() {
        let body = r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"domain":"usageLimits","reason":"userRateLimitExceeded"}]}}"#;
        let (reason, message) = parse_error_body(403, body);
        assert_eq!(reason.as_deref(), Some("userRateLimitExceeded"));
        assert_eq!(message, "Rate Limit Exceeded");

        let (reason, message) = parse_error_body(502, "<html>bad gateway</html>");
        assert_eq!(reason, None);
        assert_eq!(message, "HTTP 502");
    }

    #[test]
    fn test_backoff_schedule() {
        let secs: Vec<u64> = (0..MAX_RETRIES)
            .map(|i| backoff_delay(i).as_secs())
            .collect();
        assert_eq!(secs, vec![1, 2, 4, 8, 16]);
        assert_eq!(backoff_delay(99).as_secs(), 16);
    }

    #[test]
    fn test_parse_remote_file_full_and_minimal() {
        let json = r#"{
            "id": "f1", "name": "DSC_0001.NEF", "size": "52428800",
            "md5Checksum": "d41d8cd98f00b204e9800998ecf8427e",
            "sha256Checksum": "ABCDEF",
            "appProperties": {"rp_sha256": "abcdef", "rp_capture_date": "2026-07-31"},
            "parents": ["p1"]
        }"#;
        let f = parse_remote_file(json).expect("full file");
        assert_eq!(f.id, "f1");
        assert_eq!(f.name, "DSC_0001.NEF");
        assert_eq!(f.size, Some(52_428_800));
        assert_eq!(f.sha256.as_deref(), Some("abcdef"));
        assert_eq!(f.md5.as_deref(), Some("d41d8cd98f00b204e9800998ecf8427e"));
        assert_eq!(
            f.app_properties.get("rp_sha256").map(String::as_str),
            Some("abcdef")
        );
        assert_eq!(f.parents, vec!["p1".to_string()]);

        let min = parse_remote_file(r#"{"id":"x"}"#).expect("minimal file");
        assert_eq!(min.id, "x");
        assert_eq!(min.name, "");
        assert_eq!(min.size, None);
        assert_eq!(min.sha256, None);
        assert!(min.app_properties.is_empty());
        assert!(min.parents.is_empty());

        assert!(parse_remote_file(r#"{"name":"no id"}"#).is_err());
        assert!(parse_remote_file("not json").is_err());
    }

    #[test]
    fn test_parse_file_list_page() {
        let json =
            r#"{"nextPageToken":"tok","files":[{"id":"a","appProperties":{"rp_sha256":"h"}}]}"#;
        let list: FileList = serde_json::from_str(json).expect("list");
        assert_eq!(list.next_page_token.as_deref(), Some("tok"));
        assert_eq!(list.files.len(), 1);
        let empty: FileList = serde_json::from_str("{}").expect("empty list");
        assert!(empty.files.is_empty());
        assert!(empty.next_page_token.is_none());
    }

    #[test]
    fn test_parse_storage_quota() {
        let q = parse_storage_quota(
            r#"{"storageQuota":{"limit":"16106127360","usage":"1073741824","usageInDrive":"5"}}"#,
        )
        .expect("limited quota");
        assert_eq!(q.limit, Some(16_106_127_360));
        assert_eq!(q.usage, 1_073_741_824);
        assert_eq!(q.free_bytes(), Some(16_106_127_360 - 1_073_741_824));

        let unlimited =
            parse_storage_quota(r#"{"storageQuota":{"usage":"42"}}"#).expect("unlimited quota");
        assert_eq!(unlimited.limit, None);
        assert_eq!(unlimited.usage, 42);
        assert_eq!(unlimited.free_bytes(), None);

        let over = StorageQuota {
            limit: Some(10),
            usage: 20,
        };
        assert_eq!(over.free_bytes(), Some(0));

        assert!(parse_storage_quota("{}").is_err());
        assert!(parse_storage_quota(r#"{"storageQuota":{"limit":"abc","usage":"1"}}"#).is_err());
    }

    #[test]
    fn test_content_type_for() {
        assert_eq!(
            content_type_for(Path::new("/a/DSC_0001.NEF")),
            "image/x-nikon-nef"
        );
        assert_eq!(
            content_type_for(Path::new("DSC_0001.nef")),
            "image/x-nikon-nef"
        );
        assert_eq!(
            content_type_for(Path::new("/a/DSC09047.ARW")),
            "image/x-sony-arw"
        );
        assert_eq!(
            content_type_for(Path::new("DSC01381.arw")),
            "image/x-sony-arw"
        );
        assert_eq!(
            content_type_for(Path::new("DSC_0001.jpg")),
            "application/octet-stream"
        );
        assert_eq!(
            content_type_for(Path::new("noext")),
            "application/octet-stream"
        );
    }

    #[test]
    fn test_api_error_display_and_retry_loop() {
        assert!(ApiError::StorageQuotaExceeded.to_string().contains("quota"));
        assert!(ApiError::Cancelled.to_string().contains("cancelled"));

        let client = GDriveClient::new();
        let cancel = AtomicBool::new(true);
        let res: Result<(), ApiError> = client.with_retries(&cancel, || Ok(()));
        assert_eq!(res, Err(ApiError::Cancelled));

        let never = AtomicBool::new(false);
        let mut calls = 0;
        let res: Result<(), ApiError> = client.with_retries(&never, || {
            calls += 1;
            Err(AttemptError::Status {
                status: 401,
                body: String::new(),
            })
        });
        assert_eq!(calls, 1);
        assert_eq!(res, Err(ApiError::Unauthorized("HTTP 401".to_string())));

        let res: Result<(), ApiError> = client.with_retries(&never, || {
            Err(AttemptError::Status {
                status: 403,
                body:
                    r#"{"error":{"message":"full","errors":[{"reason":"storageQuotaExceeded"}]}}"#
                        .to_string(),
            })
        });
        assert_eq!(res, Err(ApiError::StorageQuotaExceeded));
    }
}
