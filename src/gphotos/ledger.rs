//! Append-only JSONL ledger stored under `gphotos_data_dir()/ledger.jsonl`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::gphotos::gphotos_data_dir;

/// State of a media upload tracked in the Google Photos backup ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordState {
    Pending,
    Done,
    Failed,
}

/// Tagged JSONL entry persisted in `ledger.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LedgerEntry {
    AlbumMapping {
        account_sub: String,
        album_name: String,
        album_id: String,
        created_at_unix: u64,
    },
    MediaRecord {
        account_sub: String,
        album_id: String,
        source_sha256: String,
        filename: String,
        size_bytes: u64,
        capture_date: Option<String>,
        media_item_id: Option<String>,
        state: RecordState,
        updated_at_unix: u64,
    },
}

/// Summary produced when loading [`Ledger`] from disk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadReport {
    pub entries_loaded: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AlbumMappingState {
    album_id: String,
    created_at_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MediaRecordState {
    filename: String,
    size_bytes: u64,
    capture_date: Option<String>,
    media_item_id: Option<String>,
    state: RecordState,
    updated_at_unix: u64,
}

/// Local source-of-truth ledger for Google Photos album mappings and uploaded media items.
#[derive(Debug, Clone)]
pub struct Ledger {
    path: PathBuf,
    albums: BTreeMap<(String, String), AlbumMappingState>,
    media: BTreeMap<(String, String, String), MediaRecordState>,
    has_corrupt_tail: bool,
}

impl Ledger {
    /// Returns the default ledger path (`gphotos_data_dir()/ledger.jsonl`).
    pub fn default_path() -> Result<PathBuf, String> {
        Ok(gphotos_data_dir()?.join("ledger.jsonl"))
    }

    /// Loads the ledger from the default path (`gphotos_data_dir()/ledger.jsonl`).
    pub fn load() -> Result<(Self, LoadReport), String> {
        let path = Self::default_path()?;
        Self::load_from_path(&path)
    }

    /// Loads a ledger from `path`, tolerating a truncated or corrupt final JSONL line.
    pub fn load_from_path(path: &Path) -> Result<(Self, LoadReport), String> {
        let mut ledger = Self {
            path: path.to_path_buf(),
            albums: BTreeMap::new(),
            media: BTreeMap::new(),
            has_corrupt_tail: false,
        };
        let mut report = LoadReport::default();

        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((ledger, report)),
            Err(e) => {
                return Err(format!("Failed to read ledger {}: {e}", path.display()));
            }
        };

        let non_empty_lines: Vec<(usize, &[u8])> = bytes
            .split(|&b| b == b'\n')
            .enumerate()
            .filter_map(|(idx, line)| {
                let trimmed = trim_ascii_ws(line);
                if trimmed.is_empty() {
                    None
                } else {
                    Some((idx, trimmed))
                }
            })
            .collect();

        let last_pos = non_empty_lines.len().saturating_sub(1);
        for (pos, &(line_idx, line_bytes)) in non_empty_lines.iter().enumerate() {
            let parsed = std::str::from_utf8(line_bytes)
                .map_err(|e| format!("Invalid UTF-8: {e}"))
                .and_then(|s| {
                    serde_json::from_str::<LedgerEntry>(s)
                        .map_err(|e| format!("Invalid JSON: {e}"))
                });

            match parsed {
                Ok(entry) => {
                    ledger.apply_entry(&entry);
                    report.entries_loaded += 1;
                }
                Err(err_msg) => {
                    if pos == last_pos {
                        ledger.has_corrupt_tail = true;
                        report.warnings.push(format!(
                            "Ignored truncated or corrupt final ledger line {}: {err_msg}",
                            line_idx + 1
                        ));
                    } else {
                        return Err(format!(
                            "Corrupt ledger entry at line {} in {}: {err_msg}",
                            line_idx + 1,
                            path.display()
                        ));
                    }
                }
            }
        }

        Ok((ledger, report))
    }

    /// Returns the filesystem path backing this ledger.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends `entry` to the JSONL file, calls `flush()` and `sync_data()`, and updates in-memory state.
    pub fn append_entry(&mut self, entry: &LedgerEntry) -> Result<(), String> {
        if self.has_corrupt_tail {
            self.compact()?;
            self.has_corrupt_tail = false;
        }

        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create ledger directory {}: {e}",
                    parent.display()
                )
            })?;
        }

        let mut line = serde_json::to_string(entry)
            .map_err(|e| format!("Failed to serialize ledger entry: {e}"))?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("Failed to open ledger {}: {e}", self.path.display()))?;

        file.write_all(line.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_data())
            .map_err(|e| format!("Failed to persist ledger entry to {}: {e}", self.path.display()))?;

        self.apply_entry(entry);
        Ok(())
    }

    /// Rewrites the deduplicated live state atomically to `ledger.jsonl` via a `.tmp` file.
    pub fn compact(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create ledger directory {}: {e}",
                    parent.display()
                )
            })?;
        }

        let tmp_path = self.path.with_extension("jsonl.tmp");
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(|e| {
                    format!(
                        "Failed to create temporary ledger file {}: {e}",
                        tmp_path.display()
                    )
                })?;

            for ((account_sub, album_name), st) in &self.albums {
                let entry = LedgerEntry::AlbumMapping {
                    account_sub: account_sub.clone(),
                    album_name: album_name.clone(),
                    album_id: st.album_id.clone(),
                    created_at_unix: st.created_at_unix,
                };
                if let Err(e) = write_jsonl_entry(&mut file, &entry) {
                    if fs::remove_file(&tmp_path).is_err() {
                        // Best-effort cleanup of temp file.
                    }
                    return Err(e);
                }
            }

            for ((account_sub, album_id, source_sha256), st) in &self.media {
                let entry = LedgerEntry::MediaRecord {
                    account_sub: account_sub.clone(),
                    album_id: album_id.clone(),
                    source_sha256: source_sha256.clone(),
                    filename: st.filename.clone(),
                    size_bytes: st.size_bytes,
                    capture_date: st.capture_date.clone(),
                    media_item_id: st.media_item_id.clone(),
                    state: st.state,
                    updated_at_unix: st.updated_at_unix,
                };
                if let Err(e) = write_jsonl_entry(&mut file, &entry) {
                    if fs::remove_file(&tmp_path).is_err() {
                        // Best-effort cleanup of temp file.
                    }
                    return Err(e);
                }
            }

            if let Err(e) = file.flush().and_then(|()| file.sync_all()) {
                if fs::remove_file(&tmp_path).is_err() {
                    // Best-effort cleanup of temp file.
                }
                return Err(format!(
                    "Failed to sync compacted ledger {}: {e}",
                    tmp_path.display()
                ));
            }
        }

        fs::rename(&tmp_path, &self.path).map_err(|e| {
            if fs::remove_file(&tmp_path).is_err() {
                // Best-effort cleanup of temp file.
            }
            format!(
                "Failed to replace ledger {} with compacted file: {e}",
                self.path.display()
            )
        })?;

        Ok(())
    }

    /// Looks up the Google Photos `album_id` mapped to `(account_sub, album_name)`.
    pub fn find_album_id(&self, account_sub: &str, album_name: &str) -> Option<&str> {
        self.albums
            .get(&(account_sub.to_string(), album_name.to_string()))
            .map(|st| st.album_id.as_str())
    }

    /// Returns `true` if `(account_sub, album_id, source_sha256)` is currently in [`RecordState::Done`].
    pub fn is_done_in_album(&self, account_sub: &str, album_id: &str, source_sha256: &str) -> bool {
        self.media
            .get(&(
                account_sub.to_string(),
                album_id.to_string(),
                source_sha256.to_string(),
            ))
            .is_some_and(|st| st.state == RecordState::Done)
    }

    /// Returns `true` if `(account_sub, album_id, source_sha256)` is currently in [`RecordState::Pending`].
    pub fn has_pending_in_album(
        &self,
        account_sub: &str,
        album_id: &str,
        source_sha256: &str,
    ) -> bool {
        self.media
            .get(&(
                account_sub.to_string(),
                album_id.to_string(),
                source_sha256.to_string(),
            ))
            .is_some_and(|st| st.state == RecordState::Pending)
    }

    /// Counts how many distinct media hashes are in [`RecordState::Done`] for `(account_sub, album_id)`.
    pub fn count_done_in_album(&self, account_sub: &str, album_id: &str) -> usize {
        self.media
            .iter()
            .filter(|((sub, alb, _), st)| {
                sub == account_sub && alb == album_id && st.state == RecordState::Done
            })
            .count()
    }

    fn apply_entry(&mut self, entry: &LedgerEntry) {
        match entry {
            LedgerEntry::AlbumMapping {
                account_sub,
                album_name,
                album_id,
                created_at_unix,
            } => {
                self.albums.insert(
                    (account_sub.clone(), album_name.clone()),
                    AlbumMappingState {
                        album_id: album_id.clone(),
                        created_at_unix: *created_at_unix,
                    },
                );
            }
            LedgerEntry::MediaRecord {
                account_sub,
                album_id,
                source_sha256,
                filename,
                size_bytes,
                capture_date,
                media_item_id,
                state,
                updated_at_unix,
            } => {
                self.media.insert(
                    (account_sub.clone(), album_id.clone(), source_sha256.clone()),
                    MediaRecordState {
                        filename: filename.clone(),
                        size_bytes: *size_bytes,
                        capture_date: capture_date.clone(),
                        media_item_id: media_item_id.clone(),
                        state: *state,
                        updated_at_unix: *updated_at_unix,
                    },
                );
            }
        }
    }
}

