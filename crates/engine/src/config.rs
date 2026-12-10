//! The engine configuration that the supervisor generates **in memory** and delivers
//! over the inherited pipe.
//!
//! # Invariants
//!
//! - The YAML is never written to disk by the app: it exists as a `String`, is sent as
//!   the body of the [`crate::pipe`] handshake and is dropped afterwards. The engine
//!   child receives it on stdin, so no plaintext engine config file is created.
//! - The configuration is **loopback only**: the `api` listener is always
//!   `127.0.0.1:<ephemeral port>`, the RTSP and WebRTC listeners are disabled and no
//!   ICE server (STUN/TURN) is configured. [`EngineConfig::validate`] re-checks the
//!   rendered YAML before it is sent, so a future edit that introduces a wildcard
//!   bind or an external ICE server fails closed at startup instead of silently
//!   opening a network surface.
//! - The configuration contains no credential material, with exactly one reviewed exception: when
//!   the user is signed in, the account **pass token** is rendered into the engine's
//!   `xiaomi:` section because the engine's native Xiaomi source resolves the camera with
//!   it (upstream CamDeck stores it in `go2rtc.yaml`; here it exists only in the in-memory
//!   YAML on the inherited stdin pipe, which is the same channel that carries the session
//!   key). It is never written to disk, argv, the environment or a log, and the token is
//!   only accepted as a zeroizing [`camdeck_security::SecretBytes`] (see
//!   [`EngineConfig::with_xiaomi_secret`]); values that cannot be rendered safely are
//!   refused at configuration time.
//! - **C08 additive requirement (ADR-0004 §3.8.2, C10 §9.3):** the exact loopback app
//!   origin is rendered as `api.origin`, the registered synthetic/real stream ids are
//!   rendered under `streams:` and — only when a snapshot path is requested — an
//!   **absolute** `ffmpeg.bin` is pinned. Without `api.origin` the C10 engine installs
//!   no exact-origin CORS and the browser media requests fail closed; without an
//!   absolute `ffmpeg.bin` the engine refuses snapshots. All three are optional so the
//!   C05 lifecycle tests keep rendering the minimal config.

use crate::client::LoopbackEndpoint;
use camdeck_security::SecretBytes;
use std::sync::Arc;

/// IPv4 loopback address used for every engine listener.
pub const LOOPBACK_HOST: &str = "127.0.0.1";

/// Validated Xiaomi account credentials for the engine's `xiaomi:` config section.
///
/// # Why a wrapper (C16-R1-03)
///
/// `SupervisorConfig` and `EngineConfig` previously held the account pass token as a plain
/// `(String, String)` while deriving `Debug`, so formatting either config printed the
/// token. This type keeps the token inside a [`SecretBytes`] (zeroized on drop) and
/// implements `Debug`/`Display` with `<redacted>`; there is no public accessor that returns a
/// clone of the token — only [`Self::expose_pass_token`], which borrows it for the single
/// render step that writes the in-memory YAML. `Clone` clones the [`Arc`] to the same
/// zeroizing buffer, never a plaintext copy.
///
/// # Construction (C16b)
///
/// The only constructor is [`XiaomiAccount::from_secret`], which takes an owned
/// `Arc<SecretBytes>`. The former `String` overload was removed on purpose: accepting a
/// plaintext `String` created a transient copy outside the zeroizing buffer. This must stay
/// unconstructible from a bare string:
///
/// ```compile_fail
/// use camdeck_engine::config::XiaomiAccount;
/// let _ = XiaomiAccount::new("12345", "V1:plaintext-token");
/// ```
#[derive(Clone)]
pub struct XiaomiAccount {
    user_id: String,
    pass_token: Arc<SecretBytes>,
}

impl XiaomiAccount {
    /// The only constructor: wraps an already-zeroizing pass token.
    ///
    /// This is the path the desktop shell uses: the token stays in the `SecretBytes` it
    /// received from the account session and is only borrowed for the YAML render. There is
    /// deliberately no `String` overload (C16b): accepting one would create a transient
    /// plaintext copy outside the zeroizing buffer.
    pub fn from_secret(
        user_id: impl Into<String>,
        pass_token: Arc<SecretBytes>,
    ) -> Result<Self, ConfigError> {
        let user_id = user_id.into();
        let token = pass_token
            .expose_secret_utf8()
            .map_err(|_| ConfigError::InvalidXiaomiToken)?;
        validate_xiaomi_account(&user_id, token)?;
        Ok(Self {
            user_id,
            pass_token,
        })
    }

    /// Numeric Xiaomi account id (not a credential).
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// Borrows the pass token for the in-memory YAML render (the single consumer).
    pub fn expose_pass_token(&self) -> Result<&str, ConfigError> {
        self.pass_token
            .expose_secret_utf8()
            .map_err(|_| ConfigError::InvalidXiaomiToken)
    }
}

