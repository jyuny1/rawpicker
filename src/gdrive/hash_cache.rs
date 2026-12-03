//! Append-only JSONL SHA-256 cache stored at `gdrive_data_dir()/hash_cache.jsonl`.
//!
//! The cache key is `(canonical absolute path, size in bytes, modified time in Unix nanoseconds)`.
//! A changed size or modification time is a cache miss. The latest record for a key wins.
//! The cache only lives in the application data directory, never inside photo folders.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::gdrive::{gdrive_data_dir, sha256_file};
use crate::meta::exif::parse_nikon_metadata;

/// Maximum number of leading bytes read from a file to extract the capture date.
pub const METADATA_READ_LIMIT: u64 = 1024 * 1024;

const NANOS_PER_DAY: i64 = 86_400_000_000_000;

/// Where the capture date of a file came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    /// Camera EXIF date (camera local date, no timezone conversion).
    Exif,
    /// File modification time converted to a UTC calendar date.
    FileModified,
    /// No date available.
    Unknown,
}

/// Cache key identifying one version of a file on disk.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CacheKey {
    /// Canonical absolute path string.
    pub path: String,
    pub size_bytes: u64,
    pub modified_unix_nanos: i64,
}

/// Cached result for a [`CacheKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheValue {
    pub sha256: String,
    /// `YYYY-MM-DD`.
    pub capture_date: Option<String>,
    pub date_source: DateSource,
}

/// SHA-256 and date information of one file, with its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDigest {
    pub sha256: String,
    pub size_bytes: u64,
    pub capture_date: Option<String>,
    pub date_source: DateSource,
}

/// Summary produced when loading a [`HashCache`] from disk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LoadReport {
    pub entries_loaded: usize,
    pub warnings: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct CacheRecord {
    path: String,
    size_bytes: u64,
    modified_unix_nanos: i64,
    sha256: String,
    capture_date: Option<String>,
    date_source: DateSource,
}

impl CacheRecord {
    fn from_parts(key: &CacheKey, value: &CacheValue) -> Self {
        Self {
            path: key.path.clone(),
            size_bytes: key.size_bytes,
            modified_unix_nanos: key.modified_unix_nanos,
            sha256: value.sha256.clone(),
            capture_date: value.capture_date.clone(),
            date_source: value.date_source,
        }
    }

    fn into_parts(self) -> (CacheKey, CacheValue) {
        (
            CacheKey {
                path: self.path,
                size_bytes: self.size_bytes,
                modified_unix_nanos: self.modified_unix_nanos,
            },
            CacheValue {
                sha256: self.sha256,
                capture_date: self.capture_date,
                date_source: self.date_source,
            },
        )
    }
}

/// Persistent SHA-256 and capture-date cache.
#[derive(Debug, Clone)]
pub struct HashCache {
    path: PathBuf,
    entries: BTreeMap<CacheKey, CacheValue>,
    /// `true` when the file on disk has a damaged tail and must be rewritten before appending.
    needs_rewrite: bool,
}

impl HashCache {
    /// Returns the default cache path (`gdrive_data_dir()/hash_cache.jsonl`).
    pub fn default_path() -> Result<PathBuf, String> {
        Ok(gdrive_data_dir()?.join("hash_cache.jsonl"))
    }

    /// Loads the cache from the default path.
    pub fn load() -> Result<(Self, LoadReport), String> {
        let path = Self::default_path()?;
        Self::load_from_path(&path)
    }

    /// Loads a cache from `path`. A missing file gives an empty cache.
    ///
    /// Unparseable lines are skipped and reported as warnings. The cache is
    /// regenerable, so a damaged line never blocks loading.
    pub fn load_from_path(path: &Path) -> Result<(Self, LoadReport), String> {
        let mut cache = Self {
            path: path.to_path_buf(),
            entries: BTreeMap::new(),
            needs_rewrite: false,
        };
        let mut report = LoadReport::default();

        let bytes = match fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok((cache, report)),
            Err(e) => {
                return Err(format!("Failed to read hash cache {}: {e}", path.display()));
            }
        };

