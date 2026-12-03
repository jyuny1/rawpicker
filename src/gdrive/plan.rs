//! Google Drive backup planning (scope filtering, SHA-256 dedup against Drive, and layout).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::gdrive::api::SHA256_QUERY_CHUNK;
use crate::gdrive::hash_cache::{DateSource, HashCache};
use crate::gdrive::{GDriveClient, RemoteFile, StorageQuota};
use crate::triage::{FolderTriageState, TriageMark};

/// Name of the remote folder for files without a usable capture date.
pub const UNKNOWN_DATE_FOLDER: &str = "unknown-date";

/// Scope selecting which photos in a folder are included in a backup plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupScope {
    AllInFolder,
    PickedOnly,
    ExcludeRejected,
}

/// Classification of a selected file relative to the files already on Google Drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedFileStatus {
    /// A non-trashed Drive file with the same `rp_sha256` exists.
    AlreadyBackedUp {
        remote_file_id: String,
        remote_name: String,
    },
    ToUpload,
}

/// A single file evaluated during backup planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub path: PathBuf,
    pub filename: String,
    pub size_bytes: u64,
    pub source_sha256: String,
    /// `YYYY-MM-DD`, when known.
    pub capture_date: Option<String>,
    pub date_source: DateSource,
    /// Folder path below the root folder, for example `["2026", "2026-07-31"]`.
    pub remote_folder: Vec<String>,
    pub status: PlannedFileStatus,
}

/// Result of planning a folder backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPlan {
    pub root_name: String,
    pub entries: Vec<PlannedFile>,
    pub total_selected: usize,
    pub already_backed_up: usize,
    pub to_upload: usize,
    pub total_upload_bytes: u64,
    /// Number of distinct `remote_folder` values among `ToUpload` entries.
    pub date_folder_count: usize,
    /// Number of entries whose date does not come from EXIF.
    pub fallback_date_count: usize,
    /// Free Drive bytes, or `None` when unlimited or unknown.
    pub storage_free_bytes: Option<u64>,
    /// `true` when the upload size exceeds the free Drive space.
    pub storage_warning: bool,
}

/// Filters `files` according to `triage` marks and `scope`.
pub fn filter_files_by_scope(
    files: &[PathBuf],
    triage: &FolderTriageState,
    scope: BackupScope,
) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|path| {
            let mark = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|name| triage.marks.get(name))
                .copied()
                .unwrap_or(TriageMark::Unmarked);
            match scope {
                BackupScope::AllInFolder => true,
                BackupScope::PickedOnly => mark == TriageMark::Picked,
                BackupScope::ExcludeRejected => mark != TriageMark::Rejected,
            }
        })
        .cloned()
        .collect()
}

/// Returns `true` when `date` has the exact form `YYYY-MM-DD` (ASCII digits).
fn is_iso_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// Returns the remote folder path below the root for `capture_date`.
///
/// `Some("2026-07-31")` gives `["2026", "2026-07-31"]`. A missing or malformed date
/// gives `["unknown-date"]`.
pub fn remote_folder_for(capture_date: Option<&str>) -> Vec<String> {
    match capture_date {
        Some(date) if is_iso_date(date) => match date.get(..4) {
            Some(year) => vec![year.to_string(), date.to_string()],
            None => vec![UNKNOWN_DATE_FOLDER.to_string()],
        },
        _ => vec![UNKNOWN_DATE_FOLDER.to_string()],
    }
}

/// Classifies one file by looking up its SHA-256 in the Drive search result.
pub fn classify_file(
    source_sha256: &str,
    remote_by_sha256: &HashMap<String, RemoteFile>,
) -> PlannedFileStatus {
    match remote_by_sha256.get(source_sha256) {
        Some(remote) => PlannedFileStatus::AlreadyBackedUp {
            remote_file_id: remote.id.clone(),
            remote_name: remote.name.clone(),
        },
        None => PlannedFileStatus::ToUpload,
    }
}

/// Returns `true` when `upload_bytes` does not fit into the free Drive space.
///
/// Unlimited or unknown free space never warns.
pub fn storage_warning_for(upload_bytes: u64, free_bytes: Option<u64>) -> bool {
    free_bytes.is_some_and(|free| upload_bytes > free)
}

/// Builds a [`BackupPlan`] from classified entries. Pure: no I/O.
pub fn summarize_plan(
    root_name: &str,
    entries: Vec<PlannedFile>,
    storage_free_bytes: Option<u64>,
) -> BackupPlan {
    let total_selected = entries.len();
    let mut already_backed_up: usize = 0;
    let mut to_upload: usize = 0;
    let mut total_upload_bytes: u64 = 0;
    let mut date_folders: BTreeSet<&[String]> = BTreeSet::new();
    let mut fallback_date_count: usize = 0;

    for entry in &entries {
        if entry.date_source != DateSource::Exif {
            fallback_date_count += 1;
        }
        match entry.status {
            PlannedFileStatus::AlreadyBackedUp { .. } => already_backed_up += 1,
            PlannedFileStatus::ToUpload => {
                to_upload += 1;
                total_upload_bytes = total_upload_bytes.saturating_add(entry.size_bytes);
                date_folders.insert(entry.remote_folder.as_slice());
            }
        }
    }
    let date_folder_count = date_folders.len();

    BackupPlan {
        root_name: root_name.to_string(),
        entries,
        total_selected,
        already_backed_up,
        to_upload,
        total_upload_bytes,
        date_folder_count,
        fallback_date_count,
        storage_free_bytes,
        storage_warning: storage_warning_for(total_upload_bytes, storage_free_bytes),
    }
}

