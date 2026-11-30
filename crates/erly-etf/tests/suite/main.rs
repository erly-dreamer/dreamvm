#![allow(missing_docs)]

//! Consolidated integration test suite for `erly-etf`.

#![allow(clippy::approx_constant)]

#[cfg(feature = "std")]
mod chained_lists;
#[cfg(feature = "consult")]
mod consult_deep_nesting;
#[cfg(feature = "consult")]
mod consult_oracle;
#[cfg(feature = "consult")]
mod consult_probe;
#[cfg(feature = "consult")]
mod consult_proptest;
#[cfg(feature = "consult")]
mod consult_realfixture;
#[cfg(feature = "consult")]
mod consult_unit_atoms;
#[cfg(feature = "consult")]
mod consult_unit_binaries;
#[cfg(feature = "consult")]
mod consult_unit_collections;
#[cfg(feature = "consult")]
mod consult_unit_errors;
#[cfg(feature = "consult")]
mod consult_unit_numbers;
#[cfg(feature = "consult")]
mod consult_unit_strings_chars;
// The Dbgi fixture is a COMPRESSED ETF payload; decompression requires
// the `std` feature (flate2), so the module is std-only.
#[cfg(feature = "std")]
mod decode_realfixture;
#[cfg(feature = "std")]
mod decode_unit;
#[cfg(feature = "ei")]
mod ei_print_oracle;
#[cfg(feature = "ei")]
mod ei_term_oracle;
#[cfg(feature = "ei")]
mod ei_term_probe;
#[cfg(feature = "ei")]
mod ei_term_unit;
#[cfg(feature = "std")]
mod encode_minor_version;
mod encode_stack_safety;
#[cfg(feature = "std")]
mod etf_oracle;
#[cfg(feature = "io-lib")]
mod io_lib_api;
#[cfg(feature = "io-lib")]
mod io_lib_oracle;
#[cfg(feature = "io-lib")]
mod io_lib_stack_safety;
mod order_oracle;
#[cfg(feature = "packet")]
mod packet_oracle;
#[cfg(feature = "packet")]
mod packet_proptest;
mod portable_hash_oracle;
#[cfg(feature = "std")]
mod probe;
mod roundtrip;
#[cfg(feature = "serde")]
mod serde_roundtrip;
mod term_shape_values;
mod term_stack_safety;
