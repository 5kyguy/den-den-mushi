//! Settings that can change while the daemon runs.
//!
//! `config.toml` stays read-only: the daemon never rewrites it. The
//! changeable fields live in an overlay file,
//! `$XDG_STATE_HOME/den-den-mushi/settings.json`, and the effective value
//! of a field is overlay > `config.toml` > default. The daemon follows
//! edits to that file at runtime; the control API's `SetSettings` member
//! (next phase) is the other writer. An overlay with no overrides left is
//! deleted, so every field follows `config.toml` again. `namespace` is not
//! overlay-changeable: it is coupled to the Hyprland blur layer rule in
//! r2-d2 and is read once at startup.

use crate::theme::{FileConfig, Settings};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Override for one changeable setting. `None` is "no override".
///
/// The field names mirror `config.toml`. A field with no override is not
/// written, so the file holds only what differs from the config.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_low_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_normal_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_max: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_persist: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margin: Option<i32>,
}

impl Overlay {
    // Written by `SetSettings` (control API, next phase); tested here first.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Read the overlay. A missing file is an empty overlay. A file this
/// process cannot decode is ignored, so a bad write cannot stop the
/// daemon; the effective settings then come from `config.toml` alone.
pub fn load_overlay(path: &Path) -> Overlay {
    let Ok(text) = fs::read_to_string(path) else {
        return Overlay::default();
    };
    match serde_json::from_str(&text) {
        Ok(overlay) => overlay,
        Err(error) => {
            eprintln!("den-den-mushi: ignoring settings.json ({error})");
            Overlay::default()
        }
    }
}

/// Write the overlay, or delete the file when no field is overridden.
///
/// The file mode is `0600` and the directory mode is `0700`, same as
/// `history.json` and `rules.toml`. An empty path is a no-op, for tests.
// Called by `SetSettings` (control API, next phase); tested here first.
#[allow(dead_code)]
pub fn store_overlay(path: &Path, overlay: &Overlay) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    if overlay.is_empty() {
        if path.exists() {
            fs::remove_file(path).map_err(|error| error.to_string())?;
        }
        return Ok(());
    }
    let mut text = serde_json::to_string_pretty(overlay)
        .map_err(|error| format!("could not encode settings ({error})"))?;
    text.push('\n');
    write_private(path, text.as_bytes()).map_err(|error| error.to_string())
}

/// Where the effective value of a setting came from.
// Reported by `Settings` (control API, next phase); tested here first.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingSource {
    Default,
    Config,
    Override,
}

/// One field of the settings report: the effective value, after clamps,
/// and where it came from.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldReport<T> {
    pub value: T,
    pub source: SettingSource,
}

/// The changeable settings, effective values with their sources.
/// `namespace` is not reported: it cannot change at runtime.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SettingsReport {
    pub timeout_low_ms: FieldReport<u64>,
    pub timeout_normal_ms: FieldReport<u64>,
    pub history_max: FieldReport<usize>,
    pub history_persist: FieldReport<bool>,
    pub motion: FieldReport<bool>,
    pub margin: FieldReport<Option<i32>>,
}

#[allow(dead_code)]
fn source(overlay_has: bool, config_has: bool) -> SettingSource {
    if overlay_has {
        SettingSource::Override
    } else if config_has {
        SettingSource::Config
    } else {
        SettingSource::Default
    }
}

#[allow(dead_code)]
fn field<T>(overlay_value: &Option<T>, config_value: &Option<T>, value: T) -> FieldReport<T> {
    FieldReport {
        value,
        source: source(overlay_value.is_some(), config_value.is_some()),
    }
}

/// Effective settings with the source of each changeable field. The
/// values are the post-clamp ones the daemon runs with.
// Called by `Settings` (control API, next phase); tested here first.
#[allow(dead_code)]
pub fn report(config: &FileConfig, overlay: &Overlay) -> SettingsReport {
    let settings = Settings::from_config(config.clone(), overlay);
    SettingsReport {
        timeout_low_ms: field(
            &overlay.timeout_low_ms,
            &config.timeout_low_ms,
            settings.timeout_low_ms,
        ),
        timeout_normal_ms: field(
            &overlay.timeout_normal_ms,
            &config.timeout_normal_ms,
            settings.timeout_normal_ms,
        ),
        // `history_max` is clamped to `usize` in the effective settings.
        history_max: FieldReport {
            value: settings.history_max,
            source: source(overlay.history_max.is_some(), config.history_max.is_some()),
        },
        history_persist: field(
            &overlay.history_persist,
            &config.history_persist,
            settings.history_persist,
        ),
        motion: field(&overlay.motion, &config.motion, settings.motion),
        // `margin` is itself an option: `None` follows the Hyprland gaps.
        margin: FieldReport {
            value: settings.margin,
            source: source(overlay.margin.is_some(), config.margin.is_some()),
        },
    }
}

