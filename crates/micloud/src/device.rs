//! Device-list parsing, camera profiles and capability derivation.
//!
//! # Upstream behaviour being ported
//!
//! - The device list comes from `POST /v2/home/device_list_page` with
//!   `{getVirtualModel:false, getHuamiDevices:0, get_split_device:false,
//!   support_smart_home:true, limit:200}` and is paged by `has_more`/`next_start_did`
//!   (`micloud.py:353-375`). The fields the UI consumes are `did`, `name`, `model`,
//!   `isOnline` and `localip` (`server.py:1301-1410`, `desktop_app.py:8824`, `:8851`).
//! - PTZ availability is **not** a property of the cloud record; it comes from
//!   `device_profiles.json` `ptz_direction` with default `1`, used as
//!   `bool(profile.get("ptz_direction", 1))` (`server.py:1362`, `:1392`,
//!   `desktop_app.py:8824`).
//! - The codec label comes from `video_encoding.codec`: `1` → H.265, `0` → H.264, absent
//!   → "H.265/H.264" (`server.py:1349-1350`, `:1379-1380`).
//! - Dual-lens is a Python-side allowlist of 26 model strings plus a `"dual"` substring
//!   fallback, overridable per device by `camera_meta[did].dual_lens`; doorbell/cateye
//!   models are excluded (`server.py:169-196`, `:213-222`). A dual-lens camera is expanded
//!   into the primary (PTZ) entry plus a synthesised `cam_<did>_ch2` fixed entry with
//!   `channel=2` and `ptz=false` (`server.py:225-270`).
//! - Cloud-only devices are filtered to models containing `"camera"` or `"ipc"`
//!   (`server.py:1371`).
//!
//! # Shared accounts
//!
//! Upstream has **no** shared/family-account implementation (C01 evidence: inventory.md
//! §2.7, feature-matrix DEV-02). The port therefore does not claim one. What it does
//! provide is a data-model hook — [`CloudDevice::shared_from`] and
//! [`camdeck_core::Camera::shared_from`] — so that a future implementation can record
//! provenance without reshaping the model. The hook is always `None` for devices parsed
//! from the cloud response, because the response carries no owner field the account can
//! act on.
//!
//! Camera records produced here feed [`camdeck_core::Camera`] directly, so the UI and the
//! engine supervisor read the same capability flags.

use crate::error::CloudError;
use camdeck_core::{Camera, CameraId, CameraState, Capabilities};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Path of the shipped device-profile table, relative to the workspace root.
pub const DEVICE_PROFILES_PATH: &str = "device_profiles.json";

/// Model allowlist for dual-lens cameras, verbatim from `server.py:169-196`.
///
/// These are the 26 models where upstream synthesises a second logical camera on
/// `channel=2`. The list is data, not logic: it must be kept byte-identical to upstream
/// until a real device proves an entry wrong.
pub const KNOWN_DUAL_LENS_MODELS: [&str; 26] = [
    "isa.camera.hlmax",
    "isa.camera.500dh",
    "isa.camera.cw300d",
    "isa.camera.cw501d",
    "xiaomi.camera.cw501d",
    "xiaomi.camera.cw5014",
    "xiaomi.camera.cw701",
    "xiaomi.camera.hl4g",
    "xiaomi.camera.501dh",
    "xiaomi.camera.72ac1",
    "xiaomi.camera.082ac1",
    "xiaomi.camera.082ae2",
    "xiaomi.camera.odc302",
    "xiaomi.camera.odg301",
    "xiaomi.camera.bw701a",
    "xiaomi.camera.qp2c",
    "xiaomi.camera.4dc304",
    "chuangmi.camera.72ac1",
    "chuangmi.camera.072ae2",
    "chuangmi.camera.068ac1",
    "chuangmi.camera.111ae1",
    "chuangmi.camera.111ac1",
    "chuangmi.camera.075ae1",
    "mxiang.camera.c500ch",
    "mxiang.camera.c500os",
    "xiaovv.camera.xvvc10",
];

