//! Decode and encode Erlang's external term format (ETF).
//!
//! ETF is the binary serialization Erlang uses for `term_to_binary/1`
//! and `binary_to_term/1`. Every BEAM file chunk that carries a term
//! payload, every Erlang distribution message body, and every
//! `erlang:term_to_binary/1` capture passes through this format. This
//! crate reads those bytes into a typed [`Term`] and writes typed
//! values back out to bytes that Erlang accepts.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::{decode_with_prefix, encode_with_prefix, Term};
//! use erly_symbols::Atom;
//!
//! let original = Term::Tuple(vec![
//!     Term::Atom(Atom::known("ok")),
//!     Term::SmallInteger(42),
//! ]);
//! let bytes = encode_with_prefix(&original);
//! let decoded = decode_with_prefix(&bytes).unwrap();
//! assert_eq!(decoded, original);
//! ```
//!
//! ## Background
//!
//! ETF is a tagged binary format: each value starts with a tag byte
//! that identifies its type (atom, integer, tuple, list, binary, pid,
//! ...), followed by the payload. Every Erlang value can be serialized
//! to ETF. The format is self-describing and platform-independent.
//!
//! If you are coming from Rust and have not worked with Erlang before:
//! ETF plays the role that serde + bincode or msgpack might in a
//! Rust-only project, but the tag set is Erlang-specific. Atoms
//! (named constants), pids, ports, and references are first-class
//! value types because they are first-class in Erlang.
//!
//! If you are coming from the BEAM side: this crate is
//! `binary_to_term` and `term_to_binary` in Rust for portable ETF. Legacy
//! identity, atom, and float tags decode into their modern [`Term`] shapes.
//!
//! ## Main entry points
//!
//! - [`Term`] - the enum holding every Erlang value type. Pattern-match
//!   on its variants to inspect a decoded value.
//! - [`decode_with_prefix`] / [`encode_with_prefix`] - standalone
//!   decode and encode with the leading `131` version byte. This is
//!   what `term_to_binary/1` produces and what most callers need.
//! - [`decode_term`] / [`encode_term`] - decode and encode without the
//!   version byte, returning the unread tail on decode and appending to
//!   a caller-owned buffer on encode. Used by the distribution layer
//!   and by chained encoders.
//! - [`DecodeError`] - typed errors for each failure mode (truncated
//!   input, unknown tag, invalid UTF-8 in an atom, non-finite float,
//!   duplicate map key, etc.).
//! - [`visitor`] - stream ETF bytes into [`EtfVisitor`] callbacks
//!   ([`visit_term`], [`visit_with_prefix`]) without building a [`Term`]
//!   tree. [`decode_term_resolving_cache_refs`] and
//!   [`visit_term_resolving_cache_refs`] additionally resolve
//!   `ATOM_CACHE_REF` against a per-message atom table.
//! - [`probe`] - cheap plausibility check for whether a byte slice starts
//!   with an ETF version byte and a byte in the ETF tag range. Useful to
//!   route bytes when a tool reads several BEAM formats; it does not
//!   validate the payload, [`decode_with_prefix`] does.
//!
//! ## Optional modules
//!
//! Four modules are feature-gated and off by default. Enabling a module's
//! feature (`consult`, `ei`, `io-lib`, or `packet`) also enables the
//! default `std` feature: `consult` parses the `file:consult/1`-
//! acceptable subset of Erlang source text; `ei` provides the
//! `erl_interface` (`ei`) text-term parser and printer dialects; `io_lib`
//! renders terms to text like OTP's `io_lib`, within the limits its
//! module docs record; `packet` decodes OTP's `erlang:decode_packet/3`
//! packet grammars.
//!
//! ## Inspecting a term
//!
//! ETF decodes integers into three [`Term`] variants that reflect the ETF wire
//! tag rather than disjoint numeric ranges:
//!
//! - [`Term::SmallInteger(u8)`](Term::SmallInteger) for `SMALL_INTEGER_EXT`
//! - [`Term::Integer(i32)`](Term::Integer) for `INTEGER_EXT`
//! - [`Term::BigInt(BigInt)`](Term::BigInt) for `SMALL_BIG_EXT` / `LARGE_BIG_EXT`
//!
//! Because external encoders can emit non-minimal tags (for example, `1`
//! encoded as `SMALL_BIG_EXT` decodes as `Term::BigInt`), the decoded numeric
//! ranges of these three variants can overlap. Prefer [`term_to_i64`] or
//! [`term_to_u64`] (re-exported at the crate root, alongside [`bigint_to_u64`])
//! over matching a single integer variant.
//!
//! Match on a borrowed term when you need its children:
//!
//! ```
//! # use erly_etf::Term;
//! let term = Term::Tuple(vec![Term::SmallInteger(42)]);
//! let Term::Tuple(elements) = &term else {
//!     unreachable!("the example constructs a tuple");
//! };
//! assert_eq!(elements.first(), Some(&Term::SmallInteger(42)));
//! ```
//!
//! `Term` has an iterative destructor so deeply nested values do not
//! overflow the Rust call stack. Rust therefore does not allow moving
//! one field out of an owned `Term`; borrow the field as above, or use
//! one of the `into_*` helpers described below to consume the term and
//! take its payload without copying it.
//!
//! Debug formatting is stack-safe too. It streams the complete term in
//! the usual compact enum representation; alternate Debug (`{:#?}`)
//! remains compact rather than adding pretty indentation. Debug text is
//! intended for diagnostics, not as a stable serialization format.
//!
//! ## Shape helpers
//!
//! When decoding typed replies from a BEAM peer (for example an RPC
//! result), pattern-matching raw [`Term`] variants gets verbose. The
//! [`TermDescription`] type and the `expect_*` helpers
//! ([`expect_atom`], [`expect_bool`], [`expect_tuple_ref`],
//! [`expect_list_ref`], [`expect_nonneg_integer`], [`expect_pid`])
//! plus [`decode_string`] give you a `Result<T, TermDescription>` that
//! surfaces "wrong shape" as a typed error rather than a silent
//! fallback. [`term_to_u64`] / [`term_to_i64`] instead return `Option`:
//! numeric extraction that treats a wrong shape as absence.
//!
//! When the caller already owns the term, the consuming `into_*` family
//! ([`into_binary`], [`into_bit_binary`], [`into_tuple`], [`into_list`],
//! [`into_map`], [`into_string`]) returns the same
//! `Result<T, TermDescription>` but moves the payload out instead of
//! copying it. [`into_string`] moves only a `Binary`'s byte buffer into
//! the returned `String`; a charlist is built fresh either way, exactly
//! as [`decode_string`] builds it. Prefer the `into_*` family over
//! `expect_*` plus `.clone()` wherever the payload is a byte buffer, an
//! element vector, or a term subtree:
//!
//! ```
//! # use erly_etf::{into_binary, Term};
//! let term = Term::Binary(vec![1, 2, 3]);
//! // No memcpy: the term's buffer becomes the returned Vec.
//! assert_eq!(into_binary(term).unwrap(), vec![1, 2, 3]);
//! ```
//!
//! There is deliberately no `into_atom` or `into_pid`: those payloads
//! are identity values, so `expect_atom` / `expect_pid` clone the value
//! and nothing more; a pid clone also copies its id, serial, and
//! creation scalars.
//!
//! ## Related crates
//!
//! - [`erly_symbols`] - the identity types ([`erly_symbols::Atom`],
//!   [`erly_symbols::Pid`], [`erly_symbols::Port`],
//!   [`erly_symbols::Ref`]) carried by [`Term`].
//! - `erly-dist` - wraps this crate with an atom-cache-resolving
//!   layer for the Erlang distribution protocol.
//! - `erly-beam` - reads the BEAM IFF container; several chunk
//!   types carry ETF-encoded payloads decoded here.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. [`Term`]
//! is `Send + Sync + 'static`. Cloning a term copies its structure;
//! atoms and identity values retain their own shared backing where
//! applicable. Clone, equality, hashing, and destruction walk deeply
//! nested terms without consuming the Rust call stack. Their traversal
//! continuations scale with nesting depth rather than the number of
//! siblings in a tuple, list, map, record, or fun.
//! Decoding uses the same heap-continuation posture: compound parents are
//! retained in an explicit stack while children are read in wire order. It
//! has no nesting-depth ceiling and does not consume the native call stack in
//! proportion to input depth. Encoding likewise retains compound parents in
//! an explicit continuation stack.
//!
//! The tree decoder checks byte extents before copying payloads and limits
//! initial tuple and map reserves to small allocations. With `std`, the
//! tree and streaming decoders accept a compressed wrapper directly after the
//! version byte and cap its declared decompressed output at 32 MiB. The tree
//! decoders decode the first term of the inflated body and ignore inner
//! trailing bytes; `visit_with_prefix` requires the inflated body to
//! hold exactly one term. Traversal
//! and term storage grow with the input. There is no per-call heap or work
//! budget.
//!
//! Runtime-local `LOCAL_EXT` and obsolete `FUN_EXT` return typed errors.
//! Resolve `ATOM_CACHE_REF` with a per-message atom table via
//! [`decode_term_resolving_cache_refs`] or [`visit_term_resolving_cache_refs`].
//! [`EncodeOpts`] with [`MinorVersion::V0`] or [`MinorVersion::V1`] selects
//! legacy wire tags comparable to OTP's `{minor_version, 0 | 1}` option.
//!
//! [`compare_terms`] provides standard BEAM term order.
//! [`compare_terms_exact`] uses exact key order, which distinguishes integers
//! from floats and distinguishes signed float zeros. Tree decoding checks
//! map keys for duplicates in exact order while preserving their wire shapes.
//!
//! The `serde` feature adds serialization and deserialization on public
//! types. Types with construction invariants deserialize through validating
//! constructors.
//!
//! ## Portable term hashes
//!
//! [`portable_hash`] computes OTP-exact `phash2` and legacy `phash` values
//! directly over a borrowed [`Term`]. The traversal is iterative and does not
//! clone the term graph. Both hashes support empty and single-field OTP 29
//! native records. Records with more than one field require VM atom-table
//! order. `RECORD_EXT` omits that order, so these records return a typed error.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod chunk;
#[doc(hidden)]
pub use chunk::EncodedEtfChunk;

