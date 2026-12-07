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
//! - The configuration contains no credential material. Account/stream secrets travel
//!   separately (session key on the same pipe, capability tokens per request).

use crate::client::LoopbackEndpoint;

/// IPv4 loopback address used for every engine listener.
pub const LOOPBACK_HOST: &str = "127.0.0.1";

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
}

/// In-memory engine configuration (one loopback API listener).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    api_port: u16,
}

impl EngineConfig {
    /// Configuration with the API listener on `127.0.0.1:<api_port>`.
    pub fn new(api_port: u16) -> Result<Self, ConfigError> {
        if api_port == 0 {
            return Err(ConfigError::InvalidPort);
        }
        Ok(Self { api_port })
    }

    /// The configured API port.
    pub fn api_port(&self) -> u16 {
        self.api_port
    }

    /// Loopback endpoint of the control API.
    pub fn endpoint(&self) -> Result<LoopbackEndpoint, ConfigError> {
        LoopbackEndpoint::new(self.api_port).map_err(|_| ConfigError::InvalidPort)
    }

    /// Renders the YAML that is handed to the engine over the pipe.
    ///
    /// Keep this function the single source of the engine config: the supervisor calls
    /// [`EngineConfig::validate`] on exactly these bytes before sending them.
    pub fn render_yaml(&self) -> String {
        format!(
            "# CamDeck Fork engine configuration.\n\
             # Generated in memory by the supervisor and delivered on the inherited pipe.\n\
             # Loopback only: no wildcard bind, no external ICE server.\n\
             api:\n  listen: \"{LOOPBACK_HOST}:{port}\"\n\
             rtsp:\n  listen: \"\"\n\
             webrtc:\n  listen: \"\"\n  candidates: []\n\
             log:\n  level: warn\n",
            port = self.api_port
        )
    }

    /// Renders and validates, returning the YAML that may be sent to the child.
    pub fn render_validated_yaml(&self) -> Result<String, ConfigError> {
        let yaml = self.render_yaml();
        validate_yaml(&yaml)?;
        Ok(yaml)
    }

    /// Checks that the rendered configuration cannot expose a non-loopback surface.
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_yaml(&self.render_yaml())
    }
}

/// Validates rendered engine YAML against the loopback-only invariant.
///
/// Rules:
/// - every `listen:` value must be `""`, `127.0.0.1:<port>` or `[::1]:<port>`;
/// - the string `0.0.0.0`, `::` or `[::]` anywhere is a wildcard violation;
/// - `stun:`/`turn:` keys (external ICE servers) are rejected;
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
        assert!(!yaml.contains("0.0.0.0"));
        assert!(!yaml.to_ascii_lowercase().contains("stun"));
        assert!(!yaml.to_ascii_lowercase().contains("turn"));
        assert_eq!(config.endpoint().expect("endpoint").port(), 4711);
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
    fn port_zero_is_rejected() {
        assert_eq!(EngineConfig::new(0).unwrap_err(), ConfigError::InvalidPort);
    }

    #[test]
    fn loopback_v6_listener_is_accepted() {
        let yaml = "api:\n  listen: \"[::1]:4711\"\n";
        assert!(validate_yaml(yaml).is_ok());
    }
}