fn write_jsonl_entry(file: &mut fs::File, entry: &LedgerEntry) -> Result<(), String> {
    let mut line = serde_json::to_string(entry)
        .map_err(|e| format!("Failed to serialize ledger entry during compaction: {e}"))?;
    line.push('\n');
    file.write_all(line.as_bytes())
        .map_err(|e| format!("Failed to write compacted ledger entry: {e}"))
}

fn trim_ascii_ws(mut bytes: &[u8]) -> &[u8] {
    while let Some(&first) = bytes.first() {
        if matches!(first, b' ' | b'\t' | b'\r') {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = bytes.last() {
        if matches!(last, b' ' | b'\t' | b'\r') {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_ledger_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "rawpicker_ledger_test_{name}_{}_{}.jsonl",
            std::process::id(),
            nanos
        ))
    }

    fn sample_media(
        account_sub: &str,
        album_id: &str,
        sha: &str,
        state: RecordState,
        media_item_id: Option<&str>,
        ts: u64,
    ) -> LedgerEntry {
        LedgerEntry::MediaRecord {
            account_sub: account_sub.to_string(),
            album_id: album_id.to_string(),
            source_sha256: sha.to_string(),
            filename: "_DBJ1934.NEF".to_string(),
            size_bytes: 50_000_000,
            capture_date: Some("2024-05-18".to_string()),
            media_item_id: media_item_id.map(str::to_string),
            state,
            updated_at_unix: ts,
        }
    }

    #[test]
    fn test_round_trip_and_latest_record_wins() {
        let path = temp_ledger_path("roundtrip");
        let (mut ledger, report) = Ledger::load_from_path(&path).expect("load missing");
        assert_eq!(report.entries_loaded, 0);
        assert!(report.warnings.is_empty());

        ledger
            .append_entry(&LedgerEntry::AlbumMapping {
                account_sub: "sub_a".to_string(),
                album_name: "2024-05-18".to_string(),
                album_id: "alb_1".to_string(),
                created_at_unix: 100,
            })
            .expect("append album");

        ledger
            .append_entry(&sample_media(
                "sub_a",
                "alb_1",
                "hash_1",
                RecordState::Pending,
                None,
                101,
            ))
            .expect("append pending");

        assert!(ledger.has_pending_in_album("sub_a", "alb_1", "hash_1"));
        assert!(!ledger.is_done_in_album("sub_a", "alb_1", "hash_1"));
        assert_eq!(ledger.count_done_in_album("sub_a", "alb_1"), 0);

        ledger
            .append_entry(&sample_media(
                "sub_a",
                "alb_1",
                "hash_1",
                RecordState::Done,
                Some("media_99"),
                102,
            ))
            .expect("append done");

        let (reloaded, report2) = Ledger::load_from_path(&path).expect("reload");
        assert_eq!(report2.entries_loaded, 3);
        assert!(report2.warnings.is_empty());
        assert_eq!(reloaded.find_album_id("sub_a", "2024-05-18"), Some("alb_1"));
        assert!(!reloaded.has_pending_in_album("sub_a", "alb_1", "hash_1"));
        assert!(reloaded.is_done_in_album("sub_a", "alb_1", "hash_1"));
        assert_eq!(reloaded.count_done_in_album("sub_a", "alb_1"), 1);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_truncated_last_line_recovery_and_corrupt_middle_error() {
        let path = temp_ledger_path("truncated");
        let (mut ledger, _) = Ledger::load_from_path(&path).expect("init");
        ledger
            .append_entry(&LedgerEntry::AlbumMapping {
                account_sub: "sub_a".to_string(),
                album_name: "Trip".to_string(),
                album_id: "alb_a".to_string(),
                created_at_unix: 1,
            })
            .expect("append album");
        ledger
            .append_entry(&sample_media(
                "sub_a",
                "alb_a",
                "hash_ok",
                RecordState::Done,
                Some("m1"),
                2,
            ))
            .expect("append done");

        // Simulate crash mid-write on final line without trailing newline
        {
            let mut f = OpenOptions::new().append(true).open(&path).expect("open");
            f.write_all(br#"{"kind":"media_record","account_sub":"sub_a""#)
                .expect("write truncated");
        }

        let (mut recovered, report) = Ledger::load_from_path(&path).expect("recover tail");
        assert_eq!(report.entries_loaded, 2);
        assert_eq!(report.warnings.len(), 1);
        assert!(recovered.is_done_in_album("sub_a", "alb_a", "hash_ok"));

        // Appending after truncated tail recovery compacts cleanly so subsequent load succeeds without warnings
        recovered
            .append_entry(&sample_media(
                "sub_a",
                "alb_a",
                "hash_next",
                RecordState::Done,
                Some("m2"),
                3,
            ))
            .expect("append after recovery");
        let (after_append, report_after) =
            Ledger::load_from_path(&path).expect("load after recovery append");
        assert!(report_after.warnings.is_empty());
        assert_eq!(after_append.count_done_in_album("sub_a", "alb_a"), 2);

        // Corrupt middle line must fail
        let bad_mid = temp_ledger_path("bad_mid");
        fs::write(
            &bad_mid,
            "{\"kind\":\"album_mapping\",\"account_sub\":\"s\",\"album_name\":\"n\",\"album_id\":\"id\",\"created_at_unix\":1}\n\
             {not valid json\n\
             {\"kind\":\"album_mapping\",\"account_sub\":\"s\",\"album_name\":\"n2\",\"album_id\":\"id2\",\"created_at_unix\":2}\n",
        )
        .expect("write bad mid");
        assert!(Ledger::load_from_path(&bad_mid).is_err());

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&bad_mid);
    }

    #[test]
    fn test_multi_account_isolation_and_compaction() {
        let path = temp_ledger_path("multi_acct");
        let (mut ledger, _) = Ledger::load_from_path(&path).expect("init");

        ledger
            .append_entry(&LedgerEntry::AlbumMapping {
                account_sub: "sub_a".to_string(),
                album_name: "Birds".to_string(),
                album_id: "alb_shared_id".to_string(),
                created_at_unix: 10,
            })
            .expect("sub_a album");
        ledger
            .append_entry(&LedgerEntry::AlbumMapping {
                account_sub: "sub_b".to_string(),
                album_name: "Birds".to_string(),
                album_id: "alb_b_id".to_string(),
                created_at_unix: 11,
            })
            .expect("sub_b album");

        // Same hash in same album_id across sub_a vs sub_b stays isolated
        ledger
            .append_entry(&sample_media(
                "sub_a",
                "alb_shared_id",
                "hash_1",
                RecordState::Pending,
                None,
                12,
            ))
            .expect("sub_a pending");
        ledger
            .append_entry(&sample_media(
                "sub_a",
                "alb_shared_id",
                "hash_1",
                RecordState::Done,
                Some("m_a"),
                13,
            ))
            .expect("sub_a done");
        ledger
            .append_entry(&sample_media(
                "sub_b",
                "alb_shared_id",
                "hash_1",
                RecordState::Failed,
                None,
                14,
            ))
            .expect("sub_b failed");

        assert_eq!(
            ledger.find_album_id("sub_a", "Birds"),
            Some("alb_shared_id")
        );
        assert_eq!(ledger.find_album_id("sub_b", "Birds"), Some("alb_b_id"));
        assert!(ledger.is_done_in_album("sub_a", "alb_shared_id", "hash_1"));
        assert!(!ledger.is_done_in_album("sub_b", "alb_shared_id", "hash_1"));
        assert_eq!(ledger.count_done_in_album("sub_a", "alb_shared_id"), 1);
        assert_eq!(ledger.count_done_in_album("sub_b", "alb_shared_id"), 0);

        // Compaction deduplicates 5 appended lines down to 4 live entries
        ledger.compact().expect("compact");
        let raw = fs::read_to_string(&path).expect("read compacted");
        assert_eq!(raw.lines().count(), 4);

        let (reloaded, report) = Ledger::load_from_path(&path).expect("reload compacted");
        assert_eq!(report.entries_loaded, 4);
        assert!(reloaded.is_done_in_album("sub_a", "alb_shared_id", "hash_1"));
        assert!(!reloaded.is_done_in_album("sub_b", "alb_shared_id", "hash_1"));

        let _ = fs::remove_file(&path);
    }
}
