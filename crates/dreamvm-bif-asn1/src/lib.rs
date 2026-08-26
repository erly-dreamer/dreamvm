//! BER/DER TLV encode and decode, plus PER bit-stream packing, for the
//! `asn1rt_nif` BIF surface that OTP's `:public_key` and `:ssl` applications
//! rely on.
//!
//! DREAM provides the three functions that OTP ships as the `asn1rt_nif`
//! NIF, implemented here as in-process BIFs with no native code:
//!
//! - `asn1rt_nif:decode_ber_tlv/1` decodes one BER TLV from a binary or
//!   iolist, returning `{TLV, Rest}`.
//! - `asn1rt_nif:encode_ber_tlv/1` encodes a TLV tree back to a binary.
//! - `asn1rt_nif:encode_per_complete/1` packs an OTP-internal PER instruction
//!   stream into its final byte-aligned binary.
//!
//! ## Quick start
//!
//! The three BIFs are registered by module, function, and arity and resolved
//! into a dispatch table at VM startup:
//!
//! ```
//! use dreamvm_bif_asn1::{BifTable, BIF_REGISTRY};
//!
//! let table = BifTable::new();
//! assert_eq!(BIF_REGISTRY.len(), 3);
//! assert!(table.lookup("asn1rt_nif", "decode_ber_tlv", 1).is_some());
//! assert!(table.lookup("asn1rt_nif", "encode_ber_tlv", 1).is_some());
//! assert!(table.lookup("asn1rt_nif", "encode_per_complete", 1).is_some());
//! ```
//!
//! The interpreter dispatches resolved calls through [`BifTable::dispatch`];
//! the BIF bodies themselves take and return `Term` values.
//!
//! ## Background: what these BIFs back
//!
//! ASN.1 BER (Basic Encoding Rules) and DER (Distinguished Encoding Rules)
//! are the wire formats for X.509 certificates. OTP's `:public_key`
//! application parses and emits certificates through the `asn1rt_nif` NIF, and
//! `:ssl` certificate validation depends on the same path. OTP ships these as
//! native code for speed; DREAM implements them directly in Rust as BIFs
//! registered under the `asn1rt_nif` module, so generated Erlang and
//! `:public_key` code calls them unmodified.
//!
//! The codec reproduces OTP's exact term shape: tags are packed into a single
//! unsigned integer (class bits in the upper bits, tag number in the lower
//! bits), and a value is either a binary (primitive element) or a list of
//! nested `{Tag, Value}` tuples (constructed element). No external ASN.1
//! library is pulled in; the codec is written directly against the OTP
//! behaviour.
//!
//! Encoding validates and sizes the tree into a flat, heap-backed plan before
//! emitting into one pre-sized output buffer. Constructed subtrees are not
//! copied through each ancestor, and deeply nested valid input does not consume
//! the Rust call stack.
//!
//! ## Main entry points
//!
//! - [`BifTable`]: runtime dispatch table built from the registry.
//! - [`BIF_REGISTRY`]: the static list of the three `asn1rt_nif` BIFs.
//! - [`BifEntry`] and [`BifFn`]: the registration record and
//!   function-pointer type.
//!
//! ## Related crates
//!
//! - `dreamvm-term`: the `Term` values the BIFs consume and produce, and the
//!   `BifResolver` trait `BifTable` implements.
//! - `dreamvm-error`: the `Exception` type decode failures raise.
//! - `dreamvm-bif-erlang`: the sibling BIF family covering `erlang:*` and
//!   related modules.
//! - `dreamvm-bif-ssl`: consumes this codec for TLS certificate handling.
//!
//! ## Runtime stance
//!
//! Sans-io: pure data conversion with no I/O, no async, and no runtime
//! dependency. Safe Rust throughout (`#![forbid(unsafe_code)]`).
//!
//! Out of scope: schema-driven ASN.1 compilation (OTP's ASN.1 compiler
//! generates Erlang modules that call these BIFs; compiling arbitrary
//! schemas is not this crate's job), PEM parsing (handled by pure-Erlang OTP
//! stdlib), and public-key cryptography (which lives in `dreamvm-bif-crypto`
//! and `dreamvm-bif-ssl`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ber;
/// Hidden Term-free BER tree authority for same-layer workspace consumers.
#[doc(hidden)]
pub mod ber_document;
mod dispatch;
mod iolist;
mod per;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
