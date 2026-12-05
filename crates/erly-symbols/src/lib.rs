//! Identity types for BEAM values: atoms, pids, ports, references,
//! node names, and module references.
//!
//! Every other erly crate uses these types, so a [`crate::Pid`] in
//! `erly-etf` is the same `Pid` you get back from `erly-dist` or
//! inspect in `erly-beam` and higher-layer tools. No conversion at layer
//! boundaries.
//!
//! ## Quick start
//!
//! ```
//! use erly_symbols::{Atom, NodeName};
//!
//! let ok = Atom::known("ok");
//! let node = NodeName::parse("erly@127.0.0.1").unwrap();
//!
//! assert_eq!(ok.as_str(), "ok");
//! assert_eq!(node.name(), "erly");
//! assert_eq!(node.host(), "127.0.0.1");
//! ```
//!
//! ## Background
//!
//! Erlang has several value types that have no direct Rust analog:
//!
//! - **Atoms** are named constants. `ok`, `error`, `true`, `undefined`
//!   are atoms. There is a fixed vocabulary per OTP version but the
//!   set is open; created atoms are never garbage-collected on the
//!   BEAM (the atom table grows monotonically until the node stops).
//!   Here an [`Atom`] is 24 bytes on 64-bit targets: names up to 22
//!   UTF-8 bytes live inline without heap allocation, static literals
//!   borrow directly via [`Atom::from_static`], and longer dynamic
//!   names share an `Arc<str>`. Content-equal atoms always compare
//!   and hash equal.
//! - **Pids** identify processes. A [`crate::Pid`] carries a node name,
//!   a numeric id, a serial, and a creation counter.
//! - **Ports** identify external resources (file handles, sockets). A
//!   [`crate::Port`] is structurally similar to a pid.
//! - **References** are unique tokens created by
//!   `erlang:make_ref/0`. A [`crate::Ref`] carries a node name, a
//!   creation counter, and one to five id words.
//!
//! If you are coming from the BEAM side: these are the Rust-side
//! shapes of `atom()`, `pid()`, `port()`, and `reference()`. Fields
//! are private with smart constructors so invariants (atom length
//! cap, reference id-word count) are enforced at construction time.
//!
//! ## Main types
//!
//! - [`Atom`] - named constant, the most-used type in the toolbox.
//! - [`crate::Pid`], [`crate::Port`], [`crate::Ref`] - process, port,
//!   and reference identity.
//! - [`NodeName`] - a parsed `name@host` string.
//! - [`ModuleRef`] - a cross-language module reference (Erlang, Elixir,
//!   or Gleam), with conversion helpers.
//! - [`FunctionRef`] / [`crate::TypeRef`] - `M:F/A` and `M:T/A`
//!   triples for function and type references.
//! - [`crate::Mfa`] - a `{Module, Function, Arity}` triple with public
//!   fields, used by profilers and trace tools.
//! - [`term_hash`] - representation-neutral OTP `phash2` and legacy `phash`
//!   state machines and incremental Jenkins `lookup2` block hashing.
//!
//! Construction is fallible where invariants apply ([`Atom::from_utf8`],
//! [`NodeName::parse`], [`crate::Ref::new`]) and infallible where any
//! value is valid ([`crate::Pid::new`], [`crate::Port::new`]).
//! [`Atom::known`] / [`Atom::from_static`] take caller-validated names
//! and panic past the 255-character cap instead of returning an error.
//!
//! ## Related crates
//!
//! - `erly-etf` - carries these identity types in its `Term`
//!   enum and handles byte-level encode/decode.
//! - `erly-dist` - produces [`crate::Pid`] / [`crate::Port`] /
//!   [`crate::Ref`] values from the Erlang distribution protocol.
//! - `erly-beam` - uses [`Atom`] for `.beam` module, function, and
//!   metadata views.
//!
//! ## Runtime stance
//!
//! Pure data. No I/O, no async, no logging. The fixed-size identity
//! types (atoms, node names, pids, ports, refs) are `Send + Sync +
//! 'static` and clone in `O(1)` (atoms and node names share via
//! `Arc`); [`crate::ModuleRef`] clones its parts vector per segment.
//! The borrowed hash projections in [`term_hash`] (e.g.
//! [`TermView`]) carry a borrow lifetime instead of owning their data.
//!
//! The `serde` feature (off by default) adds `Serialize` and
//! `Deserialize` to [`Atom`], [`NodeName`], [`crate::Pid`],
//! [`crate::Port`], [`crate::Ref`], [`crate::Mfa`], and
//! [`MonitorTarget`]. Types with construction invariants deserialize
//! through their validating constructors.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod atom;
mod atom_quoting;
mod error;
mod function_ref;
mod mfa;
mod module_ref;
mod monitor_target;
mod node_name;
mod pid;
mod port;
mod reference;
pub mod term_hash;
mod type_ref;

pub use atom::{Atom, AtomError};
pub use atom_quoting::{
    is_bare_atom_name, is_reserved_word, parse_atom_name, push_atom_name, write_atom_name,
    write_joined_atom_name,
};
pub use error::ConstructionError;
pub use function_ref::FunctionRef;
pub use mfa::{Mfa, MfaParseError};
pub use module_ref::{
    ModuleParts, ModuleRef, elixir_module_to_erlang_atom, erlang_atom_to_elixir_module,
    erlang_atom_to_gleam_module, gleam_module_to_erlang_atom,
};
pub use monitor_target::MonitorTarget;
pub use node_name::{NodeName, NodeNameError};
pub use pid::{Pid, PidParseError};
pub use port::{Port, PortParseError};
pub use reference::{REF_MAX_IDS, Ref, RefParseError};
pub use term_hash::{
    BigInteger, BitString, HashError, HashOutcome, PortableHashAlgorithm,
    PortableHashCapacityRejection, PortableHashEvent, PortableHashEventRejection,
    PortableHashStream, RecordField, RecordValueOrder, SelectedBlockHash, TermSource, TermView,
    atom_hash, block_hash, make_hash, make_hash2, phash_range, phash2, phash2_range,
};
pub use type_ref::TypeRef;
