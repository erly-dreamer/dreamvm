//! Consolidated live-OTP integration tests for `erly-dist`.

#[cfg(feature = "blocking")]
mod blocking_realotp;
#[cfg(all(feature = "pool", feature = "blocking"))]
mod pool_blocking_realotp;
#[cfg(all(feature = "pool", feature = "tokio"))]
mod pool_tokio_realotp;
#[cfg(all(feature = "blocking", feature = "tls"))]
mod tls_blocking_realotp;
#[cfg(feature = "tokio")]
mod tokio_realotp;
