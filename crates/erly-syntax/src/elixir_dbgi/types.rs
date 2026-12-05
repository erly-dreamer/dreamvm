//! Public types produced by the Elixir Dbgi decoder.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level result
// ---------------------------------------------------------------------------

/// The fully decoded payload of an Elixir `:elixir_v1` `Dbgi` chunk.
///
/// Produced by [`crate::elixir_dbgi::parse_module`] from the `metadata` map and `specs`
/// list that `erly_beam::DebugInfo::Elixir` surfaces. Fields with
/// complex internal shapes (see field docs) are carried as raw
/// [`erly_etf::Term`].
#[derive(Debug)]
pub struct ElixirDbgi {
    /// The BEAM module atom (e.g. `Elixir.MyApp.Server`). The mangled form
    /// exactly as the Elixir compiler wrote it; no demangling is applied.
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
    /// callers can walk the keyword list themselves.
    pub compile_opts: Term,

    // -- Additional ModuleMap keys -----------------------------------------
    /// The Erlang annotation (`erl_anno`) for the `defmodule` site. In practice
    /// a `SmallInteger` (line number) for simple annotations, or a list for
    /// extended annotations. Carried as a raw term because `erl_anno` is
    /// opaque.
    pub anno: Term,

    /// Decoded metadata for the module-map `file` key: the source file
    /// path spelled by the compiling toolchain (an absolute path by
    /// compiler convention). This crate decodes the value verbatim and
    /// never validates the path's shape or its relationship to
    /// [`Self::relative_file`]: the two spellings are independent
    /// metadata keys.
    ///
    /// The ETF value may be a binary or a charlist; either decodes to
    /// UTF-8. `None` when the key is missing (bootstrap or
    /// programmatically-generated modules) or when its value is an empty
    /// list, which decodes as no path rather than an empty string.
    pub file: Option<String>,

    /// Decoded metadata for the module-map `relative_file` key, spelled
    /// by the compiling toolchain (a path relative to the compile-time
    /// working directory by compiler convention). This crate decodes the
    /// value verbatim and never checks that it is relative or that it
    /// relates to [`Self::file`].
    ///
    /// Like `file`, the ETF value may be a binary or a charlist, and
    /// `None` covers both a missing key and an empty-list value.
    pub relative_file: Option<String>,

    /// Deprecated function/macro entries for this module.
    ///
    /// Each entry is a `(name/arity, reason)` pair: the function identity and
    /// the deprecation message supplied via `@deprecated "..."`. Wire shape: a
    /// list of `{{name_atom, arity_int}, reason_binary}` tuples.
    pub deprecated: Vec<DeprecatedEntry>,

    /// Whether this module defines a behaviour (declares at least one
    /// `@callback` or `@macrocallback`).
    pub defines_behaviour: bool,

    /// Protocol implementation entries for this module.
    ///
    /// Each entry is a `{{name, arity}, context, defaults, kind, line, file,
    /// value}` 7-tuple whose internal structure is implementation-coupled.
    /// Carried as raw [`erly_etf::Term`] values; walk them directly when you
    /// need the contents.
    pub impls: Vec<Term>,

    /// After-verify callback registrations for this module.
    ///
    /// Each entry is a `{Module, Fun}` pair where `Module:Fun(module)` is
    /// called after the module is verified.
    pub after_verify: Vec<AfterVerifyEntry>,

    /// Function/macro identities the Elixir type system determined are
    /// unreachable at compile time (dead code from the type inference pass).
    /// Empty when bootstrap mode skips type inference. Each entry is a
    /// `(name, arity)` pair.
    pub unreachable: Vec<FunArity>,
}

/// A single deprecated function/macro entry.
///
/// Produced from `@deprecated "reason"` on a definition. The name and arity
/// are the raw BEAM-atom form (no demangling). Reason is the deprecation string.
///
/// ETF wire shape: `{{name_atom, arity_int}, reason_binary}` inside the
/// `deprecated` list in the module map.
#[derive(Debug)]
pub struct DeprecatedEntry {
    /// Function or macro name atom.
    pub name: Atom,
    /// Declared arity.
    pub arity: u32,
    /// Deprecation message string (`@deprecated "..."` value).
    pub reason: String,
}

