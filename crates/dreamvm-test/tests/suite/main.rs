//! Consolidated embedded-VM and fixture integration test suite for `dreamvm-test`.

#![cfg(feature = "runtime")]

mod embedded_vm;
mod lists_ho_oracle;
mod live_facade;
mod nif_convert;
mod nif_resource;
mod oracle_and_macros;
mod services_and_sim;
mod stub_server;
mod test_cluster;
