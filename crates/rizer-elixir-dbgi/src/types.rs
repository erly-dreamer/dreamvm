//! Public types produced by the Elixir Dbgi decoder.

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level result
// ---------------------------------------------------------------------------

/// The fully decoded payload of an Elixir `:elixir_v1` `Dbgi` chunk.
///
/// Produced by [`crate::parse_module`] from the `metadata` map and `specs`
/// list that `rizer_beam_format::DebugInfo::Elixir` surfaces.
#[derive(Debug)]
pub struct ElixirDbgi {
    /// The BEAM module atom (e.g. `Elixir.MyApp.Server`). The mangled form
    /// exactly as the Elixir compiler wrote it; no demangling at this tier.
    pub module: Atom,
    /// The version atom that was decoded (`:elixir_v1` for current releases).
    pub version: Atom,
    /// All function / macro definitions found in `:definitions`.
    pub definitions: Vec<Definition>,
    /// Module attributes found in `:attributes`.
    pub attributes: Vec<Attribute>,
    /// Struct definition, if the module defines a struct via `defstruct`.
    pub struct_def: Option<StructDef>,
    /// `@spec` declarations from the sibling `specs` term.
    pub specs: Vec<Spec>,
    /// `@type` / `@typep` / `@opaque` declarations from the sibling `specs` term.
    pub types: Vec<TypeDef>,
    /// `@callback` / `@macrocallback` declarations from the sibling `specs` term.
    pub callbacks: Vec<Callback>,
    /// Compile options (`compile_opts` key in the metadata map). Raw term;
    /// consumers can walk the keyword list themselves.
    pub compile_opts: Term,
}

// ---------------------------------------------------------------------------
// Definitions
// ---------------------------------------------------------------------------

/// A single function or macro definition from `:definitions`.
///
/// Each Elixir definition corresponds to one `{Name, Arity}` pair with a
/// `Kind` and one or more [`Clause`]s.
#[derive(Debug)]
pub struct Definition {
    /// Function / macro name (bare atom, e.g. `foo`).
    pub name: Atom,
    /// Arity as declared in source. For `defmacro`, this is the Elixir-visible
    /// arity (before the compiler adds the implicit `__CALLER__` argument).
    pub arity: u32,
    /// Whether this is `def`, `defp`, `defmacro`, or `defmacrop`.
    pub kind: DefinitionKind,
    /// Per-clause breakdown (args, guards, body as raw terms).
    pub clauses: Vec<Clause>,
    /// Source line of the first clause, from the clause meta.
    pub line: u32,
    /// Source file path, if the clause meta carried a `:file` key.
    pub source_file: Option<String>,
}

/// The four Elixir definition kinds.
///
/// Only these four atoms are recognised; any other atom at the kind position
/// surfaces as [`crate::error::DbgiError::UnexpectedShape`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefinitionKind {
    /// Public function (`def`).
    Def,
    /// Private function (`defp`).
    Defp,
    /// Public macro (`defmacro`).
    Defmacro,
    /// Private macro (`defmacrop`).
    Defmacrop,
}

/// One clause of a [`Definition`].
///
/// The `args`, `guards`, and `body` fields are raw `rizer_etf::Term` values.
/// v0.1 does NOT deep-parse the expression / pattern / guard trees; that is
/// the responsibility of a future `rizer-elixir-expr` sibling crate.
#[derive(Debug)]
pub struct Clause {
    /// Argument patterns as raw Term. Shape: a list of pattern terms in the
    /// Elixir-before-translation shape (not Erlang absform).
    pub args: Term,
    /// Guard sequences as raw Term.
    pub guards: Term,
    /// Body expression as raw Term.
    pub body: Term,
    /// Source line extracted from the clause meta.
    pub line: u32,
}

// ---------------------------------------------------------------------------
// Attributes
// ---------------------------------------------------------------------------