        let lines: Vec<(usize, &[u8])> = bytes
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

        let last_pos = lines.len().saturating_sub(1);
        for (pos, &(line_idx, line_bytes)) in lines.iter().enumerate() {
            let parsed = std::str::from_utf8(line_bytes)
                .map_err(|e| format!("invalid UTF-8: {e}"))
                .and_then(|s| {
                    serde_json::from_str::<CacheRecord>(s).map_err(|e| format!("invalid JSON: {e}"))
                });
            match parsed {
                Ok(record) => {
                    let (key, value) = record.into_parts();
                    cache.entries.insert(key, value);
                    report.entries_loaded += 1;
                }
                Err(err) => {
                    if pos == last_pos {
                        cache.needs_rewrite = true;
                        report.warnings.push(format!(
                            "Ignored truncated or corrupt final hash cache line {}: {err}",
                            line_idx + 1
                        ));
                    } else {
                        cache.needs_rewrite = true;
                        report.warnings.push(format!(
                            "Skipped corrupt hash cache line {}: {err}",
                            line_idx + 1
                        ));
                    }
                }
            }
        }

        // A valid last record without a final newline would be glued to the next append.
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            cache.needs_rewrite = true;
        }

        Ok((cache, report))
    }

    /// Returns the filesystem path backing this cache.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the number of distinct keys.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the cache has no keys.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up an exact `(path, size, mtime)` key.
    pub fn get(&self, key: &CacheKey) -> Option<&CacheValue> {
        self.entries.get(key)
    }

    /// Appends a record, flushes it, and updates the in-memory state.
    pub fn append(&mut self, key: CacheKey, value: CacheValue) -> Result<(), String> {
        if self.needs_rewrite {
            self.compact()?;
        }
        self.ensure_parent_dir()?;

        let mut line = serde_json::to_string(&CacheRecord::from_parts(&key, &value))
            .map_err(|e| format!("Failed to serialize hash cache record: {e}"))?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("Failed to open hash cache {}: {e}", self.path.display()))?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.flush())
            .map_err(|e| {
                format!(
                    "Failed to write hash cache record to {}: {e}",
                    self.path.display()
                )
            })?;

        self.entries.insert(key, value);
        Ok(())
    }

    /// Rewrites the deduplicated state atomically (`.tmp` file, then rename).
    pub fn compact(&mut self) -> Result<(), String> {
        self.ensure_parent_dir()?;

        let mut contents = String::new();
        for (key, value) in &self.entries {
            let line = serde_json::to_string(&CacheRecord::from_parts(key, value))
                .map_err(|e| format!("Failed to serialize hash cache record: {e}"))?;
            contents.push_str(&line);
            contents.push('\n');
        }

        let tmp_path = self.path.with_extension("jsonl.tmp");
        let write_result = File::create(&tmp_path).and_then(|mut file| {
            file.write_all(contents.as_bytes())?;
            file.flush()?;
            file.sync_all()
        });
        if let Err(e) = write_result {
            remove_tmp_best_effort(&tmp_path);
            return Err(format!(
                "Failed to write temporary hash cache {}: {e}",
                tmp_path.display()
            ));
        }
        if let Err(e) = fs::rename(&tmp_path, &self.path) {
            remove_tmp_best_effort(&tmp_path);
            return Err(format!(
                "Failed to replace hash cache {}: {e}",
                self.path.display()
            ));
        }
        self.needs_rewrite = false;
        Ok(())
    }

    /// Returns the digest of `path` from the cache, or computes and stores it.
    ///
    /// The second tuple field is `true` on a cache hit.
    pub fn get_or_compute(&mut self, path: &Path) -> Result<(FileDigest, bool), String> {
        let (key, modified_nanos) = fingerprint(path)?;
        if let Some(value) = self.entries.get(&key) {
            return Ok((
                FileDigest {
                    sha256: value.sha256.clone(),
                    size_bytes: key.size_bytes,
                    capture_date: value.capture_date.clone(),
                    date_source: value.date_source,
                },
                true,
            ));
        }

        let digest = compute_digest(path, key.size_bytes, modified_nanos)?;
        self.append(
            key,
            CacheValue {
                sha256: digest.sha256.clone(),
                capture_date: digest.capture_date.clone(),
                date_source: digest.date_source,
            },
        )?;
        Ok((digest, false))
    }

    /// Computes the digest of `path` without reading or writing any cache.
    pub fn compute_uncached(path: &Path) -> Result<FileDigest, String> {
        let (key, modified_nanos) = fingerprint(path)?;
        compute_digest(path, key.size_bytes, modified_nanos)
    }

    fn ensure_parent_dir(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create hash cache directory {}: {e}",
                    parent.display()
                )
            })?;
        }
        Ok(())
    }
}

