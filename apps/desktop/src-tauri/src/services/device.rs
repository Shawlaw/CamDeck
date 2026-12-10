//! Device/account service seam (C06 owns the real implementation).
//!
//! The desktop shell never talks to the cloud itself: C06 provides a `DeviceService`
//! implementation backed by the Rust auth/account layer and the ADR-0002 secret store.
//! This module defines the seam, a release placeholder that reports the integration as
//! unavailable, and a feature-gated synthetic implementation used by UI development,
//! component tests and the screenshot harness. The mock is never compiled into a
//! release build (`mock-backend` is opt-in and not a default feature).

use std::sync::Mutex;

use camdeck_micloud::PtzDirection;

use crate::camera_controls::LocalPtz;
use crate::ipc::types::{
    Account, AccountQrPoll, AccountQrStart, AccountSessionStatus, AuthState, CameraState,
    Capabilities, CloudFailure, Component, DataSource, Device, DeviceList, IpcError, IpcResult,
    QrLoginState, Region, UnavailableReason,
};
use crate::services::account::{mock_qr_png, AccountEnginePlan};
use camdeck_security::SecretBytes;

/// One QR long-poll step that has not yet installed a login (camera-controls #36).
///
/// The network half and the account-transition half are separate calls so the shell can
/// keep its account-transition lock out of a long cloud poll: a control submitted during
/// the wait is refused with a typed `busy` instead of queueing behind the poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrPollStep {
    /// The poll produced a public answer; nothing was installed.
    Poll(AccountQrPoll),
    /// The cloud confirmed the scan; `qr_poll_finish` installs it under the transition lock.
    Confirmed,
}

/// Device list, reconnect, account and QR-login commands consumed by the UI.
pub trait DeviceService: Send + Sync {
    /// Provenance of this service's data (`Mock` is shown in the UI).
    fn source(&self) -> DataSource;
    /// Lists devices, optionally forcing a refresh.
    fn list(&self, refresh: bool) -> IpcResult<DeviceList>;
    /// Attempts to bring one device back online.
    fn reconnect(&self, device_id: &str) -> IpcResult<Device>;
    /// Switches the active account.
    fn switch_account(&self, account_id: &str) -> IpcResult<Account>;
    /// Signs the active account out. Never returns tokens.
    fn logout(&self) -> IpcResult<Account>;

    /// Executes one bounded PTZ step or stop for a session-scoped control target.
    fn camera_ptz(
        &self,
        _target: &str,
        _direction: PtzDirection,
        _local: Option<LocalPtz<'_>>,
    ) -> IpcResult<()> {
        Err(not_integrated())
    }
    /// Sets physical power for a session-scoped control target.
    fn camera_power(&self, _target: &str, _on: bool) -> IpcResult<()> {
        Err(not_integrated())
    }

    // ---------------------------------------------------------------- C16 account extension

    /// Current account login state.
    fn session_status(&self) -> IpcResult<AccountSessionStatus> {
        Err(not_integrated())
    }
    /// Creates a QR login session.
    fn qr_start(&self) -> IpcResult<AccountQrStart> {
        Err(not_integrated())
    }
    /// Performs one QR long-poll step **without** installing a confirmed login.
    ///
    /// The default composes [`Self::qr_poll`] so a synchronous service (the synthetic mock)
    /// keeps its one-call behaviour; the real cloud service overrides it with the split
    /// network/transition halves.
    fn qr_poll_begin(&self, session_id: &str) -> IpcResult<QrPollStep> {
        Ok(QrPollStep::Poll(self.qr_poll(session_id)?))
    }
    /// Installs the login confirmed by [`Self::qr_poll_begin`].
    fn qr_poll_finish(&self) -> IpcResult<AccountQrPoll> {
        Err(not_integrated())
    }
    /// Performs one QR long-poll step and installs a confirmed login.
    fn qr_poll(&self, _session_id: &str) -> IpcResult<AccountQrPoll> {
        Err(not_integrated())
    }
    /// Fetches the pending QR PNG (served same-origin by the asset route).
    fn qr_png(&self, _session_id: &str) -> IpcResult<Vec<u8>> {
        Err(not_integrated())
    }
    /// Account material + engine stream registrations for the signed-in account.
    fn engine_plan(&self) -> IpcResult<Option<AccountEnginePlan>> {
        Ok(None)
    }
}

fn not_integrated() -> IpcError {
    IpcError::unavailable(Component::DeviceService, UnavailableReason::NotIntegrated)
}

/// Release placeholder: the device service lands with C06.
#[derive(Debug, Default)]
pub struct UnavailableDeviceService;

