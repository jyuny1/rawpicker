//! Google OAuth 2.0 Installed App (Desktop) flow with PKCE S256 and loopback redirect.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::gdrive::gdrive_data_dir;

/// The only Drive scope rawpicker requests: access to files created by this app.
pub const DRIVE_FILE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";

/// OAuth 2.0 scopes requested for Google Drive backup.
pub const GDRIVE_SCOPES: &[&str] = &[DRIVE_FILE_SCOPE, "openid", "email"];

const OAUTH_CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
const TOKEN_REFRESH_SKEW_SECS: u64 = 60;

#[derive(Deserialize)]
struct ClientConfigFile {
    installed: InstalledClientConfig,
}

/// Google Cloud Desktop OAuth client credentials loaded from `client_secret.json`.
#[derive(Clone, Deserialize)]
pub struct InstalledClientConfig {
    pub client_id: String,
    pub client_secret: String,
    pub auth_uri: String,
    pub token_uri: String,
}

impl fmt::Debug for InstalledClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstalledClientConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .field("auth_uri", &self.auth_uri)
            .field("token_uri", &self.token_uri)
            .finish()
    }
}

/// Claims parsed from the OIDC `id_token` JWT payload.
///
/// Used strictly to identify the Google account and display the email in UI.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct IdTokenClaims {
    pub sub: String,
    pub email: Option<String>,
}

/// Persisted OAuth token set stored at `gdrive_data_dir()/token.json`.
///
/// `scope` holds the space-separated scope string granted by Google.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_unix: u64,
    pub token_type: String,
    pub scope: Option<String>,
    pub account_sub: String,
    pub account_email: Option<String>,
}

impl fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredToken")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at_unix", &self.expires_at_unix)
            .field("token_type", &self.token_type)
            .field("scope", &self.scope)
            .field("account_sub", &self.account_sub)
            .field("account_email", &self.account_email)
            .finish()
    }
}

/// Non-secret summary of the locally saved Google account status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountStatus {
    pub signed_in: bool,
    pub has_client_config: bool,
    pub account_sub: Option<String>,
    pub account_email: Option<String>,
    pub expires_at_unix: Option<u64>,
    pub is_expired: bool,
    pub can_refresh: bool,
    /// True when the saved token does not grant `drive.file` and the user must sign in again.
    pub needs_reauth: bool,
}

#[derive(Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
    scope: Option<String>,
    token_type: Option<String>,
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct OAuthErrorBody {
    error: Option<String>,
    error_description: Option<String>,
}

/// Returns the default path to `client_secret.json`.
pub fn client_secret_path() -> Result<PathBuf, String> {
    Ok(gdrive_data_dir()?.join("client_secret.json"))
}

/// Returns the default path to `token.json`.
pub fn token_path() -> Result<PathBuf, String> {
    Ok(gdrive_data_dir()?.join("token.json"))
}

/// Loads the Google Cloud Desktop OAuth client configuration JSON.
pub fn load_client_config(path: Option<&Path>) -> Result<InstalledClientConfig, String> {
    let target = match path {
        Some(p) => p.to_path_buf(),
        None => client_secret_path()?,
    };
    let text = fs::read_to_string(&target)
        .map_err(|e| format!("Failed to read client config {}: {e}", target.display()))?;
    parse_client_config_json(&text)
}

/// Parses a Google Cloud Desktop `client_secret.json` string.
pub fn parse_client_config_json(json_text: &str) -> Result<InstalledClientConfig, String> {
    let parsed: ClientConfigFile = serde_json::from_str(json_text)
        .map_err(|e| format!("Invalid Google OAuth client_secret.json format: {e}"))?;
    let cfg = parsed.installed;
    if cfg.client_id.trim().is_empty()
        || cfg.client_secret.trim().is_empty()
        || cfg.auth_uri.trim().is_empty()
        || cfg.token_uri.trim().is_empty()
    {
        return Err(
            "client_secret.json installed object contains empty required fields".to_string(),
        );
    }
    Ok(cfg)
}

