//! Lightweight user preferences persisted outside photo folders.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

static PREFS_WRITE_LOCK: Mutex<()> = Mutex::new(());
static PREFS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

/// Persisted custom `.cube` 3D LUT selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersistedLutSelection {
    GlobalSrgb { path: PathBuf },
    CameraRaw { model_key: String, path: PathBuf },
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
    #[serde(default)]
    pub raw_use_dcp: bool,
    #[serde(default)]
    pub raw_use_cube_lut: bool,
    #[serde(default)]
    pub lut_selection: Option<PersistedLutSelection>,
    #[serde(default)]
    pub optics_port: crate::optics::OpticalPort,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lens_optics_ports: BTreeMap<String, crate::optics::OpticalPort>,
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            move_mode: MoveMode::Move,
            collision_policy: CollisionPolicy::Skip,
            include_sidecars: true,
            include_paired_jpg: false,
            raw_use_dcp: false,
            raw_use_cube_lut: false,
            lut_selection: None,
            optics_port: crate::optics::OpticalPort::Auto,
            lens_optics_ports: BTreeMap::new(),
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
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create prefs directory {}: {e}", parent.display()))?;
    }

    let json = serde_json::to_string_pretty(prefs)
        .map_err(|e| format!("Failed to serialize preferences: {e}"))?;
    let seq = PREFS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("prefs.json");
    let tmp_path = path.with_file_name(format!("{file_name}.{}.{}.tmp", std::process::id(), seq));

    let _write_guard = match PREFS_WRITE_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };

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
        assert!(!prefs.raw_use_dcp);
        assert!(!prefs.raw_use_cube_lut);
        assert_eq!(prefs.lut_selection, None);
        assert_eq!(prefs.optics_port, crate::optics::OpticalPort::Auto);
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
            raw_use_dcp: true,
            raw_use_cube_lut: true,
            lut_selection: Some(PersistedLutSelection::GlobalSrgb {
                path: PathBuf::from("/profiles/luts/Kodak_2383.cube"),
            }),
            optics_port: crate::optics::OpticalPort::Dome170mm,
            lens_optics_ports: BTreeMap::from([(
                "NIKKOR Z 24-50mm f/4-6.3".to_owned(),
                crate::optics::OpticalPort::WwlC,
            )]),
        };
        save_prefs_to_path(&path, &expected).unwrap();
        let loaded = load_prefs_from_path(&path);
        assert_eq!(loaded, expected);
        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn lut_selection_variants_roundtrip_and_old_json_compat() {
        let dir = unique_tmp_dir("lut_selection");
        let path = dir.join("prefs.json");

        // Backward compatibility: legacy prefs.json lacking `lut_selection` deserializes to None.
        fs::write(
            &path,
            r#"{"move_mode":"Move","raw_use_dcp":true,"raw_use_cube_lut":false}"#,
        )
        .unwrap();
        let legacy = load_prefs_from_path(&path);
        assert!(legacy.raw_use_dcp);
        assert!(!legacy.raw_use_cube_lut);
        assert_eq!(legacy.lut_selection, None);
        assert_eq!(legacy.optics_port, crate::optics::OpticalPort::Auto);

        // GlobalSrgb variant roundtrip
        let srgb_prefs = UserPrefs {
            raw_use_cube_lut: true,
            lut_selection: Some(PersistedLutSelection::GlobalSrgb {
                path: PathBuf::from("/tmp/luts/Film_Look.cube"),
            }),
            ..UserPrefs::default()
        };
        save_prefs_to_path(&path, &srgb_prefs).unwrap();
        let srgb_json = fs::read_to_string(&path).unwrap();
        assert!(srgb_json.contains(r#""kind": "global_srgb""#));
        assert_eq!(load_prefs_from_path(&path), srgb_prefs);

        // CameraRaw variant roundtrip
        let raw_prefs = UserPrefs {
            raw_use_cube_lut: true,
            lut_selection: Some(PersistedLutSelection::CameraRaw {
                model_key: "nikon:z8".to_string(),
                path: PathBuf::from("/tmp/Nikon/Z 8/NX_Studio.cube"),
            }),
            ..UserPrefs::default()
        };
        save_prefs_to_path(&path, &raw_prefs).unwrap();
        let raw_json = fs::read_to_string(&path).unwrap();
        assert!(raw_json.contains(r#""kind": "camera_raw""#));
        assert_eq!(load_prefs_from_path(&path), raw_prefs);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn optics_port_roundtrip_and_old_json_compat() {
        let dir = unique_tmp_dir("optics_port");
        let path = dir.join("prefs.json");

        // Legacy prefs.json without optics_port defaults cleanly to Auto.
        fs::write(
            &path,
            r#"{"move_mode":"Copy","collision_policy":"AutoRename","include_sidecars":false}"#,
        )
        .unwrap();
        let legacy = load_prefs_from_path(&path);
        assert_eq!(legacy.move_mode, MoveMode::Copy);
        assert_eq!(legacy.optics_port, crate::optics::OpticalPort::Auto);
        assert!(legacy.lens_optics_ports.is_empty());

        for port in crate::optics::OpticalPort::ALL {
            let prefs = UserPrefs {
                optics_port: port,
                ..UserPrefs::default()
            };
            save_prefs_to_path(&path, &prefs).unwrap();
            let loaded = load_prefs_from_path(&path);
            assert_eq!(loaded.optics_port, port);
        }

        let _ = fs::remove_dir_all(&dir);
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
    fn partial_json_preserves_defaults_and_raw_use_dcp_compat() {
        let dir = unique_tmp_dir("partial");
        let partial = dir.join("partial.json");
        fs::write(&partial, r#"{"move_mode":"Copy"}"#).unwrap();
        let loaded = load_prefs_from_path(&partial);
        assert_eq!(loaded.move_mode, MoveMode::Copy);
        assert_eq!(loaded.collision_policy, CollisionPolicy::Skip);
        assert!(loaded.include_sidecars);
        assert!(!loaded.include_paired_jpg);
        assert!(!loaded.raw_use_dcp);
        assert!(!loaded.raw_use_cube_lut);
        assert_eq!(loaded.lut_selection, None);
        assert_eq!(loaded.optics_port, crate::optics::OpticalPort::Auto);

        let with_dcp = UserPrefs {
            raw_use_dcp: true,
            raw_use_cube_lut: true,
            ..loaded
        };
        save_prefs_to_path(&partial, &with_dcp).unwrap();
        let reloaded = load_prefs_from_path(&partial);
        assert!(reloaded.raw_use_dcp);
        assert!(reloaded.raw_use_cube_lut);
        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn concurrent_saves_do_not_collide_or_corrupt() {
        let dir = unique_tmp_dir("concurrent");
        let path = dir.join("prefs.json");
        let mut handles = Vec::new();
        for i in 0..8 {
            let p = path.clone();
            handles.push(std::thread::spawn(move || {
                let prefs = UserPrefs {
                    move_mode: if i % 2 == 0 {
                        MoveMode::Move
                    } else {
                        MoveMode::Copy
                    },
                    collision_policy: if i % 2 == 0 {
                        CollisionPolicy::Skip
                    } else {
                        CollisionPolicy::AutoRename
                    },
                    include_sidecars: i % 3 != 0,
                    include_paired_jpg: i % 2 == 1,
                    raw_use_dcp: i % 2 == 0,
                    raw_use_cube_lut: i % 2 == 1,
                    lut_selection: if i % 2 == 1 {
                        Some(PersistedLutSelection::GlobalSrgb {
                            path: PathBuf::from(format!("/tmp/lut_{i}.cube")),
                        })
                    } else {
                        None
                    },
                    optics_port: crate::optics::OpticalPort::ALL
                        [i % crate::optics::OpticalPort::ALL.len()],
                    lens_optics_ports: BTreeMap::new(),
                };
                save_prefs_to_path(&p, &prefs)
            }));
        }
        for h in handles {
            h.join().unwrap().unwrap();
        }
        let text = fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<UserPrefs>(&text).is_ok());
        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }
}
