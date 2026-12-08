//! Real account/device service on top of `crates/micloud` (C16).
//!
//! The shell's control API never talks to the cloud directly: [`CloudAccountService`] owns
//! one [`camdeck_micloud::AccountSession`] and bridges its async API to the synchronous
//! `DeviceService` seam with a private Tokio runtime (the same pattern the engine
//! supervisor uses).
//!
//! # Security properties
//!
//! * The credential set lives only in the OS secret store; this module never formats a
//!   token, never puts one in an [`IpcError`] and never returns one from a command.
//! * [`AccountEnginePlan`] carries the pass token as [`Arc<SecretBytes>`] (redacted `Debug`,
//!   zeroized on drop). Only the engine supervisor consumes it, and it renders it into the
//!   in-memory engine YAML on the inherited pipe.
//! * Cloud failures become typed [`IpcError::Cloud`] codes; the UI localizes them. Raw
//!   cloud messages, URLs and account ids never cross the control API.
//! * The region is fixed to the session's configured region (default `cn`, matching
//!   upstream's default); a wrong region surfaces as a typed cloud error, never an empty
//!   list.

use std::sync::Arc;

use camdeck_micloud::{
    AccountSession, CameraSlot, CloudError, QrLoginState as CloudQrState, Region,
};
use camdeck_security::SecretBytes;

use crate::ipc::types::{
    Account, AccountQrPoll, AccountQrStart, AccountSessionStatus, AuthState, CameraState,
    Capabilities, CloudFailure, DataSource, Device, DeviceList, IpcError, IpcResult,
    QrFailureReason, QrLoginState,
};
use crate::services::device::DeviceService;
use crate::services::qr_image;

/// One engine stream registration produced from the cloud device list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraStreamSource {
    /// Engine stream id (`cam_<did>` / `cam_<did>_ch2`).
    pub stream_id: String,
    /// `xiaomi://` source (no token; the token travels in the engine `xiaomi:` section).
    pub source: String,
}

/// The account material the engine needs to pull the signed-in account's cameras.
#[derive(Clone)]
pub struct AccountEnginePlan {
    /// Xiaomi account id (numeric, as the engine's `xiaomi:` section requires).
    pub user_id: String,
    /// Account pass token for the engine `xiaomi:` section.
    pub pass_token: Arc<SecretBytes>,
    /// Stream registrations.
    pub streams: Vec<CameraStreamSource>,
}

impl std::fmt::Debug for AccountEnginePlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountEnginePlan")
            .field("user_id", &"<redacted>")
            .field("pass_token", &"<redacted>")
            .field("streams", &self.streams.len())
            .finish()
    }
}

/// Real cloud-backed device/account service.
pub struct CloudAccountService {
    session: Arc<AccountSession>,
    runtime: tokio::runtime::Runtime,
}

impl CloudAccountService {
    /// Creates the service around one account session.
    pub fn new(session: AccountSession) -> IpcResult<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|_| IpcError::Internal {
                reason: "account_runtime".to_string(),
            })?;
        Ok(Self {
            session: Arc::new(session),
            runtime,
        })
    }

    /// The underlying session (startup restore + tests).
    pub fn session(&self) -> &Arc<AccountSession> {
        &self.session
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Restores the last signed-in account from the OS secret store at startup.
    ///
    /// Returns `Ok(None)` for a clean first run (or a stale marker, which is deleted).
    pub fn restore(&self) -> IpcResult<Option<Account>> {
        let restored = self
            .block_on(self.session.restore())
            .map_err(ipc_from_cloud)?;
        Ok(restored.map(|account| {
            let status = self.session.status();
            map_account(
                &account.account_id,
                account.region,
                if status.signed_in {
                    AuthState::Valid
                } else {
                    AuthState::Expired
                },
            )
        }))
    }
}