impl std::fmt::Debug for XiaomiAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XiaomiAccount")
            .field("user_id", &self.user_id)
            .field("pass_token", &"<redacted>")
            .finish()
    }
}

impl std::fmt::Display for XiaomiAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "XiaomiAccount(user_id={}, pass_token=<redacted>)",
            self.user_id
        )
    }
}

impl PartialEq for XiaomiAccount {
    fn eq(&self, other: &Self) -> bool {
        self.user_id == other.user_id && self.pass_token == other.pass_token
    }
}

impl Eq for XiaomiAccount {}

/// Validates the account id/token pair accepted by the engine `xiaomi:` section.
fn validate_xiaomi_account(user_id: &str, pass_token: &str) -> Result<(), ConfigError> {
    if user_id.is_empty() || !user_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ConfigError::InvalidXiaomiAccount);
    }
    if pass_token.is_empty()
        || pass_token.len() > 2048
        || !pass_token
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
        || pass_token
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(ConfigError::InvalidXiaomiToken);
    }
    Ok(())
}

/// A failure while building or validating the engine configuration.
///
/// Messages describe *listeners and servers*, never credentials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The requested API port is not usable.
    #[error("invalid engine API port")]
    InvalidPort,
    /// A listener in the generated YAML is not a loopback address.
    #[error("engine config contains a non-loopback listener: {0}")]
    NonLoopbackListener(String),
    /// A wildcard bind was found.
    #[error("engine config contains a wildcard listener: {0}")]
    WildcardListener(String),
    /// An external ICE/STUN/TURN server was configured.
    #[error("engine config mentions an external ICE server")]
    ExternalIceServer,
    /// No loopback API listener was found.
    #[error("engine config has no loopback API listener")]
    MissingLoopbackListener,
    /// The app origin rendered as `api.origin` is not an exact loopback http origin.
    #[error("engine config has an invalid or non-exact app origin")]
    InvalidOrigin,
    /// The app origin was provided but the rendered YAML does not contain it verbatim.
    #[error("engine config is missing the exact app origin")]
    MissingOrigin,
    /// A stream id or its loopback source is invalid.
    #[error("engine config has an invalid stream registration")]
    InvalidStream,
    /// A stream source is not a loopback RTSP source.
    #[error("engine config stream source is not loopback RTSP")]
    NonLoopbackStream,
    /// A Xiaomi stream source is malformed (scheme, authority, uid/region, did/model).
    #[error("engine config has an invalid Xiaomi stream source")]
    InvalidXiaomiStream,
    /// The account pass token contains characters that cannot be rendered safely in YAML.
    #[error("engine config Xiaomi pass token is not renderable")]
    InvalidXiaomiToken,
    /// The account user id is not a plain numeric Xiaomi id.
    #[error("engine config Xiaomi account id is invalid")]
    InvalidXiaomiAccount,
    /// `ffmpeg.bin` must be an absolute path.
    #[error("engine config ffmpeg.bin must be absolute")]
    RelativeFfmpeg,
    /// The rendered YAML does not pin the requested absolute ffmpeg.bin.
    #[error("engine config is missing the pinned ffmpeg.bin")]
    MissingFfmpeg,
}

/// One stream the Rust core registers with the engine (ADR-0004 §3.8.4).
///
/// The renderer can never supply a source: `source` is built by the core from the
/// device/session it owns. For the 1.0 loopback product (and the C08 synthetic E2E) it
/// is a loopback RTSP pull URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRegistration {
    stream_id: String,
    source: String,
}

impl StreamRegistration {
    /// Registers one stream, validating the opaque id and the loopback RTSP source.
    pub fn new(
        stream_id: impl Into<String>,
        source: impl Into<String>,
    ) -> Result<Self, ConfigError> {
        let stream_id = stream_id.into();
        let source = source.into();
        validate_stream_id(&stream_id)?;
        let loopback_rtsp = source
            .strip_prefix("rtsp://")
            .and_then(|rest| rest.strip_prefix("127.0.0.1:"))
            .is_some_and(|rest| {
                let port: String = rest.chars().take_while(char::is_ascii_digit).collect();
                !port.is_empty() && port.parse::<u16>().is_ok_and(|port| port > 0)
            });
        if !loopback_rtsp {
            return Err(ConfigError::NonLoopbackStream);
        }
        Ok(Self { stream_id, source })
    }

