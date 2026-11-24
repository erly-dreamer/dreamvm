//! Offline BEAM persistence formats: ETS `tab2file` snapshots, DETS v9 tables,
//! `disk_log` logs, and Mnesia data directories.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "dets")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod dets;
#[cfg(feature = "disk-log")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod disk_log;
#[cfg(feature = "ets")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod ets;
#[cfg(feature = "mnesia")]
#[allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc
)]
pub mod mnesia;