fn compute_digest(
    path: &Path,
    expected_size: u64,
    modified_nanos: Option<i64>,
) -> Result<FileDigest, String> {
    let (sha256, hashed_len) = sha256_file(path)?;
    if hashed_len != expected_size {
        return Err(format!(
            "{} changed while it was being hashed",
            path.display()
        ));
    }
    let (capture_date, date_source) = capture_date_for_file(path, modified_nanos);
    Ok(FileDigest {
        sha256,
        size_bytes: expected_size,
        capture_date,
        date_source,
    })
}

fn trim_ascii_ws(bytes: &[u8]) -> &[u8] {
    let is_ws = |b: &u8| matches!(*b, b' ' | b'\t' | b'\r');
    let start = bytes.iter().position(|b| !is_ws(b)).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !is_ws(b))
        .map_or(start, |idx| idx + 1);
    bytes.get(start..end).unwrap_or(&[])
}

fn remove_tmp_best_effort(tmp_path: &Path) {
    let _ = fs::remove_file(tmp_path); // Cleanup failure is not actionable; the original error is reported.
}

/// Builds the cache key for `path` and returns the modification time when available.
fn fingerprint(path: &Path) -> Result<(CacheKey, Option<i64>), String> {
    let canonical =
        fs::canonicalize(path).map_err(|e| format!("Failed to resolve {}: {e}", path.display()))?;
    let meta = fs::metadata(&canonical)
        .map_err(|e| format!("Failed to read metadata of {}: {e}", canonical.display()))?;
    let modified = meta.modified().ok().map(system_time_to_unix_nanos);
    Ok((
        CacheKey {
            path: canonical.to_string_lossy().into_owned(),
            size_bytes: meta.len(),
            modified_unix_nanos: modified.unwrap_or(0),
        },
        modified,
    ))
}

/// Converts a [`SystemTime`] to signed Unix nanoseconds (saturating).
pub fn system_time_to_unix_nanos(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos())
            .map(|n| -n)
            .unwrap_or(i64::MIN),
    }
}

