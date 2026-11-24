#![allow(missing_docs)]

//! Consolidated integration test suite for `erly-release`.

#[cfg(feature = "tarball")]
mod accessors;
mod app_resource_proptest_round_trip;
mod app_resource_realfixture;
mod app_resource_unit;
mod appup_proptest_round_trip;
mod appup_realfixture;
mod appup_source_bytes;
mod appup_unit_errors;
mod appup_unit_printer_regressions;
mod appup_unit_term_shapes;
mod boot_script_decoding;
mod boot_script_encoding;
mod boot_script_probe;
mod boot_script_proptest_round_trip;
mod boot_script_realfixture;
mod boot_script_round_trip;
mod config_oracle;
mod config_properties;
mod config_realfixture;
#[cfg(feature = "project")]
mod project_detect;
#[cfg(feature = "project")]
mod project_lock_mix_lock;
#[cfg(feature = "project")]
mod project_lock_realfixture;
#[cfg(feature = "project")]
mod project_lock_rebar_lock;
#[cfg(feature = "project")]
mod project_probe_parse;
#[cfg(feature = "project")]
mod project_probe_unit;
#[cfg(feature = "project")]
mod project_unit;
mod proptest_rel_round_trip;
#[cfg(feature = "tarball")]
mod realfixture;
mod registry;
mod rel_source_bytes;
mod relup_proptest_round_trip;
mod relup_realfixture;
mod relup_source_bytes;
mod relup_unit_errors;
mod relup_unit_term_shapes;
#[cfg(feature = "tarball")]
mod unit_path_traversal;
mod unit_rel_term;
#[cfg(feature = "tarball")]
mod unit_walk_errors;
