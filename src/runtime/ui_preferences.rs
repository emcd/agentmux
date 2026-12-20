//! Remembered UI preferences: the machine-written selection pins the
//! Configuration picker persists on explicit request.
//!
//! This file is state, not operator configuration: it lives under the
//! state root, is created only by an explicit Remember, and loads
//! fail-soft per axis. Operator `ui.toml` remains fail-fast at launch and
//! pre-flight even when a pin shadows it.

use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// Pins loaded from the remembered preferences file, already validated
/// against the registries the caller supplied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RememberedUiPreferences {
    /// The remembered color scheme name, when pinned and valid.
    pub color_scheme: Option<String>,
    /// The remembered binding-preset list, when pinned and every name is
    /// a shipped preset.
    pub binding_presets: Option<Vec<String>>,
    /// Why any dropped pin or unreadable file was ignored, for status and
    /// pre-flight reporting. Empty when the file was absent or clean.
    pub faults: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawPreferences {
    version: u32,
    #[serde(default, rename = "color-scheme")]
    color_scheme: Option<String>,
    #[serde(default, rename = "binding-presets")]
    binding_presets: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
struct WrittenPreferences {
    version: u32,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "color-scheme"
    )]
    color_scheme: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "binding-presets"
    )]
    binding_presets: Option<Vec<String>>,
}

/// Which axis a remembered update changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreferencesAxisUpdate {
    /// Set (`Some`) or clear (`None`) the color-scheme pin.
    ColorScheme(Option<String>),
    /// Set (`Some`) or clear (`None`) the binding-presets pin.
    BindingPresets(Option<Vec<String>>),
}

/// Loads remembered pins, failing soft per axis.
///
/// An absent file is no pins and no faults. An unparseable file, an
/// unsupported version, or a name no registry knows drops that pin (or
/// the whole file, for parse/version faults) and records the fault;
/// launch proceeds from configuration.
#[must_use]
pub fn load_remembered_ui_preferences(
    path: &Path,
    valid_color_schemes: &[String],
    valid_binding_presets: &[String],
) -> RememberedUiPreferences {
    let Ok(text) = fs::read_to_string(path) else {
        return match fs::metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                RememberedUiPreferences::default()
            },
            Err(error) => RememberedUiPreferences {
                faults: vec![format!(
                    "cannot read {}: {error}",
                    path.display()
                )],
                ..Default::default()
            },
            Ok(_) => RememberedUiPreferences {
                faults: vec![format!("cannot read {}", path.display())],
                ..Default::default()
            },
        };
    };
    let raw: RawPreferences = match toml::from_str(&text) {
        Ok(raw) => raw,
        Err(source) => {
            return RememberedUiPreferences {
                faults: vec![format!(
                    "ignoring remembered preferences at {}: {source}",
                    path.display()
                )],
                ..Default::default()
            };
        },
    };
    if raw.version != 1 {
        return RememberedUiPreferences {
            faults: vec![format!(
                "ignoring remembered preferences at {}: unsupported version {}",
                path.display(),
                raw.version
            )],
            ..Default::default()
        };
    }
    let mut preferences = RememberedUiPreferences::default();
    if let Some(scheme) = raw.color_scheme {
        if valid_color_schemes.contains(&scheme) {
            preferences.color_scheme = Some(scheme);
        } else {
            preferences.faults.push(format!(
                "ignoring remembered color scheme {scheme:?} at {}: not a built-in scheme",
                path.display()
            ));
        }
    }
    if let Some(presets) = raw.binding_presets {
        if let Some(unknown) = presets
            .iter()
            .find(|name| !valid_binding_presets.contains(name))
        {
            preferences.faults.push(format!(
                "ignoring remembered binding presets at {}: unknown preset {unknown:?}",
                path.display()
            ));
        } else {
            preferences.binding_presets = Some(presets);
        }
    }
    preferences
}

fn lock_path_for(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsString::from)
        .unwrap_or_default();
    name.push(".lock");
    path.with_file_name(name)
}

/// The advisory lock guarding one preferences file.
///
/// The lock file is a stable sidecar inode: it is created once and never
/// unlinked or stolen by age, so exclusion rests on the OS lock held on
/// the open file for the whole read-modify-publish. A crashed holder's
/// lock dies with its process; a live holder's lock is never taken away.
struct PreferencesLock {
    file: fs::File,
}