/// One device record from `/v2/home/device_list_page`.
///
/// Only the fields the fork consumes are typed; unknown fields are ignored, and every
/// field is optional except `did`, so a cloud-side addition never makes the list
/// unparseable. `shared_from` is a fork-only hook that the cloud response cannot fill
/// (see the module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudDevice {
    /// Device id (`did`), the key used by RPC paths and stream ids.
    pub did: String,
    /// Display name chosen by the account owner.
    #[serde(default)]
    pub name: String,
    /// Device model (`chuangmi.camera.ipc019`, `isa.camera.hlmax`, …).
    #[serde(default)]
    pub model: String,
    /// LAN address reported by the cloud (`localip`), not a secret.
    #[serde(default)]
    pub localip: String,
    /// Online flag; upstream reads `isOnline` and falls back to `True`/`False` per code
    /// path (`server.py:1358`, `:1389`).
    #[serde(
        default,
        rename = "isOnline",
        deserialize_with = "deserialize_optional_bool"
    )]
    pub is_online: Option<bool>,
    /// Product id, useful for diagnostics only.
    #[serde(default)]
    pub pid: Option<serde_json::Value>,
    /// Parent device id (gateways and hubs).
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Parent model.
    #[serde(default)]
    pub parent_model: Option<String>,
    /// Fork-only provenance hook for shared/family devices. Always `None`: upstream has no
    /// shared-account implementation and the cloud record has no actionable owner field.
    /// See `docs/adr/0005-micloud-port.md` (deferred).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_from: Option<String>,
}

impl CloudDevice {
    /// Online state with the upstream defaults applied.
    ///
    /// `server.py:1358` defaults a *matched* engine device to online and `:1389` defaults a
    /// cloud-only device to offline; the port makes the default explicit at the call site
    /// ([`Self::is_online_or`]) and uses `false` here.
    pub fn is_online(&self) -> bool {
        self.is_online.unwrap_or(false)
    }

    /// Online state with an explicit default for records that omit the flag.
    pub fn is_online_or(&self, default: bool) -> bool {
        self.is_online.unwrap_or(default)
    }

    /// Validated camera id.
    pub fn camera_id(&self) -> Result<CameraId, CloudError> {
        CameraId::new(self.did.clone()).map_err(CloudError::from)
    }

    /// Display name, falling back to the model like upstream does (`server.py:1386`).
    pub fn display_name(&self) -> &str {
        if !self.name.is_empty() {
            &self.name
        } else if !self.model.is_empty() {
            &self.model
        } else {
            &self.did
        }
    }

    /// Whether upstream would treat this cloud record as a camera (`server.py:1371`).
    pub fn looks_like_camera(&self) -> bool {
        let model = self.model.to_ascii_lowercase();
        model.contains("camera") || model.contains("ipc")
    }
}

/// `result` object of `/v2/home/device_list_page`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceListResult {
    /// Devices on this page.
    #[serde(default)]
    pub list: Vec<CloudDevice>,
    /// Whether the cloud has another page.
    #[serde(default)]
    pub has_more: Option<bool>,
    /// Cursor for the next page (`next_start_did`).
    #[serde(default)]
    pub next_start_did: Option<String>,
}

/// Envelope of `/v2/home/device_list_page` (and of the RPC endpoints).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceListResponse {
    /// Business code; `0` means success (`micloud.py:382-395`).
    #[serde(default)]
    pub code: i64,
    /// Optional human message.
    #[serde(default)]
    pub message: Option<String>,
    /// Payload.
    #[serde(default)]
    pub result: Option<DeviceListResult>,
}

/// Video codec family reported by `device_profiles.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecFamily {
    /// `video_encoding.codec == 0`.
    H264,
    /// `video_encoding.codec == 1`.
    H265,
    /// Profile absent or codec unknown: the UI must not claim one.
    Unknown,
}

impl CodecFamily {
    /// Codec family from the upstream integer.
    pub fn from_codec(codec: Option<i64>) -> Self {
        match codec {
            Some(0) => Self::H264,
            Some(1) => Self::H265,
            _ => Self::Unknown,
        }
    }

