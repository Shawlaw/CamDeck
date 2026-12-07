//! Shared domain model for CamDeck Fork.
//!
//! This crate intentionally has **no** I/O, no async runtime and no UI dependency:
//! every other crate may depend on it, so it must stay cheap to compile and free of
//! platform assumptions. Protocol clients, engine supervision, playback and the
//! desktop shell each own their own traits and errors.
//!
//! The types here describe the product vocabulary frozen by the design: a camera with
//! capabilities, a grid layout of 1/4/9/16 slots, and the session identity used to
//! address one live stream.

#![deny(missing_docs)]
#![deny(unsafe_code)]

pub mod camera;
pub mod error;
pub mod ids;
pub mod layout;

pub use camera::{Camera, CameraState, Capabilities, StreamQuality};
pub use error::CoreError;
pub use ids::{CameraId, SessionId};
pub use layout::{GridSize, Layout};
