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

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use camdeck_engine::StreamRegistration;

use camdeck_micloud::{
    AccountSession, CameraControlTarget, CameraSlot, CloudError, ErrorClass, PtzDirection,
    QrLoginPoll, QrLoginState as CloudQrState, QrPollStep as CloudQrPollStep, Region,
    StreamPlanDiagnostics,
};
use camdeck_security::SecretBytes;

use crate::camera_controls::{self, ControlGate, ControlPermit, LocalPtz};
use crate::ipc::types::{
    Account, AccountQrPoll, AccountQrStart, AccountSessionStatus, AuthState, CameraControlFailure,
    CameraState, Capabilities, CloudFailure, DataSource, Device, DeviceList, IpcError, IpcResult,
    QrFailureReason, QrLoginState,
};
use crate::sd::{registered_sd_channels, SdChannel};
use crate::services::device::{DeviceService, QrPollStep};
use crate::services::device_diagnostics;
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
    /// Names/codes-only build summary (total/filtered/built/skipped + reasons) for the
    /// startup diagnostic. `None` for synthetic (mock) plans, which do not have a cloud
    /// device list to summarise.
    pub diagnostics: Option<StreamPlanDiagnostics>,
}

impl std::fmt::Debug for AccountEnginePlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountEnginePlan")
            .field("user_id", &"<redacted>")
            .field("pass_token", &"<redacted>")
            .field("streams", &self.streams.len())
            .field("diagnostics", &self.diagnostics)
            .finish()
    }
}