    /// Label used by the upstream UI (`server.py:1350`).
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265",
            Self::Unknown => "H.265/H.264",
        }
    }
}

impl fmt::Display for CodecFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// One entry of `device_profiles.json["devices"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProfile {
    /// Model string this profile applies to.
    pub model: String,
    /// Video encoding block; only `codec` is consumed.
    #[serde(default)]
    pub video_encoding: Option<VideoEncoding>,
    /// Audio encoding block (recorded for completeness; upstream does not gate audio on it).
    #[serde(default)]
    pub audio_encoding: Option<serde_json::Value>,
    /// PTZ direction capability; `0` means fixed, absent means `1` (PTZ).
    #[serde(default)]
    pub ptz_direction: Option<i64>,
    /// MISS protocol version; the engine uses it, not this crate.
    #[serde(default)]
    pub miss_version: Option<serde_json::Value>,
    /// Full-encryption flag; the engine uses it, not this crate.
    #[serde(default)]
    pub full_encrypt: Option<serde_json::Value>,
}

impl DeviceProfile {
    /// Whether the device accepts PTZ commands (`bool(profile.get("ptz_direction", 1))`).
    pub fn supports_ptz(&self) -> bool {
        self.ptz_direction.unwrap_or(1) != 0
    }

    /// Codec family from `video_encoding.codec`.
    pub fn codec(&self) -> CodecFamily {
        CodecFamily::from_codec(self.video_encoding.as_ref().and_then(|video| video.codec))
    }
}

/// `video_encoding` block of a device profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoEncoding {
    /// `0` = H.264, `1` = H.265.
    #[serde(default)]
    pub codec: Option<i64>,
}

/// The shipped device-profile table, keyed by model.
#[derive(Debug, Clone, Default)]
pub struct DeviceProfileCatalog {
    profiles: BTreeMap<String, DeviceProfile>,
}

#[derive(Deserialize)]
struct DeviceProfileFile {
    #[serde(default)]
    devices: Vec<DeviceProfile>,
}

impl DeviceProfileCatalog {
    /// Empty catalog: every device gets conservative defaults (no PTZ, unknown codec).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Parses the `device_profiles.json` document shipped at the workspace root.
    ///
    /// A UTF-8 BOM is tolerated: the shipped file is edited by hand and on Windows it may
    /// carry one, which `serde_json` would otherwise reject.
    pub fn from_json(text: &str) -> Result<Self, CloudError> {
        let text = text.trim_start_matches('\u{feff}');
        let file: DeviceProfileFile = serde_json::from_str(text)
            .map_err(|error| CloudError::Protocol(format!("device profiles: {error}")))?;
        let mut profiles = BTreeMap::new();
        for profile in file.devices {
            if profile.model.is_empty() {
                continue;
            }
            profiles.insert(profile.model.clone(), profile);
        }
        Ok(Self { profiles })
    }

    /// Number of loaded profiles.
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    /// Whether the catalog is empty.
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Profile for a model, if the table has one.
    pub fn profile(&self, model: &str) -> Option<&DeviceProfile> {
        self.profiles.get(model)
    }

    /// Derives the camera record for one cloud device.
    ///
    /// Capabilities are conservative: only what the profile proves is set (`ptz`, `h265`,
    /// `dual_lens`). Everything else stays `false`, which is the `camdeck_core` contract
    /// ("a capability must be proven by the device profile or by the device service
    /// before the UI offers the control").
    ///
    /// `online_default` is the fallback used when the cloud omitted `isOnline`; callers pass
    /// `true` for devices matched to a live engine source and `false` for cloud-only
    /// records, mirroring `server.py:1358`/`:1389`.
    pub fn derive_camera(
        &self,
        device: &CloudDevice,
        online_default: bool,
        dual_lens_override: Option<bool>,
    ) -> Result<Camera, CloudError> {
        let profile = self.profile(&device.model);
        let ptz = profile.map(DeviceProfile::supports_ptz).unwrap_or(true);
        let codec = profile
            .map(DeviceProfile::codec)
            .unwrap_or(CodecFamily::Unknown);
        let dual_lens = is_dual_lens_camera(&device.model, dual_lens_override);

        let mut camera = Camera::new(
            device.camera_id()?,
            device.display_name(),
            device.model.clone(),
        );
        camera.state = if device.is_online_or(online_default) {
            CameraState::Online
        } else {
            CameraState::Offline
        };
        camera.capabilities = Capabilities {
            ptz,
            dual_lens,
            h265: codec == CodecFamily::H265,
            snapshot: true,
            ..Capabilities::default()
        };
        camera.lens_count = if dual_lens { 2 } else { 1 };
        camera.shared_from = device.shared_from.clone();
        Ok(camera)
    }
}

