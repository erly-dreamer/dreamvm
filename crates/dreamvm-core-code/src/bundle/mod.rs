//! Runtime bundles, embedded OTP/Elixir/application archives, `.ez` archives,
//! code search paths (`CodePath`), OTP `.boot` script parsing, and `.app`
//! descriptor packing.

pub mod app_descriptor;
pub mod application_bundle;
pub(crate) mod archive_entry;
pub mod artifacts;
pub mod boot;
pub mod code_path;
pub mod embedded;
pub mod erts_bindir;
pub(crate) mod ez_archive;
pub mod runtime_bundle;
