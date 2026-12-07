//! Camera model and capability flags.
//!
//! The upstream product shows PTZ, dual-lens and SD-playback controls only when the
//! device supports them. Those flags are carried here so the UI and the integration
//! layer agree on one vocabulary instead of re-deriving capabilities from strings.

use crate::ids::CameraId;
use serde::{Deserialize, Serialize};

/// Stream profile selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamQuality {
    /// Device main stream (highest resolution).
    Main,
    /// Device sub stream (lower bandwidth).
    Sub,
    /// Let the engine pick based on slot count and device capability.
    #[default]
    Auto,
}

/// Features a device is known to support.
///
/// Defaults are all `false`: a capability must be proven by the device profile or by
/// the device service before the UI offers the control.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capabilities {
    /// Pan/tilt/zoom commands are accepted.
    pub ptz: bool,
    /// Two or more lenses (dual-lens devices).
    pub dual_lens: bool,
    /// SD-card playback is available.
    pub sd_playback: bool,
    /// Live audio track is available.
    pub audio: bool,
    /// Two-way talk is available.
    pub talk: bool,
    /// Device can deliver H.265/HEVC.
    pub h265: bool,
    /// Snapshot capture is available.
    pub snapshot: bool,
    /// Local recording of the live stream is supported.
    pub recording: bool,
}

/// Online state of a camera as known to the local application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraState {
    /// Device list is being refreshed.
    Loading,
    /// Device reported online and stream-capable.
    Online,
    /// Device is known but offline.
    Offline,
    /// Last operation failed; the UI shows a retry affordance.
    Error,
}

/// One camera in the device list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Camera {
    /// Opaque device identifier.
    pub id: CameraId,
    /// Display name chosen by the account owner.
    pub name: String,
    /// Device model, as reported by the cloud.
    pub model: String,
    /// Current state.
    pub state: CameraState,
    /// Proven capabilities.
    pub capabilities: Capabilities,
    /// Number of lenses reported by the device (1 for classic cameras).
    pub lens_count: u8,
    /// Provenance hook for shared / family-account devices (added by C06, additive).
    ///
    /// Upstream CamDeck has **no** shared-account implementation (C01 finding: no
    /// family/shared API in `micloud.py`/`server.py`, feature-matrix DEV-02 deferred), so
    /// every camera produced by the cloud device service leaves this `None`. The field
    /// exists so a future implementation can record which account shared the device
    /// without reshaping the model. `serde(default)` keeps previously serialized
    /// cameras loadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_from: Option<String>,
}

impl Camera {
    /// Creates a camera with conservative defaults: unknown capabilities stay off.
    pub fn new(id: CameraId, name: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            model: model.into(),
            state: CameraState::Offline,
            capabilities: Capabilities::default(),
            lens_count: 1,
            shared_from: None,
        }
    }

    /// Whether the camera can currently be displayed.
    pub fn is_streamable(&self) -> bool {
        self.state == CameraState::Online
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> Camera {
        Camera::new(
            CameraId::new("did-1").expect("id"),
            "Front door",
            "chuangmi.camera.0c1a",
        )
    }

    #[test]
    fn capabilities_default_to_off() {
        let caps = Capabilities::default();
        assert!(!caps.ptz && !caps.audio && !caps.sd_playback && !caps.dual_lens);
    }

    #[test]
    fn new_camera_is_offline_and_not_streamable() {
        let cam = camera();
        assert_eq!(cam.state, CameraState::Offline);
        assert!(!cam.is_streamable());
        assert_eq!(cam.lens_count, 1);
    }

    #[test]
    fn online_camera_is_streamable() {
        let mut cam = camera();
        cam.state = CameraState::Online;
        assert!(cam.is_streamable());
    }

    #[test]
    fn serde_roundtrip_keeps_capabilities() {
        let mut cam = camera();
        cam.state = CameraState::Online;
        cam.capabilities.ptz = true;
        cam.lens_count = 2;
        let json = serde_json::to_string(&cam).expect("serialize");
        let back: Camera = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(cam, back);
    }

    #[test]
    fn legacy_json_without_shared_from_still_parses() {
        // A camera serialized before C06 has no `shared_from` key. The additive field must
        // keep such fixtures loadable (serde default) and must not be written when unset.
        let legacy = r#"{
            "id": "did-legacy-0001",
            "name": "Legacy camera",
            "model": "chuangmi.camera.0c1a",
            "state": "online",
            "capabilities": {"ptz": true, "h265": true},
            "lens_count": 1
        }"#;
        let cam: Camera = serde_json::from_str(legacy).expect("legacy fixture parses");
        assert_eq!(cam.shared_from, None, "no shared-account provenance");
        assert_eq!(cam.state, CameraState::Online);
        assert!(cam.capabilities.ptz);
        let reserialized = serde_json::to_string(&cam).expect("serialize");
        assert!(
            !reserialized.contains("shared_from"),
            "an unset hook must not appear in serialized output: {reserialized}"
        );
    }
}