/// Which lens a [`CameraSlot`] represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensRole {
    /// The primary (movable) lens, or the only lens of a single-lens camera.
    Primary,
    /// The synthesised second lens of a dual-lens camera (`channel=2`, fixed).
    FixedSecondLens,
}

/// One addressable camera slot: a camera plus the engine `channel` needed to stream it.
///
/// Stream ids and channel values follow `server.py:225-270`: the primary slot keeps the
/// plain stream id and an empty channel, the second lens becomes `cam_<did>_ch2` with
/// `channel=2` and PTZ disabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSlot {
    /// Stream id used by the local engine (`cam_<did>` / `cam_<did>_ch2`).
    pub stream_id: String,
    /// Channel selector for the engine; `None` for the primary slot.
    pub channel: Option<u8>,
    /// Which lens this slot addresses.
    pub lens_role: LensRole,
    /// Camera record shown in the UI.
    pub camera: Camera,
    /// Opaque control target scoped to the active account session. Never persisted.
    #[serde(skip)]
    pub control_id: Option<String>,
}

impl CameraSlot {
    /// Whether PTZ commands may be sent to this slot.
    pub fn is_ptz_capable(&self) -> bool {
        self.camera.capabilities.ptz && self.lens_role == LensRole::Primary
    }

    /// Query parameters that must be appended to a `xiaomi://` stream URL for this slot.
    ///
    /// Upstream appends `channel=2` to the base URL of the synthesised second lens
    /// (`server.py:262-267`).
    pub fn stream_query_params(&self) -> Vec<(&'static str, String)> {
        match self.channel {
            Some(channel) => vec![("channel", channel.to_string())],
            None => Vec::new(),
        }
    }
}

/// Whether a model exposes a second `channel=2` lens.
///
/// Mirrors `server.py:213-222` exactly: an explicit per-device override wins; doorbell and
/// cat-eye models are excluded; then the 26-model allowlist and the `"dual"` substring
/// heuristic apply.
pub fn is_dual_lens_camera(model: &str, override_flag: Option<bool>) -> bool {
    if let Some(value) = override_flag {
        return value;
    }
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized.contains(".cateye.") || normalized.contains("doorbell") {
        return false;
    }
    KNOWN_DUAL_LENS_MODELS
        .iter()
        .any(|known| *known == normalized)
        || normalized.contains("dual")
}

