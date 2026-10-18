//! The ProcessKernel boundary, split by concern.

#[cfg(feature = "beam")]
mod parked;
mod port;
mod residents;
mod test_hooks;