/// Write `bytes` by renaming a temp file in the same directory.
///
/// Readers see the previous file or the new file. A crash during the write
/// leaves the previous file in place.
// Called by `store_overlay` once `SetSettings` lands (next phase).
#[allow(dead_code)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    prepare_parent(path)?;
    let tmp = temp_path(path);
    if let Err(error) = write_temp(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    fs::rename(&tmp, path)?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

#[allow(dead_code)]
fn write_temp(tmp: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[allow(dead_code)]
fn prepare_parent(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    fs::create_dir_all(parent)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[allow(dead_code)]
fn temp_path(path: &Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings.json");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".{name}.{}.{nanos}.tmp", std::process::id());
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => std::path::PathBuf::from(tmp_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

    struct Scratch {
        dir: std::path::PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let n = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "den-den-mushi-settings-{}-{nanos}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("scratch dir");
            Self { dir }
        }

        fn path(&self) -> std::path::PathBuf {
            self.dir.join("settings.json")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn overlay_roundtrip_keeps_only_overridden_fields() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let overlay = Overlay {
            timeout_normal_ms: Some(8_000),
            motion: Some(false),
            ..Overlay::default()
        };
        store_overlay(&path, &overlay).expect("store");
        assert_eq!(load_overlay(&path), overlay);

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(&scratch.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        assert!(!text.contains("timeout_low_ms"));
        assert!(!text.contains("history_max"));
        let names: Vec<_> = fs::read_dir(&scratch.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["settings.json".to_string()]);
    }

    #[test]
    fn an_empty_overlay_deletes_the_file() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let overlay = Overlay {
            history_max: Some(25),
            ..Overlay::default()
        };
        store_overlay(&path, &overlay).expect("store");
        assert!(path.exists());
        store_overlay(&path, &Overlay::default()).expect("clear");
        assert!(!path.exists());
        // Clearing again is a no-op.
        store_overlay(&path, &Overlay::default()).expect("clear again");
        assert!(!path.exists());
    }

    #[test]
    fn a_missing_or_broken_file_is_an_empty_overlay() {
        let scratch = Scratch::new();
        assert_eq!(load_overlay(&scratch.path()), Overlay::default());
        fs::write(scratch.path(), b"{not json").unwrap();
        assert_eq!(load_overlay(&scratch.path()), Overlay::default());
    }

    #[test]
    fn the_empty_path_is_a_no_op() {
        let overlay = Overlay {
            margin: Some(4),
            ..Overlay::default()
        };
        store_overlay(std::path::Path::new(""), &overlay).expect("empty path");
    }

    #[test]
    fn report_marks_default_config_and_override() {
        let config: FileConfig =
            toml::from_str("timeout_low_ms = 1500\nhistory_max = 30\n").unwrap();
        let overlay = Overlay {
            timeout_normal_ms: Some(9_000),
            history_persist: Some(false),
            history_max: Some(999_999),
            ..Overlay::default()
        };
        let report = report(&config, &overlay);
        assert_eq!(
            report.timeout_low_ms,
            FieldReport {
                value: 1_500,
                source: SettingSource::Config
            }
        );
        assert_eq!(
            report.timeout_normal_ms,
            FieldReport {
                value: 9_000,
                source: SettingSource::Override
            }
        );
        // The override is clamped, and still the override.
        assert_eq!(
            report.history_max,
            FieldReport {
                value: crate::theme::HISTORY_MAX_LIMIT,
                source: SettingSource::Override
            }
        );
        assert_eq!(
            report.history_persist,
            FieldReport {
                value: false,
                source: SettingSource::Override
            }
        );
        assert_eq!(
            report.motion,
            FieldReport {
                value: true,
                source: SettingSource::Default
            }
        );
        assert_eq!(
            report.margin,
            FieldReport {
                value: None,
                source: SettingSource::Default
            }
        );
    }
}