/// Progress callback for [`build_backup_plan`]: `(files_hashed, total_files, current_path)`.
pub type PlanProgressCallback<'a> = &'a mut dyn FnMut(usize, usize, &Path);

/// Input parameters for building a Google Drive backup plan.
#[derive(Debug, Clone, Copy)]
pub struct BackupPlanRequest<'a> {
    pub root_name: &'a str,
    pub files: &'a [PathBuf],
    pub triage: &'a FolderTriageState,
    pub scope: BackupScope,
}

/// Builds a [`BackupPlan`].
///
/// 1. Filters files by scope.
/// 2. Hashes each file (or reuses the hash cache) and determines its capture date.
/// 3. Looks up the hashes on Drive (25 per query).
/// 4. Classifies files and reads the Drive storage quota.
pub fn build_backup_plan(
    req: &BackupPlanRequest<'_>,
    client: &GDriveClient,
    access_token: &str,
    cancel: &AtomicBool,
    mut progress: Option<PlanProgressCallback<'_>>,
) -> Result<BackupPlan, String> {
    let root_name = req.root_name.trim();
    if root_name.is_empty() {
        return Err("Backup folder name must not be empty".to_string());
    }

    let selected = filter_files_by_scope(req.files, req.triage, req.scope);
    let total_selected = selected.len();

    // The cache is an optimisation. An unreadable cache must not block planning.
    let mut cache = HashCache::load().map(|(cache, _report)| cache).ok();

    struct Hashed {
        path: PathBuf,
        filename: String,
        size_bytes: u64,
        sha256: String,
        capture_date: Option<String>,
        date_source: DateSource,
    }

    let mut hashed: Vec<Hashed> = Vec::with_capacity(total_selected);
    for (idx, path) in selected.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Backup planning cancelled".to_string());
        }
        let digest = match cache.as_mut() {
            Some(cache) => cache.get_or_compute(&path)?.0,
            None => HashCache::compute_uncached(&path)?,
        };
        if let Some(cb) = progress.as_deref_mut() {
            cb(idx + 1, total_selected, &path);
        }
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        hashed.push(Hashed {
            path,
            filename,
            size_bytes: digest.size_bytes,
            sha256: digest.sha256,
            capture_date: digest.capture_date,
            date_source: digest.date_source,
        });
    }

    let unique_hashes: Vec<String> = hashed
        .iter()
        .map(|h| h.sha256.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut remote_by_sha256: HashMap<String, RemoteFile> = HashMap::new();
    for chunk in unique_hashes.chunks(SHA256_QUERY_CHUNK) {
        if cancel.load(Ordering::Relaxed) {
            return Err("Backup planning cancelled".to_string());
        }
        let found = client
            .find_files_by_sha256(access_token, chunk, cancel)
            .map_err(|e| format!("Failed to check Google Drive for existing files: {e}"))?;
        remote_by_sha256.extend(found);
    }

    let entries: Vec<PlannedFile> = hashed
        .into_iter()
        .map(|h| {
            let status = classify_file(&h.sha256, &remote_by_sha256);
            let remote_folder = remote_folder_for(h.capture_date.as_deref());
            PlannedFile {
                path: h.path,
                filename: h.filename,
                size_bytes: h.size_bytes,
                source_sha256: h.sha256,
                capture_date: h.capture_date,
                date_source: h.date_source,
                remote_folder,
                status,
            }
        })
        .collect();

    if cancel.load(Ordering::Relaxed) {
        return Err("Backup planning cancelled".to_string());
    }
    let quota: StorageQuota = client
        .about_storage_quota(access_token, cancel)
        .map_err(|e| format!("Failed to read Google Drive storage quota: {e}"))?;

    Ok(summarize_plan(root_name, entries, quota.free_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn remote(id: &str, name: &str) -> RemoteFile {
        RemoteFile {
            id: id.to_string(),
            name: name.to_string(),
            size: Some(1),
            sha256: None,
            md5: None,
            app_properties: BTreeMap::new(),
            parents: Vec::new(),
        }
    }

    fn entry(
        name: &str,
        size: u64,
        date: Option<&str>,
        source: DateSource,
        status: PlannedFileStatus,
    ) -> PlannedFile {
        PlannedFile {
            path: PathBuf::from(format!("/photos/{name}")),
            filename: name.to_string(),
            size_bytes: size,
            source_sha256: format!("sha-{name}"),
            capture_date: date.map(str::to_string),
            date_source: source,
            remote_folder: remote_folder_for(date),
            status,
        }
    }

    #[test]
    fn test_filter_files_by_scope() {
        let files = vec![
            PathBuf::from("/photos/a.NEF"),
            PathBuf::from("/photos/b.NEF"),
            PathBuf::from("/photos/c.NEF"),
        ];
        let mut triage = FolderTriageState::default();
        triage.marks.insert("a.NEF".to_string(), TriageMark::Picked);
        triage
            .marks
            .insert("b.NEF".to_string(), TriageMark::Rejected);

        let all = filter_files_by_scope(&files, &triage, BackupScope::AllInFolder);
        assert_eq!(all.len(), 3);

        let picked = filter_files_by_scope(&files, &triage, BackupScope::PickedOnly);
        assert_eq!(picked, vec![PathBuf::from("/photos/a.NEF")]);

        let excl = filter_files_by_scope(&files, &triage, BackupScope::ExcludeRejected);
        assert_eq!(
            excl,
            vec![
                PathBuf::from("/photos/a.NEF"),
                PathBuf::from("/photos/c.NEF"),
            ]
        );
    }

    #[test]
    fn test_remote_folder_for() {
        assert_eq!(
            remote_folder_for(Some("2026-07-31")),
            vec!["2026".to_string(), "2026-07-31".to_string()]
        );
        let unknown = vec![UNKNOWN_DATE_FOLDER.to_string()];
        assert_eq!(remote_folder_for(None), unknown);
        assert_eq!(remote_folder_for(Some("")), unknown);
        assert_eq!(remote_folder_for(Some("2026-7-31")), unknown);
        assert_eq!(remote_folder_for(Some("2026/07/31")), unknown);
        assert_eq!(remote_folder_for(Some("../../etc")), unknown);
    }

    #[test]
    fn test_classify_file() {
        let mut remote_map = HashMap::new();
        remote_map.insert("aaa".to_string(), remote("id-1", "DSC_0001.NEF"));
        assert_eq!(
            classify_file("aaa", &remote_map),
            PlannedFileStatus::AlreadyBackedUp {
                remote_file_id: "id-1".to_string(),
                remote_name: "DSC_0001.NEF".to_string(),
            }
        );
        assert_eq!(
            classify_file("bbb", &remote_map),
            PlannedFileStatus::ToUpload
        );
        assert_eq!(
            classify_file("aaa", &HashMap::new()),
            PlannedFileStatus::ToUpload
        );
    }

    #[test]
    fn test_storage_warning_for() {
        assert!(!storage_warning_for(100, None));
        assert!(!storage_warning_for(100, Some(100)));
        assert!(storage_warning_for(101, Some(100)));
        assert!(!storage_warning_for(0, Some(0)));
    }

    #[test]
    fn test_summarize_plan_counts() {
        let done = PlannedFileStatus::AlreadyBackedUp {
            remote_file_id: "id".to_string(),
            remote_name: "x.NEF".to_string(),
        };
        let entries = vec![
            entry(
                "a.NEF",
                100,
                Some("2026-07-31"),
                DateSource::Exif,
                PlannedFileStatus::ToUpload,
            ),
            entry(
                "b.NEF",
                200,
                Some("2026-07-31"),
                DateSource::Exif,
                PlannedFileStatus::ToUpload,
            ),
            entry(
                "c.NEF",
                300,
                Some("2026-08-01"),
                DateSource::FileModified,
                PlannedFileStatus::ToUpload,
            ),
            entry(
                "d.NEF",
                400,
                None,
                DateSource::Unknown,
                PlannedFileStatus::ToUpload,
            ),
            // Already backed up: counted in totals, not in upload bytes or date folders.
            entry(
                "e.NEF",
                500,
                Some("2025-01-01"),
                DateSource::FileModified,
                done,
            ),
        ];
        let plan = summarize_plan("rawpicker-backup", entries, Some(900));

        assert_eq!(plan.root_name, "rawpicker-backup");
        assert_eq!(plan.total_selected, 5);
        assert_eq!(plan.already_backed_up, 1);
        assert_eq!(plan.to_upload, 4);
        assert_eq!(plan.total_upload_bytes, 1000);
        assert_eq!(plan.date_folder_count, 3);
        assert_eq!(plan.fallback_date_count, 3);
        assert_eq!(plan.storage_free_bytes, Some(900));
        assert!(plan.storage_warning);
    }

    #[test]
    fn test_summarize_plan_empty_and_unlimited() {
        let plan = summarize_plan("root", Vec::new(), None);
        assert_eq!(plan.total_selected, 0);
        assert_eq!(plan.to_upload, 0);
        assert_eq!(plan.total_upload_bytes, 0);
        assert_eq!(plan.date_folder_count, 0);
        assert_eq!(plan.fallback_date_count, 0);
        assert!(!plan.storage_warning);

        let entries = vec![entry(
            "a.NEF",
            u64::MAX,
            Some("2026-07-31"),
            DateSource::Exif,
            PlannedFileStatus::ToUpload,
        )];
        let plan = summarize_plan("root", entries, None);
        assert!(!plan.storage_warning);
        assert_eq!(plan.fallback_date_count, 0);
    }
}