fn acquire_lock(path: &Path) -> Result<PreferencesLock, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| {
            format!("create {}: {source}", parent.display())
        })?;
    }
    let lock_path = lock_path_for(path);
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| {
            format!(
                "open remembered preferences lock {}: {error}",
                lock_path.display()
            )
        })?;
    file.lock().map_err(|error| {
        format!(
            "lock remembered preferences {}: {error}",
            lock_path.display()
        )
    })?;
    Ok(PreferencesLock { file })
}

impl Drop for PreferencesLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn read_current_pins(path: &Path) -> Result<WrittenPreferences, String> {
    let empty = WrittenPreferences {
        version: 1,
        color_scheme: None,
        binding_presets: None,
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(empty),
        Err(error) => {
            return Err(format!(
                "read remembered preferences {}: {error}",
                path.display()
            ));
        },
    };
    let raw: RawPreferences = toml::from_str(&text).map_err(|source| {
        format!("read remembered preferences {}: {source}", path.display())
    })?;
    if raw.version != 1 {
        return Err(format!(
            "read remembered preferences {}: unsupported version {}",
            path.display(),
            raw.version
        ));
    }
    Ok(WrittenPreferences {
        version: 1,
        color_scheme: raw.color_scheme,
        binding_presets: raw.binding_presets,
    })
}

/// Applies one axis update under the lock and publishes atomically.
///
/// The current pins are re-read under the lock so an update built from a
/// stale snapshot cannot discard another writer's unrelated axis: the
/// changed axis comes from the caller, the other axis from disk at
/// publish time. Writes go to a temp file in the same directory and
/// rename over the target; clearing the last pin removes the file.
pub fn update_remembered_axis(
    path: &Path,
    update: PreferencesAxisUpdate,
) -> Result<(), String> {
    let _lock = acquire_lock(path)?;
    update_remembered_axis_locked(path, update)
}

