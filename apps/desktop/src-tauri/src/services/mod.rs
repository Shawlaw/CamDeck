//! Service seams consumed by the desktop shell.
//!
//! * [`device`] — account/device service (C06 implements it; mock for previews);
//! * [`store`] — typed JSON persistence for shell-owned settings/layout.
//!
//! Engine lifecycle lives in [`crate::engine`] because the window-close path depends on
//! it directly.

pub mod device;
pub mod store;
