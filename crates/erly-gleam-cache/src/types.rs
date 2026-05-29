//! Public types for the Gleam module cache.
#![allow(missing_docs)]
//!
//! Every type here is owned and `Send + Sync + 'static`. No borrows
//! from the input slice; Cap'n Proto packed framing is unpacked into
//! an internal buffer during decode so borrowing into the input is
//! not meaningful.
//!
//! Field names are Rust-cased versions of the schema field names.
//! Semantics match the Gleam compiler's own decoder in
//! `compiler-core/src/metadata/module_decoder.rs`.

use std::collections::BTreeMap;

/// A fully-decoded Gleam module type cache.
///
/// Corresponds to the `Module` struct in `schema.capnp`. Fourteen fields
/// covering the module's identity, type signatures, value shapes,
/// record accessors, source locations, and cross-module references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleInterface {
    /// Module name, e.g. `"gleam/option"`. The cache stores the
    /// Gleam-side path with `/` separators; consumers that need
    /// the BEAM-side `gleam@option` form perform the canonical
    /// rewrite themselves.
    pub name: String,

    /// Package name as declared in `gleam.toml`.
    pub package: String,

    /// Path to the source `.gleam` file relative to the project root.
    /// Useful for span -> file resolution.
    pub src_path: String,

    /// Whether this is a Gleam-internal module (`@internal`).
    /// Affects publicity rules across packages.
    pub is_internal: bool,

    /// Whether this module's source contains any `echo` calls.
    /// Gleam tooling uses this for the build-step "echo present"
    /// warning; surfaced verbatim.
    pub contains_echo: bool,

    /// Minimum Gleam version required to read this cache. The parser
    /// rejects caches whose `required_version` exceeds the schema floor
    /// compiled into this crate.
    pub required_version: Version,

    /// Per-byte-offset line-number index. Used to map source spans
    /// (carried in `Type::App`, `ValueVariant::ModuleFn`, etc.) back
    /// to (line, column) pairs.
    pub line_numbers: LineNumbers,

    /// Documentation strings extracted from the module header.
    /// Order is preserved; one entry per `////` line.
    pub documentation: Vec<String>,

    /// Type constructors declared in the module. Keyed by type name
    /// (e.g. `"Option"`, `"Result"`).
    pub types: BTreeMap<String, TypeConstructor>,

    /// Type aliases declared in the module. Keyed by alias name.
    pub type_aliases: BTreeMap<String, TypeAliasConstructor>,

    /// Variants for each algebraic data type. Keyed by type name;
    /// values list the `TypeValueConstructor`s for that type's
    /// variants (e.g. `Some`, `None` for `Option(a)`).
    pub types_constructors: BTreeMap<String, TypesVariantConstructors>,

    /// Values declared in the module: functions, module-level
    /// constants, record constructors. Keyed by value name.
    pub values: BTreeMap<String, ValueConstructor>,

    /// Record-field accessors. Keyed by type name; values map the
    /// type's accessors plus any variant-specific or positional
    /// access patterns.
    pub accessors: BTreeMap<String, AccessorsMap>,

    /// Cross-module imports, value references, and type references.
    /// The compiler uses these for incremental rebuild-graph
    /// invalidation; tool builders use them for callgraph and
    /// import-graph construction.
    pub references: References,
}

/// A three-part semantic version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Per-byte-offset line-number index for mapping spans to source positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineNumbers {
    /// Byte offsets at which each line starts, including line 1 at offset 0.
    pub line_starts: Vec<u32>,
    /// Source length in bytes.
    pub length: u32,
    /// Per-character UTF-8 / UTF-16 length mapping. Required to translate
    /// column counts between encodings (Gleam uses UTF-8 internally; LSP
    /// wants UTF-16).
    pub mapping: Vec<Character>,
}

/// A single character's encoding lengths, for UTF-8 / UTF-16 span translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Character {
    pub byte_index: u64,
    pub length_utf8: u8,
    pub length_utf16: u8,
}

/// A source span: byte offsets into the source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrcSpan {
    pub start: u32,
    pub end: u32,
}

/// Visibility of a type or value declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Publicity {
    Public,
    Private,
    /// `@internal` annotation. Carries the optional source span of the
    /// annotation when present.
    Internal {
        span: Option<SrcSpan>,
    },
}

/// A Gleam type, as decoded from the cache's `Type` union.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    /// Saturated type application: `Result(Int, Error)` is
    /// `App { name: "Result", module: "gleam", arguments: [Int, Error], ... }`.
    App {
        name: String,
        module: String,
        package: String,
        arguments: Vec<Type>,
        inferred_variant: InferredVariant,
        publicity: Publicity,
    },
    /// Function type: `fn(Int, String) -> Bool`.
    Fn {
        arguments: Vec<Type>,
        return_: Box<Type>,
    },
    /// Type variable carrying the compiler's interned id. Distinct `Var`
    /// values with the same id refer to the same type variable.
    Var { id: u64 },
    /// Tuple type.
    Tuple { elements: Vec<Type> },
}

/// Whether the compiler has pinned a specific variant for a type application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InferredVariant {
    /// The compiler did not pin a specific variant; the App is
    /// "any variant of this type".
    Unknown,
    /// The compiler pinned a specific variant by its constructor index.
    Inferred(u16),
}

/// A type constructor declared in the module (e.g. `type Option(a)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeConstructor {
    pub publicity: Publicity,
    pub module: String,
    pub type_: Type,
    pub parameters: Vec<Type>,
    pub deprecated: Option<String>,
    pub origin: SrcSpan,
    pub documentation: Option<String>,
}