/// A module attribute entry from `:attributes`.
///
/// These are the persisted attributes (`:vsn`, `:behaviour`, and any
/// user-defined `@attr` declarations that use `Module.register_attribute/3`
/// with `persist: true`).
#[derive(Debug)]
pub struct Attribute {
    /// Attribute name atom.
    pub name: Atom,
    /// Attribute value as raw Term. The outer list wrapper that the BEAM stores
    /// is stripped: this is the single attribute value, not `[value]`.
    pub value: Term,
}

// ---------------------------------------------------------------------------
// Struct
// ---------------------------------------------------------------------------

/// Struct definition extracted from the `:struct` key.
///
/// Present when the module defines a struct via `defstruct`. The fields list
/// preserves declaration order. The `enforce_keys` list is the set of keys
/// that must be supplied to `%MyStruct{...}`.
#[derive(Debug)]
pub struct StructDef {
    /// Fields in declaration order.
    pub fields: Vec<StructField>,
    /// Keys listed in `@enforce_keys`.
    pub enforce_keys: Vec<Atom>,
}

/// A single struct field.
#[derive(Debug)]
pub struct StructField {
    /// Field name atom.
    pub name: Atom,
    /// Default value as raw Term (`nil` if no default was given).
    pub default: Term,
}

// ---------------------------------------------------------------------------
// Typespecs (from the sibling `specs` term)
// ---------------------------------------------------------------------------

/// A `@spec` declaration.
///
/// The `spec` field is the raw typespec Term (a list of Erlang type-AST
/// expressions). Typed-grammar parsing is the responsibility of the future
/// `rizer-elixir-spec` sibling crate.
#[derive(Debug)]
pub struct Spec {
    /// Function name.
    pub name: Atom,
    /// Function arity.
    pub arity: u32,
    /// Raw spec term (the `{Key, Exprs}` value from the absform
    /// `{attribute, Line, spec, {Key, Exprs}}` form).
    pub spec: Term,
    /// Source line from the absform annotation.
    pub line: u32,
}

/// A `@type` / `@typep` / `@opaque` declaration.
#[derive(Debug)]
pub struct TypeDef {
    /// Type name.
    pub name: Atom,
    /// Type arity (number of type parameters).
    pub arity: u32,
    /// Visibility: public, private, or opaque.
    pub visibility: TypeVisibility,
    /// Raw type definition Term.
    pub definition: Term,
    /// Source line from the absform annotation.
    pub line: u32,
}

/// Whether a type declaration is publicly visible, private, or opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeVisibility {
    /// `@type` -- publicly visible.
    Type,
    /// `@typep` -- private.
    Typep,
    /// `@opaque` -- publicly visible but definition is hidden.
    Opaque,
}

/// A `@callback` or `@macrocallback` declaration.
#[derive(Debug)]
pub struct Callback {
    /// Callback name.
    pub name: Atom,
    /// Callback arity.
    pub arity: u32,
    /// Raw callback spec Term.
    pub spec: Term,
    /// Whether this callback came from `@macrocallback` (true) or `@callback`
    /// (false), derived from the [`name`](Self::name) prefix.
    ///
    /// **Elixir encoding note:** there is no `:macrocallback` debug-info kind.
    /// Elixir compiles `@macrocallback` to a `:callback` absform whose name
    /// carries the `MACRO-` macro-mangling prefix (and arity incremented by one
    /// for the implicit `__CALLER__` argument). `MACRO-` is not valid Elixir
    /// identifier syntax, so only the compiler's macrocallback mangling produces
    /// it -- detection is unambiguous. The [`name`](Self::name) and
    /// [`arity`](Self::arity) are surfaced verbatim (`MACRO-transform`, `2`); no
    /// demangling at this tier (consistent with module-name-verbatim). A consumer
    /// wanting the logical form strips the `MACRO-` prefix and subtracts 1.
    ///
    /// Note: `:optional_callbacks` (a separate module attribute for the
    /// "which callbacks are optional at the behaviour level" cross-ref) is a
    /// distinct concept and is NOT reflected here -- that is deferred; see the
    /// scope doc.
    pub is_macro: bool,
    /// Source line from the absform annotation.
    pub line: u32,
}
