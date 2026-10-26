//! The ProcessKernel boundary, split by concern.

#[cfg(feature = "beam")]
mod apply;
mod drive;
mod exit;
mod ingress;
#[cfg(feature = "beam")]
mod owner_transfer;
#[cfg(feature = "beam")]
mod parked;
mod port;
#[cfg(feature = "beam")]
mod process_info;
mod publish;
mod residents;
mod rust_host;
mod signals;
#[cfg(feature = "beam")]
pub(crate) use signals::SelectedSignalDrainOutcome;
mod spawn;
mod test_hooks;
#[cfg(feature = "beam")]
mod trace;