/// A type alias declared in the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeAliasConstructor {
    pub publicity: Publicity,
    pub module: String,
    pub type_: Type,
    pub arity: u32,
    pub deprecation: Option<String>,
    pub documentation: Option<String>,
    pub origin: SrcSpan,
    pub parameters: Vec<Type>,
}

/// The variant constructors for an algebraic data type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypesVariantConstructors {
    pub variants: Vec<TypeValueConstructor>,
    pub type_parameters_ids: Vec<u16>,
    pub opaque: bool,
}

/// A single variant constructor (e.g. `Some(value: a)`, `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeValueConstructor {
    pub name: String,
    pub parameters: Vec<TypeValueConstructorParameter>,
    pub documentation: Option<String>,
}

/// A single field in a variant constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeValueConstructorParameter {
    pub type_: Type,
    /// `None` means positional; `Some(label)` means the field has a name.
    pub label: Option<String>,
    pub documentation: Option<String>,
}

/// A value declared in the module: function, constant, or record constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueConstructor {
    pub publicity: Publicity,
    pub type_: Type,
    pub variant: ValueVariant,
    pub deprecated: Option<String>,
}

/// The specific shape of a `ValueConstructor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueVariant {
    /// `pub const X = ...`.
    ModuleConstant {
        literal: Constant,
        location: SrcSpan,
        module: String,
        name: String,
        documentation: Option<String>,
        implementations: Implementations,
    },
    /// `pub fn name(args) -> ret`.
    ModuleFn {
        name: String,
        field_map: Option<FieldMap>,
        module: String,
        arity: u16,
        location: SrcSpan,
        documentation: Option<String>,
        implementations: Implementations,
        external_erlang: Option<External>,
        external_javascript: Option<External>,
        purity: Purity,
    },
    /// Record constructor, e.g. `Some(value)`.
    Record {
        name: String,
        arity: u16,
        field_map: Option<FieldMap>,
        location: SrcSpan,
        module: String,
        constructors_count: u16,
        documentation: Option<String>,
        constructor_index: u16,
    },
}

/// Purity classification for a function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purity {
    Pure,
    TrustedPure,
    Impure,
    Unknown,
}

/// An `@external` binding pointing to a foreign module and function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct External {
    pub module: String,
    pub function: String,
}

/// Platform-availability flags for a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Implementations {
    pub gleam: bool,
    pub uses_erlang_externals: bool,
    pub uses_javascript_externals: bool,
    pub can_run_on_erlang: bool,
    pub can_run_on_javascript: bool,
}

/// A field name -> position mapping for labeled constructor arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMap {
    pub arity: u32,
    /// (field_name, positional_index) pairs, in source order.
    pub fields: Vec<(String, u32)>,
}

/// Record-accessor information for a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessorsMap {
    pub type_: Type,
    pub publicity: Publicity,
    /// Accessors shared across all variants of the type.
    /// Vec of (accessor_name, accessor_info) pairs, in source order.
    pub shared_accessors: Vec<(String, RecordAccessor)>,
    /// Per-variant accessor sets: one inner `Vec` per variant, each
    /// holding (name, accessor) pairs for that variant's unique fields.
    pub variant_specific_accessors: Vec<Vec<(String, RecordAccessor)>>,
    /// Per-variant positional accessor type lists.
    pub positional_accessors: Vec<Vec<Type>>,
}

/// A single record-field accessor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordAccessor {
    pub type_: Type,
    pub index: u16,
    pub label: String,
    pub documentation: Option<String>,
}

/// Cross-module reference data for incremental build and analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct References {
    pub imported_modules: Vec<String>,
    pub value_references: Vec<ReferenceMap>,
    pub type_references: Vec<ReferenceMap>,
}

/// A grouped set of references to a single (module, name) pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceMap {
    pub module: String,
    pub name: String,
    pub references: Vec<Reference>,
}

/// A single reference site: where something is used and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub location: SrcSpan,
    pub kind: ReferenceKind,
}

/// How a name is referenced at a site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReferenceKind {
    Qualified,
    Unqualified,
    Import,
    Definition,
    Alias,
}

/// A constant value, as stored in the cache for `ModuleConstant` literals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Constant {
    /// Integer literal stored as a decimal string (arbitrary-precision).
    Int(String),
    /// Float literal stored as a string.
    Float(String),
    /// String literal.
    String(String),
    Tuple {
        elements: Vec<Constant>,
        type_: Type,
    },
    List {
        elements: Vec<Constant>,
        type_: Type,
    },
    Record {
        args: Vec<Constant>,
        tag: String,
        type_: Type,
    },
    BitArray(Vec<BitArraySegment>),
    Var {
        /// The qualifying module name, or `None` for a local (same-module)
        /// reference. The capnp encoder maps `None` to an empty string on the
        /// wire; the decoder restores the `None` convention via
        /// `optional_text_field`.
        module: Option<String>,
        name: String,
        type_: Type,
        constructor: Box<ValueConstructor>,
    },
    StringConcatenation {
        left: Box<Constant>,
        right: Box<Constant>,
    },
}

/// A single segment in a bit-array literal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitArraySegment {
    pub value: Constant,
    pub options: Vec<BitArraySegmentOption>,
    pub type_: Type,
}

/// Options that annotate a bit-array segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BitArraySegmentOption {
    Bytes,
    Integer,
    Float,
    Bits,
    Utf8,
    Utf16,
    Utf32,
    Utf8Codepoint,
    Utf16Codepoint,
    Utf32Codepoint,
    Signed,
    Unsigned,
    Big,
    Little,
    Native,
    Size { value: Constant, short_form: bool },
    Unit { value: u8, short_form: bool },
}
