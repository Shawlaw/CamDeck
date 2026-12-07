//! Small JSON persistence helper for shell-owned state (settings and layout).
//!
//! The WebView never chooses a path: the shell decides the file location inside the
//! per-user application config directory and only writes app-owned JSON. Writes are
//! atomic (temp file in the same directory + rename) so a crash cannot leave a truncated
//! settings file, and read failures fall back to defaults instead of blocking startup.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{de::DeserializeOwned, Serialize};

use crate::ipc::types::{IpcError, IpcResult, PersistOperation};

/// A typed JSON document owned by the shell.
pub struct JsonStore<T> {
    path: Option<PathBuf>,
    value: Mutex<T>,
    load_defaulted: bool,
    label: &'static str,
}

impl<T> JsonStore<T>
where
    T: Default + Clone + Serialize + DeserializeOwned,
{
    /// Loads the document from `path`, falling back to `T::default()` when the file is
    /// missing or unreadable. `None` keeps the document memory-only (tests, previews).
    pub fn load(path: Option<PathBuf>, label: &'static str) -> Self {
        let (value, load_defaulted) = match path.as_deref() {
            Some(path) => match fs::read_to_string(path) {
                Ok(text) => match serde_json::from_str::<T>(&text) {
                    Ok(value) => (value, false),
                    Err(_) => {
                        // Corrupt file: do not delete user data; start from defaults and
                        // let the next successful write replace it.
                        (T::default(), true)
                    }
                },
                Err(_) => (T::default(), true),
            },
            None => (T::default(), false),
        };
        Self {
            path,
            value: Mutex::new(value),
            load_defaulted,
            label,
        }
    }

    /// Current in-memory value.
    pub fn get(&self) -> T {
        self.value.lock().expect("json store lock").clone()
    }

    /// Replaces the value and persists it atomically.
    pub fn set(&self, value: T, save_operation: PersistOperation) -> IpcResult<()> {
        {
            let mut guard = self.value.lock().expect("json store lock");
            *guard = value;
        }
        self.persist(save_operation)
    }

    /// Writes the current value to disk.
    fn persist(&self, save_operation: PersistOperation) -> IpcResult<()> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        let value = self.value.lock().expect("json store lock").clone();
        let json = serde_json::to_vec_pretty(&value)
            .map_err(|_| IpcError::Persistence { operation: save_operation })?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|_| IpcError::Persistence { operation: save_operation })?;
        }
        let temp = path.with_extension("tmp");
        fs::write(&temp, &json)
            .map_err(|_| IpcError::Persistence { operation: save_operation })?;
        fs::rename(&temp, path)
            .map_err(|_| IpcError::Persistence { operation: save_operation })?;
        let _ = self.label;
        Ok(())
    }

    /// Whether the last load fell back to defaults (corrupt/missing file).
    pub fn load_defaulted(&self) -> bool {
        self.load_defaulted
    }

    /// Path of the backing file, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

/// Resolves a shell state file inside the application config directory.
pub fn state_file(config_dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    config_dir.map(|dir| dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct Doc {
        value: u32,
    }

    #[test]
    fn missing_file_starts_from_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = JsonStore::<Doc>::load(Some(dir.path().join("state.json")), "test");
        assert_eq!(store.get(), Doc::default());
        assert!(store.load_defaulted());
    }

    #[test]
    fn roundtrips_atomically_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        let store = JsonStore::<Doc>::load(Some(path.clone()), "test");
        store
            .set(Doc { value: 7 }, PersistOperation::SaveSettings)
            .expect("save");
        let reloaded = JsonStore::<Doc>::load(Some(path.clone()), "test");
        assert_eq!(reloaded.get(), Doc { value: 7 });
        assert!(!reloaded.load_defaulted());
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults_without_deleting_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        fs::write(&path, b"{not json").expect("write corrupt");
        let store = JsonStore::<Doc>::load(Some(path.clone()), "test");
        assert_eq!(store.get(), Doc::default());
        assert!(store.load_defaulted());
        assert!(path.exists());
    }

    #[test]
    fn memory_only_store_never_touches_disk() {
        let store = JsonStore::<Doc>::load(None, "test");
        store
            .set(Doc { value: 3 }, PersistOperation::SaveLayout)
            .expect("save");
        assert_eq!(store.get(), Doc { value: 3 });
        assert!(store.path().is_none());
    }

    #[test]
    fn state_file_is_inside_config_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = state_file(Some(dir.path()), "settings.json").expect("path");
        assert!(path.starts_with(dir.path()));
    }
}