/// Encodes `input` using RFC 4648 URL-safe base64 without `=` padding.
pub(crate) fn base64url_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        out.push(ALPHABET[(b0 >> 2) as usize] as char);
        match chunk.len() {
            1 => {
                out.push(ALPHABET[((b0 & 0x03) << 4) as usize] as char);
            }
            2 => {
                let b1 = chunk[1];
                out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
                out.push(ALPHABET[((b1 & 0x0F) << 2) as usize] as char);
            }
            3 => {
                let b1 = chunk[1];
                let b2 = chunk[2];
                out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
                out.push(ALPHABET[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
                out.push(ALPHABET[(b2 & 0x3F) as usize] as char);
            }
            _ => {}
        }
    }
    out
}

/// Decodes an RFC 4648 URL-safe base64 string (unpadded or `=`-padded).
pub(crate) fn base64url_decode(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim_end_matches('=');
    let pad_len = input.len() - trimmed.len();
    if pad_len > 2 || trimmed.contains('=') || (pad_len > 0 && !input.len().is_multiple_of(4)) {
        return Err("Invalid base64url padding".to_string());
    }
    if trimmed.len() % 4 == 1 {
        return Err("Invalid base64url length".to_string());
    }

    let decode_val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'-' => Ok(62),
            b'_' => Ok(63),
            _ => Err(format!("Invalid base64url byte: 0x{b:02x}")),
        }
    };

    let bytes = trimmed.as_bytes();
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let v0 = decode_val(bytes[i])?;
        let v1 = decode_val(bytes[i + 1])?;
        let v2 = decode_val(bytes[i + 2])?;
        let v3 = decode_val(bytes[i + 3])?;
        out.push((v0 << 2) | (v1 >> 4));
        out.push((v1 << 4) | (v2 >> 2));
        out.push((v2 << 6) | v3);
        i += 4;
    }

    match bytes.len() - i {
        0 => {}
        2 => {
            let v0 = decode_val(bytes[i])?;
            let v1 = decode_val(bytes[i + 1])?;
            out.push((v0 << 2) | (v1 >> 4));
        }
        3 => {
            let v0 = decode_val(bytes[i])?;
            let v1 = decode_val(bytes[i + 1])?;
            let v2 = decode_val(bytes[i + 2])?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        }
        _ => return Err("Invalid base64url remainder".to_string()),
    }

    Ok(out)
}

fn entropy_32_bytes(domain_sep: u64) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain_sep.to_le_bytes());

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());

    for round in 0u64..8 {
        let state = RandomState::new();
        let mut h = state.build_hasher();
        h.write_u64(round);
        h.write_u64(domain_sep);
        hasher.update(h.finish().to_le_bytes());
    }

    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Generates a 64-character URL-safe PKCE `code_verifier`.
pub fn generate_pkce_verifier() -> String {
    let mut raw = [0u8; 48];
    let first = entropy_32_bytes(1);
    let second = entropy_32_bytes(2);
    raw[..32].copy_from_slice(&first);
    raw[32..48].copy_from_slice(&second[..16]);
    base64url_encode(&raw)
}

/// Computes the PKCE `S256` `code_challenge` for `verifier`.
pub fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_encode(&digest)
}

/// Generates a random URL-safe OAuth `state` parameter.
pub fn generate_oauth_state() -> String {
    let bytes = entropy_32_bytes(3);
    base64url_encode(&bytes)
}

/// Parses `sub` and `email` from a JWT `id_token` payload without logging the raw token.
pub fn parse_id_token_claims(id_token: &str) -> Result<IdTokenClaims, String> {
    let mut parts = id_token.split('.');
    let Some(_header) = parts.next() else {
        return Err("Malformed id_token: missing header".to_string());
    };
    let Some(payload_b64) = parts.next() else {
        return Err("Malformed id_token: missing payload".to_string());
    };
    let Some(_signature) = parts.next() else {
        return Err("Malformed id_token: missing signature".to_string());
    };
    if parts.next().is_some() {
        return Err("Malformed id_token: unexpected extra segment".to_string());
    }

    let payload_bytes = base64url_decode(payload_b64)
        .map_err(|e| format!("Failed to decode id_token payload: {e}"))?;
    let claims: IdTokenClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|e| format!("Failed to parse id_token claims JSON: {e}"))?;
    if claims.sub.trim().is_empty() {
        return Err("id_token payload missing non-empty sub claim".to_string());
    }
    Ok(claims)
}

