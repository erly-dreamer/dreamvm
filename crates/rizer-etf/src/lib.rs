//! Erlang external term format (ETF) encode and decode.
//!
//! See `docs/crates/rizer-etf.md` for scope, performance budget,
//! test strategy, and the open questions whose resolution will be
//! reflected in the type bodies below.
//!
//! This crate is layer 2 per ADR 0001 and depends on
//! [`rizer_symbols`] for identity types per ADR 0004. Per ADR 0008
//! the differential oracle for ETF lives in
//! `crates/rizer-etf/tests/fixtures/etf_oracle.toml`, regenerated
//! by `cargo xtask gen-etf-oracle`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decode;
mod encode;
mod error;
mod probe;
mod term;
mod term_shape;

pub use decode::{
    decode_term, decode_term_resolving_cache_refs, decode_term_with_cache_refs, decode_with_prefix,
};
pub use encode::{encode_term, encode_with_prefix};
pub use error::DecodeError;
pub use probe::probe;
pub use term::{
    BigInt, BitBinary, EtfFloat, Export, InvalidBitCountError, NewFun, NonFiniteFloatError, Sign,
    Term,
};
pub use term_shape::{TermDescription, describe_term, etf_map_get_atom_strict, term_to_u64};