/// Converts Unix nanoseconds to a UTC calendar date `YYYY-MM-DD`.
///
/// The date is always UTC. No local timezone conversion is applied.
pub fn utc_date_from_unix_nanos(nanos: i64) -> String {
    let days = nanos.div_euclid(NANOS_PER_DAY);
    // Civil-from-days algorithm (proleptic Gregorian calendar).
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Reads the EXIF capture date from the first [`METADATA_READ_LIMIT`] bytes of `path`.
fn read_exif_capture_date(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(METADATA_READ_LIMIT).read_to_end(&mut buf).ok()?;
    parse_nikon_metadata(&buf).ok()?.capture_date
}

/// Determines the capture date and its source for `path`.
///
/// Order: EXIF date, then file modification time as a UTC date, then unknown.
pub fn capture_date_for_file(
    path: &Path,
    modified_unix_nanos: Option<i64>,
) -> (Option<String>, DateSource) {
    if let Some(date) = read_exif_capture_date(path) {
        return (Some(date), DateSource::Exif);
    }
    match modified_unix_nanos {
        Some(nanos) => (
            Some(utc_date_from_unix_nanos(nanos)),
            DateSource::FileModified,
        ),
        None => (None, DateSource::Unknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn temp_dir_for_test(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_hash_cache_{name}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn key(path: &str, size: u64, mtime: i64) -> CacheKey {
        CacheKey {
            path: path.to_string(),
            size_bytes: size,
            modified_unix_nanos: mtime,
        }
    }

    fn value(sha: &str, date: Option<&str>, source: DateSource) -> CacheValue {
        CacheValue {
            sha256: sha.to_string(),
            capture_date: date.map(str::to_string),
            date_source: source,
        }
    }

    #[test]
    fn test_round_trip() {
        let dir = temp_dir_for_test("round_trip");
        let path = dir.join("hash_cache.jsonl");
        let (mut cache, report) = HashCache::load_from_path(&path).unwrap();
        assert!(cache.is_empty());
        assert_eq!(report, LoadReport::default());

        cache
            .append(
                key("/a.NEF", 10, 5),
                value("aa", Some("2026-07-31"), DateSource::Exif),
            )
            .unwrap();
        cache
            .append(key("/b.NEF", 20, 6), value("bb", None, DateSource::Unknown))
            .unwrap();

        let (loaded, report) = HashCache::load_from_path(&path).unwrap();
        assert_eq!(report.entries_loaded, 2);
        assert!(report.warnings.is_empty());
        assert_eq!(loaded.len(), 2);
        assert_eq!(
            loaded.get(&key("/a.NEF", 10, 5)),
            Some(&value("aa", Some("2026-07-31"), DateSource::Exif))
        );
        assert_eq!(
            loaded.get(&key("/b.NEF", 20, 6)),
            Some(&value("bb", None, DateSource::Unknown))
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_latest_record_wins() {
        let dir = temp_dir_for_test("latest_wins");
        let path = dir.join("hash_cache.jsonl");
        let (mut cache, _) = HashCache::load_from_path(&path).unwrap();
        let k = key("/a.NEF", 10, 5);
        cache
            .append(k.clone(), value("old", None, DateSource::Unknown))
            .unwrap();
        cache
            .append(
                k.clone(),
                value("new", Some("2026-01-02"), DateSource::FileModified),
            )
            .unwrap();
        assert_eq!(cache.get(&k).map(|v| v.sha256.as_str()), Some("new"));

        let (loaded, report) = HashCache::load_from_path(&path).unwrap();
        assert_eq!(report.entries_loaded, 2);
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded.get(&k),
            Some(&value("new", Some("2026-01-02"), DateSource::FileModified))
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_truncated_tail_is_ignored_and_repaired() {
        let dir = temp_dir_for_test("truncated");
        let path = dir.join("hash_cache.jsonl");
        let (mut cache, _) = HashCache::load_from_path(&path).unwrap();
        cache
            .append(key("/a.NEF", 1, 1), value("aa", None, DateSource::Unknown))
            .unwrap();
        cache
            .append(key("/b.NEF", 2, 2), value("bb", None, DateSource::Unknown))
            .unwrap();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"{\"path\":\"/c.NEF\",\"size_by").unwrap();
        drop(f);

        let (mut loaded, report) = HashCache::load_from_path(&path).unwrap();
        assert_eq!(report.entries_loaded, 2);
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(loaded.len(), 2);

        loaded
            .append(key("/d.NEF", 4, 4), value("dd", None, DateSource::Unknown))
            .unwrap();
        let (reloaded, report) = HashCache::load_from_path(&path).unwrap();
        assert!(report.warnings.is_empty());
        assert_eq!(reloaded.len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_compaction_removes_superseded_records() {
        let dir = temp_dir_for_test("compact");
        let path = dir.join("hash_cache.jsonl");
        let (mut cache, _) = HashCache::load_from_path(&path).unwrap();
        let k = key("/a.NEF", 1, 1);
        for sha in ["one", "two", "three"] {
            cache
                .append(k.clone(), value(sha, None, DateSource::Unknown))
                .unwrap();
        }
        cache
            .append(key("/b.NEF", 2, 2), value("bb", None, DateSource::Unknown))
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 4);

        cache.compact().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);
        assert!(!path.with_extension("jsonl.tmp").exists());

        let (loaded, report) = HashCache::load_from_path(&path).unwrap();
        assert_eq!(report.entries_loaded, 2);
        assert_eq!(loaded.get(&k).map(|v| v.sha256.as_str()), Some("three"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_cache_miss_when_size_or_mtime_changes() {
        let dir = temp_dir_for_test("miss_key");
        let path = dir.join("hash_cache.jsonl");
        let (mut cache, _) = HashCache::load_from_path(&path).unwrap();
        cache
            .append(key("/a.NEF", 10, 5), value("aa", None, DateSource::Unknown))
            .unwrap();
        assert!(cache.get(&key("/a.NEF", 10, 5)).is_some());
        assert!(cache.get(&key("/a.NEF", 11, 5)).is_none());
        assert!(cache.get(&key("/a.NEF", 10, 6)).is_none());
        assert!(cache.get(&key("/other.NEF", 10, 5)).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_get_or_compute_hit_then_miss_after_size_change() {
        let dir = temp_dir_for_test("compute");
        let cache_path = dir.join("hash_cache.jsonl");
        let file_path = dir.join("photo.bin");
        fs::write(&file_path, b"abc").unwrap();

        let (mut cache, _) = HashCache::load_from_path(&cache_path).unwrap();
        let (digest, hit) = cache.get_or_compute(&file_path).unwrap();
        assert!(!hit);
        assert_eq!(
            digest.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(digest.size_bytes, 3);
        assert_eq!(digest.date_source, DateSource::FileModified);
        assert!(digest
            .capture_date
            .as_deref()
            .is_some_and(|d| d.len() == 10));

        let (again, hit) = cache.get_or_compute(&file_path).unwrap();
        assert!(hit);
        assert_eq!(again, digest);

        fs::write(&file_path, b"abcd").unwrap();
        let (changed, hit) = cache.get_or_compute(&file_path).unwrap();
        assert!(!hit);
        assert_eq!(changed.size_bytes, 4);
        assert_ne!(changed.sha256, digest.sha256);

        let (reloaded, _) = HashCache::load_from_path(&cache_path).unwrap();
        assert_eq!(reloaded.len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_utc_date_from_unix_nanos() {
        assert_eq!(utc_date_from_unix_nanos(0), "1970-01-01");
        assert_eq!(utc_date_from_unix_nanos(-1), "1969-12-31");
        assert_eq!(
            utc_date_from_unix_nanos(951_782_400 * 1_000_000_000),
            "2000-02-29"
        );
        assert_eq!(
            utc_date_from_unix_nanos(1_700_000_000 * 1_000_000_000),
            "2023-11-14"
        );
        assert_eq!(
            utc_date_from_unix_nanos(1_785_455_999 * 1_000_000_000),
            "2026-07-30"
        );
    }

    #[test]
    fn test_capture_date_unknown_without_mtime() {
        let dir = temp_dir_for_test("unknown_date");
        let file_path = dir.join("plain.bin");
        fs::write(&file_path, b"not a nef").unwrap();
        assert_eq!(
            capture_date_for_file(&file_path, None),
            (None, DateSource::Unknown)
        );
        let (date, source) = capture_date_for_file(&file_path, Some(0));
        assert_eq!(date.as_deref(), Some("1970-01-01"));
        assert_eq!(source, DateSource::FileModified);
        fs::remove_dir_all(&dir).unwrap();
    }
}