/// Maps a cloud failure to the typed control-API error (never the server text).
pub fn ipc_from_cloud(error: CloudError) -> IpcError {
    use camdeck_micloud::ErrorClass;
    let reason = match error.class() {
        ErrorClass::Network => CloudFailure::Network,
        ErrorClass::Timeout => CloudFailure::Timeout,
        ErrorClass::Tls | ErrorClass::Server => CloudFailure::Upstream,
        ErrorClass::RateLimited => CloudFailure::RateLimited,
        ErrorClass::AuthExpired => CloudFailure::AuthExpired,
        ErrorClass::Protocol => CloudFailure::Protocol,
        ErrorClass::InvalidCredentials
        | ErrorClass::PermissionDenied
        | ErrorClass::Client
        | ErrorClass::Rejected
        | ErrorClass::CaptchaRequired
        | ErrorClass::TwoFactorRequired
        | ErrorClass::QrExpired => CloudFailure::Rejected,
        ErrorClass::NotConfigured => match &error {
            CloudError::Secret(_) => CloudFailure::SecretStore,
            _ => CloudFailure::NotConfigured,
        },
    };
    IpcError::Cloud { reason }
}

/// Maps the protocol region to the wire region.
fn map_region(region: Region) -> crate::ipc::types::Region {
    use crate::ipc::types::Region as WireRegion;
    match region {
        Region::Cn => WireRegion::Cn,
        Region::De => WireRegion::De,
        Region::I2 => WireRegion::I2,
        Region::I3 => WireRegion::I3,
        Region::Ru => WireRegion::Ru,
        Region::Sg => WireRegion::Sg,
        Region::Tw => WireRegion::Tw,
        Region::Us => WireRegion::Us,
    }
}

fn map_qr_state(state: CloudQrState) -> QrLoginState {
    match state {
        CloudQrState::Pending => QrLoginState::Pending,
        CloudQrState::Scanned => QrLoginState::Scanned,
        CloudQrState::Confirmed => QrLoginState::Confirmed,
        CloudQrState::Expired => QrLoginState::Expired,
        CloudQrState::Failed => QrLoginState::Failed,
    }
}

fn map_qr_failure(failure: camdeck_micloud::QrFailureReason) -> QrFailureReason {
    use camdeck_micloud::QrFailureReason as Cloud;
    match failure {
        Cloud::Network => QrFailureReason::Network,
        Cloud::Timeout => QrFailureReason::Timeout,
        Cloud::Rejected => QrFailureReason::Rejected,
        Cloud::RateLimited => QrFailureReason::RateLimited,
        Cloud::Upstream => QrFailureReason::Upstream,
        Cloud::Protocol => QrFailureReason::Protocol,
        Cloud::SecretStore => QrFailureReason::SecretStore,
        Cloud::NotConfigured => QrFailureReason::NotConfigured,
    }
}

/// Builds the typed account projection.
fn map_account(account_id: &str, region: Region, auth_state: AuthState) -> Account {
    Account {
        account_id: account_id.to_string(),
        display_name: String::new(),
        region: map_region(region),
        shared_device_count: 0,
        auth_state,
    }
}

/// Maps one camera slot to the UI device model.
pub fn map_slot(slot: &CameraSlot) -> Device {
    let camera = &slot.camera;
    let state = match camera.state {
        camdeck_core::CameraState::Loading => CameraState::Loading,
        camdeck_core::CameraState::Online => CameraState::Online,
        camdeck_core::CameraState::Offline => CameraState::Offline,
        camdeck_core::CameraState::Error => CameraState::Error,
    };
    Device {
        id: slot.stream_id.clone(),
        name: if camera.name.trim().is_empty() {
            camera.model.clone()
        } else {
            camera.name.clone()
        },
        model: camera.model.clone(),
        state,
        capabilities: Capabilities {
            ptz: camera.capabilities.ptz,
            dual_lens: camera.capabilities.dual_lens,
            sd_playback: camera.capabilities.sd_playback,
            audio: camera.capabilities.audio,
            talk: camera.capabilities.talk,
            h265: camera.capabilities.h265,
            snapshot: camera.capabilities.snapshot,
            recording: camera.capabilities.recording,
        },
        lens_count: camera.lens_count,
        shared: camera.shared_from.is_some(),
    }
}