fn update_remembered_axis_locked(
    path: &Path,
    update: PreferencesAxisUpdate,
) -> Result<(), String> {
    let mut current = read_current_pins(path)?;
    match update {
        PreferencesAxisUpdate::ColorScheme(value) => {
            current.color_scheme = value
        },
        PreferencesAxisUpdate::BindingPresets(value) => {
            current.binding_presets = value;
        },
    }
    if current.color_scheme.is_none() && current.binding_presets.is_none() {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "remove remembered preferences {}: {error}",
                    path.display()
                ));
            },
        }
    }
    let text = toml::to_string(&current).map_err(|source| {
        format!("serialize remembered preferences: {source}")
    })?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp_path =
        parent.join(format!("ui-preferences.toml.tmp{}", std::process::id()));
    let write_result = (|| -> Result<(), String> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path).map_err(|source| {
            format!("create {}: {source}", temp_path.display())
        })?;
        file.write_all(text.as_bytes()).map_err(|source| {
            format!("write {}: {source}", temp_path.display())
        })?;
        fs::rename(&temp_path, path).map_err(|source| {
            format!(
                "publish remembered preferences {}: {source}",
                path.display()
            )
        })
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;

    fn preferences_path(temporary: &TempDir) -> PathBuf {
        temporary.path().join("ui-preferences.toml")
    }

    #[test]
    fn absent_file_loads_no_pins_and_no_faults() {
        let temporary = TempDir::new().expect("temporary");
        let loaded = load_remembered_ui_preferences(
            &preferences_path(&temporary),
            &["default".to_string()],
            &[],
        );
        assert_eq!(loaded, RememberedUiPreferences::default());
    }

    #[test]
    fn remember_creates_and_reset_removes() {
        let temporary = TempDir::new().expect("temporary");
        let path = preferences_path(&temporary);
        update_remembered_axis(
            &path,
            PreferencesAxisUpdate::ColorScheme(Some("contrast".to_string())),
        )
        .expect("remember creates the file");
        let loaded = load_remembered_ui_preferences(
            &path,
            &["contrast".to_string()],
            &[],
        );
        assert_eq!(loaded.color_scheme.as_deref(), Some("contrast"));
        assert!(loaded.faults.is_empty());

        update_remembered_axis(
            &path,
            PreferencesAxisUpdate::ColorScheme(None),
        )
        .expect("clearing the last pin removes the file");
        assert!(!path.exists());
    }

    #[test]
    fn interleaved_axes_both_survive() {
        let temporary = TempDir::new().expect("temporary");
        let path = preferences_path(&temporary);
        update_remembered_axis(
            &path,
            PreferencesAxisUpdate::ColorScheme(Some("s0".to_string())),
        )
        .expect("seed scheme");
        update_remembered_axis(
            &path,
            PreferencesAxisUpdate::BindingPresets(Some(vec![
                "p0".to_string(),
            ])),
        )
        .expect("seed presets");
        // A writer that staged scheme S1 against the seeded base, then a
        // writer that staged presets P1: the second publish re-reads S1.
        update_remembered_axis(
            &path,
            PreferencesAxisUpdate::ColorScheme(Some("s1".to_string())),
        )
        .expect("remember s1");
        update_remembered_axis(
            &path,
            PreferencesAxisUpdate::BindingPresets(Some(vec![
                "p1".to_string(),
            ])),
        )
        .expect("remember p1");
        let loaded = load_remembered_ui_preferences(
            &path,
            &["s0".to_string(), "s1".to_string()],
            &["p0".to_string(), "p1".to_string()],
        );
        assert_eq!(loaded.color_scheme.as_deref(), Some("s1"));
        assert_eq!(loaded.binding_presets, Some(vec!["p1".to_string()]));
        assert!(loaded.faults.is_empty());
    }

    #[test]
    fn unknown_and_corrupt_pins_fall_back_softly() {
        let temporary = TempDir::new().expect("temporary");
        let path = preferences_path(&temporary);
        fs::write(
            &path,
            "version = 1\ncolor-scheme = \"midnight\"\nbinding-presets = [\"nope\"]\n",
        )
        .expect("write corrupt pins");
        let loaded = load_remembered_ui_preferences(
            &path,
            &["default".to_string()],
            &["enter-newline-primary-enter-sends".to_string()],
        );
        assert_eq!(loaded.color_scheme, None);
        assert_eq!(loaded.binding_presets, None);
        assert_eq!(loaded.faults.len(), 2);

        fs::write(&path, "version = 99\n").expect("write future version");
        let loaded = load_remembered_ui_preferences(&path, &[], &[]);
        assert_eq!(loaded.color_scheme, None);
        assert_eq!(loaded.faults.len(), 1);
    }

    #[test]
    fn parked_writer_excludes_another_until_released() {
        let temporary = TempDir::new().expect("temporary");
        let path = preferences_path(&temporary);
        update_remembered_axis(
            &path,
            PreferencesAxisUpdate::ColorScheme(Some("s0".to_string())),
        )
        .expect("seed scheme");
        let lock = acquire_lock(&path).expect("a live holder takes the lock");
        let (sender, receiver) = mpsc::channel();
        let writer_path = path.clone();
        let writer = std::thread::spawn(move || {
            let result = update_remembered_axis(
                &writer_path,
                PreferencesAxisUpdate::BindingPresets(Some(vec![
                    "p1".to_string(),
                ])),
            );
            let _ = sender.send(result);
        });
        assert!(
            matches!(
                receiver.recv_timeout(Duration::from_millis(300)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "the second writer must wait behind the live holder"
        );
        drop(lock);
        let result = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("second writer completes after release");
        result.expect("second writer succeeds");
        writer.join().expect("writer thread joins");
        let loaded = load_remembered_ui_preferences(
            &path,
            &["s0".to_string()],
            &["p1".to_string()],
        );
        assert_eq!(loaded.color_scheme.as_deref(), Some("s0"));
        assert_eq!(loaded.binding_presets, Some(vec!["p1".to_string()]));
        assert!(loaded.faults.is_empty());
    }

    #[test]
    fn reread_io_error_is_not_treated_as_empty_pins() {
        let temporary = TempDir::new().expect("temporary");
        let path = preferences_path(&temporary);
        fs::create_dir_all(&path).expect("preferences path is a directory");
        let error = update_remembered_axis(
            &path,
            PreferencesAxisUpdate::ColorScheme(Some("contrast".to_string())),
        )
        .expect_err("an unreadable preferences file must refuse the update");
        assert!(
            error.contains("read remembered preferences"),
            "refusal names the read failure: {error}"
        );
        assert!(path.is_dir(), "the unreadable artifact is left untouched");
    }
}
