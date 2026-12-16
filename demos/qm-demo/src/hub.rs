//! Re-export of the production multi-party SFU/MCU [`Hub`] from `qm-sfu`.
//!
//! Kept as a thin facade in `qm-demo` so existing `crate::hub::*` imports continue working
//! while the implementation lives cleanly in `crates/qm-sfu/src/hub.rs`.
pub use qm_sfu::hub::*;
