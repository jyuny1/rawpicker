//! Pure Google Photos backup planning logic (scope filtering, SHA-256 dedup, and quota/limit estimation).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::gphotos::api::{MAX_ALBUM_ITEMS, MAX_BATCH_CREATE_ITEMS};
use crate::gphotos::ledger::Ledger;
use crate::gphotos::sha256_file;
use crate::triage::{FolderTriageState, TriageMark};

/// Scope selecting which photos in a folder are included in a backup plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupScope {
    AllInFolder,
    PickedOnly,
    ExcludeRejected,
}

/// Classification of a selected file relative to the target Google Photos album ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedFileStatus {
    AlreadyInAlbum,
    PendingRecovery,
    ToUpload,
}

/// A single file evaluated during backup planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub path: PathBuf,
    pub filename: String,
    pub source_sha256: String,
    pub size_bytes: u64,
    pub status: PlannedFileStatus,
}

/// Result of planning a folder backup against a target Google account and album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPlan {
    pub album_name: String,
    pub existing_album_id: Option<String>,
    pub entries: Vec<PlannedFile>,
    pub total_selected: usize,
    pub already_in_album: usize,
    pub pending_recovery: usize,
    pub to_upload: usize,
    pub estimated_api_requests: usize,
    pub album_limit_warning: bool,
    pub total_upload_bytes: u64,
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

/// Estimates Google Photos API request count for uploading `to_upload` files.
pub fn estimate_api_requests(to_upload: usize, is_new_album: bool) -> usize {
    let batch_calls = if to_upload == 0 {
        0
    } else {
        to_upload.div_ceil(MAX_BATCH_CREATE_ITEMS)
    };
    let create_album_call = usize::from(is_new_album);
    to_upload
        .saturating_add(batch_calls)
        .saturating_add(create_album_call)
}

/// Progress callback for [`build_backup_plan`]: `(files_hashed, total_files, current_path)`.
pub type PlanProgressCallback<'a> = &'a mut dyn FnMut(usize, usize, &Path);

/// Input parameters for building a Google Photos backup plan.
#[derive(Debug, Clone, Copy)]
pub struct BackupPlanRequest<'a> {
    pub account_sub: &'a str,
    pub album_name: &'a str,
    pub files: &'a [PathBuf],
    pub triage: &'a FolderTriageState,
    pub scope: BackupScope,
    pub ledger: &'a Ledger,
}