/// Runs the interactive Desktop OAuth 2.0 Installed App flow with PKCE and a loopback redirect.
pub fn run_installed_app_oauth(
    agent: &ureq::Agent,
    config: &InstalledClientConfig,
    cancel: &AtomicBool,
) -> Result<StoredToken, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("OAuth sign-in cancelled".to_string());
    }

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("Failed to bind loopback OAuth listener: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read loopback listener address: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let verifier = generate_pkce_verifier();
    let challenge = pkce_s256_challenge(&verifier);
    let state = generate_oauth_state();
    let auth_url = build_authorization_url(config, &redirect_uri, &state, &challenge);

    open_browser(&auth_url)?;

    let code = wait_for_loopback_callback(&listener, &state, cancel)?;
    let token = exchange_authorization_code(agent, config, &code, &redirect_uri, &verifier)?;
    save_token(&token)?;
    Ok(token)
}

/// Refreshes an expired access token using `refresh_token` and persists the updated token.
pub fn refresh_access_token(
    agent: &ureq::Agent,
    config: &InstalledClientConfig,
    token: &StoredToken,
) -> Result<StoredToken, String> {
    let path = token_path()?;
    refresh_access_token_at_path(agent, config, token, &path)
}

/// Refreshes an expired access token and persists it to `save_path`.
pub fn refresh_access_token_at_path(
    agent: &ureq::Agent,
    config: &InstalledClientConfig,
    token: &StoredToken,
    save_path: &Path,
) -> Result<StoredToken, String> {
    let refresh_token = token
        .refresh_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "No refresh_token available; re-authentication required".to_string())?;

    let form_body = encode_form_params(&[
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ]);

    let resp = post_token_endpoint(agent, &config.token_uri, &form_body)?;
    let now = now_unix_secs();

    let (account_sub, account_email) = match resp.id_token.as_deref() {
        Some(raw_id) if !raw_id.is_empty() => {
            let claims = parse_id_token_claims(raw_id)?;
            (
                claims.sub,
                claims.email.or_else(|| token.account_email.clone()),
            )
        }
        _ => (token.account_sub.clone(), token.account_email.clone()),
    };

    let updated = StoredToken {
        access_token: resp.access_token,
        // Preserve existing refresh_token if Google omits it in the refresh response.
        refresh_token: resp
            .refresh_token
            .filter(|s| !s.is_empty())
            .or_else(|| token.refresh_token.clone()),
        expires_at_unix: now.saturating_add(resp.expires_in),
        token_type: resp.token_type.unwrap_or_else(|| token.token_type.clone()),
        scope: resp.scope.or_else(|| token.scope.clone()),
        account_sub,
        account_email,
    };

    save_token_to_path(save_path, &updated)?;
    Ok(updated)
}

/// Ensures `token` has a non-expired `access_token`, refreshing and persisting if needed.
pub fn ensure_valid_token(
    agent: &ureq::Agent,
    config: &InstalledClientConfig,
    token: &mut StoredToken,
) -> Result<String, String> {
    let now = now_unix_secs();
    if now.saturating_add(TOKEN_REFRESH_SKEW_SECS) >= token.expires_at_unix {
        let refreshed = refresh_access_token(agent, config, token)?;
        *token = refreshed;
    }
    Ok(token.access_token.clone())
}

/// Saves `token` atomically to `gdrive_data_dir()/token.json` (with mode `0o600` on Unix).
pub fn save_token(token: &StoredToken) -> Result<(), String> {
    let path = token_path()?;
    save_token_to_path(&path, token)
}

/// Saves `token` atomically to `path` via a `.tmp` file (with mode `0o600` on Unix).
pub fn save_token_to_path(path: &Path, token: &StoredToken) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }

    let json = serde_json::to_string_pretty(token)
        .map_err(|e| format!("Failed to serialize OAuth token: {e}"))?;
    let tmp_path = path.with_extension("json.tmp");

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
            .map_err(|e| format!("Failed to create temporary token file: {e}"))?;
        if let Err(e) = file
            .write_all(json.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all())
        {
            if fs::remove_file(&tmp_path).is_err() {
                // Best-effort cleanup of partial temp file.
            }
            return Err(format!("Failed to write temporary token file: {e}"));
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)) {
            if fs::remove_file(&tmp_path).is_err() {
                // Best-effort cleanup of temp file.
            }
            return Err(format!("Failed to set permissions on token file: {e}"));
        }
    }

    fs::rename(&tmp_path, path).map_err(|e| {
        if fs::remove_file(&tmp_path).is_err() {
            // Best-effort cleanup of temp file.
        }
        format!("Failed to finalize token file {}: {e}", path.display())
    })?;

    Ok(())
}

