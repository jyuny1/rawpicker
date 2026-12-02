//! Blocking Google Photos Library REST API client with retry and cancellation support.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::gphotos::oauth::percent_encode;

/// Maximum items accepted in a single `mediaItems:batchCreate` request.
pub const MAX_BATCH_CREATE_ITEMS: usize = 50;
/// Maximum items allowed in a single Google Photos album.
pub const MAX_ALBUM_ITEMS: usize = 20_000;
/// Google Photos Library API daily request quota reference.
pub const DAILY_QUOTA_REQUESTS: usize = 10_000;

pub const DEFAULT_BASE_URL: &str = "https://photoslibrary.googleapis.com";
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RETRIES: u32 = 3;
const MIN_RATE_LIMIT_SLEEP_SECS: u64 = 30;
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Errors returned by [`GPhotosClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    Unauthorized(String),
    Cancelled,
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
            Self::Cancelled => write!(f, "Google Photos API operation cancelled"),
            Self::RateLimited { attempts, message } => {
                write!(f, "Rate limited (429) after {attempts} attempts: {message}")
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

/// Metadata for a Google Photos album.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumInfo {
    pub id: String,
    pub title: Option<String>,
    pub product_url: Option<String>,
    pub media_items_count: Option<String>,
    pub is_writeable: Option<bool>,
}

/// Input item for `POST /v1/mediaItems:batchCreate`.
///
/// Intentionally omits `description` so filenames or auto-generated text are never uploaded as descriptions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewUploadItem {
    pub upload_token: String,
    pub file_name: String,
}

/// Per-item outcome returned by `POST /v1/mediaItems:batchCreate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCreateItemResult {
    pub upload_token: String,
    pub status_code: i32,
    pub status_message: Option<String>,
    pub media_item_id: Option<String>,
    pub product_url: Option<String>,
}

#[derive(Serialize)]
struct CreateAlbumRequest<'a> {
    album: CreateAlbumTitle<'a>,
}