/// Builds the engine plan from the cached cloud records.
/// (Projection lives in `AccountSession::stream_plan`; this module only maps its result.)

impl DeviceService for CloudAccountService {
    fn source(&self) -> DataSource {
        DataSource::Live
    }

    fn list(&self, refresh: bool) -> IpcResult<DeviceList> {
        let snapshot = self
            .block_on(self.session.devices(refresh))
            .map_err(ipc_from_cloud)?;
        let status = self.session.status();
        let account = status
            .account
            .as_ref()
            .ok_or_else(|| IpcError::cloud(CloudFailure::AuthRequired))?;
        let auth_state = if status.expired {
            AuthState::Expired
        } else if status.signed_in {
            AuthState::Valid
        } else {
            AuthState::SignedOut
        };
        let shared = snapshot
            .devices
            .iter()
            .filter(|device| device.shared_from.is_some())
            .count();
        let mut account_dto = map_account(&account.account_id, account.region, auth_state);
        account_dto.shared_device_count = u32::try_from(shared).unwrap_or(u32::MAX);
        Ok(DeviceList {
            devices: snapshot.slots.iter().map(map_slot).collect(),
            account: account_dto,
            fetched_at_ms: u64::try_from(snapshot.fetched_at_ms).unwrap_or(0),
            source: DataSource::Live,
        })
    }

    fn reconnect(&self, device_id: &str) -> IpcResult<Device> {
        let slot = self
            .block_on(self.session.reconnect(device_id))
            .map_err(ipc_from_cloud)?;
        Ok(map_slot(&slot))
    }

    fn switch_account(&self, account_id: &str) -> IpcResult<Account> {
        let account = self
            .block_on(self.session.switch_account(account_id))
            .map_err(ipc_from_cloud)?;
        Ok(map_account(
            &account.account_id,
            account.region,
            AuthState::Valid,
        ))
    }

    fn logout(&self) -> IpcResult<Account> {
        self.block_on(self.session.logout())
            .map_err(ipc_from_cloud)?;
        let _ = self.session.region();
        Ok(Account {
            account_id: "signed-out".to_string(),
            display_name: String::new(),
            region: map_region(self.session.region()),
            shared_device_count: 0,
            auth_state: AuthState::SignedOut,
        })
    }

    fn session_status(&self) -> IpcResult<AccountSessionStatus> {
        let status = self.session.status();
        let auth = status.account.as_ref().map(|account| {
            let auth_state = if status.expired {
                AuthState::Expired
            } else if status.signed_in {
                AuthState::Valid
            } else {
                AuthState::SignedOut
            };
            map_account(&account.account_id, account.region, auth_state)
        });
        Ok(AccountSessionStatus {
            signed_in: status.signed_in,
            account: auth,
            region: Some(map_region(self.session.region())),
        })
    }

    fn qr_start(&self) -> IpcResult<AccountQrStart> {
        let start = self
            .block_on(self.session.start_qr())
            .map_err(ipc_from_cloud)?;
        Ok(AccountQrStart {
            qr_png_url: format!("/api/qr/{}.png", start.session_id),
            session_id: start.session_id,
            expires_at_ms: start.expires_at_ms,
        })
    }

    fn qr_poll(&self, session_id: &str) -> IpcResult<AccountQrPoll> {
        let poll = self
            .block_on(self.session.poll_qr(session_id))
            .map_err(ipc_from_cloud)?;
        let account = poll.account.as_ref().map(|account| {
            let status = self.session.status();
            map_account(
                &account.account_id,
                account.region,
                if status.signed_in {
                    AuthState::Valid
                } else {
                    AuthState::Expired
                },
            )
        });
        Ok(AccountQrPoll {
            state: map_qr_state(poll.state),
            failure: poll.failure.map(map_qr_failure),
            // C16c: redacted, names-only payload-shape detail (never a token/user id).
            detail: poll.detail,
            account,
        })
    }

