//! The ProcessKernel boundary, split by concern.

mod exit;
#[cfg(feature = "beam")]
mod parked;
mod port;
mod residents;
mod test_hooks;
