//! Parse Erlang's abstract format into a typed AST.
//!
//! Turn the form-list [`erly_etf::Term`] produced by the
//! `erl_abstract_code` debug-info backend into a typed [`Module`]:
//! every top-level form, expression, clause, pattern, guard, type,
//! and bitstring shape OTP 23+ can emit.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! // The absform encodes `-module(m).` as
//! // `{attribute, Anno, module, Name}`; `parse_forms` takes the
//! // whole form list.
//! let forms = Term::List {
//!     elements: vec![Term::Tuple(vec![
//!         Term::Atom(Atom::known("attribute")),
//!         Term::SmallInteger(0),
//!         Term::Atom(Atom::known("module")),
//!         Term::Atom(Atom::known("m")),
//!     ])],
//!     tail: Box::new(Term::Nil),
//! };
//!
//! let module = erly_syntax::erl_ast::parse_forms(forms).unwrap();
//!
//! assert_eq!(module.name.as_str(), "m");
//! ```
//!
//! ## Background
//!
//! When the Erlang compiler reads a `.erl` file it produces an
//! *abstract form* (absform): a list of tagged tuples describing the
//! module's attributes, functions, clauses, and types. The compiler
//! stores that list inside the `Dbgi` chunk of the `.beam` file under
//! `erl_abstract_code`, so tooling can recover the parsed source
//! shape without re-running the parser.
//!
//! If you are coming from Rust and have not worked with Erlang before:
//! absform plays the role that `syn` or a language AST crate plays for
//! Rust source. The wire shapes are tagged tuples of atoms and
//! integers (an Erlang idiom), not a Rust enum; this crate lifts them
//! into a typed [`Module`] you can pattern-match on.
//!
//! If you are coming from the BEAM side: this is `erl_parse` output in
//! Rust. The decoder covers the OTP 23+ absform vocabulary, including
//! OTP 28 nominals, OTP 29 native records, and the OTP 29 multi-valued
//! comprehension form.
//!
//! ## Main entry points
//!
//! - [`parse_forms`] - decode a whole form list into a [`Module`]. The
//!   input is the bare `AbstrCode` list (no `raw_abstract_v1`
//!   wrapper).
//! - [`parse_form`] - decode a single form. Useful for tests and for
//!   streaming decoders that walk a form list themselves.
//! - [`Module`] / [`Form`] - the top-level AST types.
//! - [`Expr`] / [`Clause`] - expressions, patterns, and clauses.
//! - [`TypeExpr`] / [`FunctionType`] - type expressions for `-type`,
//!   `-opaque`, `-nominal`, and `-spec` forms.
//! - [`print_module`] / [`print_form`] and the borrowed sub-form
//!   printers - pretty-print parsed AST values back to Erlang source.
//! - [`for_equivalence`] - normalise a [`Module`] so a printed-then-
//!   reparsed module compares equal to the original.
//! - [`ParseError`] - typed errors for every malformed-form shape.
//!
//! ## Related crates
//!
//! - [`erly_etf`] - decodes the bytes of a `Dbgi` chunk into the
//!   [`erly_etf::Term`] values this crate consumes.
//! - `erly-beam` - reads the BEAM container; the `Dbgi` chunk
//!   carries an `erl_abstract_code` payload decoded by `erly-etf` and
//!   parsed here.
//! - [`erly_symbols`] - identity types ([`erly_symbols::Atom`])
//!   carried by the AST.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: the parser takes an already-decoded [`erly_etf::Term`]
//! and produces an owned AST. No sockets, no runtime, no threads, no
//! logging.
//!
//! The decoder covers OTP 23 and later. Earlier absform shapes (the
//! pre-OTP-19 negative-line convention for generated forms) are not
//! accepted. Malformed input surfaces a typed [`ParseError`] rather
//! than panicking; no value is fabricated to keep the decoder going.
//!
//! The parser, the printer, the rewrite passes, `Clone`, and `Drop` all
//! recurse once per nested expression or type. The parser rejects input
//! nested past [`MAX_NESTING_DEPTH`](crate::MAX_NESTING_DEPTH) or with a
//! list longer than [`MAX_LIST_LENGTH`](crate::MAX_LIST_LENGTH), and within
//! those bounds all of them fit a
//! [`READER_STACK_SIZE`](crate::READER_STACK_SIZE) thread. Attribute values
//! are plain terms: they are not counted and print recursively, so a very
//! deeply nested attribute value still needs a deeper stack. An AST built
//! by hand is not checked.

mod anno;
mod decode_helpers;
pub(crate) use decode_helpers::expect_integer_i64;
mod equivalence;
mod error;
mod expr;
mod form;
mod parse;
mod parse_expr;
mod parse_type;
mod print;
mod type_expr;

// Types this crate hands back inside its own AST nodes and errors:
// `parse_forms` takes an owned form-list `Term`, `Expr::Float` carries
// an `EtfFloat`, `TypeExpr::BigInteger` a `BigInt`, every name is an
// `Atom`, and `ParseError::BadAtomInForm` carries an `AtomError`. Naming
// them from this root spares consumers a dependency on `erly-etf` /
// `erly-symbols` they otherwise have no reason to take.
pub use erly_etf::{BigInt, EtfFloat, Term};
pub use erly_symbols::{Atom, AtomError};

pub use anno::{Anno, AnnoError, EndLocation};
pub use equivalence::for_equivalence;
pub use error::{ParseError, ParseMarker, TermDescription};
pub use expr::{
    BinElement, BinOpKind, BinTypeSpec, Clause, Expr, MapEntry, MapEntryKind, MapTypeEntry,
    Qualifier, ReceiveAfter, RecordFieldInit, RecordFieldInitName, RecordName, UnaryOpKind,
};
pub use form::{
    Form, FunRef, FunctionType, Module, RecordFieldDecl, SpecTarget, TypeKind, TypeVar,
};
pub use parse::{parse_form, parse_forms};
pub use print::{
    print_callback_attribute, print_form, print_function_type, print_module, print_spec_attribute,
    print_type_attribute, print_type_expr,
};
pub use type_expr::{FunctionTypeShape, ListKind, TypeConstraint, TypeExpr, TypeRecordName};

// Re-exports for integration tests.  Not part of the stable API.
//
// Rationale for keeping these as `pub` rather than `pub(crate)`:
// `tests/parse_expr_unit.rs` and `tests/parse_type_unit.rs` are
// integration tests (they live outside the crate) and cannot see
// `pub(crate)` items.  Wrapping every expression test in a full
// `{function, ...}` wrapper form is busywork without payoff.
// Downgrading to `pub(crate)` and moving the tests inline is
// tracked as an open question in `erly-syntax`.
#[doc(hidden)]
pub use parse_expr::{parse_clause, parse_expr};
#[doc(hidden)]
pub use parse_type::{parse_function_type, parse_type_constraint, parse_type_expr};