impl DeviceService for UnavailableDeviceService {
    fn source(&self) -> DataSource {
        DataSource::Live
    }

    fn list(&self, _refresh: bool) -> IpcResult<DeviceList> {
        Err(IpcError::unavailable(
            Component::DeviceService,
            UnavailableReason::NotIntegrated,
        ))
    }

    fn reconnect(&self, _device_id: &str) -> IpcResult<Device> {
        Err(IpcError::unavailable(
            Component::DeviceService,
            UnavailableReason::NotIntegrated,
        ))
    }

    fn switch_account(&self, _account_id: &str) -> IpcResult<Account> {
        Err(IpcError::unavailable(
            Component::DeviceService,
            UnavailableReason::NotIntegrated,
        ))
    }

    fn logout(&self) -> IpcResult<Account> {
        Err(IpcError::unavailable(
            Component::DeviceService,
            UnavailableReason::NotIntegrated,
        ))
    }
}

// --------------------------------------------------------------------------- mock

/// Scenario for the synthetic device service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockScenario {
    /// Seven synthetic devices with mixed states/capabilities.
    Ready,
    /// Nine online H.264 devices (the C08 live 1/4/9 E2E grid; synthetic only).
    Nine,
    /// Account session expired: re-login required.
    AuthExpired,
    /// No devices returned (empty-state coverage).
    Empty,
    /// Signed out: the login flow starts here (C16 mock E2E).
    SignedOut,
}

impl MockScenario {
    /// Parses the `CAMDECK_MOCK_SCENARIO` development variable.
    pub fn from_env(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("auth_expired") => MockScenario::AuthExpired,
            Some("empty") => MockScenario::Empty,
            Some("nine") => MockScenario::Nine,
            Some("signed_out") => MockScenario::SignedOut,
            _ => MockScenario::Ready,
        }
    }
}

/// Synthetic device service. All names/ids/models are clearly demo values; there is no
/// account, token, camera or network call behind it.
pub struct MockDeviceService {
    state: Mutex<MockState>,
}

#[derive(Debug)]
struct MockState {
    devices: Vec<Device>,
    account: Account,
    reconnect_pending: Vec<String>,
    signed_in: bool,
    qr: Option<MockQr>,
    control_generation: u64,
}

impl MockState {
    fn control_id(&self, device: &Device) -> Option<String> {
        (self.signed_in && self.account.auth_state == AuthState::Valid && !device.shared)
            .then(|| format!("demo-control-{}-{}", self.control_generation, device.id))
    }

    fn project(&self, device: &Device) -> Device {
        let mut device = device.clone();
        device.control_id = self.control_id(&device);
        device
    }

    fn control_device(&self, field: &str, id: &str) -> IpcResult<&Device> {
        if !self.signed_in {
            return Err(IpcError::cloud(CloudFailure::AuthRequired));
        }
        if self.account.auth_state != AuthState::Valid {
            return Err(IpcError::cloud(CloudFailure::AuthExpired));
        }
        self.devices
            .iter()
            .find(|device| self.control_id(device).as_deref() == Some(id))
            .ok_or_else(|| IpcError::invalid(field, "unknown_control_target"))
    }
}

/// Synthetic QR login state machine for the mock service / E2E tests.
#[derive(Debug, Clone)]
struct MockQr {
    session_id: String,
    polls: u32,
}

