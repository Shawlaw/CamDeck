//! Tauri asset adapter.
//!
//! The loopback UI server must serve exactly the assets Tauri bundled for the app —
//! never a path on disk. `AssetResolver` is the supported way to read the embedded
//! frontend bundle (and, in dev builds without `devUrl`, the built `frontendDist`), so
//! the server and Tauri's own `tauri://` protocol share one source of bytes.

use crate::server::{AssetSource, ServedAsset};

/// Serves the Tauri-bundled frontend assets to the loopback server.
pub struct TauriAssetSource<R: tauri::Runtime> {
    handle: tauri::AppHandle<R>,
}

impl<R: tauri::Runtime> TauriAssetSource<R> {
    /// Wraps the application handle.
    pub fn new(handle: tauri::AppHandle<R>) -> Self {
        Self { handle }
    }
}

impl<R: tauri::Runtime> AssetSource for TauriAssetSource<R> {
    fn get(&self, path: &str) -> Option<ServedAsset> {
        self.handle
            .asset_resolver()
            .get(path.to_string())
            .map(|asset| ServedAsset {
                bytes: asset.bytes().to_vec(),
                mime: asset.mime_type().to_string(),
            })
    }
}
