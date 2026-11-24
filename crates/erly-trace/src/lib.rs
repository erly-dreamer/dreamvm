//! Sans-I/O BEAM trace events, TTB session readers, profiler decoders
//! (`cprof`, `eprof`, `fprof`, `msacc`), coverage models (`cover`), and
//! allocator/carrier diagnostics (`instrument`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod continuous;
#[cfg(feature = "cover")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod cover;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod cprof;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod eprof;
#[cfg(feature = "events")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod events;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod fprof;
#[cfg(feature = "instrument")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod instrument;
#[cfg(feature = "profilers")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod msacc;
#[cfg(feature = "profilers")]
#[allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod ttb;