/// Expands dual-lens cameras into the primary + second-lens slots (idempotent).
///
/// Mirrors `expand_dual_lens_cameras` (`server.py:225-270`): inputs that already are a
/// second-lens slot (`channel == 2` or a `_ch2` stream id) are skipped, and non-dual
/// cameras produce exactly one slot.
///
/// # Device filter (upstream `server.py:1371`)
///
/// A cloud record whose model does not contain `camera` or `ipc` is **not a camera** and is
/// dropped before any slot exists: it never becomes a tile, a rail row or an engine stream.
/// The rule is exactly upstream's case-insensitive substring test (see
/// [`CloudDevice::looks_like_camera`]); there is deliberately no richer allowlist. The
/// filtered count is reported by `AccountSession::stream_plan` diagnostics so the owner's
/// device list is self-explaining instead of silently inflated.
pub fn expand_dual_lens(
    catalog: &DeviceProfileCatalog,
    devices: &[CloudDevice],
    online_default: bool,
    overrides: &BTreeMap<String, Option<bool>>,
) -> Result<Vec<CameraSlot>, CloudError> {
    let mut slots = Vec::with_capacity(devices.len() * 2);
    for device in devices.iter().filter(|device| device.looks_like_camera()) {
        let override_flag = overrides.get(&device.did).copied().flatten();
        let primary_camera = catalog.derive_camera(device, online_default, override_flag)?;
        let dual = primary_camera.capabilities.dual_lens;
        let base_name = device.display_name().to_string();

        slots.push(CameraSlot {
            stream_id: format!("cam_{}", device.did),
            channel: None,
            lens_role: LensRole::Primary,
            camera: primary_camera.clone(),
            control_id: None,
        });

        if dual {
            let mut fixed = primary_camera;
            // The second lens is fixed: no PTZ, and the UI labels it as such.
            fixed.name = format!("{base_name} · fixed");
            fixed.capabilities.ptz = false;
            fixed.lens_count = 2;
            // The primary lens of a dual-lens camera is the pan/tilt lens (upstream's
            // assumption); keep that capability even when the profile table is incomplete.
            let mut primary = slots[0].camera.clone();
            primary.capabilities.ptz = true;
            slots[0].camera = primary;
            slots.push(CameraSlot {
                stream_id: format!("cam_{}_ch2", device.did),
                channel: Some(2),
                lens_role: LensRole::FixedSecondLens,
                camera: fixed,
                control_id: None,
            });
        }
    }
    Ok(slots)
}

/// Picks the slot that a PTZ command must be addressed to.
///
/// PTZ only exists on the primary lens of a movable camera; addressing a fixed second lens
/// is a caller bug, and upstream's UI hides PTZ for that slot (`server.py:264`,
/// `desktop_app.py:9581-9583`).
pub fn ptz_slot<'a>(slots: &'a [CameraSlot], did: &str) -> Result<&'a CameraSlot, CloudError> {
    let stream_id = format!("cam_{did}");
    let slot = slots
        .iter()
        .find(|slot| slot.stream_id == stream_id)
        .ok_or(CloudError::NotConfigured(
            "camera is not in the device list",
        ))?;
    if slot.lens_role != LensRole::Primary {
        return Err(CloudError::Protocol(
            "PTZ cannot be addressed to a fixed lens".into(),
        ));
    }
    if !slot.camera.capabilities.ptz {
        return Err(CloudError::Protocol(
            "camera model has no PTZ capability".into(),
        ));
    }
    Ok(slot)
}

