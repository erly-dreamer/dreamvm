//! Parse and pretty-print Erlang `.appup` release-upgrade files.
//!
//! An `.appup` file describes how an Erlang/OTP application moves between
//! versions: which modules to swap, suspend, purge, or restart when
//! upgrading from a prior version or downgrading back to one. This crate
//! takes the term form of an `.appup` file (an [`erly_etf::Term`]),
//! validates its structure, fills in every instruction default, and
//! returns a typed [`Appup`]. It also renders an [`Appup`] back to
//! source-level Erlang via [`print_appup`].
//!
//! ## Quick start
//!
//! Parse a `.appup` from source text, inspect the upgrade instructions,
//! and render the value back to Erlang:
//!
//! ```
//! use erly_release::appup::{from_source_bytes, print_appup, Instruction};
//!
//! let src = br#"{"2.0",
//!  [{"1.9", [{update, gen_server_mod, {advanced, []}},
//!            {load_module, helper_mod}]}],
//!  [{"1.9", [{update, gen_server_mod, {advanced, []}}]}]}.
//! "#;
//!
//! let appup = from_source_bytes(src).expect("valid appup source");
//! assert_eq!(appup.current_vsn.0, "2.0");
//! assert!(matches!(
//!     appup.upgrades[0].instructions[1],
//!     Instruction::LoadModule(_)
//! ));
//!
//! let rendered = print_appup(&appup);
//! assert!(rendered.starts_with("{\"2.0\""));
//! ```
//!
//! ## Background
//!
//! Erlang/OTP supports hot code upgrade: a running system can move from
//! one application version to another without restarting. `systools` reads
//! each application's `.appup` file when it constructs a release upgrade
//! script (`systools_relup:get_script_from_appup/5`); the `release_handler`
//! then evaluates that script's instruction list during release
//! installation, and OTP also provides paths for testing a single
//! application's upgrade directly. The file holds one Erlang term,
//! `{Vsn, [{UpFromVsn, Instructions}], [{DownToVsn, Instructions}]}`,
//! where the second element is the upgrade script and the third is the
//! rollback script.
//!
//! If you are coming from Rust and have not worked with OTP releases:
//! think of `.appup` as a declarative migration script, one list of
//! instructions for the forward path and one for the rollback, executed
//! by the VM's release handler rather than by your application code.
//!
//! ## Main entry points
//!
//! - [`from_term`] - parse an [`erly_etf::Term`] into an [`Appup`],
//!   consuming the term.
//! - [`from_source_bytes`] - parse `.appup` source bytes directly
//!   (composes [`erly_etf::consult`] with [`from_term`]).
//! - [`print_appup`] / [`print_instruction`] - render an [`Appup`] or a
//!   single [`Instruction`] back to source-level Erlang.
//! - [`Instruction`] - every documented high- and low-level `.appup`
//!   instruction, with defaults filled in.
//! - [`AppupError`] - typed errors for each structural failure mode.
//!
//! ## Related crates
//!
//! - [`erly_etf`] - the [`erly_etf::Term`] type this crate parses from.
//! - [`erly_symbols`] - the [`erly_symbols::Atom`] identity type carried
//!   by module and application names.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no I/O. Every public
//! type is `Send + Sync + 'static` and owns its data (no borrows into
//! the source `Term`). No `unsafe`.
//!
//! The parser does not execute regex version patterns: a
//! [`VersionMatch::Regex`] carries the raw pattern bytes, and tool builders
//! pick their own regex engine. OTP's own matcher
//! (`systools_relup:appup_search_for_version/2`) walks entries in source
//! order and accepts a regex only when its first capture equals the
//! complete version string, compiled in Unicode mode; engines other than
//! `re` need that acceptance rule reproduced for OTP-compatible matching.
//! Source order is preserved in `upgrades`
//! and `downgrades`; OTP matches versions with a linear walk, so
//! reordering entries changes matcher behaviour for overlapping patterns.

pub(crate) mod parse;
mod print;
mod types;

pub mod error;

pub use error::{AppupError, ToplevelDetail, VersionSide};

// Re-export the typed `#[source]` carried by `AppupError::SourceParse` so
// callers can name it without taking a direct dependency on
// `erly-etf`.
pub use erly_etf::consult::ParseError as ErlTermParseError;

// The term vocabulary this crate parses over and hands back:
// `from_term` takes a `Term`, `Instruction::CodeChange.targets` carries
// one, and the application / module names on the instructions are `Atom`s.
pub use erly_etf::Term;
pub use erly_symbols::Atom;

pub use print::{print_appup, print_instruction};
pub use types::{
    AddApplicationInstruction, AddModuleInstruction, ApplicationStartType, Appup, Change,
    CodeChangeMode, DeleteModuleInstruction, Instruction, LoadLowInstruction,
    LoadModuleInstruction, ModType, PurgeKind, RemoveLowInstruction, SuspendTarget, SuspendTimeout,
    SyncNodesSource, UpdateInstruction, Version, VersionMatch, VersionRegex, VersionedInstructions,
};

/// Parse a [`erly_etf::Term`] into a typed [`Appup`].
///
/// The input must be the single term from an Erlang `.appup` file as
/// produced by `file:consult/1` (typically re-encoded as ETF for offline
/// consumption). All instruction defaults are materialised on parse;
/// callers always see a fully-populated value.
///
/// Takes the term by value so the parser can move the subterms it keeps
/// -- `{advanced, Extra}` change payloads, `code_change` extras,
/// `sync_nodes` ids, and `sync_nodes` / `apply` argument lists are all
/// arbitrary user terms -- rather than deep-copying each one. Callers who
/// need the input term afterwards clone before calling.
///
/// Errors do not carry source positions; `.appup` terms have none.
pub fn from_term(term: erly_etf::Term) -> Result<Appup, AppupError> {
    parse::from_term(term)
}

/// Parse `.appup` source bytes directly into a typed [`Appup`].
///
/// Composes [`erly_etf::consult::parse_term`] with [`from_term`]. Source-
/// position errors from the term parser surface as
/// [`AppupError::SourceParse`]; structural errors from the appup-shape
/// validation surface as the existing variants without source positions.
pub fn from_source_bytes(bytes: &[u8]) -> Result<Appup, AppupError> {
    let term = erly_etf::consult::parse_term(bytes)
        .map_err(|source| AppupError::SourceParse { source })?;
    from_term(term)
}
