//! Module routing scope for OTP's `os_mon` application callbacks.

/// Modules whose application callbacks need interpreter setup before dispatch.
pub const OS_MON_MODULES: &[&str] = &["os_mon"];