/// A `{module, function}` pair registered as an `@after_verify` callback.
///
/// ETF wire shape: a `{module_atom, fun_atom}` 2-tuple inside the
/// `after_verify` list in the module map.
#[derive(Debug)]
pub struct AfterVerifyEntry {
    /// The module atom that contains the callback function.
    pub module: Atom,
    /// The function name atom (defaults to `__after_verify__` when the
    /// attribute is set to a bare module atom).
    pub function: Atom,
}

/// A function/macro `{name, arity}` identity pair.
///
/// Used for `unreachable` entries: functions the Elixir type system
/// determined are dead code at compile time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunArity {
    /// Function or macro name atom.
    pub name: Atom,
    /// Declared arity.
    pub arity: u32,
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
    /// Source line of the definition, from the definition meta (not the
    /// per-clause meta; those lines live in [`Clause::line`]).
    ///
    /// `None` when the definition meta does not carry a `:line` key
    /// (generated code). A present key decodes verbatim: any
    /// non-negative integer that fits `u32` is admitted, including `0`,
    /// so `Some(0)` means a present zero rather than a missing line.
    /// Authentic Elixir emits 1-indexed lines.
    pub line: Option<u32>,
    /// Source file path, if the definition meta carried a `:file` key.
    pub source_file: Option<String>,
}

/// The four Elixir definition kinds.
///
/// Only these four atoms are recognised; any other atom at the kind position
/// surfaces as [`crate::elixir_dbgi::DbgiError::UnexpectedShape`].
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
/// The `args`, `guards`, and `body` fields are raw [`erly_etf::Term`] values;
/// walk them directly to inspect expression, pattern, and guard trees.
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
    ///
    /// `None` when the clause meta does not carry a `:line` key
    /// (generated code). A present key decodes verbatim: any
    /// non-negative integer that fits `u32` is admitted, including `0`,
    /// so `Some(0)` means a present zero rather than a missing line.
    /// Authentic Elixir emits 1-indexed lines.
    pub line: Option<u32>,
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
/// The `spec` field is the raw typespec [`erly_etf::Term`] (a list of Erlang
/// type-AST expressions).
#[derive(Debug)]
pub struct Spec {
    /// Function name.
    pub name: Atom,
    /// Function arity.
    pub arity: u32,
    /// Raw spec term: the `Exprs` list from the absform
    /// `{attribute, Line, spec, {{Name, Arity}, Exprs}}` payload (the
    /// `{Name, Arity}` key is decoded into [`name`](Self::name) and
    /// [`arity`](Self::arity)).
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
    /// Type-variable names in declaration order, extracted from the third
    /// element of the absform `{Name, Body, [Vars]}` payload.
    ///
    /// Carries the parameters verbatim, including phantom params (declared
    /// but unused in the body, e.g. `_ignored`) and annotation-only vars.
    /// `vars.len() == arity` always holds. Callers should source the
    /// declaration-order parameter list from here rather than reconstructing
    /// it from the body, which loses phantoms and declaration order.
    pub vars: Vec<Atom>,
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
    /// Whether this callback came from `@macrocallback` (`true`) or `@callback`
    /// (`false`), derived from the [`name`](Self::name) prefix.
    ///
    /// There is no `:macrocallback` debug-info kind. Elixir compiles
    /// `@macrocallback` to a `:callback` absform whose name carries the
    /// `MACRO-` macro-mangling prefix (and arity incremented by one for the
    /// implicit `__CALLER__` argument). `MACRO-` is not valid Elixir identifier
    /// syntax, so only the compiler's macrocallback mangling produces it and
    /// detection is unambiguous. [`name`](Self::name) and
    /// [`arity`](Self::arity) are surfaced verbatim (`MACRO-transform`, `2`);
    /// no demangling is applied. A caller wanting the logical form strips
    /// the `MACRO-` prefix and subtracts 1 from the arity.
    ///
    pub is_macro: bool,
    /// Whether this callback is optional (appeared in an `optional_callbacks`
    /// attribute form in the same specs list).
    ///
    /// Elixir emits `{attribute, Line, optional_callbacks, [{Name, Arity}, ...]}`
    /// forms alongside the `:callback` absforms. Set by [`crate::elixir_dbgi::parse_module`]:
    /// after collecting every `optional_callbacks` `{name, arity}` pair from
    /// the specs list, each callback whose `(name, arity)` appears in that set
    /// has `is_optional = true`.
    pub is_optional: bool,
    /// Source line from the absform annotation.
    pub line: u32,
}