#[cfg(feature = "consult")]
pub mod consult;
mod decode;
#[cfg(feature = "ei")]
pub mod ei;
mod encode;
mod error;
mod float_literal;
mod identical;
#[cfg(feature = "io-lib")]
pub mod io_lib;
mod order;
#[cfg(feature = "packet")]
pub mod packet;
pub mod portable_hash;
mod probe;
mod term;
mod term_shape;
pub mod visitor;

// Identity types carried by `Term`'s own variants, and the hash types
// `portable_hash` hands back. A consumer that matches `Term::Pid(p)` or
// calls `portable_hash::make_hash2` is handed these by this crate and
// has to be able to name them from this crate's root.
pub use erly_symbols::term_hash::{HashError, HashOutcome};
pub use erly_symbols::{Atom, Pid, Port, Ref};

pub use decode::{decode_term, decode_term_resolving_cache_refs, decode_with_prefix};
pub use encode::{
    EncodeOpts, MinorVersion, encode_term, encode_term_opts, encode_with_prefix,
    encode_with_prefix_opts,
};
pub use error::DecodeError;
pub use float_literal::push_float_literal;
pub use identical::terms_identical;
pub(crate) use identical::terms_wire_key_identical;
pub use order::{compare_terms, compare_terms_exact};
pub use probe::probe;
pub use term::{
    BigInt, BitBinary, EtfFloat, Export, InvalidBitCountError, NativeRecord, NewFun,
    NonFiniteFloatError, Sign, Term,
};
pub use term_shape::{
    TermDescription, bigint_to_u64, decode_string, describe_term, etf_map_get_atom_strict,
    expect_atom, expect_bool, expect_list_ref, expect_nonneg_integer, expect_pid, expect_tuple_ref,
    into_binary, into_bit_binary, into_list, into_map, into_string, into_tuple, term_from_i64,
    term_from_u64, term_to_i64, term_to_u64,
};
pub use visitor::{
    EtfSink, EtfVisitor, NewFunHeader, visit_term, visit_term_resolving_cache_refs,
    visit_with_prefix,
};
