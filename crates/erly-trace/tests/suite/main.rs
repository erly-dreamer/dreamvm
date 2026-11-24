//! Consolidated fast test suite for `erly-trace`.

#[cfg(feature = "cover")]
mod cover_oracle;
#[cfg(all(feature = "cover", feature = "serde"))]
mod cover_serde_roundtrip;
#[cfg(feature = "cover")]
mod cover_unit;

#[cfg(feature = "profilers")]
mod cprof_oracle;
#[cfg(feature = "profilers")]
mod cprof_probe;
#[cfg(feature = "profilers")]
mod cprof_property;
#[cfg(feature = "profilers")]
mod cprof_unit;

#[cfg(feature = "profilers")]
mod eprof_oracle;
#[cfg(feature = "profilers")]
mod eprof_probe;
#[cfg(feature = "profilers")]
mod eprof_property;
#[cfg(feature = "profilers")]
mod eprof_unit;

#[cfg(feature = "events")]
mod events_oracle_test;
#[cfg(feature = "events")]
mod events_probe;
#[cfg(feature = "events")]
mod events_property_tests;
#[cfg(feature = "events")]
mod events_streaming_resync;
#[cfg(feature = "events")]
mod events_unit_tests;

#[cfg(feature = "profilers")]
mod fprof_analysis;
#[cfg(feature = "profilers")]
mod fprof_error_paths;
#[cfg(feature = "profilers")]
mod fprof_oracle;
#[cfg(feature = "profilers")]
mod fprof_probe;
#[cfg(feature = "profilers")]
mod fprof_property;
#[cfg(feature = "profilers")]
mod fprof_streaming;

#[cfg(feature = "instrument")]
mod instrument_oracle;
#[cfg(feature = "instrument")]
mod instrument_unit;

#[cfg(feature = "profilers")]
mod msacc_oracle;
#[cfg(feature = "profilers")]
mod msacc_probe;
#[cfg(feature = "profilers")]
mod msacc_unit;

#[cfg(feature = "profilers")]
mod ttb_oracle;
#[cfg(feature = "profilers")]
mod ttb_properties;
#[cfg(feature = "profilers")]
mod ttb_unit;