    /// Registers one Xiaomi cloud stream the core constructed from the account's device list.
    ///
    /// The source is `xiaomi://<uid>:<region>@<camera ip>?did=…&model=…` exactly as the
    /// patched engine expects (upstream CamDeck builds it at `server.py:1374`; the engine's
    /// `internal/camdeck/config.go` allows the `xiaomi` scheme). A camera that reported no
    /// `localip` keeps the same shape with an **empty host** (`xiaomi://<uid>:<region>@?did=…`);
    /// the engine's patched CS2 producer then uses WAN direct / Xiaomi cloud relay instead of
    /// a LAN dial. It carries **no token**: the account pass token travels in the engine
    /// `xiaomi:` config section, which the supervisor renders only into the in-memory YAML on
    /// the inherited pipe.
    ///
    /// Validation here is structural and fail-closed: scheme, authority, no whitespace, no
    /// quotes/YAML metacharacters, no control characters, bounded length, numeric user id, a
    /// known region and (when present) an IP-literal host. The did/model were already
    /// validated by the core when it built the URL.
    pub fn xiaomi(
        stream_id: impl Into<String>,
        source: impl Into<String>,
    ) -> Result<Self, ConfigError> {
        let stream_id = stream_id.into();
        let source = source.into();
        validate_stream_id(&stream_id)?;
        let rest = source
            .strip_prefix("xiaomi://")
            .ok_or(ConfigError::InvalidXiaomiStream)?;
        if rest.is_empty()
            || source.len() > 512
            || source
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '"' | '\'' | '\\'))
        {
            return Err(ConfigError::InvalidXiaomiStream);
        }
        let (authority, query) = rest
            .split_once('?')
            .ok_or(ConfigError::InvalidXiaomiStream)?;
        let (userinfo, host) = authority
            .rsplit_once('@')
            .ok_or(ConfigError::InvalidXiaomiStream)?;
        let (uid, region) = userinfo
            .split_once(':')
            .ok_or(ConfigError::InvalidXiaomiStream)?;
        if uid.is_empty()
            || !uid.bytes().all(|byte| byte.is_ascii_digit())
            || !matches!(
                region,
                "cn" | "de" | "i2" | "i3" | "ru" | "tw" | "sg" | "us"
            )
        {
            return Err(ConfigError::InvalidXiaomiStream);
        }
        // An **empty** host is a cloud-only camera: the engine's `xiaomi://` handler performs
        // its cloud MISS/P2P lookup from the userinfo and the patched CS2 producer then uses
        // WAN direct / Xiaomi cloud relay (there is no LAN host to dial). A non-empty host
        // must be an IP literal — the source is built by the core from the cloud `localip`,
        // and a hostname/arbitrary authority is refused.
        if !host.is_empty()
            && host.parse::<std::net::IpAddr>().is_err()
            && strip_ipv6_brackets(host).is_none()
        {
            return Err(ConfigError::InvalidXiaomiStream);
        }
        let mut has_did = false;
        let mut has_model = false;
        for pair in query.split('&') {
            let (key, value) = pair
                .split_once('=')
                .ok_or(ConfigError::InvalidXiaomiStream)?;
            if key == "did" && !value.is_empty() {
                has_did = true;
            } else if key == "model" && !value.is_empty() {
                has_model = true;
            }
        }
        if !has_did || !has_model {
            return Err(ConfigError::InvalidXiaomiStream);
        }
        Ok(Self { stream_id, source })
    }

    /// The opaque stream id the renderer sees.
    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    /// The loopback RTSP source the core constructed.
    pub fn source(&self) -> &str {
        &self.source
    }
}

/// Engine stream id rule: 1..=128 printable ASCII, no space/control.
fn validate_stream_id(stream_id: &str) -> Result<(), ConfigError> {
    if stream_id.is_empty()
        || stream_id.len() > 128
        || !stream_id.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Err(ConfigError::InvalidStream);
    }
    Ok(())
}

/// Parses a bracketed IPv6 literal (`[fe80::1]`) as the engine's source form uses it.
fn strip_ipv6_brackets(host: &str) -> Option<std::net::IpAddr> {
    host.strip_prefix('[')?.strip_suffix(']')?.parse().ok()
}

/// In-memory engine configuration (one loopback API listener).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    api_port: u16,
    app_origin: Option<String>,
    streams: Vec<StreamRegistration>,
    ffmpeg_bin: Option<String>,
    xiaomi_account: Option<XiaomiAccount>,
}

impl EngineConfig {
    /// Configuration with the API listener on `127.0.0.1:<api_port>`.
    pub fn new(api_port: u16) -> Result<Self, ConfigError> {
        if api_port == 0 {
            return Err(ConfigError::InvalidPort);
        }
        Ok(Self {
            api_port,
            app_origin: None,
            streams: Vec::new(),
            ffmpeg_bin: None,
            xiaomi_account: None,
        })
    }