/// Loads the saved token from `gdrive_data_dir()/token.json`, returning `Ok(None)` if absent.
pub fn load_token() -> Result<Option<StoredToken>, String> {
    let path = token_path()?;
    load_token_from_path(&path)
}

/// Loads a saved token from `path`, returning `Ok(None)` if the file does not exist.
pub fn load_token_from_path(path: &Path) -> Result<Option<StoredToken>, String> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let token: StoredToken = serde_json::from_str(&text)
                .map_err(|e| format!("Failed to parse token file {}: {e}", path.display()))?;
            Ok(Some(token))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Failed to read token file {}: {e}", path.display())),
    }
}

/// Deletes the locally saved token file if present.
pub fn delete_token() -> Result<(), String> {
    let path = token_path()?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "Failed to delete token file {}: {e}",
            path.display()
        )),
    }
}

/// Returns true when the space-separated `scope` string contains the `drive.file` scope.
pub fn scope_grants_drive_file(scope: Option<&str>) -> bool {
    scope.is_some_and(|s| s.split_whitespace().any(|part| part == DRIVE_FILE_SCOPE))
}

/// Loads non-secret account status (email, sub, expiry) from the default storage location.
pub fn load_saved_account_status() -> Result<AccountStatus, String> {
    let client_path = client_secret_path()?;
    let tok_path = token_path()?;
    account_status_from_paths(&client_path, &tok_path, now_unix_secs())
}

