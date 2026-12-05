//! Structural diff over two compiled BEAM modules.
//!
//! Compare two [`CompiledModule`] values and get back a [`ModuleDiff`]
//! enumerating what changed across exports, imports, attributes,
//! behaviours, compile info, and (when `Dbgi` is present on both sides)
//! the abstract-form surface: records, callbacks, and function
//! presence.
//!
//! The crate surfaces the *shape* of a change. It does not decide
//! whether a change is safe for hot code reload; that classification is
//! policy for a higher-layer caller.
//!
//! ## Quick start
//!
//! Requires the opt-in `beam-diff` feature.
//!
//! ```
//! use std::collections::BTreeSet;
//!
//! use erly_syntax::beam_diff::{Atom, CompiledModule, ModuleRef, Term, diff_modules};
//!
//! fn module(name: &str) -> CompiledModule {
//!     CompiledModule {
//!         module: ModuleRef::Erlang(Atom::known(name)),
//!         exports: Vec::new(),
//!         imports: Vec::new(),
//!         attributes: Vec::new(),
//!         compile_info: Vec::new(),
//!         behaviours: BTreeSet::new(),
//!         compiler_version: None,
//!         source: None,
//!         abstract_form: None,
//!     }
//! }
//!
//! let left = module("m");
//!
//! let mut right = module("m");
//! right.attributes.push((Atom::known("vsn"), Term::SmallInteger(2)));
//!
//! let diff = diff_modules(&left, &right);
//!
//! assert!(diff.attributes.added.contains_key(&Atom::known("vsn")));
//! assert!(!diff.is_empty());
//! ```
//!
//! ## Background
//!
//! A compiled `.beam` file is an IFF container of typed chunks: `ExpT`
//! (exports), `ImpT` (imports), `Attr` (module attributes), `CInf`
//! (compile info), and `Dbgi` (debug info, including the Erlang
//! abstract forms). Comparing two `.beam` files byte-by-byte is noisy:
//! recompiling the same source can shift line tables and reorder the
//! literal pool. This crate lifts the chunks to typed values (via
//! `erly-beam` and `erly_syntax::erl_ast`) and reports the structural
//! delta, axis by axis.
//!
//! If you are coming from the BEAM side: the closest `beam_lib` relative
//! is `beam_lib:cmp/2`, but the comparison domains differ. `beam_lib:cmp/2`
//! checks its selected chunks for equality and answers
//! `ok | {error, Reason}`; this crate lifts the chunks to typed values
//! and decomposes the structural delta axis by axis, handing back a
//! [`ModuleDiff`] you can pattern-match on rather than a single
//! equal/unequal verdict.
//!
//! ## Main entry points
//!
//! - [`from_parsed_beam`] decodes a single
//!   [`erly_beam::ParsedBeam`] into a [`CompiledModule`]. This
//!   is the side that can fail (chunk decode or absform parse errors).
//! - [`diff_modules`] walks two `CompiledModule` values axis by axis
//!   and produces a [`ModuleDiff`]. Total over both inputs; never fails.
//! - [`CompiledModule`] and [`ModuleDiff`] are the input and output
//!   types. Every axis of `ModuleDiff` exposes an `is_empty()` helper.
//!
//! ## Related crates
//!
//! - `erly-beam` parses `.beam` bytes into the `ParsedBeam` view
//!   this crate consumes.
//! - `erly_syntax::erl_ast` parses the abstract-form term from `Dbgi` into
//!   typed `Form`s.
//! - `erly-etf` carries the `Term` values used in attribute and
//!   compile-info entries.
//! - `erly-symbols` provides the identity types (`Atom`, `ModuleRef`,
//!   `FunctionRef`) shared across the toolbox.
//!
//! ## Runtime stance and limitations
//!
//! Pure data. No I/O, no async, no logging. Every public type is
//! `Send + Sync + 'static`.
//!
//! The crate reports *presence* diffs (a record was added, an export
//! was removed) rather than *body* diffs (how a function's clauses
//! changed). Signature, spec, type, and function-body diff belong to
//! higher-layer callers. See the `absform` field on [`ModuleDiff`]
//! for the boundary.

