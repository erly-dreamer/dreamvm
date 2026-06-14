//! Public types produced by the Elixir Dbgi decoder.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level result
// ---------------------------------------------------------------------------

/// The fully decoded payload of an Elixir `:elixir_v1` `Dbgi` chunk.
///
/// Produced by [`crate::parse_module`] from the `metadata` map and `specs`
/// list that `erly_beam_format::DebugInfo::Elixir` surfaces.
///
/// Surfaces all 13 keys produced by the Elixir compiler's module-map
/// construction in `elixir_module.erl:209-223`, plus the sibling Dbgi
/// `version` and decoded declarations from the sibling `specs` term. Keys
/// with complex internal shapes (see field docs) are carried as raw `Term`.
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

    // -- Additional ModuleMap keys (elixir_module.erl:212-222) ---------------
    /// The Erlang annotation (`erl_anno`) for the `defmodule` site. In practice
    /// a `SmallInteger` (line number) for simple annotations, or a list for
    /// extended annotations. Raw term -- `erl_anno` is opaque at this tier.
    ///
    /// Source: `elixir_module.erl` `anno => Anno` where
    /// `Anno = ?ann(Meta)` = `erl_anno:new(Line)`.
    pub anno: Term,

    /// Absolute source file path of the module's defining `.ex` file.
    ///
    /// Present for all normally-compiled modules; `None` only for bootstrap or
    /// programmatically-generated modules that carry no file annotation.
    ///
    /// Source: `elixir_module.erl` `file => File` where `File = ?key(E, file)`.
    /// In ETF the value is a binary.
    pub file: Option<String>,

    /// Source file path relative to the project's working directory.
    ///
    /// Produced by `elixir_utils:relative_to_cwd(File)`; may equal [`file`]
    /// if the module was compiled outside the current working directory.
    ///
    /// Source: `elixir_module.erl` `relative_file => elixir_utils:relative_to_cwd(File)`.
    pub relative_file: Option<String>,

    /// Deprecated function/macro entries for this module.
    ///
    /// Each entry is `(name/arity, reason_string)`: a pair of the function
    /// identity and the deprecation message supplied via `@deprecated "..."`.
    /// Built from `bag_lookup_element(DataBag, deprecated, 2)` at
    /// `elixir_module.erl:219`.
    ///
    /// Shape in ETF: list of `{{name_atom, arity_int}, reason_binary}` tuples.
    pub deprecated: Vec<DeprecatedEntry>,

    /// Whether this module defines a behaviour (i.e. declares at least one
    /// `@callback` or `@macrocallback`).
    ///
    /// Derived by `defines_behaviour(DataBag)` at `elixir_module.erl:344`:
    /// `true` if the bag contains any `{accumulate, callback}` or
    /// `{accumulate, macrocallback}` entry.
    pub defines_behaviour: bool,

    /// Protocol implementation entries for this module.
    ///
    /// Shape in ETF: list of `{{name, arity}, context, defaults, kind, line, file, value}`
    /// 7-tuples (see `Module.compile_impl/7` in `module.ex:1947-1954`). The
    /// internal structure is complex and implementation-coupled; consumers that
    /// need it should walk the raw terms directly.
    ///
    /// Raw `Term` list items; carries as-is from the module map.
    pub impls: Vec<Term>,

    /// After-verify callback registrations for this module.
    ///
    /// Each entry is `(module_atom, function_atom)` -- a `{Module, Fun}` pair
    /// where `Module:Fun(module)` is called after the module is verified.
    /// Collected from `bag_lookup_element(DataBag, {accumulate, after_verify}, 2)`
    /// at `elixir_module.erl:187`.
    pub after_verify: Vec<AfterVerifyEntry>,

    /// Function/macro identities that the Elixir type system determined are
    /// unreachable at compile time (dead code as of the type inference pass).
    ///
    /// Each entry is a `(name, arity)` pair. Computed by
    /// `Elixir.Module.Types:infer/8` at `elixir_module.erl:194-202`.
    /// Empty when bootstrap mode is active (type inference is skipped then).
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
    /// attribute is set to a bare module atom via
    /// `preprocess_attribute(:after_verify, atom)`).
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
    /// Source line of the first clause, from the clause meta.
    ///
    /// `None` when the clause meta does not carry a `:line` key (generated
    /// code). Elixir always uses 1-indexed lines, so `Some(0)` never appears
    /// in practice, but `None` is the honest sentinel rather than `0`.
    pub line: Option<u32>,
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
/// The `args`, `guards`, and `body` fields are raw `erly_etf::Term` values.
/// v0.1 does NOT deep-parse the expression / pattern / guard trees; that is
/// the responsibility of a future `erly-elixir-expr` sibling crate.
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
    /// `None` when the clause meta does not carry a `:line` key (generated
    /// code). Elixir always uses 1-indexed lines, so `Some(0)` never appears
    /// in practice, but `None` is the honest sentinel rather than `0`.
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
/// The `spec` field is the raw typespec Term (a list of Erlang type-AST
/// expressions). Typed-grammar parsing is the responsibility of the future
/// `erly-elixir-spec` sibling crate.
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
    /// Type-variable names in declaration order, extracted from the third
    /// element of the absform `{Name, Body, [Vars]}` payload.
    ///
    /// Carries the parameters verbatim, including phantom params (declared
    /// but unused in the body, e.g. `_ignored`) and annotation-only vars.
    /// `vars.len() == arity` always holds. Consumers should source the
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
    pub is_macro: bool,
    /// Whether this callback is optional (i.e. appeared in an
    /// `optional_callbacks` attribute form in the same specs list).
    ///
    /// Per `elixir_erl.erl:484-487`, Elixir emits
    /// `{attribute, Line, optional_callbacks, [{Name, Arity}, ...]}` forms
    /// alongside the `:callback` absforms. This field is set by a post-parse
    /// cross-reference pass in [`crate::parse_module`]: after collecting all
    /// `optional_callbacks` `{name, arity}` pairs from the specs list, each
    /// `Callback` whose `(name, arity)` appears in that set has
    /// `is_optional = true`.
    pub is_optional: bool,
    /// Source line from the absform annotation.
    pub line: u32,
}
