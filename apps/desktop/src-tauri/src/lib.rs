//! CamDeck Fork desktop shell library.
//!
//! The binary is a thin Tauri host (`src/main.rs`); everything testable lives here:
//! typed IPC commands, the loopback UI + control server, the service seams, the player
//! interface stub and the shell state.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod assets;
pub mod buildinfo;
pub mod camera_controls;
pub mod control;
pub mod engine;
pub mod ipc;
pub mod player;
pub mod recording;
pub mod sd;
pub mod server;
pub mod services;
pub mod state;

pub use assets::TauriAssetSource;
pub use control::IpcControl;
pub use state::AppState;
