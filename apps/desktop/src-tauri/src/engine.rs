//! Engine lifecycle hand-off.
//!
//! C04 froze the player architecture (ADR-0004) and C05/C08 own the real engine
//! supervisor (job-object containment, loopback-only listeners, exact-origin CORS).
//! C07 only needs two things: a typed status for the UI and a shutdown hook that the
//! window-close path must call so no engine/child process outlives the window.
//!
//! [`EngineLifecycle`] is the seam C08 implements. This module ships a placeholder that
//! reports "supervisor not integrated" and a mock used by the `mock-backend` build for
//! UI previews; neither pretends the engine is running.

use std::sync::Mutex;

use crate::ipc::types::{
    Component, EngineReason, EngineState, EngineStatus, IpcError, IpcResult, UnavailableReason,
};

/// Minimal engine lifecycle surface consumed by the desktop shell.
pub trait EngineLifecycle: Send + Sync {
    /// Current engine status (never blocks on the engine itself).
    fn status(&self) -> EngineStatus;
    /// Release the engine and every child process. Idempotent; called on window close
    /// and on application exit. C08 replaces the placeholder with the supervisor's
    /// shutdown (job-object kill + verified no orphans).
    fn shutdown(&self) -> IpcResult<()>;
}

/// Release-build placeholder: no engine is started by C07.
#[derive(Debug, Default)]
pub struct UnintegratedEngine {
    stopped: Mutex<bool>,
}

impl UnintegratedEngine {
    /// Creates the placeholder.
    pub fn new() -> Self {
        Self::default()
    }
}

impl EngineLifecycle for UnintegratedEngine {
    fn status(&self) -> EngineStatus {
        let stopped = *self.stopped.lock().expect("engine state lock");
        if stopped {
            EngineStatus {
                state: EngineState::Stopped,
                reason: Some(EngineReason::NotStarted),
                port: None,
            }
        } else {
            EngineStatus {
                state: EngineState::Unavailable,
                reason: Some(EngineReason::SupervisorNotIntegrated),
                port: None,
            }
        }
    }

    fn shutdown(&self) -> IpcResult<()> {
        *self.stopped.lock().expect("engine state lock") = true;
        Ok(())
    }
}

/// Mock engine used by the `mock-backend` build so the UI can render both the neutral
/// and the failure banner. The port is synthetic and is never dialed by the UI.
pub struct MockEngine {
    scenario: MockEngineScenario,
    stopped: Mutex<bool>,
}

/// Scenario for the mock engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockEngineScenario {
    /// Ready, synthetic port.
    Ready,
    /// Unreachable (failure banner + retry path).
    Down,
}

impl MockEngine {
    /// Creates the mock engine for one scenario.
    pub fn new(scenario: MockEngineScenario) -> Self {
        Self { scenario, stopped: Mutex::new(false) }
    }
}

/// Synthetic port reported by the mock engine. Documented as synthetic; never dialed.
pub const MOCK_ENGINE_PORT: u16 = 39201;

impl EngineLifecycle for MockEngine {
    fn status(&self) -> EngineStatus {
        if *self.stopped.lock().expect("engine state lock") {
            return EngineStatus {
                state: EngineState::Stopped,
                reason: Some(EngineReason::NotStarted),
                port: None,
            };
        }
        match self.scenario {
            MockEngineScenario::Ready => EngineStatus {
                state: EngineState::Ready,
                reason: None,
                port: Some(MOCK_ENGINE_PORT),
            },
            MockEngineScenario::Down => EngineStatus {
                state: EngineState::Error,
                reason: Some(EngineReason::Unreachable),
                port: None,
            },
        }
    }

    fn shutdown(&self) -> IpcResult<()> {
        *self.stopped.lock().expect("engine state lock") = true;
        Ok(())
    }
}

/// Placeholder used when a command asks the engine supervisor something it does not own.
pub fn not_integrated() -> IpcError {
    IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::NotIntegrated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unintegrated_engine_is_honest_and_shuts_down() {
        let engine = UnintegratedEngine::new();
        assert_eq!(engine.status().state, EngineState::Unavailable);
        assert_eq!(
            engine.status().reason,
            Some(EngineReason::SupervisorNotIntegrated)
        );
        engine.shutdown().expect("shutdown");
        assert_eq!(engine.status().state, EngineState::Stopped);
        // Idempotent second call.
        engine.shutdown().expect("shutdown twice");
    }

    #[test]
    fn mock_engine_reports_ready_or_down() {
        let ready = MockEngine::new(MockEngineScenario::Ready);
        assert_eq!(ready.status().state, EngineState::Ready);
        assert_eq!(ready.status().port, Some(MOCK_ENGINE_PORT));
        let down = MockEngine::new(MockEngineScenario::Down);
        assert_eq!(down.status().state, EngineState::Error);
        assert_eq!(down.status().reason, Some(EngineReason::Unreachable));
        down.shutdown().expect("shutdown");
        assert_eq!(down.status().state, EngineState::Stopped);
    }
}
