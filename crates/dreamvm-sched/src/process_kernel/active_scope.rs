//! The active BEAM slot facade (ActiveBeamKernelResidentScope), split by concern.

#[cfg(feature = "beam")]
mod exception;
#[cfg(feature = "beam")]
mod materialize;
#[cfg(feature = "beam")]
mod nif;
#[cfg(feature = "beam")]
mod port;
#[cfg(feature = "beam")]
mod process_bif;
#[cfg(feature = "beam")]
mod process_info;
#[cfg(feature = "beam")]
mod resident_bif;
#[cfg(feature = "beam")]
mod send;
#[cfg(feature = "beam")]
mod spawn;
#[cfg(feature = "beam")]
pub(crate) mod system;
#[cfg(feature = "beam")]
mod trace;