/// Real cloud-backed device/account service.
pub struct CloudAccountService {
    session: Arc<AccountSession>,
    runtime: tokio::runtime::Runtime,
    control_gate: ControlGate,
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
            control_gate: ControlGate::default(),
        })
    }

    /// The underlying session (startup restore + tests).
    pub fn session(&self) -> &Arc<AccountSession> {
        &self.session
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Resolves one opaque control target and claims the device for the operation.
    ///
    /// The target is bound to the currently signed-in account's own cached device list
    /// (`camera_control_target`), so the renderer's id is the only input. A stale cache is
    /// refreshed (bounded) before any send; a refresh failure is a typed refusal, never a
    /// guess. The returned permit holds the per-device in-flight claim and releases it on
    /// drop, including error paths.
    async fn permit_camera_control<'a>(
        &'a self,
        id: &str,
        ptz: bool,
    ) -> IpcResult<(CameraControlTarget<'a>, ControlPermit<'a>)> {
        let field = if ptz { "streamId" } else { "deviceId" };
        let resolve = || {
            self.session
                .camera_control_target(id, ptz)
                .map_err(|error| camera_controls::denied(field, error))
        };
        let mut target = resolve()?;
        let device = target.stream_id().to_string();
        let Some(permit) = self.control_gate.begin(&device) else {
            return Err(camera_controls::failure(CameraControlFailure::Busy));
        };
        if target.needs_refresh() {
            match tokio::time::timeout(Duration::from_secs(3), self.session.devices(false)).await {
                Ok(Ok(_)) => target = resolve()?,
                Ok(Err(error)) if error.class() == ErrorClass::AuthExpired => {
                    return Err(IpcError::cloud(CloudFailure::AuthExpired));
                }
                _ => {
                    return Err(camera_controls::failure(
                        CameraControlFailure::RefreshRequired,
                    ));
                }
            }
        }
        Ok((target, permit))
    }

    /// Maps one cloud QR answer to the wire DTO (account auth state included).
    fn map_qr_poll(&self, poll: QrLoginPoll) -> AccountQrPoll {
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
        AccountQrPoll {
            state: map_qr_state(poll.state),
            failure: poll.failure.map(map_qr_failure),
            // C16c: redacted, names-only payload-shape detail (never a token/user id).
            detail: poll.detail,
            account,
        }
    }

    fn sd_channels(&self) -> BTreeMap<String, SdChannel> {
        // The plan uses the same cached account data as the device list. Its Xiaomi
        // registrations determine where a timeline query is allowed; card presence is
        // only known after the device answers.
        let Ok(Some(plan)) = self.session.stream_plan() else {
            return BTreeMap::new();
        };
        let registrations = plan
            .streams
            .into_iter()
            .filter_map(|stream| StreamRegistration::xiaomi(stream.stream_id, stream.source).ok())
            .collect::<Vec<_>>();
        registered_sd_channels(&registrations)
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

/// Maps a cloud failure to the typed control-API error.
///
/// C16d: a **business rejection** keeps its Xiaomi code and (bounded, sanitized) server
/// message. The live defect was that this mapping collapsed every rejection into a
/// code-less `cloud/rejected`, so neither the owner nor the diagnostics could see why
/// Xiaomi refused `device_list`. The class mapping itself is unchanged; only the evidence
/// that was already available is carried through.
///
/// C16e: when the bounded authentication recovery ran, its names/codes-only summary rides
/// along in the IPC `detail`. `70016` with an empty message does not say whether we refreshed,
/// which token source was in play, or whether the replay changed anything — so those answers
/// travel with the failure instead of being inferable only from a log file.
pub fn ipc_from_cloud(error: CloudError) -> IpcError {
    use camdeck_micloud::ErrorClass;
    let recovery = error.auth_recovery().map(|evidence| evidence.summary());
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
    match error.rejection() {
        // A business refusal: keep the number and (bounded) server message.
        Some(rejection) => {
            let mut failure = IpcError::cloud_rejected(reason, rejection.code, rejection.message);
            attach_recovery(&mut failure, recovery);
            failure
        }
        // A rejected stored token carries an SSO code but no server message: keep the code,
        // because it tells the owner *why* the token was refused (the live finding).
        None => match error.business_code() {
            Some(code) => {
                let mut failure = IpcError::Cloud {
                    reason,
                    cloud_class: Some(error.class().as_str().to_string()),
                    cloud_code: Some(code),
                    message: None,
                    auth_recovery: None,
                };
                attach_recovery(&mut failure, recovery);
                failure
            }
            // Everything else keeps its own fine-grained class so `rejected` is not a dead
            // end: a 403 ("check the region") and a plain 4xx are different verdicts that
            // would otherwise render identically.
            None => {
                let mut failure = IpcError::cloud_classified(reason, error.class().as_str());
                attach_recovery(&mut failure, recovery);
                failure
            }
        },
    }
}

/// Attaches the recovery summary to a cloud failure, when one is present (C16e).
fn attach_recovery(error: &mut IpcError, recovery: Option<String>) {
    if let (IpcError::Cloud { auth_recovery, .. }, Some(summary)) = (error, recovery) {
        *auth_recovery = Some(summary);
    }
}

/// Appends one redacted line describing a cloud failure to the device-list diagnostics log.
///
/// C16d: the IPC detail is what the UI shows, but a value the user cannot copy is not
/// evidence. This writes the same information (class, business code, bounded message) to
/// `%APPDATA%\io.camdeckfork.desktop\device-diagnostics.log`, rotated once at 256 KiB.
///
/// Nothing secret can reach it: the line is built only from the error class, a numeric
/// code and the sanitized message; no token, `ssecurity`, cookie or account id is
/// available on this path (the snapshot/plan types do not carry them here).
pub fn record_device_failure(error: &CloudError) {
    let line = format_device_failure_line(error);
    device_diagnostics::append(&line);
}

/// Builds the names/codes-only diagnostics line for a cloud failure.
///
/// C16e adds the bounded-recovery evidence when it exists: `70016` with an empty message says
/// nothing on its own, and "we refreshed, the new token was refused too" is a different verdict
/// from "we never refreshed". Both are still only a class, a numeric code, a source *name* and
/// two outcome words — never a token, `ssecurity`, cookie or account id.
pub fn format_device_failure_line(error: &CloudError) -> String {
    let class = error.class().as_str();
    let recovery = error
        .auth_recovery()
        .map(|evidence| format!(" {}", evidence.summary()))
        .unwrap_or_default();
    match error.rejection() {
        Some(rejection) => format!(
            "stage=device_list class={class} cloud_code={} message={:?}{recovery}",
            rejection.code, rejection.message
        ),
        None => format!(
            "stage=device_list class={class} cloud_code={} message=\"\"{recovery}",
            error
                .business_code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string())
        ),
    }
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
fn map_slot(slot: &CameraSlot, sd_channels: &BTreeMap<String, SdChannel>) -> Device {
    let camera = &slot.camera;
    let sd_playback = matches!(
        (slot.channel, sd_channels.get(&slot.stream_id)),
        (None, Some(SdChannel::Primary)) | (Some(2), Some(SdChannel::Second))
    );
    let state = match camera.state {
        camdeck_core::CameraState::Loading => CameraState::Loading,
        camdeck_core::CameraState::Online => CameraState::Online,
        camdeck_core::CameraState::Offline => CameraState::Offline,
        camdeck_core::CameraState::Error => CameraState::Error,
    };
    Device {
        id: slot.stream_id.clone(),
        control_id: slot.control_id.clone(),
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
            sd_playback,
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
        let snapshot = self.block_on(self.session.devices(refresh)).map_err(|error| {
            // C16d: write the redacted reason to the device diagnostics log *before* mapping
            // it, so a refusal survives even when the user cannot copy from the UI.
            record_device_failure(&error);
            ipc_from_cloud(error)
        })?;
        let status = &snapshot.status;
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
        let sd_channels = self.sd_channels();
        Ok(DeviceList {
            devices: snapshot
                .slots
                .iter()
                .map(|slot| map_slot(slot, &sd_channels))
                .collect(),
            account: account_dto,
            fetched_at_ms: u64::try_from(snapshot.fetched_at_ms).unwrap_or(0),
            source: DataSource::Live,
        })
    }

    fn reconnect(&self, device_id: &str) -> IpcResult<Device> {
        let slot = self
            .block_on(self.session.reconnect(device_id))
            .map_err(ipc_from_cloud)?;
        Ok(map_slot(&slot, &self.sd_channels()))
    }

    fn camera_ptz(
        &self,
        id: &str,
        direction: PtzDirection,
        local: Option<LocalPtz<'_>>,
    ) -> IpcResult<()> {
        self.block_on(async {
            let (target, _permit) = self.permit_camera_control(id, true).await?;
            if let Some(local) = local {
                if local.step(&target, direction).await? {
                    return Ok(());
                }
            }
            target
                .ptz_step(direction)
                .await
                .map_err(camera_controls::from_cloud)
        })
    }

    fn camera_power(&self, id: &str, on: bool) -> IpcResult<()> {
        self.block_on(async {
            let (target, _permit) = self.permit_camera_control(id, false).await?;
            target
                .set_power(on)
                .await
                .map_err(camera_controls::from_cloud)
        })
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
        match self.qr_poll_begin(session_id)? {
            QrPollStep::Poll(poll) => Ok(poll),
            QrPollStep::Confirmed => self.qr_poll_finish(),
        }
    }

    fn qr_poll_begin(&self, session_id: &str) -> IpcResult<QrPollStep> {
        let step = self
            .block_on(self.session.poll_qr_begin(session_id))
            .map_err(ipc_from_cloud)?;
        Ok(match step {
            CloudQrPollStep::Poll(poll) => QrPollStep::Poll(self.map_qr_poll(poll)),
            CloudQrPollStep::Confirmed => QrPollStep::Confirmed,
        })
    }

    fn qr_poll_finish(&self) -> IpcResult<AccountQrPoll> {
        // The account install (secret-store write, marker, in-memory session) happens here;
        // the shell calls this under its account-transition lock.
        let poll = self
            .block_on(self.session.finish_qr_login())
            .map_err(ipc_from_cloud)?;
        Ok(self.map_qr_poll(poll))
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
            diagnostics: Some(plan.diagnostics),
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
        // Every cloud failure carries its fine-grained class now (C16d); the coarse `reason`
        // is what these assertions pin, so existing UI copy keeps working.
        let coarse = |error: CloudError| match ipc_from_cloud(error) {
            IpcError::Cloud { reason, .. } => reason,
            other => panic!("expected a cloud error, got {other:?}"),
        };
        assert_eq!(coarse(CloudError::Timeout), CloudFailure::Timeout);
        assert_eq!(coarse(CloudError::AuthExpired), CloudFailure::AuthExpired);
        assert_eq!(
            coarse(CloudError::Secret(
                camdeck_security::SecretError::Unsupported
            )),
            CloudFailure::SecretStore
        );
        assert_eq!(
            coarse(CloudError::NotConfigured("x")),
            CloudFailure::NotConfigured
        );
        assert_eq!(
            coarse(CloudError::RateLimited { retry_after: None }),
            CloudFailure::RateLimited
        );
    }

    /// C16d: a business refusal reaches the IPC detail with its code and message.
    ///
    /// This is the exact regression the owner hit: before, every rejection became
    /// `{"code":"cloud","detail":{"reason":"rejected"}}` and the Xiaomi number was dropped.
    #[test]
    fn a_cloud_refusal_keeps_its_code_in_the_ipc_detail() {
        let error = ipc_from_cloud(CloudError::Rejected {
            code: 70016,
            message: "rejected by risk control".to_string(),
        });
        assert_eq!(
            error,
            IpcError::cloud_rejected(
                CloudFailure::Rejected,
                70016,
                "rejected by risk control".to_string()
            )
        );

        // The wire shape the renderer sees: `reason` stays the typed class (so the existing
        // UI copy keeps working) and the evidence is additive.
        let value = serde_json::to_value(&error).expect("json");
        assert_eq!(value["code"], "cloud");
        assert_eq!(value["detail"]["reason"], "rejected");
        assert_eq!(value["detail"]["cloudCode"], 70016);
        assert_eq!(value["detail"]["message"], "rejected by risk control");
    }

    /// C16d: a non-rejection cloud failure carries its fine-grained class — never a
    /// fabricated business code.
    #[test]
    fn a_non_rejection_cloud_failure_carries_no_business_code() {
        let value = serde_json::to_value(ipc_from_cloud(CloudError::Timeout)).expect("json");
        assert_eq!(value["code"], "cloud");
        assert_eq!(value["detail"]["reason"], "timeout");
        // The fine-grained class is present (closed vocabulary)…
        assert_eq!(value["detail"]["cloudClass"], "timeout");
        // …but no business code or message: those exist only on a real refusal.
        assert!(value["detail"].get("cloudCode").is_none(), "{value}");
        assert!(value["detail"].get("message").is_none(), "{value}");
    }

    /// C16d (live finding): the coarse class `rejected` collapses several distinct cloud
    /// verdicts, so each keeps its own fine-grained class in the IPC detail.
    ///
    /// The release probe on the owner's machine reported `class=invalid_credentials` for the
    /// stored session while the IPC detail said only `rejected`. These four failures must be
    /// distinguishable, because the right user action differs for each.
    #[test]
    fn distinct_rejections_keep_distinct_fine_grained_classes() {
        let cases = [
            (
                CloudError::InvalidCredentials { code: None },
                "invalid_credentials",
            ),
            (CloudError::PermissionDenied, "permission_denied"),
            (CloudError::Client { status: 400 }, "client"),
            (
                CloudError::Rejected {
                    code: 70016,
                    message: "denied".to_string(),
                },
                "rejected",
            ),
        ];
        let mut seen = Vec::new();
        for (error, expected) in cases {
            let value = serde_json::to_value(ipc_from_cloud(error)).expect("json");
            assert_eq!(value["detail"]["reason"], "rejected", "coarse class is unchanged");
            assert_eq!(
                value["detail"]["cloudClass"], expected,
                "the fine-grained class must survive: {value}"
            );
            seen.push(expected);
        }
        assert_eq!(seen.len(), 4);
        assert_eq!(
            seen.iter().collect::<std::collections::BTreeSet<_>>().len(),
            4,
            "all four verdicts stay distinguishable"
        );
    }

    /// C16d: a rejected stored token (the live finding) is advertised as re-auth-needed.
    #[test]
    fn a_rejected_token_is_marked_reauthentication_needed() {
        let error = ipc_from_cloud(CloudError::InvalidCredentials { code: Some(70016) });
        let value = serde_json::to_value(&error).expect("json");
        assert_eq!(value["detail"]["reason"], "rejected");
        assert_eq!(value["detail"]["cloudClass"], "invalid_credentials");
        // The SSO number is evidence too, and is carried without a fabricated message.
        assert_eq!(value["detail"]["cloudCode"], 70016, "{value}");
        assert!(value["detail"].get("message").is_none(), "{value}");
    }

    /// C16d: the diagnostics line reports the class, and the number when the cloud sent one —
    /// including the SSO code on a rejected token, which is what identified the live cause.
    #[test]
    fn the_device_failure_line_is_names_and_codes_only() {
        let line = format_device_failure_line(&CloudError::Rejected {
            code: 70022,
            message: "denied".to_string(),
        });
        assert!(line.contains("stage=device_list"), "{line}");
        assert!(line.contains("class=rejected"), "{line}");
        assert!(line.contains("cloud_code=70022"), "{line}");
        assert!(line.contains("message=\"denied\""), "{line}");
        assert!(!line.contains('\n'), "one line, always");

        let plain = format_device_failure_line(&CloudError::Timeout);
        assert!(plain.contains("cloud_code=-"), "{plain}");
        assert!(plain.contains("class=timeout"), "{plain}");

        // The live finding: a rejected stored token logs its class and SSO code, so the cause
        // is visible without ever reading a token.
        let token = format_device_failure_line(&CloudError::InvalidCredentials { code: Some(70016) });
        assert!(token.contains("class=invalid_credentials"), "{token}");
        assert!(token.contains("cloud_code=70016"), "{token}");
        assert!(token.contains("message=\"\""), "{token}");
    }

    /// C16e: the bounded-recovery evidence rides in the IPC detail.
    ///
    /// `70016` with an empty message cannot say whether the client refreshed, which token
    /// source it used, or whether the replay changed anything. Those answers must reach the
    /// renderer, not just a log file — this is the wire assertion for that.
    #[test]
    fn the_auth_recovery_summary_reaches_the_ipc_detail() {
        use camdeck_micloud::{AuthRecovery, ErrorClass, RefreshOutcome, TokenSource};

        let evidence = AuthRecovery {
            class: ErrorClass::Rejected,
            code: Some(70016),
            refresh: RefreshOutcome::Succeeded,
            identity: Some("body-userId"),
            token_source: TokenSource::ConfirmPayload,
            replay_attempted: true,
            replay_changed_outcome: false,
        };
        let error = CloudError::Rejected {
            code: 70016,
            message: String::new(),
        }
        .with_auth_recovery(evidence);
        let value = serde_json::to_value(ipc_from_cloud(error)).expect("json");

        assert_eq!(value["code"], "cloud");
        assert_eq!(value["detail"]["reason"], "rejected");
        assert_eq!(value["detail"]["cloudCode"], 70016, "{value}");
        let summary = value["detail"]["authRecovery"]
            .as_str()
            .expect("the recovery summary must be on the wire");
        assert!(summary.contains("class=rejected"), "{summary}");
        assert!(summary.contains("code=70016"), "{summary}");
        assert!(summary.contains("refresh=succeeded"), "{summary}");
        assert!(summary.contains("token_source=confirm-payload"), "{summary}");
        assert!(summary.contains("replay=unchanged"), "{summary}");
        // Names and codes only: no token-shaped or account-shaped value.
        for secret in [
            "test-service-token-initial",
            "test-service-token-refreshed",
            "synthetic-pass-token",
            "synthetic-uid",
        ] {
            assert!(!summary.contains(secret), "{summary}");
        }
    }

    /// C16e repair R1: the **live** shape must carry its evidence.
    ///
    /// The owner's log line was `stage=device_list class=invalid_credentials cloud_code=70016`,
    /// and that class can only come from the SSO refresh being refused inside the 401 branch.
    /// Before this repair the failure carried no evidence at all, so the line could not say
    /// which field supplied the identity, whether a refresh was attempted, or what SSO
    /// answered beyond the number. This pins the wire shape for exactly that failure.
    #[test]
    fn a_refused_refresh_carries_its_evidence_in_the_ipc_detail() {
        use camdeck_micloud::{AuthRecovery, ErrorClass, RefreshOutcome, TokenSource};

        let error = CloudError::InvalidCredentials { code: Some(70016) }.with_auth_recovery(
            AuthRecovery {
                class: ErrorClass::InvalidCredentials,
                code: Some(70016),
                refresh: RefreshOutcome::Failed(ErrorClass::InvalidCredentials),
                identity: Some("body-userId"),
                token_source: TokenSource::ConfirmPayload,
                replay_attempted: false,
                replay_changed_outcome: false,
            },
        );
        let value = serde_json::to_value(ipc_from_cloud(error)).expect("json");
        // The verdict shape is unchanged: re-auth, the class and the SSO number.
        assert_eq!(value["detail"]["reason"], "rejected", "{value}");
        assert_eq!(value["detail"]["cloudClass"], "invalid_credentials", "{value}");
        assert_eq!(value["detail"]["cloudCode"], 70016, "{value}");
        let summary = value["detail"]["authRecovery"]
            .as_str()
            .expect("a refused refresh must carry its evidence");
        assert!(summary.contains("refresh=failed"), "{summary}");
        assert!(summary.contains("refresh_class=invalid_credentials"), "{summary}");
        assert!(summary.contains("identity=body-userId"), "{summary}");
        assert!(summary.contains("token_source=confirm-payload"), "{summary}");
        assert!(summary.contains("replay=not-run"), "{summary}");

        // The diagnostics line carries it too — one line answers the whole question.
        let line = format_device_failure_line(
            &CloudError::InvalidCredentials { code: Some(70016) }.with_auth_recovery(
                AuthRecovery {
                    class: ErrorClass::InvalidCredentials,
                    code: Some(70016),
                    refresh: RefreshOutcome::Failed(ErrorClass::InvalidCredentials),
                    identity: Some("body-userId"),
                    token_source: TokenSource::ConfirmPayload,
                    replay_attempted: false,
                    replay_changed_outcome: false,
                },
            ),
        );
        assert!(line.contains("class=invalid_credentials"), "{line}");
        assert!(line.contains("cloud_code=70016"), "{line}");
        assert!(line.contains("refresh=failed"), "{line}");
        assert!(line.contains("identity=body-userId"), "{line}");
    }

    /// C16e: a failure that did **not** go through the recovery keeps exactly the old shape.
    #[test]
    fn a_failure_without_recovery_adds_no_auth_recovery_field() {
        for error in [
            CloudError::Timeout,
            CloudError::Rejected {
                code: 1_000_003,
                message: "not allowed".to_string(),
            },
            CloudError::PermissionDenied,
        ] {
            let value = serde_json::to_value(ipc_from_cloud(error)).expect("json");
            assert!(
                value["detail"].get("authRecovery").is_none(),
                "an additive field must stay absent when there is nothing to report: {value}"
            );
        }
    }

    /// C16e: the diagnostics line carries the same summary, so the log answers the question
    /// the code cannot.
    #[test]
    fn the_device_failure_line_reports_the_bounded_recovery() {
        use camdeck_micloud::{AuthRecovery, ErrorClass, RefreshOutcome, TokenSource};

        let error = CloudError::Rejected {
            code: 70016,
            message: String::new(),
        }
        .with_auth_recovery(AuthRecovery {
            class: ErrorClass::Rejected,
            code: Some(70016),
            refresh: RefreshOutcome::Failed(ErrorClass::InvalidCredentials),
            identity: Some("body-userId"),
            token_source: TokenSource::ConfirmPayload,
            replay_attempted: true,
            replay_changed_outcome: false,
        });
        let line = format_device_failure_line(&error);
        assert!(line.contains("stage=device_list"), "{line}");
        assert!(line.contains("cloud_code=70016"), "{line}");
        assert!(line.contains("refresh=failed"), "{line}");
        assert!(line.contains("refresh_class=invalid_credentials"), "{line}");
        assert!(line.contains("token_source=confirm-payload"), "{line}");
        assert!(line.contains("replay=unchanged"), "{line}");
        assert!(!line.contains('\n'), "one line, always: {line}");
    }

    /// C16d R3: a secret that a server echoed into its refusal never reaches the IPC detail.
    ///
    /// The client redacts the raw session values before the rejection leaves `crates/micloud`,
    /// so this layer only has to forward the already-scrubbed message. This test pins that the
    /// forwarding path does not reintroduce anything and that the wire detail is clean.
    #[test]
    fn an_echoed_secret_never_reaches_the_ipc_detail_or_the_log_line() {
        // A realistic echoed secret and the message as it arrives *after* client-side
        // redaction (the raw value was replaced in place by the `REDACTED` marker).
        const ECHOED_SECRET: &str = "c3ludGhldGljLXNzZWN1cml0eS12YWx1ZS0wMDAx";
        let scrubbed = CloudError::Rejected {
            code: 70016,
            message: format!("denied: ssecurity={} reason=risk", camdeck_micloud::REDACTED),
        };
        let value = serde_json::to_value(ipc_from_cloud(scrubbed.clone())).expect("json");
        let wire = value.to_string();
        assert!(
            !wire.contains(ECHOED_SECRET),
            "the secret value must not reach the renderer: {wire}"
        );
        assert_eq!(value["detail"]["cloudCode"], 70016, "{value}");
        assert!(
            value["detail"]["message"]
                .as_str()
                .is_some_and(|message| message.contains(camdeck_micloud::REDACTED)),
            "{value}"
        );

        // The diagnostics line carries the same scrubbed text and the same guarantee.
        let line = format_device_failure_line(&scrubbed);
        assert!(
            !line.contains(ECHOED_SECRET),
            "no secret value may reach the log: {line}"
        );
        assert!(line.contains(camdeck_micloud::REDACTED), "{line}");
        assert!(!line.contains('\n'), "one line, always");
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
            diagnostics: None,
        };
        let debug = format!("{plan:?}");
        assert!(!debug.contains("V1:secret-token"), "{debug}");
        assert!(!debug.contains("1234567890"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }
}