/// Builds a [`BackupPlan`] by filtering files, computing streaming SHA-256 digests, and
/// classifying each file against `req.ledger`.
pub fn build_backup_plan(
    req: &BackupPlanRequest<'_>,
    cancel: &AtomicBool,
    mut progress: Option<PlanProgressCallback<'_>>,
) -> Result<BackupPlan, String> {
    if req.album_name.trim().is_empty() {
        return Err("Target album name must not be empty".to_string());
    }

    let selected = filter_files_by_scope(req.files, req.triage, req.scope);
    let total_selected = selected.len();
    let existing_album_id = req
        .ledger
        .find_album_id(req.account_sub, req.album_name)
        .map(str::to_string);

    let mut entries = Vec::with_capacity(total_selected);
    let mut already_in_album: usize = 0;
    let mut pending_recovery: usize = 0;
    let mut to_upload: usize = 0;
    let mut total_upload_bytes: u64 = 0;

    for (idx, path) in selected.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Backup planning cancelled".to_string());
        }

        let (source_sha256, size_bytes) = sha256_file(&path)?;
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let status = match existing_album_id.as_deref() {
            Some(album_id) => {
                if req
                    .ledger
                    .is_done_in_album(req.account_sub, album_id, &source_sha256)
                {
                    already_in_album += 1;
                    PlannedFileStatus::AlreadyInAlbum
                } else if req
                    .ledger
                    .has_pending_in_album(req.account_sub, album_id, &source_sha256)
                {
                    pending_recovery += 1;
                    PlannedFileStatus::PendingRecovery
                } else {
                    to_upload += 1;
                    total_upload_bytes = total_upload_bytes.saturating_add(size_bytes);
                    PlannedFileStatus::ToUpload
                }
            }
            None => {
                to_upload += 1;
                total_upload_bytes = total_upload_bytes.saturating_add(size_bytes);
                PlannedFileStatus::ToUpload
            }
        };

        if let Some(cb) = progress.as_deref_mut() {
            cb(idx + 1, total_selected, &path);
        }

        entries.push(PlannedFile {
            path,
            filename,
            source_sha256,
            size_bytes,
            status,
        });
    }

    let existing_done_count = existing_album_id
        .as_deref()
        .map(|album_id| req.ledger.count_done_in_album(req.account_sub, album_id))
        .unwrap_or(0);
    let album_limit_warning = existing_done_count.saturating_add(to_upload) > MAX_ALBUM_ITEMS;
    let estimated_api_requests = estimate_api_requests(to_upload, existing_album_id.is_none());

    Ok(BackupPlan {
        album_name: req.album_name.to_string(),
        existing_album_id,
        entries,
        total_selected,
        already_in_album,
        pending_recovery,
        to_upload,
        estimated_api_requests,
        album_limit_warning,
        total_upload_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gphotos::ledger::{LedgerEntry, RecordState};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir_for_test(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_plan_test_{name}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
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
    fn test_estimate_api_requests() {
        assert_eq!(estimate_api_requests(0, false), 0);
        assert_eq!(estimate_api_requests(0, true), 1);
        assert_eq!(estimate_api_requests(1, false), 2);
        assert_eq!(estimate_api_requests(1, true), 3);
        assert_eq!(estimate_api_requests(50, false), 51);
        assert_eq!(estimate_api_requests(51, false), 53);
        assert_eq!(estimate_api_requests(51, true), 54);
    }

    #[test]
    fn test_build_backup_plan_dedup_and_progress() {
        let dir = temp_dir_for_test("dedup");
        let f_done = dir.join("done.NEF");
        let f_pending = dir.join("pending.NEF");
        let f_new = dir.join("new.NEF");
        fs::write(&f_done, b"done-bytes").expect("write done");
        fs::write(&f_pending, b"pending-bytes").expect("write pending");
        fs::write(&f_new, b"new-bytes-12345").expect("write new");

        let (sha_done, sz_done) = sha256_file(&f_done).expect("hash done");
        let (sha_pending, sz_pending) = sha256_file(&f_pending).expect("hash pending");

        let ledger_path = dir.join("ledger.jsonl");
        let (mut ledger, _) = Ledger::load_from_path(&ledger_path).expect("load ledger");
        ledger
            .append_entry(&LedgerEntry::AlbumMapping {
                account_sub: "sub_1".to_string(),
                album_name: "2024-05-18".to_string(),
                album_id: "alb_1".to_string(),
                created_at_unix: 100,
            })
            .expect("album");
        ledger
            .append_entry(&LedgerEntry::MediaRecord {
                account_sub: "sub_1".to_string(),
                album_id: "alb_1".to_string(),
                source_sha256: sha_done,
                filename: "done.NEF".to_string(),
                size_bytes: sz_done,
                capture_date: Some("2024-05-18".to_string()),
                media_item_id: Some("m_done".to_string()),
                state: RecordState::Done,
                updated_at_unix: 101,
            })
            .expect("done record");
        ledger
            .append_entry(&LedgerEntry::MediaRecord {
                account_sub: "sub_1".to_string(),
                album_id: "alb_1".to_string(),
                source_sha256: sha_pending,
                filename: "pending.NEF".to_string(),
                size_bytes: sz_pending,
                capture_date: Some("2024-05-18".to_string()),
                media_item_id: None,
                state: RecordState::Pending,
                updated_at_unix: 102,
            })
            .expect("pending record");

        let files = vec![f_done.clone(), f_pending.clone(), f_new.clone()];
        let triage = FolderTriageState::default();
        let cancel = AtomicBool::new(false);
        let mut progress_steps = Vec::new();
        let mut cb = |done: usize, total: usize, _p: &Path| {
            progress_steps.push((done, total));
        };

        let req = BackupPlanRequest {
            account_sub: "sub_1",
            album_name: "2024-05-18",
            files: &files,
            triage: &triage,
            scope: BackupScope::AllInFolder,
            ledger: &ledger,
        };
        let plan = build_backup_plan(&req, &cancel, Some(&mut cb)).expect("build plan");

        assert_eq!(progress_steps, vec![(1, 3), (2, 3), (3, 3)]);
        assert_eq!(plan.existing_album_id.as_deref(), Some("alb_1"));
        assert_eq!(plan.total_selected, 3);
        assert_eq!(plan.already_in_album, 1);
        assert_eq!(plan.pending_recovery, 1);
        assert_eq!(plan.to_upload, 1);
        assert_eq!(plan.total_upload_bytes, 15);
        assert_eq!(plan.estimated_api_requests, 2); // 1 upload + 1 batchCreate + 0 createAlbum
        assert!(!plan.album_limit_warning);
        assert_eq!(plan.entries[0].status, PlannedFileStatus::AlreadyInAlbum);
        assert_eq!(plan.entries[1].status, PlannedFileStatus::PendingRecovery);
        assert_eq!(plan.entries[2].status, PlannedFileStatus::ToUpload);

        // New album plan counts create_album request and marks all as ToUpload
        let new_album_req = BackupPlanRequest {
            album_name: "New Album",
            ..req
        };
        let new_album_plan =
            build_backup_plan(&new_album_req, &cancel, None).expect("build new album plan");
        assert_eq!(new_album_plan.existing_album_id, None);
        assert_eq!(new_album_plan.to_upload, 3);
        assert_eq!(new_album_plan.estimated_api_requests, 5); // 3 uploads + 1 batchCreate + 1 createAlbum

        // Cancellation test
        let cancelled = AtomicBool::new(true);
        assert!(build_backup_plan(&req, &cancelled, None).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_album_limit_warning_at_20000_threshold() {
        let dir = temp_dir_for_test("limit");
        let ledger_path = dir.join("ledger.jsonl");
        let (mut ledger, _) = Ledger::load_from_path(&ledger_path).expect("load ledger");

        ledger
            .append_entry(&LedgerEntry::AlbumMapping {
                account_sub: "sub_limit".to_string(),
                album_name: "BigAlbum".to_string(),
                album_id: "alb_big".to_string(),
                created_at_unix: 1,
            })
            .expect("album");

        // Write 20,000 Done entries directly to ledger file and reload for fast test setup
        {
            use std::io::Write;
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(&ledger_path)
                .expect("open ledger");
            for i in 0..MAX_ALBUM_ITEMS {
                let entry = LedgerEntry::MediaRecord {
                    account_sub: "sub_limit".to_string(),
                    album_id: "alb_big".to_string(),
                    source_sha256: format!("sha_{i:06}"),
                    filename: format!("IMG_{i:05}.NEF"),
                    size_bytes: 100,
                    capture_date: None,
                    media_item_id: Some(format!("mid_{i}")),
                    state: RecordState::Done,
                    updated_at_unix: 2,
                };
                let line = serde_json::to_string(&entry).expect("ser");
                writeln!(f, "{line}").expect("write");
            }
        }

        let (loaded, _) = Ledger::load_from_path(&ledger_path).expect("reload 20k");
        assert_eq!(
            loaded.count_done_in_album("sub_limit", "alb_big"),
            MAX_ALBUM_ITEMS
        );

        let f_extra = dir.join("extra.NEF");
        fs::write(&f_extra, b"extra-file").expect("write extra");

        let triage = FolderTriageState::default();
        let cancel = AtomicBool::new(false);

        // 0 new uploads + 20,000 existing == 20,000 -> no warning
        let req_ok = BackupPlanRequest {
            account_sub: "sub_limit",
            album_name: "BigAlbum",
            files: &[],
            triage: &triage,
            scope: BackupScope::AllInFolder,
            ledger: &loaded,
        };
        let plan_ok = build_backup_plan(&req_ok, &cancel, None).expect("plan ok");
        assert!(!plan_ok.album_limit_warning);

        // 1 new upload + 20,000 existing == 20,001 -> warning
        let extra_files = [f_extra];
        let req_warn = BackupPlanRequest {
            files: &extra_files,
            ..req_ok
        };
        let plan_warn = build_backup_plan(&req_warn, &cancel, None).expect("plan warn");
        assert!(plan_warn.album_limit_warning);

        let _ = fs::remove_dir_all(&dir);
    }
}