impl MockDeviceService {
    /// Creates the mock service for one scenario.
    pub fn new(scenario: MockScenario) -> Self {
        let devices = if scenario == MockScenario::Nine {
            demo_devices_nine()
        } else {
            demo_devices()
        };
        let account = demo_account(AuthState::Valid);
        let account = if scenario == MockScenario::AuthExpired {
            demo_account(AuthState::Expired)
        } else {
            account
        };
        let devices = if scenario == MockScenario::Empty {
            Vec::new()
        } else {
            devices
        };
        let signed_in = scenario != MockScenario::SignedOut;
        Self {
            state: Mutex::new(MockState {
                devices,
                account,
                reconnect_pending: vec!["demo-cam-03".to_string(), "demo-cam-04".to_string()],
                signed_in,
                qr: None,
                control_generation: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().expect("mock device service lock")
    }
}

impl DeviceService for MockDeviceService {
    fn source(&self) -> DataSource {
        DataSource::Mock
    }

    fn list(&self, _refresh: bool) -> IpcResult<DeviceList> {
        let state = self.lock();
        if !state.signed_in {
            return Err(IpcError::cloud(CloudFailure::AuthRequired));
        }
        Ok(DeviceList {
            devices: state
                .devices
                .iter()
                .map(|device| state.project(device))
                .collect(),
            account: state.account.clone(),
            fetched_at_ms: 1_765_000_000_000,
            source: DataSource::Mock,
        })
    }
    fn reconnect(&self, device_id: &str) -> IpcResult<Device> {
        crate::ipc::types::validate_id("deviceId", device_id)?;
        let mut state = self.lock();
        if !state.devices.iter().any(|device| device.id == device_id) {
            return Err(IpcError::invalid("deviceId", "unknown"));
        }
        let pending = state.reconnect_pending.iter().any(|id| id == device_id);
        if pending {
            state.reconnect_pending.retain(|id| id != device_id);
        }
        let device = state
            .devices
            .iter_mut()
            .find(|device| device.id == device_id)
            .expect("device existence checked above");
        if pending {
            device.state = CameraState::Online;
        }
        let device = device.clone();
        Ok(state.project(&device))
    }

    fn camera_ptz(
        &self,
        id: &str,
        _direction: PtzDirection,
        _local: Option<LocalPtz<'_>>,
    ) -> IpcResult<()> {
        if !self.lock().control_device("streamId", id)?.capabilities.ptz {
            return Err(IpcError::invalid("streamId", "unsupported_control"));
        }
        Ok(())
    }

    fn camera_power(&self, id: &str, _on: bool) -> IpcResult<()> {
        self.lock().control_device("deviceId", id)?;
        Ok(())
    }

    fn switch_account(&self, account_id: &str) -> IpcResult<Account> {
        crate::ipc::types::validate_id("accountId", account_id)?;
        let mut state = self.lock();
        let account = match account_id {
            "demo-account-01" => demo_account(AuthState::Valid),
            "demo-account-02" => Account {
                account_id: "demo-account-02".to_string(),
                display_name: "Demo account 2".to_string(),
                region: Region::Sg,
                shared_device_count: 0,
                auth_state: AuthState::Valid,
            },
            _ => return Err(IpcError::invalid("accountId", "unknown")),
        };
        state.account = account.clone();
        state.control_generation += 1;
        state.devices = if account_id == "demo-account-01" {
            demo_devices()
        } else {
            demo_devices()
                .into_iter()
                .filter(|device| device.id == "demo-cam-05")
                .collect()
        };
        Ok(account)
    }

    fn logout(&self) -> IpcResult<Account> {
        // Mirrors the C06 contract: a local sign-out clears local state; a server-side
        // revoke cannot be proven here, so the UI must not claim one.
        let mut state = self.lock();
        state.signed_in = false;
        state.qr = None;
        state.devices.clear();
        state.account = Account {
            account_id: "signed-out".to_string(),
            display_name: String::new(),
            region: Region::Cn,
            shared_device_count: 0,
            auth_state: AuthState::SignedOut,
        };
        Ok(state.account.clone())
    }

    fn session_status(&self) -> IpcResult<AccountSessionStatus> {
        let state = self.lock();
        Ok(AccountSessionStatus {
            signed_in: state.signed_in,
            account: state.signed_in.then(|| state.account.clone()),
            region: Some(state.account.region),
        })
    }

    fn qr_start(&self) -> IpcResult<AccountQrStart> {
        let mut state = self.lock();
        // Synthetic session id (never a token, never a real SSO id).
        let session_id = "mock-qr-session-0001".to_string();
        state.qr = Some(MockQr {
            session_id: session_id.clone(),
            polls: 0,
        });
        state.signed_in = false;
        Ok(AccountQrStart {
            qr_png_url: format!("/api/qr/{session_id}.png"),
            session_id,
            expires_at_ms: 1_765_000_240_000,
        })
    }

    fn qr_poll(&self, session_id: &str) -> IpcResult<AccountQrPoll> {
        crate::ipc::types::validate_id("sessionId", session_id)?;
        let mut state = self.lock();
        let Some(qr) = state.qr.as_mut() else {
            return Err(IpcError::invalid("sessionId", "unknown"));
        };
        if qr.session_id != session_id {
            return Err(IpcError::invalid("sessionId", "unknown"));
        }
        qr.polls = qr.polls.saturating_add(1);
        if qr.polls == 1 {
            return Ok(AccountQrPoll {
                state: QrLoginState::Pending,
                failure: None,
                detail: None,
                account: None,
            });
        }
        state.qr = None;
        state.signed_in = true;
        state.account = demo_account(AuthState::Valid);
        state.control_generation += 1;
        Ok(AccountQrPoll {
            state: QrLoginState::Confirmed,
            failure: None,
            detail: None,
            account: Some(state.account.clone()),
        })
    }

    fn qr_png(&self, session_id: &str) -> IpcResult<Vec<u8>> {
        crate::ipc::types::validate_id("sessionId", session_id)?;
        let state = self.lock();
        let pending = state
            .qr
            .as_ref()
            .is_some_and(|qr| qr.session_id == session_id);
        drop(state);
        if !pending {
            return Err(IpcError::cloud(CloudFailure::NotConfigured));
        }
        mock_qr_png()
    }

    fn engine_plan(&self) -> IpcResult<Option<AccountEnginePlan>> {
        let state = self.lock();
        if !state.signed_in {
            return Ok(None);
        }
        // Synthetic account: numeric uid + a clearly synthetic pass token. Stream sources are
        // loopback RTSP so nothing outside the machine is contacted.
        let streams = state
            .devices
            .iter()
            .map(|device| crate::services::account::CameraStreamSource {
                stream_id: device.id.clone(),
                source: format!("rtsp://127.0.0.1:8554/{}", device.id),
            })
            .collect();
        Ok(Some(AccountEnginePlan {
            user_id: "1000000001".to_string(),
            pass_token: std::sync::Arc::new(SecretBytes::from_utf8("V1:mock-pass-token").map_err(
                |_| IpcError::Internal {
                    reason: "mock_pass_token".to_string(),
                },
            )?),
            streams,
            diagnostics: None,
        }))
    }
}

/// Synthetic account; no real account or token exists.
pub fn demo_account(auth_state: AuthState) -> Account {
    Account {
        account_id: "demo-account-01".to_string(),
        display_name: "Demo account".to_string(),
        region: Region::Cn,
        shared_device_count: 1,
        auth_state,
    }
}

/// Nine online H.264 devices for the C08 live 1/4/9 E2E (synthetic; data source = mock).
///
/// The ids match the engine stream ids the shell registers from
/// `CAMDECK_E2E_STREAMS`, so the renderer opens a real loopback playback session per tile.
/// This is a development/evidence scenario only; release builds never select it.
pub fn demo_devices_nine() -> Vec<Device> {
    let base = demo_devices()
        .into_iter()
        .find(|device| device.id == "demo-cam-01")
        .expect("demo-cam-01 fixture exists");
    (1..=9)
        .map(|index| {
            let mut device = base.clone();
            device.id = format!("demo-cam-{index:02}");
            device.name = format!("Demo camera {index:02}");
            device.model = "demo.camera.h264".to_string();
            device.state = CameraState::Online;
            device.capabilities.h265 = false;
            device.capabilities.dual_lens = false;
            device
        })
        .collect()
}

/// Seven synthetic devices that cover the UI states and capability gates.
///
/// * `demo-cam-01` online, full controls
/// * `demo-cam-02` online, dual lens
/// * `demo-cam-03` offline (reconnect path)
/// * `demo-cam-04` error (retry path)
/// * `demo-cam-05` online, H.265 (must render the explicit unsupported state, ADR-0004)
/// * `demo-cam-06` online, shared from another account (badge, no PTZ)
/// * `demo-cam-07` online, snapshot/recording
// C17 gate: the fixture is built by pushing seven `Device`s in sequence; Clippy 1.95 flags
// "push immediately after creation". Rewriting the whole literal would be a large unrelated
// diff, so the lint is allowed here with the reason recorded.
#[allow(clippy::vec_init_then_push)]
pub fn demo_devices() -> Vec<Device> {
    let mut devices = Vec::new();
    devices.push(Device {
        id: "demo-cam-01".to_string(),
        control_id: None,
        name: "Demo camera A".to_string(),
        model: "demo.camera.h264".to_string(),
        state: CameraState::Online,
        capabilities: Capabilities {
            ptz: true,
            audio: true,
            snapshot: true,
            recording: true,
            sd_playback: true,
            ..Capabilities::default()
        },
        lens_count: 1,
        shared: false,
    });
    devices.push(Device {
        id: "demo-cam-02".to_string(),
        control_id: None,
        name: "Demo camera B".to_string(),
        model: "demo.camera.dual".to_string(),
        state: CameraState::Online,
        capabilities: Capabilities {
            dual_lens: true,
            audio: true,
            snapshot: true,
            ..Capabilities::default()
        },
        lens_count: 2,
        shared: false,
    });
    devices.push(Device {
        id: "demo-cam-03".to_string(),
        control_id: None,
        name: "Demo camera C".to_string(),
        model: "demo.camera.h264".to_string(),
        state: CameraState::Offline,
        capabilities: Capabilities {
            ptz: true,
            audio: true,
            ..Capabilities::default()
        },
        lens_count: 1,
        shared: false,
    });
    devices.push(Device {
        id: "demo-cam-04".to_string(),
        control_id: None,
        name: "Demo camera D".to_string(),
        model: "demo.camera.h264".to_string(),
        state: CameraState::Error,
        capabilities: Capabilities {
            audio: true,
            snapshot: true,
            ..Capabilities::default()
        },
        lens_count: 1,
        shared: false,
    });
    devices.push(Device {
        id: "demo-cam-05".to_string(),
        control_id: None,
        name: "Demo camera E (H.265)".to_string(),
        model: "demo.camera.h265".to_string(),
        state: CameraState::Online,
        capabilities: Capabilities {
            h265: true,
            audio: true,
            sd_playback: true,
            snapshot: true,
            ..Capabilities::default()
        },
        lens_count: 1,
        shared: false,
    });
    devices.push(Device {
        id: "demo-cam-06".to_string(),
        control_id: None,
        name: "Demo doorbell F".to_string(),
        model: "demo.doorbell".to_string(),
        state: CameraState::Online,
        capabilities: Capabilities {
            audio: true,
            snapshot: true,
            ..Capabilities::default()
        },
        lens_count: 1,
        shared: true,
    });
    devices.push(Device {
        id: "demo-cam-07".to_string(),
        control_id: None,
        name: "Demo camera G".to_string(),
        model: "demo.camera.h264".to_string(),
        state: CameraState::Online,
        capabilities: Capabilities {
            ptz: true,
            audio: true,
            sd_playback: true,
            snapshot: true,
            recording: true,
            ..Capabilities::default()
        },
        lens_count: 1,
        shared: false,
    });
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_service_reports_typed_error() {
        let service = UnavailableDeviceService;
        assert_eq!(service.source(), DataSource::Live);
        for result in [
            service.list(true).map(|_| ()),
            service.reconnect("demo-cam-01").map(|_| ()),
            service.switch_account("demo-account-01").map(|_| ()),
            service.logout().map(|_| ()),
        ] {
            assert_eq!(
                result,
                Err(IpcError::unavailable(
                    Component::DeviceService,
                    UnavailableReason::NotIntegrated
                ))
            );
        }
    }

    #[cfg(feature = "mock-backend")]
    #[test]
    fn mock_lists_synthetic_devices_and_states() {
        let service = MockDeviceService::new(MockScenario::Ready);
        let list = service.list(false).expect("list");
        assert_eq!(list.source, DataSource::Mock);
        assert_eq!(list.devices.len(), 7);
        assert!(list.devices.iter().any(|d| d.state == CameraState::Offline));
        assert!(list.devices.iter().any(|d| d.state == CameraState::Error));
        assert!(list.devices.iter().any(|d| d.capabilities.dual_lens));
        assert!(list.devices.iter().any(|d| d.shared));
        assert_eq!(service.source(), DataSource::Mock);
    }

    #[cfg(feature = "mock-backend")]
    #[test]
    fn mock_reconnect_recovers_offline_device_once() {
        let service = MockDeviceService::new(MockScenario::Ready);
        let device = service.reconnect("demo-cam-03").expect("reconnect");
        assert_eq!(device.state, CameraState::Online);
        // Already recovered: remains online, no error.
        let again = service.reconnect("demo-cam-03").expect("reconnect again");
        assert_eq!(again.state, CameraState::Online);
        assert!(matches!(
            service.reconnect("nope").unwrap_err(),
            IpcError::InvalidArgument { .. }
        ));
    }

    #[cfg(feature = "mock-backend")]
    #[test]
    fn mock_account_switch_and_logout_are_typed() {
        let service = MockDeviceService::new(MockScenario::Ready);
        let account = service.switch_account("demo-account-02").expect("switch");
        assert_eq!(account.account_id, "demo-account-02");
        assert_eq!(service.list(false).unwrap().devices.len(), 1);
        let signed_out = service.logout().expect("logout");
        assert_eq!(signed_out.auth_state, AuthState::SignedOut);
        assert!(service.list(false).unwrap().devices.is_empty());
        assert!(service.switch_account("unknown-account").is_err());
    }

    #[cfg(feature = "mock-backend")]
    #[test]
    fn mock_scenarios_cover_expiry_and_empty() {
        let expired = MockDeviceService::new(MockScenario::AuthExpired);
        assert_eq!(
            expired.list(false).unwrap().account.auth_state,
            AuthState::Expired
        );
        let empty = MockDeviceService::new(MockScenario::Empty);
        assert!(empty.list(false).unwrap().devices.is_empty());
        assert_eq!(
            MockScenario::from_env(Some("auth_expired")),
            MockScenario::AuthExpired
        );
        assert_eq!(MockScenario::from_env(None), MockScenario::Ready);
    }
}
