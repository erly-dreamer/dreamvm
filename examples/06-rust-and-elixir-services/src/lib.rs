//! The Rust half of the fulfillment application.
//!
//! `src/main.rs` links this library into the program that boots DREAM.
//! `dreamvm test` also loads it into the VM that runs the ExUnit suite in
//! `beam/test`, so the Elixir tests talk to the same Rust service.

pub mod catalog_resource;
pub mod stock_service;