mod build;
mod diff;
mod error;
mod types;

// The foreign vocabulary this crate's own surface hands back:
// `from_parsed_beam` takes a `ParsedBeam`, `CompiledModule` carries
// `Export` / `Import` / `Form` in public fields, and the diff and error
// types carry `Term`, `Anno`, `ParseError` and the `erly-symbols`
// identity types. Nameable from this root so a consumer reading a
// `ModuleDiff` needs no direct dep on the crates that define them.
pub use erly_beam::{BeamError, Export, Import, ParsedBeam};
// `ParseError` is aliased to the format it belongs to, following
// `erly-release` (`project_lock`) and the release-artifact modules: a bare
// `ParseError` at this root would read as "the diff failed to parse",
// when what failed is the Erlang abstract format underneath it.
pub use crate::erl_ast::{Anno, Form, ParseError as ErlAstParseError};
pub use erly_etf::{Term, TermDescription};
pub use erly_symbols::{Atom, FunctionRef, ModuleRef};

pub use error::BeamDiffError;
pub use types::{
    AbsformDiff, AttributeValueDiff, AttributesDiff, BehavioursDiff, CallbacksPresenceDiff,
    CompileInfoDiff, CompiledModule, ExportsDiff, FunctionsPresenceDiff, ImportsDiff, ModuleDiff,
    ModuleNameDiff, RecordFieldsDiff, RecordsDiff,
};

/// Build a [`CompiledModule`] from a borrowed [`ParsedBeam`].
///
/// Pulls the relevant chunks (`ExpT`, `ImpT`, `Attr`, `CInf`, `Dbgi`)
/// via the `ParsedBeam` accessors and decodes each. The abstract-form
/// view is populated only from `Dbgi` carrying Erlang abstract code;
/// when `Dbgi` is absent, empty, encrypted, or produced by a
/// non-Erlang backend (Elixir, other `DebugInfo::Other`), the binary
/// is not "stripped" in the erlang sense but its Erlang abstract-form
/// view is unavailable, so `abstract_form` is `None` and the
/// downstream diff degrades to chunk-only comparison. There is no
/// legacy `Abst` fallback lookup.
///
/// # Errors
///
/// Returns [`BeamDiffError::BeamFormat`] if a chunk decode fails
/// upstream, [`BeamDiffError::ErlAst`] if absform parsing fails, or
/// [`BeamDiffError::MissingModuleAtom`] if the input's atom table is
/// empty. The metadata validation over the decoded `Attr` / `CInf`
/// proplists can also fail through the same call with
/// [`BeamDiffError::MalformedProplist`] (a non-`{atom(), Value}`
/// entry or a non-proper-list chunk),
/// [`BeamDiffError::MalformedBehaviour`] (a `behaviour` / `behavior`
/// value that is neither an atom nor a proper list of atoms), or
/// [`BeamDiffError::MalformedCompileInfoString`] (a present `version`
/// / `source` value that is not a charlist).
pub fn from_parsed_beam(parsed: &ParsedBeam<'_>) -> Result<CompiledModule, BeamDiffError> {
    build::from_parsed_beam(parsed)
}

/// Diff two [`CompiledModule`] values axis by axis and produce a
/// [`ModuleDiff`].
///
/// Total over both inputs. Because both inputs were already constructed
/// successfully, the diff itself cannot fail. Each axis (exports,
/// imports, attributes, behaviours, compile info, and the abstract-form
/// surface when present on both sides) is computed by its own
/// independent projection over the inputs.
pub fn diff_modules(left: &CompiledModule, right: &CompiledModule) -> ModuleDiff {
    diff::diff_modules(left, right)
}
