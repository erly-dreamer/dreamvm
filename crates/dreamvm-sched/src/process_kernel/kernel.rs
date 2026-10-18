//! The ProcessKernel boundary, split by concern.

mod exit;
mod ingress;
#[cfg(feature = "beam")]
mod parked;
mod port;
mod publish;
mod residents;
mod test_hooks;