    /// Pins the exact loopback app origin as the engine's CORS `api.origin`.
    ///
    /// Accepts only a bare `http://127.0.0.1:<1..=65535>` origin: no wildcard, no path,
    /// no credentials, no `localhost`, no `https` (there is no TLS listener).
    pub fn with_app_origin(mut self, origin: impl Into<String>) -> Result<Self, ConfigError> {
        let origin = origin.into();
        validate_app_origin(&origin)?;
        self.app_origin = Some(origin);
        Ok(self)
    }

    /// Registers the streams the core owns. Replaces any previous list.
    pub fn with_streams(mut self, streams: Vec<StreamRegistration>) -> Self {
        self.streams = streams;
        self
    }

    /// Pins an absolute ffmpeg binary for the engine snapshot helper.
    pub fn with_ffmpeg_bin(mut self, path: impl Into<String>) -> Result<Self, ConfigError> {
        let path = path.into();
        if path.is_empty() || !std::path::Path::new(&path).is_absolute() {
            return Err(ConfigError::RelativeFfmpeg);
        }
        self.ffmpeg_bin = Some(path);
        Ok(self)
    }

    /// Installs the account pass token the engine's native `xiaomi:` source needs.
    ///
    /// The token is kept inside [`XiaomiAccount`] (zeroizing, redacted `Debug`) and is only
    /// borrowed for the **in-memory** YAML that the supervisor sends over the inherited
    /// pipe. It is never written to disk, argv, the environment or a log. Values that cannot
    /// be rendered safely are refused. The parameter is an `Arc<SecretBytes>`; there is no
    /// `String`/`impl Into<String>` overload (C16b), so no plaintext copy of the token is
    /// created on the way in.
    pub fn with_xiaomi_secret(
        mut self,
        user_id: impl Into<String>,
        pass_token: Arc<SecretBytes>,
    ) -> Result<Self, ConfigError> {
        self.xiaomi_account = Some(XiaomiAccount::from_secret(user_id, pass_token)?);
        Ok(self)
    }

    /// Installs an already-validated account value (supervisor path; `Clone` shares the
    /// zeroizing buffer via `Arc`, it does not copy the token).
    pub fn with_xiaomi_account_value(mut self, account: XiaomiAccount) -> Self {
        self.xiaomi_account = Some(account);
        self
    }

    /// The configured API port.
    pub fn api_port(&self) -> u16 {
        self.api_port
    }

    /// The exact app origin pinned as `api.origin`, if any.
    pub fn app_origin(&self) -> Option<&str> {
        self.app_origin.as_deref()
    }

    /// Registered streams.
    pub fn streams(&self) -> &[StreamRegistration] {
        &self.streams
    }

    /// Loopback endpoint of the control API.
    pub fn endpoint(&self) -> Result<LoopbackEndpoint, ConfigError> {
        LoopbackEndpoint::new(self.api_port).map_err(|_| ConfigError::InvalidPort)
    }

    /// Renders the YAML that is handed to the engine over the pipe.
    ///
    /// Keep this function the single source of the engine config: the supervisor calls
    /// [`EngineConfig::validate`] on exactly these bytes before sending them.
    pub fn render_yaml(&self) -> Result<String, ConfigError> {
        let mut yaml = String::new();
        yaml.push_str(
            "# CamDeck Fork engine configuration.\n\
             # Generated in memory by the supervisor and delivered on the inherited pipe.\n\
             # Loopback only: no wildcard bind, no external ICE server.\n",
        );
        yaml.push_str(&format!(
            "api:\n  listen: \"{LOOPBACK_HOST}:{port}\"",
            port = self.api_port
        ));
        if let Some(origin) = &self.app_origin {
            // `origin` is validated as a bare loopback http origin, so quoting is safe.
            yaml.push_str(&format!("\n  origin: \"{origin}\""));
        }
        // C21: the global level stays `warn`; only the Xiaomi MISS producer's diagnostic
        // module (dial facts and SD seek keyframes) is raised to `info`, so those lines reach
        // the captured output without letting every other module's info chatter through.
        yaml.push_str("\nrtsp:\n  listen: \"\"\nwebrtc:\n  listen: \"\"\n  candidates: []\nlog:\n  level: warn\n  miss: info\n");
        if let Some(ffmpeg) = &self.ffmpeg_bin {
            // YAML double-quoted strings interpret `\` escapes on Windows, so forward
            // slashes are used (accepted by the engine's validator).
            yaml.push_str(&format!(
                "ffmpeg:\n  bin: \"{}\"\n",
                ffmpeg.replace('\\', "/")
            ));
        }
        if !self.streams.is_empty() {
            yaml.push_str("streams:\n");
            for stream in &self.streams {
                yaml.push_str(&format!(
                    "  {}: \"{}\"\n",
                    stream.stream_id(),
                    stream.source().replace('"', "")
                ));
            }
        }
        if let Some(account) = &self.xiaomi_account {
            // Values are validated ASCII without quotes/backslashes, so the quoted scalars
            // cannot be escaped out of. The token is borrowed from the zeroizing Secret only
            // for this render; the returned YAML is consumed by the pipe writer and dropped.
            let pass_token = account.expose_pass_token()?;
            yaml.push_str(&format!(
                "xiaomi:\n  \"{}\": \"{pass_token}\"\n",
                account.user_id()
            ));
        }
        Ok(yaml)
    }

