#![allow(missing_docs)]

//! Consolidated integration test suite for `erly-beam`.

mod beam_oracle;
#[cfg(feature = "companion")]
mod companion_api;
mod decode_realfixture;
mod decode_unit;
#[cfg(feature = "disasm")]
mod disasm_corrupt;
#[cfg(feature = "disasm")]
mod disasm_oracle;
#[cfg(feature = "disasm")]
mod disasm_smoke;
mod probe;
mod rewrite;