#[derive(Serialize)]
struct CreateAlbumTitle<'a> {
    title: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListAlbumsResponse {
    #[serde(default)]
    albums: Vec<AlbumInfo>,
    next_page_token: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchCreateRequest<'a> {
    album_id: &'a str,
    new_media_items: Vec<NewMediaItemReq<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewMediaItemReq<'a> {
    simple_media_item: SimpleMediaItemReq<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SimpleMediaItemReq<'a> {
    upload_token: &'a str,
    file_name: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchCreateResponse {
    #[serde(default)]
    new_media_item_results: Vec<RawNewMediaItemResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawNewMediaItemResult {
    #[serde(default)]
    upload_token: String,
    status: Option<RawRpcStatus>,
    media_item: Option<RawMediaItem>,
}

#[derive(Deserialize)]
struct RawRpcStatus {
    #[serde(default)]
    code: i32,
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMediaItem {
    id: String,
    product_url: Option<String>,
}

#[derive(Deserialize)]
struct GoogleApiErrorEnvelope {
    error: Option<GoogleApiErrorDetail>,
}

#[derive(Deserialize)]
struct GoogleApiErrorDetail {
    message: Option<String>,
    status: Option<String>,
}

enum OpError {
    Ureq(Box<ureq::Error>),
    Fatal(ApiError),
}

impl OpError {
    fn from_ureq(err: ureq::Error) -> Self {
        Self::Ureq(Box::new(err))
    }
}

/// Blocking Google Photos Library API client.
#[derive(Debug, Clone)]
pub struct GPhotosClient {
    agent: ureq::Agent,
    base_url: String,
}

impl Default for GPhotosClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GPhotosClient {
    /// Creates a new client targeting `https://photoslibrary.googleapis.com`.
    pub fn new() -> Self {
        Self::with_base_url(DEFAULT_BASE_URL)
    }

    /// Creates a new client targeting `base_url`.
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(CONNECT_TIMEOUT)
            .timeout(DEFAULT_TIMEOUT)
            .build();
        let normalized = base_url.into().trim_end_matches('/').to_string();
        Self {
            agent,
            base_url: normalized,
        }
    }

    /// Returns a reference to the underlying `ureq::Agent`.
    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// Creates a new album (`POST /v1/albums`).
    pub fn create_album(&self, access_token: &str, title: &str) -> Result<AlbumInfo, ApiError> {
        let never_cancel = AtomicBool::new(false);
        self.create_album_with_cancel(access_token, title, &never_cancel)
    }

    /// Creates a new album (`POST /v1/albums`) with cancellation support during retries.
    pub fn create_album_with_cancel(
        &self,
        access_token: &str,
        title: &str,
        cancel: &AtomicBool,
    ) -> Result<AlbumInfo, ApiError> {
        if title.trim().is_empty() {
            return Err(ApiError::InvalidInput(
                "Album title must not be empty".to_string(),
            ));
        }
        let url = format!("{}/v1/albums", self.base_url);
        let payload = serde_json::to_string(&CreateAlbumRequest {
            album: CreateAlbumTitle { title },
        })
        .map_err(|e| ApiError::InvalidInput(format!("Failed to serialize album request: {e}")))?;

        let resp = self.execute_with_retry(cancel, || {
            self.agent
                .post(&url)
                .set("Authorization", &format!("Bearer {access_token}"))
                .set("Content-Type", "application/json")
                .send_string(&payload)
                .map_err(OpError::from_ureq)
        })?;

        let body = resp
            .into_string()
            .map_err(|e| ApiError::InvalidResponse(format!("Failed to read album response: {e}")))?;
        serde_json::from_str::<AlbumInfo>(&body)
            .map_err(|e| ApiError::InvalidResponse(format!("Failed to parse album JSON: {e}")))
    }

    /// Lists app-created albums across all `nextPageToken` pages (`GET /v1/albums`).
    pub fn list_albums(&self, access_token: &str) -> Result<Vec<AlbumInfo>, ApiError> {
        let never_cancel = AtomicBool::new(false);
        self.list_albums_with_cancel(access_token, &never_cancel)
    }

    /// Lists app-created albums across all `nextPageToken` pages (`GET /v1/albums`) with cancellation support.
    pub fn list_albums_with_cancel(
        &self,
        access_token: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<AlbumInfo>, ApiError> {
        let url = format!("{}/v1/albums", self.base_url);
        let mut albums = Vec::new();
        let mut page_token: Option<String> = None;

        loop {
            let resp = self.execute_with_retry(cancel, || {
                let mut req = self
                    .agent
                    .get(&url)
                    .set("Authorization", &format!("Bearer {access_token}"))
                    .query("pageSize", "50");
                if let Some(tok) = page_token.as_deref() {
                    req = req.query("pageToken", tok);
                }
                req.call().map_err(OpError::from_ureq)
            })?;

            let body = resp.into_string().map_err(|e| {
                ApiError::InvalidResponse(format!("Failed to read albums list response: {e}"))
            })?;
            let page: ListAlbumsResponse = serde_json::from_str(&body).map_err(|e| {
                ApiError::InvalidResponse(format!("Failed to parse albums list JSON: {e}"))
            })?;
            albums.extend(page.albums);

            match page.next_page_token.filter(|t| !t.is_empty()) {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }

        Ok(albums)
    }

    /// Fetches metadata for a single album (`GET /v1/albums/{albumId}`).
    pub fn get_album(&self, access_token: &str, album_id: &str) -> Result<AlbumInfo, ApiError> {
        let never_cancel = AtomicBool::new(false);
        self.get_album_with_cancel(access_token, album_id, &never_cancel)
    }

    /// Fetches metadata for a single album (`GET /v1/albums/{albumId}`) with cancellation support.
    pub fn get_album_with_cancel(
        &self,
        access_token: &str,
        album_id: &str,
        cancel: &AtomicBool,
    ) -> Result<AlbumInfo, ApiError> {
        if album_id.trim().is_empty() {
            return Err(ApiError::InvalidInput(
                "Album ID must not be empty".to_string(),
            ));
        }
        let url = format!("{}/v1/albums/{}", self.base_url, percent_encode(album_id));

        let resp = self.execute_with_retry(cancel, || {
            self.agent
                .get(&url)
                .set("Authorization", &format!("Bearer {access_token}"))
                .call()
                .map_err(OpError::from_ureq)
        })?;

        let body = resp
            .into_string()
            .map_err(|e| ApiError::InvalidResponse(format!("Failed to read album response: {e}")))?;
        serde_json::from_str::<AlbumInfo>(&body)
            .map_err(|e| ApiError::InvalidResponse(format!("Failed to parse album JSON: {e}")))
    }

    /// Streams raw bytes from `path` to `POST /v1/uploads` and returns the Google upload token.
    pub fn upload_raw_bytes(
        &self,
        access_token: &str,
        path: &Path,
        content_type: &str,
    ) -> Result<String, ApiError> {
        let never_cancel = AtomicBool::new(false);
        self.upload_raw_bytes_with_cancel(access_token, path, content_type, &never_cancel)
    }

    /// Streams raw bytes from `path` to `POST /v1/uploads` with cancellation support during retries.
    pub fn upload_raw_bytes_with_cancel(
        &self,
        access_token: &str,
        path: &Path,
        content_type: &str,
        cancel: &AtomicBool,
    ) -> Result<String, ApiError> {
        let url = format!("{}/v1/uploads", self.base_url);

        let resp = self.execute_with_retry(cancel, || {
            let file = File::open(path).map_err(|e| {
                OpError::Fatal(ApiError::Io(format!(
                    "Failed to open {}: {e}",
                    path.display()
                )))
            })?;
            let file_len = file
                .metadata()
                .map_err(|e| {
                    OpError::Fatal(ApiError::Io(format!(
                        "Failed to read metadata for {}: {e}",
                        path.display()
                    )))
                })?
                .len();

            self.agent
                .post(&url)
                .timeout(UPLOAD_TIMEOUT)
                .set("Authorization", &format!("Bearer {access_token}"))
                .set("Content-Type", "application/octet-stream")
                .set("X-Goog-Upload-Content-Type", content_type)
                .set("X-Goog-Upload-Protocol", "raw")
                .set("Content-Length", &file_len.to_string())
                .send(file)
                .map_err(OpError::from_ureq)
        })?;

        let upload_token = resp
            .into_string()
            .map_err(|e| {
                ApiError::InvalidResponse(format!("Failed to read upload token response: {e}"))
            })?
            .trim()
            .to_string();

        if upload_token.is_empty() {
            return Err(ApiError::InvalidResponse(
                "Upload endpoint returned an empty upload token".to_string(),
            ));
        }

        Ok(upload_token)
    }

    /// Creates media items sequentially in chunks of at most 50 (`POST /v1/mediaItems:batchCreate`).
    ///
    /// Never populates `description`.
    pub fn batch_create(
        &self,
        access_token: &str,
        album_id: &str,
        items: &[NewUploadItem],
    ) -> Result<Vec<BatchCreateItemResult>, ApiError> {
        let never_cancel = AtomicBool::new(false);
        self.batch_create_with_cancel(access_token, album_id, items, &never_cancel)
    }

    /// Creates media items sequentially in chunks of at most 50 (`POST /v1/mediaItems:batchCreate`)
    /// with cancellation support.
    pub fn batch_create_with_cancel(
        &self,
        access_token: &str,
        album_id: &str,
        items: &[NewUploadItem],
        cancel: &AtomicBool,
    ) -> Result<Vec<BatchCreateItemResult>, ApiError> {
        if album_id.trim().is_empty() {
            return Err(ApiError::InvalidInput(
                "Album ID must not be empty".to_string(),
            ));
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let url = format!("{}/v1/mediaItems:batchCreate", self.base_url);
        let mut results = Vec::with_capacity(items.len());

        for chunk in items.chunks(MAX_BATCH_CREATE_ITEMS) {
            let body_str = build_batch_create_payload(album_id, chunk)?;

            let resp = self.execute_with_retry(cancel, || {
                self.agent
                    .post(&url)
                    .set("Authorization", &format!("Bearer {access_token}"))
                    .set("Content-Type", "application/json")
                    .send_string(&body_str)
                    .map_err(OpError::from_ureq)
            })?;

            let resp_text = resp.into_string().map_err(|e| {
                ApiError::InvalidResponse(format!("Failed to read batchCreate response: {e}"))
            })?;
            let parsed: BatchCreateResponse = serde_json::from_str(&resp_text).map_err(|e| {
                ApiError::InvalidResponse(format!("Failed to parse batchCreate JSON: {e}"))
            })?;

            for item in parsed.new_media_item_results {
                let (status_code, status_message) = match item.status {
                    Some(st) => (st.code, st.message),
                    None => (0, None),
                };
                let (media_item_id, product_url) = match item.media_item {
                    Some(mi) => (Some(mi.id), mi.product_url),
                    None => (None, None),
                };
                results.push(BatchCreateItemResult {
                    upload_token: item.upload_token,
                    status_code,
                    status_message,
                    media_item_id,
                    product_url,
                });
            }
        }

        Ok(results)
    }

    fn execute_with_retry<F>(&self, cancel: &AtomicBool, mut op: F) -> Result<ureq::Response, ApiError>
    where
        F: FnMut() -> Result<ureq::Response, OpError>,
    {
        let mut attempt: u32 = 0;

        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(ApiError::Cancelled);
            }

            let err = match op() {
                Ok(resp) => return Ok(resp),
                Err(OpError::Fatal(err)) => return Err(err),
                Err(OpError::Ureq(err)) => *err,
            };

            match err {
                ureq::Error::Status(401, resp) => {
                    let msg = extract_api_error_message(401, resp);
                    return Err(ApiError::Unauthorized(msg));
                }
                ureq::Error::Status(429, resp) => {
                    let retry_after = resp
                        .header("retry-after")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .unwrap_or(MIN_RATE_LIMIT_SLEEP_SECS)
                        .max(MIN_RATE_LIMIT_SLEEP_SECS);
                    let msg = extract_api_error_message(429, resp);

                    if attempt >= MAX_RETRIES {
                        return Err(ApiError::RateLimited {
                            attempts: attempt + 1,
                            message: msg,
                        });
                    }
                    sleep_with_cancel(Duration::from_secs(retry_after), cancel)?;
                    attempt += 1;
                }
                ureq::Error::Status(status, resp) if (500..=599).contains(&status) => {
                    let msg = extract_api_error_message(status, resp);
                    if attempt >= MAX_RETRIES {
                        return Err(ApiError::Http {
                            status,
                            message: msg,
                        });
                    }
                    let backoff_secs = 1u64.checked_shl(attempt).unwrap_or(8);
                    sleep_with_cancel(Duration::from_secs(backoff_secs), cancel)?;
                    attempt += 1;
                }
                ureq::Error::Status(status, resp) => {
                    let msg = extract_api_error_message(status, resp);
                    return Err(ApiError::Http {
                        status,
                        message: msg,
                    });
                }
                ureq::Error::Transport(t) => {
                    let msg = t.to_string();
                    if attempt >= MAX_RETRIES {
                        return Err(ApiError::Transport(msg));
                    }
                    let backoff_secs = 1u64.checked_shl(attempt).unwrap_or(8);
                    sleep_with_cancel(Duration::from_secs(backoff_secs), cancel)?;
                    attempt += 1;
                }
            }
        }
    }
}

fn build_batch_create_payload(
    album_id: &str,
    items: &[NewUploadItem],
) -> Result<String, ApiError> {
    let req = BatchCreateRequest {
        album_id,
        new_media_items: items
            .iter()
            .map(|item| NewMediaItemReq {
                simple_media_item: SimpleMediaItemReq {
                    upload_token: &item.upload_token,
                    file_name: &item.file_name,
                },
            })
            .collect(),
    };
    serde_json::to_string(&req)
        .map_err(|e| ApiError::InvalidInput(format!("Failed to serialize batchCreate body: {e}")))
}

fn extract_api_error_message(status: u16, resp: ureq::Response) -> String {
    let body = resp.into_string().unwrap_or_default();
    if let Ok(env) = serde_json::from_str::<GoogleApiErrorEnvelope>(&body) {
        if let Some(detail) = env.error {
            match (detail.status, detail.message) {
                (Some(st), Some(msg)) => return format!("{st}: {msg}"),
                (None, Some(msg)) => return msg,
                (Some(st), None) => return st,
                (None, None) => {}
            }
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        format!("HTTP {status}")
    } else {
        trimmed.chars().take(256).collect()
    }
}

pub(crate) fn sleep_with_cancel(duration: Duration, cancel: &AtomicBool) -> Result<(), ApiError> {
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ApiError::Cancelled);
        }
        let elapsed = start.elapsed();
        if elapsed >= duration {
            return Ok(());
        }
        let remaining = duration.saturating_sub(elapsed);
        thread::sleep(remaining.min(CANCEL_POLL_INTERVAL));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn test_batch_create_payload_omits_description() {
        let items = vec![NewUploadItem {
            upload_token: "tok_1".to_string(),
            file_name: "_DBJ1934.NEF".to_string(),
        }];
        let json = build_batch_create_payload("album_xyz", &items).expect("serialize batchCreate");
        assert!(!json.contains("description"));
        let val: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(val["albumId"], "album_xyz");
        assert_eq!(
            val["newMediaItems"][0]["simpleMediaItem"]["uploadToken"],
            "tok_1"
        );
        assert_eq!(
            val["newMediaItems"][0]["simpleMediaItem"]["fileName"],
            "_DBJ1934.NEF"
        );
    }

    #[test]
    fn test_batch_create_response_parsing_with_default_code() {
        let raw = r#"{
            "newMediaItemResults": [
                {
                    "uploadToken": "tok_ok",
                    "status": { "message": "Success" },
                    "mediaItem": { "id": "media_1", "productUrl": "https://photos.google.com/1" }
                },
                {
                    "uploadToken": "tok_err",
                    "status": { "code": 3, "message": "Invalid image" }
                }
            ]
        }"#;
        let parsed: BatchCreateResponse = serde_json::from_str(raw).expect("parse response");
        assert_eq!(parsed.new_media_item_results.len(), 2);
        assert_eq!(parsed.new_media_item_results[0].upload_token, "tok_ok");
        assert_eq!(
            parsed.new_media_item_results[0]
                .status
                .as_ref()
                .map(|s| s.code),
            Some(0)
        );
        assert_eq!(
            parsed.new_media_item_results[1]
                .status
                .as_ref()
                .map(|s| s.code),
            Some(3)
        );
    }

    #[test]
    fn test_sleep_with_cancel_aborts_promptly() {
        let cancel = AtomicBool::new(true);
        let start = Instant::now();
        let res = sleep_with_cancel(Duration::from_secs(30), &cancel);
        assert_eq!(res, Err(ApiError::Cancelled));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn test_local_http_mock_pagination_retry_and_401() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock server");
        let port = listener.local_addr().expect("local addr").port();

        let server = thread::spawn(move || {
            // 1. GET /v1/albums page 1 -> returns nextPageToken
            // 2. GET /v1/albums page 2 -> returns final album
            // 3. POST /v1/albums -> 500 then 200
            // 4. GET /v1/albums/a1 -> 401
            let responses = [
                ("200 OK", r#"{"albums":[{"id":"a1","title":"Trip 1"}],"nextPageToken":"p2"}"#),
                ("200 OK", r#"{"albums":[{"id":"a2","title":"Trip 2"}]}"#),
                ("500 Internal Server Error", r#"{"error":{"message":"transient"}}"#),
                ("200 OK", r#"{"id":"a3","title":"Trip 3"}"#),
                ("401 Unauthorized", r#"{"error":{"status":"UNAUTHENTICATED","message":"expired"}}"#),
            ];
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).expect("write reply");
                stream.flush().expect("flush reply");
            }
        });

        let client = GPhotosClient::with_base_url(format!("http://127.0.0.1:{port}"));
        let listed = client.list_albums("tok").expect("list albums paginated");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "a1");
        assert_eq!(listed[1].id, "a2");

        let created = client.create_album("tok", "Trip 3").expect("retry 500 then 200");
        assert_eq!(created.id, "a3");

        let unauth = client.get_album("tok", "a1");
        assert!(matches!(unauth, Err(ApiError::Unauthorized(_))));

        server.join().expect("server thread");
    }
}