    /// Renders and validates, returning the YAML that may be sent to the child.
    pub fn render_validated_yaml(&self) -> Result<String, ConfigError> {
        let yaml = self.render_yaml()?;
        validate_yaml(&yaml)?;
        if let Some(origin) = &self.app_origin
            && !yaml.contains(&format!("origin: \"{origin}\""))
        {
            return Err(ConfigError::MissingOrigin);
        }
        if let Some(ffmpeg) = &self.ffmpeg_bin
            && !yaml.contains(&ffmpeg.replace('\\', "/"))
        {
            return Err(ConfigError::MissingFfmpeg);
        }
        Ok(yaml)
    }

    /// Checks that the rendered configuration cannot expose a non-loopback surface.
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_yaml(&self.render_yaml()?)
    }
}

/// Validates a rendered engine YAML against the loopback-only invariant.
///
/// Rules:
/// - every `listen:` value must be `""`, `127.0.0.1:<port>` or `[::1]:<port>`;
/// - the string `0.0.0.0`, `::` or `[::]` anywhere is a wildcard violation;
/// - `stun:`/`turn:` keys (external ICE servers) are rejected;
/// - an `origin:` value must be the exact loopback http origin or absent (`*` and any
///   non-loopback origin are rejected — C10 also refuses them, this is the app-side
///   fail-closed gate);
/// - at least one `127.0.0.1:<port>` API listener must be present.
pub fn validate_yaml(yaml: &str) -> Result<(), ConfigError> {
    if yaml.contains("0.0.0.0") || yaml.contains("[::]") {
        return Err(ConfigError::WildcardListener(yaml.to_string()));
    }
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("listen:") {
            let value = trimmed
                .trim_start_matches("listen:")
                .trim()
                .trim_matches('"')
                .trim();
            let ok = value.is_empty()
                || (value.starts_with("127.0.0.1:") && value.len() > "127.0.0.1:".len())
                || (value.starts_with("[::1]:") && value.len() > "[::1]:".len());
            if !ok {
                return Err(ConfigError::NonLoopbackListener(value.to_string()));
            }
        }
        if let Some(value) = trimmed.strip_prefix("origin:") {
            let value = value.trim().trim_matches('"').trim();
            validate_app_origin(value)?;
        }
        let lowered = trimmed.to_ascii_lowercase();
        if lowered.starts_with("stun:")
            || lowered.starts_with("turn:")
            || lowered.starts_with("ice_servers:")
        {
            return Err(ConfigError::ExternalIceServer);
        }
    }
    if !(yaml.contains(&format!("{LOOPBACK_HOST}:")) || yaml.contains("[::1]:")) {
        return Err(ConfigError::MissingLoopbackListener);
    }
    Ok(())
}

