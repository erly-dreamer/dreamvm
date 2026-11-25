//! Consolidated fast test suite for `erly-epmd`.

#[cfg(feature = "blocking")]
mod blocking_unit;
#[cfg(feature = "cookie")]
mod cookie_oracle;
#[cfg(feature = "cookie")]
mod cookie_unit;
#[cfg(feature = "host")]
mod daemon_unit;
mod epmd_oracle;
mod epmd_unit;
#[cfg(all(feature = "host", feature = "tokio"))]
mod host_tokio_roundtrip;
mod proptest_round_trip;
#[cfg(feature = "tokio")]
mod tokio_unit;