    fn qr_png(&self, session_id: &str) -> IpcResult<Vec<u8>> {
        self.block_on(self.session.qr_png(session_id))
            .map_err(ipc_from_cloud)
    }

    fn engine_plan(&self) -> IpcResult<Option<AccountEnginePlan>> {
        // Populate the device cache first so a fresh login can register streams.
        if self
            .session
            .stream_plan()
            .map_err(ipc_from_cloud)?
            .is_none()
        {
            let _ = self.block_on(self.session.devices(false));
        }
        let Some(plan) = self.session.stream_plan().map_err(ipc_from_cloud)? else {
            return Ok(None);
        };
        Ok(Some(AccountEnginePlan {
            user_id: plan.account_id,
            pass_token: plan.pass_token,
            streams: plan
                .streams
                .into_iter()
                .map(|stream| CameraStreamSource {
                    stream_id: stream.stream_id,
                    source: stream.source,
                })
                .collect(),
        }))
    }
}

/// Encodes the synthetic mock QR image (used by the feature-gated mock service).
pub fn mock_qr_png() -> IpcResult<Vec<u8>> {
    qr_image::mock_login_qr_png().map_err(|_| IpcError::Internal {
        reason: "mock_qr_png".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use camdeck_micloud::QrFailureReason as CloudReason;

    #[test]
    fn cloud_errors_map_to_typed_codes() {
        assert_eq!(
            ipc_from_cloud(CloudError::Timeout),
            IpcError::cloud(CloudFailure::Timeout)
        );
        assert_eq!(
            ipc_from_cloud(CloudError::AuthExpired),
            IpcError::cloud(CloudFailure::AuthExpired)
        );
        assert_eq!(
            ipc_from_cloud(CloudError::Secret(
                camdeck_security::SecretError::Unsupported
            )),
            IpcError::cloud(CloudFailure::SecretStore)
        );
        assert_eq!(
            ipc_from_cloud(CloudError::NotConfigured("x")),
            IpcError::cloud(CloudFailure::NotConfigured)
        );
        assert_eq!(
            ipc_from_cloud(CloudError::RateLimited { retry_after: None }),
            IpcError::cloud(CloudFailure::RateLimited)
        );
    }

    #[test]
    fn qr_failures_map_to_typed_codes() {
        assert_eq!(
            map_qr_failure(CloudReason::SecretStore),
            QrFailureReason::SecretStore
        );
        assert_eq!(
            map_qr_failure(CloudReason::Network),
            QrFailureReason::Network
        );
        // C16c: an incomplete confirm payload is a protocol failure, and a finished session
        // is a timeout ("scan again") — `not_configured` is reserved for missing components.
        assert_eq!(
            map_qr_failure(CloudReason::Protocol),
            QrFailureReason::Protocol
        );
        assert_eq!(
            map_qr_failure(CloudReason::Timeout),
            QrFailureReason::Timeout
        );
        assert_eq!(
            map_qr_failure(CloudReason::NotConfigured),
            QrFailureReason::NotConfigured
        );
        assert_eq!(
            map_qr_state(CloudQrState::Confirmed),
            QrLoginState::Confirmed
        );
        assert_eq!(map_qr_state(CloudQrState::Expired), QrLoginState::Expired);
    }

    #[test]
    fn plan_debug_is_redacted() {
        let plan = AccountEnginePlan {
            user_id: "1234567890".to_string(),
            pass_token: Arc::new(SecretBytes::from_utf8("V1:secret-token").expect("secret")),
            streams: Vec::new(),
        };
        let debug = format!("{plan:?}");
        assert!(!debug.contains("V1:secret-token"), "{debug}");
        assert!(!debug.contains("1234567890"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }
}
