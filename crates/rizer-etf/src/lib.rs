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
mod term;

pub use decode::{decode_term, decode_with_prefix};
pub use encode::{encode_term, encode_with_prefix};
pub use error::DecodeError;
pub use term::{
    BigInt, BitBinary, EtfFloat, Export, InvalidBitCountError, NewFun, NonFiniteFloatError, Sign,
    Term,
};