/// Validates that `origin` is a bare `http://127.0.0.1:<port>` origin.
///
/// This is the app-side half of the C04/C10 exact-origin contract: the engine refuses
/// anything else at startup too, and no wildcard may ever reach the renderer path.
pub fn validate_app_origin(origin: &str) -> Result<(), ConfigError> {
    let Some(port_text) = origin.strip_prefix("http://127.0.0.1:") else {
        return Err(ConfigError::InvalidOrigin);
    };
    if port_text.is_empty()
        || !port_text.bytes().all(|b| b.is_ascii_digit())
        || port_text.len() > 5
        || port_text.parse::<u16>().map_or(true, |port| port == 0)
    {
        return Err(ConfigError::InvalidOrigin);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_config_is_loopback_only() {
        let config = EngineConfig::new(4711).expect("valid port");
        let yaml = config.render_validated_yaml().expect("valid config");
        assert!(
            yaml.contains("api:\n  listen: \"127.0.0.1:4711\""),
            "{yaml}"
        );
        assert!(yaml.contains("rtsp:\n  listen: \"\""), "{yaml}");
        assert!(yaml.contains("webrtc:\n  listen: \"\""), "{yaml}");
        assert!(yaml.contains("candidates: []"), "{yaml}");
        // C21: the MISS diagnostics module is raised while every other module stays quiet.
        assert!(
            yaml.contains("log:\n  level: warn\n  miss: info\n"),
            "{yaml}"
        );
        assert!(!yaml.contains("0.0.0.0"));
        assert!(!yaml.to_ascii_lowercase().contains("stun"));
        assert!(!yaml.to_ascii_lowercase().contains("turn"));
        assert_eq!(config.endpoint().expect("endpoint").port(), 4711);
    }

    #[test]
    fn api_origin_is_rendered_and_revalidated() {
        let config = EngineConfig::new(4711)
            .expect("valid port")
            .with_app_origin("http://127.0.0.1:53001")
            .expect("origin");
        let yaml = config.render_validated_yaml().expect("valid config");
        assert!(
            yaml.contains(
                "api:\n  listen: \"127.0.0.1:4711\"\n  origin: \"http://127.0.0.1:53001\""
            ),
            "{yaml}"
        );
        assert!(!yaml.contains("origin: \"*\""));
    }

    #[test]
    fn api_origin_rejects_wildcards_and_non_loopback() {
        for bad in [
            "*",
            "https://127.0.0.1:53001",
            "http://localhost:53001",
            "http://127.0.0.1:0",
            "http://127.0.0.1:53001/path",
            "http://127.0.0.1",
            "http://0.0.0.0:53001",
            "http://[::1]:53001",
            "",
        ] {
            assert_eq!(
                EngineConfig::new(4711)
                    .expect("port")
                    .with_app_origin(bad)
                    .err(),
                Some(ConfigError::InvalidOrigin),
                "must reject origin {bad:?}"
            );
        }
    }

    #[test]
    fn streams_are_rendered_for_loopback_rtsp_only() {
        let stream = StreamRegistration::new("demo-cam-01", "rtsp://127.0.0.1:8554/h264")
            .expect("valid stream");
        let config = EngineConfig::new(4711)
            .expect("port")
            .with_streams(vec![stream]);
        let yaml = config.render_validated_yaml().expect("valid config");
        assert!(
            yaml.contains("streams:\n  demo-cam-01: \"rtsp://127.0.0.1:8554/h264\""),
            "{yaml}"
        );
        for bad in [
            "rtsp://10.0.0.2:8554/h264",
            "rtsp://localhost:8554/h264",
            "http://127.0.0.1:8554/h264",
            "rtsp://127.0.0.1:0/h264",
            "rtsp://127.0.0.1:/h264",
        ] {
            assert_eq!(
                StreamRegistration::new("demo-cam-01", bad).err(),
                Some(ConfigError::NonLoopbackStream),
                "must reject source {bad:?}"
            );
        }
        for bad_id in ["", "has space", "new\nline", &"a".repeat(129)] {
            assert_eq!(
                StreamRegistration::new(bad_id, "rtsp://127.0.0.1:8554/h264").err(),
                Some(ConfigError::InvalidStream)
            );
        }
    }

    #[test]
    fn ffmpeg_bin_must_be_absolute_and_is_rendered_with_forward_slashes() {
        let relative = EngineConfig::new(4711)
            .expect("port")
            .with_ffmpeg_bin("ffmpeg");
        assert_eq!(relative.err(), Some(ConfigError::RelativeFfmpeg));
        let config = EngineConfig::new(4711)
            .expect("port")
            .with_ffmpeg_bin(r"C:\tools\ffmpeg.exe")
            .expect("absolute");
        let yaml = config.render_validated_yaml().expect("valid config");
        assert!(
            yaml.contains("ffmpeg:\n  bin: \"C:/tools/ffmpeg.exe\""),
            "{yaml}"
        );
        assert!(!yaml.contains(r"C:\tools"));
    }

    #[test]
    fn validation_rejects_non_loopback_and_wildcard_listeners() {
        let wildcard = "api:\n  listen: \"0.0.0.0:8080\"\n";
        assert!(matches!(
            validate_yaml(wildcard).unwrap_err(),
            ConfigError::WildcardListener(_)
        ));
        let lan = "api:\n  listen: \"192.168.1.5:8080\"\n";
        assert!(matches!(
            validate_yaml(lan).unwrap_err(),
            ConfigError::NonLoopbackListener(_)
        ));
        let named = "api:\n  listen: \"localhost:8080\"\n";
        assert!(matches!(
            validate_yaml(named).unwrap_err(),
            ConfigError::NonLoopbackListener(_)
        ));
        let no_api = "rtsp:\n  listen: \"\"\n";
        assert_eq!(
            validate_yaml(no_api).unwrap_err(),
            ConfigError::MissingLoopbackListener
        );
    }

    #[test]
    fn validation_rejects_external_ice_servers() {
        let stun = "api:\n  listen: \"127.0.0.1:4711\"\nstun: stun.l.google.com:19302\n";
        assert_eq!(
            validate_yaml(stun).unwrap_err(),
            ConfigError::ExternalIceServer
        );
        let ice =
            "api:\n  listen: \"127.0.0.1:4711\"\nice_servers:\n  - urls: [\"turn:example\"]\n";
        assert_eq!(
            validate_yaml(ice).unwrap_err(),
            ConfigError::ExternalIceServer
        );
    }

    #[test]
    fn validation_rejects_wildcard_origin_in_yaml() {
        let wildcard = "api:\n  listen: \"127.0.0.1:4711\"\n  origin: \"*\"\n";
        assert_eq!(
            validate_yaml(wildcard).unwrap_err(),
            ConfigError::InvalidOrigin
        );
        let foreign = "api:\n  listen: \"127.0.0.1:4711\"\n  origin: \"http://evil.example\"\n";
        assert_eq!(
            validate_yaml(foreign).unwrap_err(),
            ConfigError::InvalidOrigin
        );
    }

    #[test]
    fn xiaomi_account_and_engine_config_debug_never_print_the_token() {
        // C16-R1-03: derived Debug on the configs used to print the raw pass token.
        let secret_text = "V1:probe-account-token-value";
        let secret = Arc::new(SecretBytes::from_utf8(secret_text).expect("secret"));
        let account = XiaomiAccount::from_secret("12345", Arc::clone(&secret)).expect("account");
        let debug = format!("{account:?}");
        let display = format!("{account}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(debug.contains("12345"), "{debug}");
        assert!(!debug.contains(secret_text), "{debug}");
        assert!(!display.contains(secret_text), "{display}");

        let config = EngineConfig::new(4711)
            .expect("port")
            .with_xiaomi_secret("12345", Arc::clone(&secret))
            .expect("account");
        let config_debug = format!("{config:?}");
        assert!(config_debug.contains("<redacted>"), "{config_debug}");
        assert!(!config_debug.contains(secret_text), "{config_debug}");
        let yaml = config.render_validated_yaml().expect("yaml");
        assert!(
            yaml.contains(secret_text),
            "the render is the one intended use"
        );

        // Cloning shares the zeroizing buffer rather than copying the token out.
        let cloned = account.clone();
        assert_eq!(cloned.user_id(), "12345");
        assert!(format!("{cloned:?}").contains("<redacted>"));
    }

    #[test]
    fn xiaomi_stream_and_account_are_rendered_without_a_token_in_the_url() {
        let stream = StreamRegistration::xiaomi(
            "cam_did-1",
            "xiaomi://12345:cn@192.168.1.50?did=did-1&model=chuangmi.camera.ipc019",
        )
        .expect("valid xiaomi stream");
        let config = EngineConfig::new(4711)
            .expect("port")
            .with_streams(vec![stream])
            .with_xiaomi_secret(
                "12345",
                Arc::new(SecretBytes::from_utf8("V1:placeholder-token").expect("secret")),
            )
            .expect("account");
        let yaml = config.render_validated_yaml().expect("valid config");
        assert!(
            yaml.contains(
                "streams:\n  cam_did-1: \"xiaomi://12345:cn@192.168.1.50?did=did-1&model=chuangmi.camera.ipc019\""
            ),
            "{yaml}"
        );
        assert!(
            yaml.contains("xiaomi:\n  \"12345\": \"V1:placeholder-token\""),
            "{yaml}"
        );
        // The token is only in that one section; the source URL carries no token.
        assert_eq!(
            yaml.matches("V1:placeholder-token").count(),
            1,
            "the token appears once, in the xiaomi section: {yaml}"
        );
        assert!(!yaml.contains("0.0.0.0"));
    }

    #[test]
    fn xiaomi_sources_and_account_values_fail_closed() {
        for bad in [
            "rtsp://10.0.0.2:8554/x",
            "xiaomi://uid:cn@192.168.1.50?did=1&model=m",
            "xiaomi://12345:xx@192.168.1.50?did=1&model=m",
            "xiaomi://12345:cn@192.168.1.50?model=m",
            "xiaomi://12345:cn@192.168.1.50?did=1",
            "xiaomi://12345:cn@192.168.1.50?did=1&model=m extra",
            "xiaomi://12345:cn@192.168.1.50?did=1&model=m\"",
        ] {
            assert_eq!(
                StreamRegistration::xiaomi("cam_1", bad).err(),
                Some(ConfigError::InvalidXiaomiStream),
                "must reject {bad:?}"
            );
        }
        for token in ["has space", "with\"quote", "with\\backslash", "line\nbreak"] {
            let secret = SecretBytes::from_utf8(token).expect("non-empty token");
            assert!(
                EngineConfig::new(4711)
                    .expect("port")
                    .with_xiaomi_secret("12345", Arc::new(secret))
                    .is_err(),
                "must reject token {token:?}"
            );
        }
        // An empty token cannot even be wrapped in the zeroizing type, so there is no way
        // to hand it to the config: that is the fail-closed outcome for the empty value.
        assert!(SecretBytes::from_utf8("").is_err());
        let valid_secret = Arc::new(SecretBytes::from_utf8("token").expect("secret"));
        for uid in ["", "12a", "user-1"] {
            assert!(
                EngineConfig::new(4711)
                    .expect("port")
                    .with_xiaomi_secret(uid, Arc::clone(&valid_secret))
                    .is_err(),
                "must reject account id {uid:?}"
            );
        }
    }

    #[test]
    fn xiaomi_cloud_only_sources_and_ip_literal_hosts_are_validated() {
        // A camera with no LAN address keeps the upstream URL shape with an empty host; the
        // engine's CS2 producer then uses WAN direct / Xiaomi cloud relay. The source must
        // still render as one quoted YAML scalar.
        let cloud_only = StreamRegistration::xiaomi(
            "cam_did-9",
            "xiaomi://12345:cn@?did=did-9&model=chuangmi.camera.ipc019",
        )
        .expect("valid cloud-only source");
        let config = EngineConfig::new(4711)
            .expect("port")
            .with_streams(vec![cloud_only])
            .with_xiaomi_secret(
                "12345",
                Arc::new(SecretBytes::from_utf8("V1:synthetic-token").expect("secret")),
            )
            .expect("account");
        let yaml = config.render_validated_yaml().expect("valid config");
        assert!(
            yaml.contains(
                "cam_did-9: \"xiaomi://12345:cn@?did=did-9&model=chuangmi.camera.ipc019\""
            ),
            "{yaml}"
        );

        // Both IP literal forms are accepted; anything else is not a camera host.
        StreamRegistration::xiaomi("cam_6", "xiaomi://1:us@[fe80::1]?did=d6&model=m.camera.x")
            .expect("bracketed IPv6 host");
        for bad in [
            "xiaomi://12345:cn@camera.local?did=1&model=m",
            "xiaomi://12345:cn@10.0.0.2:8080?did=1&model=m",
            "xiaomi://12345:cn@@192.168.1.50?did=1&model=m",
        ] {
            assert_eq!(
                StreamRegistration::xiaomi("cam_1", bad).err(),
                Some(ConfigError::InvalidXiaomiStream),
                "must reject {bad:?}"
            );
        }
    }

    #[test]
    fn xiaomi_account_is_constructible_only_from_a_zeroizing_secret() {
        // C16b-01: the `String` constructor and the `impl Into<String>` config setters are
        // gone. The only way in is a `SecretBytes`, which owns and wipes its bytes.
        let secret_text = "V1:secret-only-construction-token";
        let secret = Arc::new(SecretBytes::from_utf8(secret_text).expect("secret"));
        let account = XiaomiAccount::from_secret("12345", Arc::clone(&secret)).expect("account");

        // The exposed token borrows the zeroizing buffer (identical pointer, no copy).
        let exposed = account.expose_pass_token().expect("token");
        assert_eq!(exposed, secret_text);
        assert_eq!(exposed.as_ptr(), secret.expose_secret().as_ptr());
        assert_eq!(exposed.len(), secret.expose_secret().len());

        // `Clone` shares the same `Arc<SecretBytes>`; it does not copy the token.
        let cloned = account.clone();
        assert_eq!(
            cloned.expose_pass_token().expect("token").as_ptr(),
            exposed.as_ptr()
        );
        let cloned_debug = format!("{cloned:?}");
        assert!(cloned_debug.contains("<redacted>"), "{cloned_debug}");
        assert!(!cloned_debug.contains(secret_text), "{cloned_debug}");

        // The config setter takes the same zeroizing handle and redacts it in Debug.
        let config = EngineConfig::new(4711)
            .expect("port")
            .with_xiaomi_secret("12345", Arc::clone(&secret))
            .expect("account");
        let config_debug = format!("{config:?}");
        assert!(!config_debug.contains(secret_text), "{config_debug}");
        // The single intended exposure is the in-memory YAML handed to the engine.
        let yaml = config.render_validated_yaml().expect("yaml");
        assert!(yaml.contains(secret_text), "{yaml}");
    }

    #[test]
    fn port_zero_is_rejected() {
        assert_eq!(EngineConfig::new(0).unwrap_err(), ConfigError::InvalidPort);
    }

    #[test]
    fn loopback_v6_listener_is_accepted() {
        let yaml = "api:\n  listen: \"[::1]:4711\"\n";
        assert!(validate_yaml(yaml).is_ok());
    }
}
