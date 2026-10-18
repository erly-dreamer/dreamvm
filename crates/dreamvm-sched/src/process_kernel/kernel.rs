//! The ProcessKernel boundary, split by concern.

mod drive;
mod exit;
mod ingress;
#[cfg(feature = "beam")]
mod parked;
mod port;
mod publish;
mod residents;
mod rust_host;
mod spawn;
mod test_hooks;
#[cfg(feature = "beam")]
mod trace;
