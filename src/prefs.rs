//! Lightweight user preferences persisted outside photo folders.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const fn default_true() -> bool {
    true
}

/// Transfer behavior for the Grid View Picked-file organizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MoveMode {
    #[default]
    Move,
    Copy,
}

/// Destination filename conflict behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CollisionPolicy {
    #[default]
    Skip,
    AutoRename,
}

/// Persisted UI preferences stored at `data_base_dir()/rawpicker/prefs.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPrefs {
    #[serde(default)]
    pub move_mode: MoveMode,
    #[serde(default)]
    pub collision_policy: CollisionPolicy,
    #[serde(default = "default_true")]
    pub include_sidecars: bool,
    #[serde(default)]
    pub include_paired_jpg: bool,
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            move_mode: MoveMode::Move,
            collision_policy: CollisionPolicy::Skip,
            include_sidecars: true,
            include_paired_jpg: false,
        }
    }
}

/// Returns the external JSON path used to persist user preferences.
pub fn prefs_store_path() -> Option<PathBuf> {
    let base = crate::triage::data_base_dir()?;
    Some(base.join("rawpicker").join("prefs.json"))
}

/// Loads user preferences from `path`, silently falling back to defaults if missing or corrupt.
pub fn load_prefs_from_path(path: &Path) -> UserPrefs {
    let Ok(text) = fs::read_to_string(path) else {
        return UserPrefs::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Loads user preferences from the default preferences location.
pub fn load_prefs() -> UserPrefs {
    let Some(path) = prefs_store_path() else {
        return UserPrefs::default();
    };
    load_prefs_from_path(&path)
}

/// Saves `prefs` to `path` using a `.tmp` + atomic rename with direct-write fallback.
pub fn save_prefs_to_path(path: &Path, prefs: &UserPrefs) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create prefs directory {}: {e}", parent.display()))?;
    }

    let json = serde_json::to_string_pretty(prefs)
        .map_err(|e| format!("Failed to serialize preferences: {e}"))?;
    let tmp_path = path.with_extension("json.tmp");

    if fs::write(&tmp_path, json.as_bytes()).is_ok() {
        if fs::rename(&tmp_path, path).is_ok() {
            return Ok(());
        }
        let _ = fs::remove_file(&tmp_path); // Clean up temp file before direct-write fallback.
    }

    fs::write(path, json.as_bytes())
        .map_err(|e| format!("Failed to write prefs file {}: {e}", path.display()))
}

/// Saves `prefs` to the default preferences location.
pub fn save_prefs(prefs: &UserPrefs) -> Result<(), String> {
    let path = prefs_store_path()
        .ok_or_else(|| "Unable to determine preferences storage directory".to_string())?;
    save_prefs_to_path(&path, prefs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_prefs_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_spec() {
        let prefs = UserPrefs::default();
        assert_eq!(prefs.move_mode, MoveMode::Move);
        assert_eq!(prefs.collision_policy, CollisionPolicy::Skip);
        assert!(prefs.include_sidecars);
        assert!(!prefs.include_paired_jpg);
    }

    #[test]
    fn roundtrip_save_and_load() {
        let dir = unique_tmp_dir("roundtrip");
        let path = dir.join("nested").join("prefs.json");
        let expected = UserPrefs {
            move_mode: MoveMode::Copy,
            collision_policy: CollisionPolicy::AutoRename,
            include_sidecars: false,
            include_paired_jpg: true,
        };
        save_prefs_to_path(&path, &expected).unwrap();
        let loaded = load_prefs_from_path(&path);
        assert_eq!(loaded, expected);
        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn missing_and_corrupt_json_fallback_to_defaults() {
        let dir = unique_tmp_dir("fallback");
        let missing = dir.join("does_not_exist.json");
        assert_eq!(load_prefs_from_path(&missing), UserPrefs::default());

        let corrupt = dir.join("corrupt.json");
        fs::write(&corrupt, "{ not valid json !!!").unwrap();
        assert_eq!(load_prefs_from_path(&corrupt), UserPrefs::default());

        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn partial_json_preserves_include_sidecars_true_default() {
        let dir = unique_tmp_dir("partial");
        let partial = dir.join("partial.json");
        fs::write(&partial, r#"{"move_mode":"Copy"}"#).unwrap();
        let loaded = load_prefs_from_path(&partial);
        assert_eq!(loaded.move_mode, MoveMode::Copy);
        assert_eq!(loaded.collision_policy, CollisionPolicy::Skip);
        assert!(loaded.include_sidecars);
        assert!(!loaded.include_paired_jpg);
        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }
}
