//! Consolidated fast test suite for `erly-storage`.

#[cfg(feature = "dets")]
mod dets_lookup;
#[cfg(feature = "dets")]
mod dets_oracle;
#[cfg(feature = "dets")]
mod dets_probe;
#[cfg(feature = "dets")]
mod dets_properties;
#[cfg(feature = "dets")]
mod dets_unit;

#[cfg(feature = "disk-log")]
mod disk_log_oracle;
#[cfg(feature = "disk-log")]
mod disk_log_probe;
#[cfg(feature = "disk-log")]
mod disk_log_properties;
#[cfg(feature = "disk-log")]
mod disk_log_unit;
#[cfg(feature = "disk-log")]
mod disk_log_write;

#[cfg(feature = "ets")]
mod ets_oracle;
#[cfg(feature = "ets")]
mod ets_probe;
#[cfg(feature = "ets")]
mod ets_property;
#[cfg(feature = "ets")]
mod ets_unit;
#[cfg(feature = "ets")]
mod ets_write;

#[cfg(feature = "mnesia")]
mod mnesia_oracle;
#[cfg(feature = "mnesia")]
mod mnesia_properties;
#[cfg(feature = "mnesia")]
mod mnesia_unit;