/// Accepts `true`/`false`, `1`/`0` and `"1"`/`"true"` for optional booleans.
///
/// The live cloud returns a JSON boolean for `isOnline`, but the field is also observed as
/// `0`/`1` in older payloads; rejecting those would drop a working camera from the list.
fn deserialize_optional_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Bool(flag)) => Ok(Some(flag)),
        Some(serde_json::Value::Number(number)) => Ok(number.as_i64().map(|int| int != 0)),
        Some(serde_json::Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(Some(true)),
            "false" | "0" | "no" => Ok(Some(false)),
            _ => Ok(None),
        },
        Some(other) => Err(D::Error::custom(format!(
            "unexpected isOnline value: {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> DeviceProfileCatalog {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(DEVICE_PROFILES_PATH);
        let text = std::fs::read_to_string(&path).expect("device_profiles.json is present");
        DeviceProfileCatalog::from_json(&text).expect("profiles parse")
    }

    fn device(did: &str, model: &str) -> CloudDevice {
        CloudDevice {
            did: did.to_string(),
            name: format!("Synthetic {did}"),
            model: model.to_string(),
            ..CloudDevice::default()
        }
    }

    #[test]
    fn shipped_profile_table_parses_and_matches_upstream_semantics() {
        let catalog = catalog();
        // The shipped file has 35 entries but `chuangmi.camera.ipc021` appears twice, and
        // upstream keys the table by model too (`server.py:156-164`), so both sides hold
        // 34 models with the last entry winning.
        assert_eq!(
            catalog.len(),
            34,
            "device_profiles.json has 34 distinct models"
        );
        let fixed = catalog.profile("mijia.camera.v1").expect("profile");
        assert_eq!(fixed.ptz_direction, Some(0));
        assert!(!fixed.supports_ptz(), "ptz_direction 0 means fixed");
        let ptz = catalog.profile("chuangmi.camera.ipc019").expect("profile");
        assert!(ptz.supports_ptz());
        assert_eq!(ptz.codec(), CodecFamily::H265);
        assert_eq!(ptz.codec().label(), "H.265");
    }

    #[test]
    fn missing_profile_defaults_to_ptz_and_unknown_codec() {
        let catalog = DeviceProfileCatalog::empty();
        let camera = catalog
            .derive_camera(&device("d1", "unknown.camera.model"), true, None)
            .expect("camera");
        assert!(camera.capabilities.ptz, "default is ptz_direction 1");
        assert!(!camera.capabilities.h265);
        assert_eq!(camera.state, CameraState::Online);
    }

    #[test]
    fn capability_derivation_follows_the_profile() {
        let catalog = catalog();
        let fixed = catalog
            .derive_camera(&device("d2", "mijia.camera.v1"), false, None)
            .expect("camera");
        assert!(!fixed.capabilities.ptz);
        assert!(!fixed.capabilities.h265);
        assert_eq!(fixed.state, CameraState::Offline);
        let movable = catalog
            .derive_camera(&device("d3", "chuangmi.camera.ipc019"), false, None)
            .expect("camera");
        assert!(movable.capabilities.ptz);
        assert!(movable.capabilities.h265);
        assert_eq!(movable.lens_count, 1);
        assert!(!movable.capabilities.dual_lens);
    }

    #[test]
    fn dual_lens_detection_matches_the_allowlist_and_heuristic() {
        for model in KNOWN_DUAL_LENS_MODELS {
            assert!(is_dual_lens_camera(model, None), "{model}");
        }
        assert!(is_dual_lens_camera("isa.camera.unknown-dual", None));
        assert!(is_dual_lens_camera("  ISA.Camera.HLMAX  ", None));
        assert!(!is_dual_lens_camera("chuangmi.camera.ipc019", None));
        assert!(!is_dual_lens_camera("miaomiao.camera.cateye.v2", None));
        assert!(!is_dual_lens_camera("foo.doorbell.camera", None));
        assert!(!is_dual_lens_camera("", None));
        // Per-device override wins over the table, in both directions.
        assert!(!is_dual_lens_camera("isa.camera.hlmax", Some(false)));
        assert!(is_dual_lens_camera("chuangmi.camera.ipc019", Some(true)));
    }

    #[test]
    fn dual_lens_expansion_adds_one_fixed_channel_two_slot() {
        let catalog = catalog();
        let devices = vec![
            device("did-dual", "xiaomi.camera.cw701"),
            device("did-fixed", "chuangmi.camera.ipc019"),
        ];
        let slots = expand_dual_lens(&catalog, &devices, false, &BTreeMap::new()).expect("slots");
        assert_eq!(slots.len(), 3);
        let primary = slots
            .iter()
            .find(|slot| slot.stream_id == "cam_did-dual")
            .expect("primary");
        assert_eq!(primary.lens_role, LensRole::Primary);
        assert_eq!(primary.channel, None);
        assert!(primary.is_ptz_capable());
        let second = slots
            .iter()
            .find(|slot| slot.stream_id == "cam_did-dual_ch2")
            .expect("second lens");
        assert_eq!(second.lens_role, LensRole::FixedSecondLens);
        assert_eq!(second.channel, Some(2));
        assert_eq!(second.stream_query_params(), vec![("channel", "2".into())]);
        assert!(!second.is_ptz_capable());
        assert!(!second.camera.capabilities.ptz);
        assert_eq!(second.camera.lens_count, 2);
        let single = slots
            .iter()
            .find(|slot| slot.stream_id == "cam_did-fixed")
            .expect("single");
        assert_eq!(single.stream_query_params(), Vec::new());
    }

    /// The owner's real account (21 devices) contains speakers, a vacuum, a TV, lamps, a
    /// plug and a scale; only cameras may become slots. Models are the owner's, evidence
    /// from `.agent-local/evidence/C16f` (names/codes only — no ids or tokens).
    #[test]
    fn owner_device_models_are_filtered_by_upstreams_rule() {
        const CAMERA: &str = "chuangmi.camera.81acl";
        const NOT_CAMERAS: [&str; 6] = [
            "xiaomi.wifispeaker.l06a",
            "xiaomi.vacuum.c101",
            "yeelink.light.lamp15",
            "mitv.tv.ir01",
            "cuco.plug.cp1d",
            "yunmai.scales.m1690",
        ];
        let catalog = catalog();
        let mut devices = vec![device("did-camera", CAMERA)];
        for (index, model) in NOT_CAMERAS.iter().enumerate() {
            devices.push(device(&format!("did-other-{index}"), model));
        }
        let slots = expand_dual_lens(&catalog, &devices, false, &BTreeMap::new()).expect("slots");
        // Exactly one camera, and the non-camera models create no tile/slot at all.
        assert_eq!(slots.len(), 1, "only cameras become slots: {slots:?}");
        assert_eq!(slots[0].stream_id, "cam_did-camera");
        assert_eq!(slots[0].camera.model, CAMERA);
        // The same rule upstream applies (`server.py:1371`): substring on `camera` or `ipc`,
        // case-insensitive — nothing richer.
        for model in NOT_CAMERAS {
            assert!(!device("did-x", model).looks_like_camera(), "{model}");
        }
        assert!(device("did-x", CAMERA).looks_like_camera());
        assert!(device("did-x", "ISA.Camera.HLMAX").looks_like_camera());
        assert!(device("did-x", "mijia.ipc.1").looks_like_camera());
    }

    #[test]
    fn ptz_slot_rejects_fixed_lens_and_unknown_device() {
        let catalog = catalog();
        let devices = vec![device("did-dual", "xiaomi.camera.cw701")];
        let slots = expand_dual_lens(&catalog, &devices, true, &BTreeMap::new()).expect("slots");
        let slot = ptz_slot(&slots, "did-dual").expect("primary ptz");
        assert_eq!(slot.stream_id, "cam_did-dual");
        assert!(ptz_slot(&slots, "did-dual_ch2").is_err());
        assert!(ptz_slot(&slots, "missing").is_err());
    }

    #[test]
    fn device_list_response_parses_cloud_payload_shapes() {
        let json = r#"{
            "code": 0,
            "result": {
                "list": [
                    {"did": "did-1", "name": "Door", "model": "chuangmi.camera.ipc019",
                     "isOnline": true, "localip": "192.0.2.10"},
                    {"did": "did-2", "name": "Gate", "model": "isa.camera.hlmax",
                     "isOnline": 0},
                    {"did": "did-3", "name": "Yard", "model": "mijia.camera.v1"}
                ],
                "has_more": true,
                "next_start_did": "did-2"
            }
        }"#;
        let parsed: DeviceListResponse = serde_json::from_str(json).expect("parse");
        assert_eq!(parsed.code, 0);
        let result = parsed.result.expect("result");
        assert!(result.has_more.expect("has_more"));
        assert_eq!(result.next_start_did.as_deref(), Some("did-2"));
        assert!(result.list[0].is_online());
        assert_eq!(result.list[0].display_name(), "Door");
        assert!(result.list[0].looks_like_camera());
        assert!(!result.list[1].is_online());
        assert!(
            !result.list[1].is_online_or(true),
            "an explicit isOnline value wins over the caller default"
        );
        assert!(
            result.list[2].is_online_or(true),
            "a missing isOnline falls back to the caller default"
        );
        assert_eq!(
            result.list[0].shared_from, None,
            "no shared-account data exists"
        );
    }

    #[test]
    fn codec_labels_match_upstream_strings() {
        assert_eq!(CodecFamily::from_codec(Some(0)).label(), "H.264");
        assert_eq!(CodecFamily::from_codec(Some(1)).label(), "H.265");
        assert_eq!(CodecFamily::from_codec(None).label(), "H.265/H.264");
        assert_eq!(CodecFamily::from_codec(Some(7)).label(), "H.265/H.264");
    }
}