/// Loads non-secret account status from explicit `client_path` and `tok_path`.
pub fn account_status_from_paths(
    client_path: &Path,
    tok_path: &Path,
    now_unix: u64,
) -> Result<AccountStatus, String> {
    let has_client_config = load_client_config(Some(client_path)).is_ok();
    match load_token_from_path(tok_path)? {
        Some(token) => Ok(AccountStatus {
            needs_reauth: !scope_grants_drive_file(token.scope.as_deref()),
            signed_in: true,
            has_client_config,
            account_sub: Some(token.account_sub),
            account_email: token.account_email,
            expires_at_unix: Some(token.expires_at_unix),
            is_expired: now_unix.saturating_add(TOKEN_REFRESH_SKEW_SECS) >= token.expires_at_unix,
            can_refresh: token
                .refresh_token
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
        }),
        None => Ok(AccountStatus {
            signed_in: false,
            has_client_config,
            account_sub: None,
            account_email: None,
            expires_at_unix: None,
            is_expired: false,
            can_refresh: false,
            needs_reauth: false,
        }),
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn build_authorization_url(
    config: &InstalledClientConfig,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
) -> String {
    let scope_str = GDRIVE_SCOPES.join(" ");
    let query = encode_form_params(&[
        ("client_id", config.client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", scope_str.as_str()),
        ("state", state),
        ("code_challenge", code_challenge),
        ("code_challenge_method", "S256"),
        ("access_type", "offline"),
        ("prompt", "consent"),
    ]);
    let sep = if config.auth_uri.contains('?') {
        '&'
    } else {
        '?'
    };
    format!("{}{sep}{query}", config.auth_uri)
}

fn exchange_authorization_code(
    agent: &ureq::Agent,
    config: &InstalledClientConfig,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<StoredToken, String> {
    let form_body = encode_form_params(&[
        ("code", code),
        ("client_id", config.client_id.as_str()),
        ("client_secret", config.client_secret.as_str()),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
        ("code_verifier", code_verifier),
    ]);

    let resp = post_token_endpoint(agent, &config.token_uri, &form_body)?;
    let now = now_unix_secs();

    let raw_id_token = resp
        .id_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Google token response missing id_token".to_string())?;
    let claims = parse_id_token_claims(raw_id_token)?;

    Ok(StoredToken {
        access_token: resp.access_token,
        refresh_token: resp.refresh_token.filter(|s| !s.is_empty()),
        expires_at_unix: now.saturating_add(resp.expires_in),
        token_type: resp.token_type.unwrap_or_else(|| "Bearer".to_string()),
        scope: resp.scope,
        account_sub: claims.sub,
        account_email: claims.email,
    })
}

fn post_token_endpoint(
    agent: &ureq::Agent,
    token_uri: &str,
    form_body: &str,
) -> Result<TokenEndpointResponse, String> {
    let result = agent
        .post(token_uri)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(form_body);

    match result {
        Ok(resp) => {
            let body = resp
                .into_string()
                .map_err(|e| format!("Failed to read OAuth token response: {e}"))?;
            serde_json::from_str::<TokenEndpointResponse>(&body)
                .map_err(|e| format!("Failed to parse OAuth token JSON: {e}"))
        }
        Err(ureq::Error::Status(status, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let detail = serde_json::from_str::<OAuthErrorBody>(&body)
                .ok()
                .and_then(|err| match (err.error, err.error_description) {
                    (Some(e), Some(d)) => Some(format!("{e}: {d}")),
                    (Some(e), None) => Some(e),
                    (None, Some(d)) => Some(d),
                    (None, None) => None,
                })
                .unwrap_or_else(|| format!("HTTP {status}"));
            Err(format!("OAuth token request failed ({status}): {detail}"))
        }
        Err(ureq::Error::Transport(t)) => Err(format!("OAuth token request transport error: {t}")),
    }
}

fn open_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let spawn_res = Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let spawn_res = Command::new("open").arg(url).spawn();
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let spawn_res = Command::new("xdg-open").arg(url).spawn();

    spawn_res
        .map(|_child| ())
        .map_err(|e| format!("Failed to launch system browser for OAuth: {e}"))
}

fn wait_for_loopback_callback(
    listener: &TcpListener,
    expected_state: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Failed to configure loopback listener: {e}"))?;
    let start = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("OAuth sign-in cancelled".to_string());
        }
        if start.elapsed() >= OAUTH_CALLBACK_TIMEOUT {
            return Err("Timed out waiting for OAuth browser callback".to_string());
        }

        match listener.accept() {
            Ok((mut stream, _addr)) => {
                if let Some(outcome) = handle_callback_connection(&mut stream, expected_state)? {
                    return Ok(outcome);
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                return Err(format!("Loopback listener accept error: {e}"));
            }
        }
    }
}

fn handle_callback_connection(
    stream: &mut TcpStream,
    expected_state: &str,
) -> Result<Option<String>, String> {
    if stream.set_nonblocking(false).is_err() {
        // Ignore if already blocking.
    }
    if stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .is_err()
    {
        // Best-effort read timeout.
    }
    if stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .is_err()
    {
        // Best-effort write timeout.
    }

    let mut buf = [0u8; 8192];
    let n = match stream.read(&mut buf) {
        Ok(n) => n,
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(format!("Failed to read OAuth callback request: {e}")),
    };
    let req_text = String::from_utf8_lossy(&buf[..n]);
    let first_line = req_text.lines().next().unwrap_or("");
    let target = first_line.split_whitespace().nth(1).unwrap_or("");

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };

    if path != "/callback" {
        write_http_response(stream, "404 Not Found", "Not found.");
        return Ok(None);
    }

    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut oauth_error: Option<String> = None;
    let mut oauth_error_desc: Option<String> = None;

    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k).unwrap_or_else(|_| k.to_string());
        let val = percent_decode(v).unwrap_or_else(|_| v.to_string());
        match key.as_str() {
            "code" => code = Some(val),
            "state" => state = Some(val),
            "error" => oauth_error = Some(val),
            "error_description" => oauth_error_desc = Some(val),
            _ => {}
        }
    }

    if state.as_deref() != Some(expected_state) {
        write_http_response(
            stream,
            "400 Bad Request",
            "OAuth state mismatch. Please retry sign-in from RawPicker.",
        );
        return Err("OAuth callback state parameter mismatch".to_string());
    }

    if let Some(err) = oauth_error {
        write_http_response(
            stream,
            "400 Bad Request",
            "Google sign-in was declined or failed. You may close this tab.",
        );
        let msg = match oauth_error_desc {
            Some(desc) if !desc.is_empty() => format!("OAuth authorization failed: {err} ({desc})"),
            _ => format!("OAuth authorization failed: {err}"),
        };
        return Err(msg);
    }

    let Some(auth_code) = code.filter(|c| !c.is_empty()) else {
        write_http_response(
            stream,
            "400 Bad Request",
            "Missing authorization code in OAuth callback.",
        );
        return Err("OAuth callback missing authorization code".to_string());
    };

    write_http_response(
        stream,
        "200 OK",
        "Sign-in complete. You may close this browser tab and return to RawPicker.",
    );
    Ok(Some(auth_code))
}

