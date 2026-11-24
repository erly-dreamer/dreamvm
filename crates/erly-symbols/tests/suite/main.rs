#![allow(missing_docs)]

//! Consolidated integration test suite for `erly-symbols`.

mod atom_oracle;
mod atom_props;
mod atom_realfixture;
mod elixir_module_oracle;
mod gleam_module_oracle;
mod identity_order_oracle;
mod identity_props;
mod module_ref_props;
mod monitor_target;
#[cfg(feature = "serde")]
mod serde_roundtrip;
