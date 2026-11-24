//! Consolidated live-OTP `epmd` subprocess tests for `erly-epmd`.

#[cfg(feature = "blocking")]
mod blocking_realotp;
#[cfg(feature = "tokio")]
mod tokio_realotp;