fn write_http_response(stream: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>RawPicker</title></head>\
         <body style=\"font-family:sans-serif;padding:2rem;\"><h2>RawPicker</h2><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if stream
        .write_all(response.as_bytes())
        .and_then(|()| stream.flush())
        .is_err()
    {
        // Best-effort browser response.
    }
}

pub(crate) fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if matches!(
            b,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~'
        ) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let hi = *bytes
                    .get(i + 1)
                    .ok_or_else(|| "Truncated percent-escape".to_string())?;
                let lo = *bytes
                    .get(i + 2)
                    .ok_or_else(|| "Truncated percent-escape".to_string())?;
                let val = (hex_nibble(hi)? << 4) | hex_nibble(lo)?;
                out.push(val);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|e| format!("Invalid UTF-8 in percent-decoded string: {e}"))
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(format!("Invalid hex digit in percent-escape: 0x{b:02x}")),
    }
}

fn encode_form_params(params: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in params.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode(k));
        out.push('=');
        out.push_str(&percent_encode(v));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "rawpicker_oauth_test_{name}_{}_{}.json",
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn test_base64url_round_trip_and_errors() {
        let vectors: &[&[u8]] = &[
            b"",
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0, 255, 62, 63, 128],
        ];
        for &v in vectors {
            let enc = base64url_encode(v);
            assert!(!enc.contains('='));
            assert!(!enc.contains('+'));
            assert!(!enc.contains('/'));
            let dec = base64url_decode(&enc).expect("decode round-trip");
            assert_eq!(dec.as_slice(), v);
        }

        // Also accept valid padded base64url
        assert_eq!(base64url_decode("Zm8=").expect("padded"), b"fo");
        assert_eq!(base64url_decode("Zg==").expect("padded 2"), b"f");

        // Reject invalid inputs
        assert!(base64url_decode("a").is_err());
        assert!(base64url_decode("ab+c").is_err());
        assert!(base64url_decode("ab/c").is_err());
        assert!(base64url_decode("ab=c").is_err());
    }

    #[test]
    fn test_pkce_s256_challenge_rfc7636_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);

        let generated = generate_pkce_verifier();
        assert!(generated.len() >= 43 && generated.len() <= 128);
        assert!(generated
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    }

    #[test]
    fn test_parse_id_token_claims() {
        let header = base64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = base64url_encode(
            br#"{"iss":"https://accounts.google.com","sub":"112233445566","email":"user@example.com","email_verified":true}"#,
        );
        let jwt = format!("{header}.{payload}.sig_placeholder");
        let claims = parse_id_token_claims(&jwt).expect("valid jwt payload");
        assert_eq!(claims.sub, "112233445566");
        assert_eq!(claims.email.as_deref(), Some("user@example.com"));

        // Missing email is allowed if sub is present
        let payload_no_email = base64url_encode(br#"{"sub":"998877"}"#);
        let jwt_no_email = format!("{header}.{payload_no_email}.sig");
        let claims_no_email = parse_id_token_claims(&jwt_no_email).expect("valid sub only");
        assert_eq!(claims_no_email.sub, "998877");
        assert_eq!(claims_no_email.email, None);

        // Reject malformed JWTs or empty sub
        assert!(parse_id_token_claims("only_two.parts").is_err());
        let empty_sub = base64url_encode(br#"{"sub":"","email":"a@b.c"}"#);
        assert!(parse_id_token_claims(&format!("{header}.{empty_sub}.sig")).is_err());
    }

    #[test]
    fn test_parse_client_config_json() {
        let valid_json = r#"{
            "installed": {
                "client_id": "12345.apps.googleusercontent.com",
                "project_id": "rawpicker-demo",
                "auth_uri": "https://accounts.google.com/o/oauth2/auth",
                "token_uri": "https://oauth2.googleapis.com/token",
                "auth_provider_x509_cert_url": "https://www.googleapis.com/oauth2/v1/certs",
                "client_secret": "GOCSPX-secret",
                "redirect_uris": ["http://localhost"]
            }
        }"#;
        let cfg = parse_client_config_json(valid_json).expect("valid desktop client config");
        assert_eq!(cfg.client_id, "12345.apps.googleusercontent.com");
        assert_eq!(cfg.client_secret, "GOCSPX-secret");
        assert_eq!(cfg.auth_uri, "https://accounts.google.com/o/oauth2/auth");
        assert_eq!(cfg.token_uri, "https://oauth2.googleapis.com/token");

        // Debug output must never leak client_secret
        let dbg_str = format!("{cfg:?}");
        assert!(!dbg_str.contains("GOCSPX-secret"));
        assert!(dbg_str.contains("REDACTED"));

        // Reject empty fields or wrong top-level key
        assert!(parse_client_config_json(r#"{"web":{"client_id":"a"}}"#).is_err());
        assert!(parse_client_config_json(
            r#"{"installed":{"client_id":"","client_secret":"s","auth_uri":"a","token_uri":"t"}}"#
        )
        .is_err());
    }

    #[test]
    fn test_token_persistence_and_account_status() {
        let client_file = temp_path("client");
        let token_file = temp_path("token");
        fs::write(
            &client_file,
            r#"{"installed":{"client_id":"cid","client_secret":"csec","auth_uri":"https://a","token_uri":"https://t"}}"#,
        )
        .expect("write client config");

        let token = StoredToken {
            access_token: "ya29.access".to_string(),
            refresh_token: Some("1//refresh".to_string()),
            expires_at_unix: 2_000_000_000,
            token_type: "Bearer".to_string(),
            scope: Some(format!("openid email {DRIVE_FILE_SCOPE}")),
            account_sub: "sub-123".to_string(),
            account_email: Some("photo@example.com".to_string()),
        };

        save_token_to_path(&token_file, &token).expect("save token");
        let loaded = load_token_from_path(&token_file)
            .expect("load token")
            .expect("token present");
        assert_eq!(loaded, token);

        let dbg_tok = format!("{loaded:?}");
        assert!(!dbg_tok.contains("ya29.access"));
        assert!(!dbg_tok.contains("1//refresh"));

        let status = account_status_from_paths(&client_file, &token_file, 1_900_000_000)
            .expect("account status");
        assert!(status.signed_in);
        assert!(status.has_client_config);
        assert_eq!(status.account_sub.as_deref(), Some("sub-123"));
        assert_eq!(status.account_email.as_deref(), Some("photo@example.com"));
        assert!(!status.is_expired);
        assert!(status.can_refresh);
        assert!(!status.needs_reauth);

        let expired_status = account_status_from_paths(&client_file, &token_file, 2_000_000_000)
            .expect("expired status");
        assert!(expired_status.is_expired);

        let old_scope_token = StoredToken {
            scope: Some(
                "openid email https://www.googleapis.com/auth/photoslibrary.appendonly".to_string(),
            ),
            ..token.clone()
        };
        save_token_to_path(&token_file, &old_scope_token).expect("save old-scope token");
        let reauth_status = account_status_from_paths(&client_file, &token_file, 1_900_000_000)
            .expect("reauth status");
        assert!(reauth_status.signed_in);
        assert!(reauth_status.needs_reauth);

        let _ = fs::remove_file(&client_file);
        let _ = fs::remove_file(&token_file);
    }

    #[test]
    fn test_scopes_and_scope_check() {
        assert_eq!(
            GDRIVE_SCOPES,
            &[
                "https://www.googleapis.com/auth/drive.file",
                "openid",
                "email"
            ]
        );
        assert!(scope_grants_drive_file(Some(
            "openid email https://www.googleapis.com/auth/drive.file"
        )));
        assert!(!scope_grants_drive_file(Some("openid email")));
        assert!(!scope_grants_drive_file(Some(
            "https://www.googleapis.com/auth/drive.file.extra"
        )));
        assert!(!scope_grants_drive_file(None));
    }
}
