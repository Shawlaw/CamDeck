//! Service seams consumed by the desktop shell.
//!
//! * [`device`] — account/device service seam + synthetic service (previews, tests);
//! * [`account`] — real Xiaomi cloud service on top of `crates/micloud` (C16);
//! * [`qr_image`] — QR PNG encoder for the mock login path (the real path serves SSO bytes);
//! * [`store`] — typed JSON persistence for shell-owned settings/layout.
//!
//! Engine lifecycle lives in [`crate::engine`] because the window-close path depends on
//! it directly.

pub mod account;
pub mod device;
pub mod qr_image;
pub mod store;
