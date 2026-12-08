//! Calling the Elixir module `Fulfillment.TaxPolicy` from Rust.
//!
//! `#[beam_module]` turns the body-less signature below into typed Rust
//! functions. Each call runs the Elixir function in a short-lived BEAM process,
//! encodes the Rust arguments, and decodes the result as `i64`. Anything that
//! goes wrong arrives as an `ImportError` value:
//!
//! - `ImportError::Raised` when the Elixir code raises (an unknown region),
//! - `ImportError::Timeout` when it does not answer in time,
//! - `ImportError::Undef` when the module or function is not loaded.

use dreamvm::imports::beam_module;

#[beam_module("Elixir.Fulfillment.TaxPolicy")]
pub mod tax_policy {
    /// `Fulfillment.TaxPolicy.calculate!(region, subtotal_cents)`: the tax in
    /// cents. Generates `calculate` (async) and `calculate_blocking`.
    #[import(name = "calculate!")]
    pub fn calculate(region: &str, subtotal_cents: i64) -> i64;
}
