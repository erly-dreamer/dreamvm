//! The decoded Gleam module interface.
//!
//! Every type here mirrors, field for field and variant for variant, a type
//! the Gleam compiler serialises into a `.cache` file. The wire format is
//! `bitcode`'s serde encoding (`bitcode::serialize` / `bitcode::deserialize`),
//! which is *positional*: field names and variant names never reach the wire,
//! so what has to match is declaration order, enum variant order, and integer
//! width. See the crate-level docs for the full discipline.
//!
//! Where erly's spelling differs from Gleam's it is because Gleam's type is
//! not expressible outside its own crate:
//!
//! | Gleam | erly | why |
//! |---|---|---|
//! | `EcoString` | `String` | inline-capacity string; same wire shape |
//! | `Utf8PathBuf` | `String` | camino path; serialises as a string |
//! | `Arc<Type>` | `Box<Type>` | shared ownership is not on the wire |
//! | `Arc<RefCell<TypeVar>>` | `Box<TypeVar>` | ditto |
//! | `HashMap<K, V>` | `BTreeMap<K, V>` | deterministic iteration |
//! | `HashSet<K>` | `BTreeSet<K>` | ditto |
//! | `imbl::HashMap<K, V>` | `BTreeMap<K, V>` | same serde map shape |
//! | `bimap::BiMap<K, V>` | `BTreeMap<K, V>` | same serde map shape |
//! | `usize` | `u64` | serde/bitcode wire width |
//! | `num_bigint::BigInt` | [`BigInt`] | see `bigint.rs` |
//! | `hexpm::version::Version` | [`Version`] | see `version.rs` |
//! | `LiteralFloatValue` | [`FloatValue`] | see below |
//!
//! `BTreeMap` for `HashMap`, `imbl::HashMap`, and `bimap::BiMap` is safe
//! because serde encodes all of them through `serialize_map` /
//! `deserialize_map`; nothing in the format depends on map iteration order,
//! and sorting makes erly's output deterministic where Gleam's is not.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::gleam_cache::bigint::BigInt;
use crate::gleam_cache::version::Version;

/// A fully-decoded Gleam module type cache.
///
/// Mirrors `gleam_core::type_::ModuleInterface`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleInterface {
    /// Module name, e.g. `"gleam/option"`. The cache stores the Gleam-side
    /// path with `/` separators; callers that need the BEAM-side
    /// `gleam@option` form perform the rewrite themselves.
    pub name: String,

    /// Which source tree the module came from.
    pub origin: Origin,

    /// Package name as declared in `gleam.toml`.
    pub package: String,

    /// Type constructors declared in the module, keyed by type name.
    pub types: BTreeMap<String, TypeConstructor>,

    /// Variants of each custom type, keyed by type name.
    pub types_value_constructors: BTreeMap<String, TypeVariantConstructors>,

    /// Values declared in the module -- functions, module constants, record
    /// constructors -- keyed by value name.
    pub values: BTreeMap<String, ValueConstructor>,

    /// Record-field accessors, keyed by type name.
    pub accessors: BTreeMap<String, AccessorsMap>,

    /// Byte-offset to line/column index for the module's source.
    pub line_numbers: LineNumbers,

    /// Path to the source `.gleam` file, as the compiler recorded it.
    pub src_path: String,

    /// Whether the module is internal per the package configuration.
    /// Gleam derives this from the package's `internal_modules` setting
    /// rather than from a per-module annotation
    /// (`compiler-core/src/analyse.rs`, `is_internal_module`).
    pub is_internal: bool,

    /// Warnings the compiler persisted for this module. Gleam replays them
    /// from the cache so a warning survives an incremental rebuild that did
    /// not recompile the module. Only warnings that were encoded are
    /// present: the compiler strips warnings for dependency packages when
    /// cache policy excludes them
    /// (`compiler-core/src/build/package_compiler.rs`), so an empty list
    /// here does not mean the compiler was silent.
    pub warnings: Vec<Warning>,

    /// The lowest Gleam version that can compile this module, derived from
    /// the language features it uses.
    pub minimum_required_version: Version,

    /// Type aliases declared in the module, keyed by alias name.
    pub type_aliases: BTreeMap<String, TypeAliasConstructor>,

    /// Module-level documentation, one entry per `////` line.
    pub documentation: Vec<String>,

    /// Whether the module's source contains any `echo`.
    pub contains_echo: bool,

    /// Cross-module imports, value references, and type references.
    pub references: References,
}

/// Which source tree a module came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    /// `src/`.
    Src,
    /// `test/`.
    Test,
    /// `dev/`.
    Dev,
}

// ---------------------------------------------------------------------------
// Source positions
// ---------------------------------------------------------------------------

/// A source span: byte offsets into the source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SrcSpan {
    /// First byte of the span.
    pub start: u32,
    /// One past the last byte of the span.
    pub end: u32,
}

/// Byte-offset to line/column index for a source file. The field values
/// below are the Gleam compiler's producer conventions; the cache format
/// stores them verbatim and neither the encoder nor the decoder validates
/// them against a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineNumbers {
    /// Byte offset at which each line starts, including line 1 at offset 0,
    /// as the compiler records it.
    pub line_starts: Vec<u32>,
    /// Source length in bytes.
    pub length: u32,
    /// Encoding lengths for the multi-byte characters in the source, keyed by
    /// byte offset. Only characters that are not one byte in UTF-8 appear.
    pub mapping: BTreeMap<u64, Character>,
}

/// A character's encoding lengths, for UTF-8 / UTF-16 column translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Character {
    /// Length in UTF-8 bytes.
    pub length_utf8: u8,
    /// Length in UTF-16 code units.
    pub length_utf16: u8,
}

// ---------------------------------------------------------------------------
// The type system
// ---------------------------------------------------------------------------

/// Visibility of a type or value declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Publicity {
    /// `pub`.
    Public,
    /// No modifier.
    Private,
    /// `@internal`, with the span of the attribute when one was written.
    Internal {
        /// Span of the `@internal` attribute.
        attribute_location: Option<SrcSpan>,
    },
}

/// A Gleam type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Type {
    /// A named type, saturated with its arguments: `Result(Int, String)`.
    Named {
        /// Visibility of the type's declaration.
        publicity: Publicity,
        /// Package that declares the type.
        package: String,
        /// Module that declares the type; `"gleam"` for prelude types.
        module: String,
        /// Type name.
        name: String,
        /// Type arguments.
        arguments: Vec<Type>,
        /// Constructor index, when variant inference pinned one.
        inferred_variant: Option<u16>,
    },
    /// A function type.
    Fn {
        /// Parameter types.
        arguments: Vec<Type>,
        /// Return type.
        return_: Box<Type>,
    },
    /// A type variable.
    Var {
        /// The variable's current binding.
        type_: Box<TypeVar>,
    },
    /// A tuple type.
    Tuple {
        /// Element types.
        elements: Vec<Type>,
    },
}

/// The state of a type variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeVar {
    /// Not yet resolved to a concrete type. Within one decoded interface,
    /// two `Unbound` variables with the same id are the same variable; ids
    /// are per-cache-file, and Gleam itself remaps them through a
    /// caller-owned generator at decode time
    /// (`compiler-core/src/metadata.rs`, `remap_type_variable_ids`), so ids
    /// from different caches are unrelated.
    Unbound {
        /// Compiler-assigned variable id.
        id: u64,
    },
    /// Resolved: the variable stands for this type.
    Link {
        /// The type the variable resolved to.
        type_: Box<Type>,
    },
    /// A generic parameter, which cannot be specialised.
    Generic {
        /// Compiler-assigned variable id.
        id: u64,
    },
}

/// A deprecation annotation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Deprecation {
    /// No `@deprecated`.
    #[default]
    NotDeprecated,
    /// `@deprecated("...")`.
    Deprecated {
        /// The message given to the annotation.
        message: String,
    },
}

/// A type constructor declared in the module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeConstructor {
    /// Visibility of the declaration.
    pub publicity: Publicity,
    /// Span of the declaration.
    pub origin: SrcSpan,
    /// Module that declares the type.
    pub module: String,
    /// Type parameters, as types.
    pub parameters: Vec<Type>,
    /// The constructed type.
    pub type_: Type,
    /// Deprecation annotation, if any.
    pub deprecation: Deprecation,
    /// Doc comment, if any.
    pub documentation: Option<String>,
}

/// A type alias declared in the module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeAliasConstructor {
    /// Visibility of the declaration.
    pub publicity: Publicity,
    /// Module that declares the alias.
    pub module: String,
    /// The aliased type.
    pub type_: Type,
    /// Number of type parameters.
    pub arity: u64,
    /// Deprecation annotation, if any.
    pub deprecation: Deprecation,
    /// Doc comment, if any.
    pub documentation: Option<String>,
    /// Span of the declaration.
    pub origin: SrcSpan,
    /// Type parameters, as types.
    pub parameters: Vec<Type>,
}

/// Whether a custom type is `opaque`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Opaque {
    /// Declared `pub opaque type`.
    Opaque,
    /// Not opaque.
    NotOpaque,
}

/// The constructors of a custom type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeVariantConstructors {
    /// Ids of the generic type variables of the type these constructors
    /// belong to. For `pub type Option(a)` with `a` at id 1, this is `[1]`.
    pub type_parameters_ids: Vec<u64>,
    /// Whether the type is opaque.
    pub opaque: Opaque,
    /// The constructors, in declaration order.
    pub variants: Vec<TypeValueConstructor>,
}

/// A single constructor of a custom type, e.g. `Some(value: a)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeValueConstructor {
    /// Constructor name.
    pub name: String,
    /// Constructor fields, in positional order.
    pub parameters: Vec<TypeValueConstructorField>,
    /// Doc comment, if any.
    pub documentation: Option<String>,
    /// Deprecation annotation, if any.
    pub deprecation: Deprecation,
}

/// A field of a custom-type constructor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeValueConstructorField {
    /// The field's type.
    pub type_: Type,
    /// Field label, or `None` when the field is positional.
    pub label: Option<String>,
    /// Doc comment, if any.
    pub documentation: Option<String>,
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// A value declared in the module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueConstructor {
    /// Visibility of the declaration.
    pub publicity: Publicity,
    /// Deprecation annotation, if any.
    pub deprecation: Deprecation,
    /// What kind of value this is.
    pub variant: ValueConstructorVariant,
    /// The value's type.
    pub type_: Type,
}

/// What kind of value a [`ValueConstructor`] describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ValueConstructorVariant {
    /// A local binding or function parameter. Does not appear in a module
    /// interface in practice, but shares the type with in-memory analysis.
    LocalVariable {
        /// Span of the binding.
        location: SrcSpan,
        /// How the variable was introduced.
        origin: VariableOrigin,
    },
    /// A module constant.
    ModuleConstant {
        /// Doc comment, if any.
        documentation: Option<String>,
        /// Span of the declaration.
        location: SrcSpan,
        /// Declaring module.
        module: String,
        /// Constant name.
        name: String,
        /// The constant's value.
        literal: Constant,
        /// Target availability.
        implementations: Implementations,
    },
    /// A module function.
    ModuleFn {
        /// Function name.
        name: String,
        /// Label to position mapping for labelled arguments.
        field_map: Option<FieldMap>,
        /// Declaring module.
        module: String,
        /// Number of parameters.
        arity: u64,
        /// Span of the declaration.
        location: SrcSpan,
        /// Doc comment, if any.
        documentation: Option<String>,
        /// Target availability.
        implementations: Implementations,
        /// `@external(erlang, module, function)`, if present.
        external_erlang: Option<(String, String)>,
        /// `@external(javascript, module, function)`, if present.
        external_javascript: Option<(String, String)>,
        /// Purity classification.
        purity: Purity,
    },
    /// A custom-type constructor.
    Record {
        /// Constructor name.
        name: String,
        /// Number of fields.
        arity: u16,
        /// Label to position mapping for labelled fields.
        field_map: Option<FieldMap>,
        /// Span of the declaration.
        location: SrcSpan,
        /// Declaring module.
        module: String,
        /// How many constructors the type has in total.
        variants_count: u16,
        /// This constructor's index within the type.
        variant_index: u16,
        /// Doc comment, if any.
        documentation: Option<String>,
    },
}

/// How a local variable was introduced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariableOrigin {
    /// The syntax that bound the name.
    pub syntax: VariableSyntax,
    /// The construct the binding belongs to.
    pub declaration: VariableDeclaration,
}

/// The syntax that bound a variable name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VariableSyntax {
    /// A plain name.
    Variable(String),
    /// A label shorthand, e.g. `Wibble(wobble:)`.
    LabelShorthand(String),
    /// The variable an `as` assignment pattern introduces.
    AssignmentPattern {
        /// Bound variable name.
        name: String,
        /// Span from the end of the inner pattern to the end of `as name`.
        location: SrcSpan,
    },
    /// A generated name with no user-visible spelling.
    Generated,
}

/// The construct a variable binding belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VariableDeclaration {
    /// A `let` binding.
    LetPattern,
    /// A `use` callback parameter.
    UsePattern,
    /// A `case` clause pattern.
    ClausePattern,
    /// A function or anonymous-function parameter.
    FunctionParameter {
        /// Name of the defining function, or `None` for an anonymous one.
        function_name: Option<String>,
        /// Zero-based position in the parameter list.
        index: u64,
    },
    /// A binding the compiler generated.
    Generated,
}

/// Purity classification for a function. Gleam's tracking is an
/// approximation used for warnings (unused pure functions), not a proof of
/// effect freedom (`compiler-core/src/type_/expression.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Purity {
    /// Classified pure: written in pure Gleam and free of side-effecting
    /// features and impure calls, per the compiler's approximation.
    Pure,
    /// Trusted pure: from the standard library or another trusted source
    /// that may use FFI the compiler cannot analyse.
    TrustedPure,
    /// Known to have side effects.
    Impure,
    /// Not determined.
    Unknown,
}

/// Which targets a value can run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Implementations {
    /// Has a pure-Gleam implementation.
    pub gleam: bool,
    /// Can run on the Erlang target.
    pub can_run_on_erlang: bool,
    /// Can run on the JavaScript target.
    pub can_run_on_javascript: bool,
    /// Depends on an Erlang external.
    pub uses_erlang_externals: bool,
    /// Depends on a JavaScript external.
    pub uses_javascript_externals: bool,
}

/// Label to positional-index mapping for labelled arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldMap {
    /// Total number of arguments.
    pub arity: u32,
    /// Label to zero-based position.
    pub fields: BTreeMap<String, u32>,
}

/// Record-accessor information for a type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessorsMap {
    /// Visibility of the accessors.
    pub publicity: Publicity,
    /// The type being accessed.
    pub type_: Type,
    /// Accessors valid for every variant of the type.
    pub shared_accessors: BTreeMap<String, RecordAccessor>,
    /// Per-variant accessors, indexed by constructor index.
    pub variant_specific_accessors: Vec<BTreeMap<String, RecordAccessor>>,
    /// Per-variant positional field types, indexed by constructor index.
    pub variant_positional_accessors: Vec<Vec<Type>>,
}

/// A single record-field accessor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAccessor {
    /// Zero-based field position.
    pub index: u64,
    /// Field label.
    pub label: String,
    /// Field type.
    pub type_: Type,
    /// Doc comment, if any.
    pub documentation: Option<String>,
}

// ---------------------------------------------------------------------------
// References
// ---------------------------------------------------------------------------

/// Cross-module reference data, used for incremental rebuild and for
/// go-to-reference in the language server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct References {
    /// Modules this module imports.
    pub imported_modules: BTreeSet<String>,
    /// Reference sites for values, keyed by `(module, name)`.
    pub value_references: BTreeMap<(String, String), Vec<Reference>>,
    /// Reference sites for types, keyed by `(module, name)`.
    pub type_references: BTreeMap<(String, String), Vec<Reference>>,
    /// Reference sites for module names (renaming / go-to-definition).
    pub module_references: BTreeMap<String, Vec<ModuleNameReference>>,
    /// Reference sites for record-field and function-argument labels.
    pub label_references: BTreeMap<LabelKey, Vec<LabelReference>>,
    /// Definition sites for record-field and function-argument labels.
    pub label_definitions: BTreeMap<LabelKey, Vec<LabelDefinition>>,
}

/// A single reference site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    /// Where the reference appears.
    pub location: SrcSpan,
    /// How the name is referenced.
    pub kind: ReferenceKind,
}

/// How a name is referenced at a site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferenceKind {
    /// `module.name`. Carries the alias used and the span of the qualifier.
    Qualified {
        /// The module alias as written.
        module_alias: String,
        /// Span of the module qualifier.
        module_location: SrcSpan,
    },
    /// `name`, imported unqualified.
    Unqualified,
    /// The name in an `import` statement; carries the name's span.
    Import(SrcSpan),
    /// The declaration itself.
    Definition,
    /// An `as` alias.
    Alias,
}

/// A module-name reference site (go-to-definition / rename / find-references).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModuleNameReference {
    /// `module.name` select.
    ModuleSelect(SrcSpan),
    /// `module.name` select through an alias.
    AliasedModuleSelect(SrcSpan),
    /// The module name in an `import` statement.
    Import {
        /// Span of the module name in the import.
        module_location: SrcSpan,
        /// End offset of the import statement.
        import_end: u32,
    },
    /// An aliased `import module as alias` statement.
    AliasedImport {
        /// Span of the module name in the import.
        module_location: SrcSpan,
        /// Span of the alias.
        alias_location: SrcSpan,
        /// The alias as written.
        alias: String,
    },
}

/// A record-label reference site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelReference {
    /// Where the reference appears.
    pub location: SrcSpan,
    /// Whether the label was longhand or shorthand.
    pub syntax: LabelSyntax,
}

/// How a record field label was written where it is used. Gleam classifies
/// the spelled-out forms as longhand and the `label:` shorthand standing
/// for a same-named variable as shorthand
/// (`compiler-core/src/reference.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LabelSyntax {
    /// The label written out on its own, as in `field: value` or
    /// `record.field`.
    Longhand,
    /// The `field:` shorthand, which stands for both the label and a
    /// variable with the same name.
    Shorthand,
}

/// A label definition site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelDefinition {
    /// Where the definition appears.
    pub location: SrcSpan,
    /// The custom-type variant that defines the label, or `None` for a
    /// function argument label.
    pub variant: Option<String>,
}

/// What declaration owns a label.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LabelOwner {
    /// Labels of custom-type record fields.
    Record {
        /// The module the record type is defined in.
        module: String,
        /// The name of the record type.
        name: String,
    },
    /// Labels of function arguments.
    Function {
        /// The module the function is defined in.
        module: String,
        /// The name of the function.
        name: String,
    },
}

/// Identifies a label within a custom type or function argument. Used as the
/// key for label references and definitions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LabelKey {
    /// The record type or function that owns this label.
    pub owner: LabelOwner,
    /// The label name.
    pub label: String,
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// A float literal.
///
/// Gleam's `LiteralFloatValue` is an `f64` newtype that serialises with
/// `serialize_f64` and refuses NaN on the way back in
/// (`compiler-core/src/parse.rs`). Equality is numeric, mirroring the
/// derived `PartialEq`; `Hash` canonicalises the two signed zeroes onto
/// `+0.0` so equal values hash equal (NaN never reaches `Hash` --
/// [`FloatValue::new`] rejects it).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatValue(f64);

impl FloatValue {
    /// Wrap an `f64`, rejecting NaN.
    #[must_use]
    pub fn new(value: f64) -> Option<Self> {
        (!value.is_nan()).then_some(Self(value))
    }

    /// The wrapped value.
    #[must_use]
    pub fn value(self) -> f64 {
        self.0
    }
}

impl Eq for FloatValue {}

impl std::hash::Hash for FloatValue {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // +0.0 and -0.0 compare equal, so they must hash equal; every
        // other value's bit pattern is already equality-distinct.
        let canonical = if self.0 == 0.0 { 0.0 } else { self.0 };
        canonical.to_bits().hash(state);
    }
}

impl Serialize for FloatValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(self.0)
    }
}

impl<'de> Deserialize<'de> for FloatValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = f64::deserialize(deserializer)?;
        FloatValue::new(value).ok_or_else(|| serde::de::Error::custom("NaN is not allowed"))
    }
}

/// Something the compiler has or has not worked out.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Inferred<T> {
    /// The compiler determined the value.
    Known(T),
    /// The compiler could not determine the value.
    #[default]
    Unknown,
}

/// A constant expression, as stored for a module constant's value.
///
/// Mirrors Gleam's `Constant<Arc<Type>>` (the fully-typed instantiation used
/// in a module interface, where `type_` is a [`Type`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Constant {
    /// An integer literal.
    Int {
        /// Span of the literal.
        location: SrcSpan,
        /// The literal exactly as written, including any `_` separators.
        value: String,
        /// The numeric value.
        int_value: BigInt,
    },
    /// A float literal.
    Float {
        /// Span of the literal.
        location: SrcSpan,
        /// The literal exactly as written.
        value: String,
        /// The numeric value.
        float_value: FloatValue,
    },
    /// A string literal.
    String {
        /// Span of the literal.
        location: SrcSpan,
        /// The string's contents.
        value: String,
    },
    /// A tuple literal.
    Tuple {
        /// Span of the literal.
        location: SrcSpan,
        /// Element constants.
        elements: Vec<Constant>,
        /// The tuple's type.
        type_: Type,
    },
    /// A list literal.
    List {
        /// Span of the literal.
        location: SrcSpan,
        /// Element constants.
        elements: Vec<Constant>,
        /// The list's type.
        type_: Type,
        /// Tail expression for a `..rest` spread.
        tail: Option<Box<Constant>>,
    },
    /// A record construction.
    Record {
        /// Span of the expression.
        location: SrcSpan,
        /// Byte offset where the arguments list begins (for error reporting).
        arguments_start_position: u32,
        /// Qualifying module and the span of the qualifier, when qualified.
        module: Option<(String, SrcSpan)>,
        /// Constructor name as written.
        name: String,
        /// The parenthesized argument group: `Some` when `name(..)` is
        /// written (possibly with zero arguments), `None` when the constant
        /// has no parenthesized argument group at all
        /// (`compiler-core/src/parse.rs`).
        arguments: Option<Vec<CallArg<Constant>>>,
        /// The record's type.
        type_: Type,
        /// Label mapping, once resolved.
        field_map: Inferred<FieldMap>,
        /// The constructor being called, once resolved.
        record_constructor: Option<Box<ValueConstructor>>,
    },
    /// A record update: `Wibble(..base, field: value)`.
    RecordUpdate {
        /// Span of the whole expression.
        location: SrcSpan,
        /// Span of the constructor being named.
        constructor_location: SrcSpan,
        /// Qualifying module and the span of the qualifier, when qualified.
        module: Option<(String, SrcSpan)>,
        /// Constructor name as written.
        name: String,
        /// The record being updated.
        record: RecordBeingUpdated,
        /// The fields being replaced.
        arguments: Vec<RecordUpdateArg>,
        /// The record's type.
        type_: Type,
        /// Label mapping, once resolved.
        field_map: Inferred<FieldMap>,
    },
    /// A bit-array literal.
    BitArray {
        /// Span of the literal.
        location: SrcSpan,
        /// The literal's segments.
        segments: Vec<BitArraySegment>,
    },
    /// A reference to another constant.
    Var {
        /// Span of the reference.
        location: SrcSpan,
        /// Qualifying module and the span of the qualifier, when qualified.
        module: Option<(String, SrcSpan)>,
        /// The referenced name.
        name: String,
        /// The referenced value, once resolved.
        constructor: Option<Box<ValueConstructor>>,
        /// The referenced value's type.
        type_: Type,
    },
    /// A binary operation in constant position, such as `"a" <> "b"`.
    BinaryOperator {
        /// Span of the expression.
        location: SrcSpan,
        /// Byte offset where the operator token begins.
        operator_start: u32,
        /// The binary operator.
        operator: BinOp,
        /// Left operand.
        left: Box<Constant>,
        /// Right operand.
        right: Box<Constant>,
        /// The expression's inferred type.
        type_: Type,
    },
    /// A constant the compiler could not analyse. Gleam records these so the
    /// language server can still answer questions about broken code.
    Invalid {
        /// Span of the expression.
        location: SrcSpan,
        /// The type inferred despite the error.
        type_: Type,
        /// What made it invalid, when known.
        extra_information: Option<InvalidExpression>,
    },
    /// A `todo` in constant position. Added in Gleam 1.17.
    Todo {
        /// Span of the expression.
        location: SrcSpan,
        /// The type inferred for the todo.
        type_: Type,
        /// The diagnostic message, when one was supplied.
        message: Option<Box<Constant>>,
    },
}

/// Why an expression could not be analysed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InvalidExpression {
    /// `module.label` where the pair does not resolve.
    ModuleSelect {
        /// The module named.
        module_name: String,
        /// The label named.
        label: String,
    },
    /// A name that does not resolve.
    UnknownVariable {
        /// The name.
        name: String,
    },
}

/// The record operand of a record update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordBeingUpdated {
    /// The expression producing the record.
    pub base: Box<Constant>,
    /// Span of that expression.
    pub location: SrcSpan,
}

/// One field replacement in a record update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordUpdateArg {
    /// Field label.
    pub label: String,
    /// Span of the replacement.
    pub location: SrcSpan,
    /// Replacement value.
    pub value: Constant,
}

/// One argument in a call or record construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallArg<A> {
    /// Argument label, when written.
    pub label: Option<String>,
    /// Span of the argument.
    pub location: SrcSpan,
    /// The argument value.
    pub value: A,
    /// Set when the compiler inserted the argument rather than the author.
    pub implicit: Option<ImplicitCallArgOrigin>,
}

/// Why the compiler inserted a call argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImplicitCallArgOrigin {
    /// The callback a `use` expression appends.
    Use,
    /// The left-hand side of a `|>`.
    Pipe,
    /// A `..` spread in a pattern.
    PatternFieldSpread,
    /// A `use` whose callback arity is wrong; recorded to keep analysing.
    IncorrectArityUse,
    /// A field carried over by a record update.
    RecordUpdate,
}

/// One segment of a bit-array literal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitArraySegment {
    /// Span of the segment.
    pub location: SrcSpan,
    /// The segment's value.
    pub value: Box<Constant>,
    /// The segment's options, e.g. `:int-big-size(16)`.
    pub options: Vec<BitArrayOption>,
    /// The segment's type.
    pub type_: Type,
}

/// An option annotating a bit-array segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BitArrayOption {
    /// `:bytes`.
    Bytes {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:int`.
    Int {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:float`.
    Float {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:bits`.
    Bits {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:utf8`.
    Utf8 {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:utf16`.
    Utf16 {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:utf32`.
    Utf32 {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:utf8_codepoint`.
    Utf8Codepoint {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:utf16_codepoint`.
    Utf16Codepoint {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:utf32_codepoint`.
    Utf32Codepoint {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:signed`.
    Signed {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:unsigned`.
    Unsigned {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:big`.
    Big {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:little`.
    Little {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:native`.
    Native {
        /// Span of the option.
        location: SrcSpan,
    },
    /// `:size(n)`, or the bare `:n` short form.
    Size {
        /// Span of the option.
        location: SrcSpan,
        /// The size expression.
        value: Box<Constant>,
        /// Whether the bare `:n` spelling was used.
        short_form: bool,
    },
    /// `:unit(n)`.
    Unit {
        /// Span of the option.
        location: SrcSpan,
        /// The unit.
        value: u8,
    },
}

/// A Gleam binary operator, as stored in [`Constant::BinaryOperator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinOp {
    /// `&&`.
    And,
    /// `||`.
    Or,
    /// `==`.
    Eq,
    /// `!=`.
    NotEq,
    /// `<`.
    LtInt,
    /// `<=`.
    LtEqInt,
    /// `<.`.
    LtFloat,
    /// `<=.`.
    LtEqFloat,
    /// `>=`.
    GtEqInt,
    /// `>`.
    GtInt,
    /// `>=.`.
    GtEqFloat,
    /// `>.`.
    GtFloat,
    /// `+`.
    AddInt,
    /// `+.`.
    AddFloat,
    /// `-`.
    SubInt,
    /// `-.`.
    SubFloat,
    /// `*`.
    MultInt,
    /// `*.`.
    MultFloat,
    /// `/`.
    DivInt,
    /// `/.`.
    DivFloat,
    /// `%`.
    RemainderInt,
    /// `<>`.
    Concatenate,
}

// ---------------------------------------------------------------------------
// Warnings
// ---------------------------------------------------------------------------

/// Whether a name refers to a value or a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Layer {
    /// The value namespace.
    #[default]
    Value,
    /// The type namespace.
    Type,
}

/// Which `todo` spelling produced a warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TodoKind {
    /// The `todo` keyword was written.
    Keyword,
    /// A function body was left empty.
    EmptyFunction {
        /// Span of the function.
        function_location: SrcSpan,
    },
    /// A `use` chain was left incomplete.
    IncompleteUse,
    /// A block was left empty.
    EmptyBlock,
}

/// `todo` or `panic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TodoOrPanic {
    /// `todo`.
    Todo,
    /// `panic`.
    Panic,
}

/// Where unreachable code sat relative to the `panic` that made it dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanicPosition {
    /// An earlier argument of the same call.
    PreviousFunctionArgument,
    /// The last argument of the same call.
    LastFunctionArgument,
    /// Inside an `echo`.
    EchoExpression,
    /// An earlier expression in the same block.
    PreviousExpression,
}

/// Which emptiness a list check was testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmptyListCheckKind {
    /// Testing for empty.
    Empty,
    /// Testing for non-empty.
    NonEmpty,
}

/// The kind of literal collection a `case` matched on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiteralCollectionKind {
    /// A list literal.
    List,
    /// A tuple literal.
    Tuple,
    /// A record literal.
    Record,
}

/// How a comparison is known to turn out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComparisonOutcome {
    /// The comparison is always false.
    AlwaysFails,
    /// The comparison is always true.
    AlwaysSucceeds,
}

/// A language feature that raises a module's minimum required Gleam version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeatureKind {
    /// `Wibble(field:)`.
    LabelShorthandSyntax,
    /// `<>` in constant position.
    ConstantStringConcatenation,
    /// Arithmetic inside a guard.
    ArithmeticInGuards,
    /// `<>` inside a guard.
    ConcatenateInGuards,
    /// A UTF-8 string segment without an annotation.
    UnannotatedUtf8StringSegment,
    /// A float segment without an annotation.
    UnannotatedFloatSegment,
    /// `tuple.0.1`.
    NestedTupleAccess,
    /// `@internal`.
    InternalAnnotation,
    /// `@` in a JavaScript external module path.
    AtInJavascriptModules,
    /// Variant inference through a record update.
    RecordUpdateVariantInference,
    /// Variant inference through a field access.
    RecordAccessVariantInference,
    /// `let assert ... as "message"`.
    LetAssertWithMessage,
    /// `@deprecated` on a single variant.
    VariantWithDeprecatedAnnotation,
    /// Unaligned bit arrays on the JavaScript target.
    JavaScriptUnalignedBitArray,
    /// `assert`.
    BoolAssert,
    /// `@external` on a custom type.
    ExternalCustomType,
    /// A record update in constant position.
    ConstantRecordUpdate,
    /// An expression in a bit-array segment size.
    ExpressionInSegmentSize,
    /// A constant list with a `..rest` tail spread.
    ConstantListWithTail,
}

/// Why a `let assert` pattern can never match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssertImpossiblePattern {
    /// Variant inference rules the pattern out.
    InferredVariant,
    /// The bit-array segments rule the pattern out.
    ImpossibleSegments {
        /// The offending segments.
        segments: Vec<ImpossibleBitArraySegmentPattern>,
    },
}

/// Why a bit-array segment pattern can never match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImpossibleBitArraySegmentPattern {
    /// The literal does not fit the segment's declared size.
    UnrepresentableInteger {
        /// The literal.
        value: BigInt,
        /// The declared size in bits.
        size: u32,
        /// Span of the segment.
        location: SrcSpan,
        /// Whether the segment is signed.
        signed: bool,
    },
}

/// Why a `case` pattern is unreachable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnreachablePatternReason {
    /// An earlier clause already covers it.
    DuplicatePattern,
    /// Variant inference rules it out.
    ImpossibleVariant,
    /// The bit-array segments rule it out.
    ImpossibleSegments(Vec<ImpossibleBitArraySegmentPattern>),
}

/// A bit-array segment literal that the compiler truncated to fit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitArraySegmentTruncation {
    /// The value as written.
    pub truncated_value: BigInt,
    /// The value after truncation.
    pub truncated_into: BigInt,
    /// Span of the value.
    pub value_location: SrcSpan,
    /// The segment's size in bits.
    pub segment_bits: i64,
}

/// Pretty-printer naming context, mirroring
/// `gleam_core::type_::printer::Names`. It rides onto the wire via
/// `Warning::Todo.names`. Gleam stores the maps in `imbl::HashMap` and
/// `bimap::BiMap`, which under `bitcode`'s serde bridge serialize through
/// `serialize_map` identically to `BTreeMap`; this crate models them with
/// `BTreeMap` to stay on std + serde.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Names {
    /// Locally-defined or unqualified-imported types: `(module, type) -> alias`.
    pub local_types: BTreeMap<(String, String), String>,
    /// Imported modules: `module -> (alias, span)`.
    pub imported_modules: BTreeMap<String, (String, SrcSpan)>,
    /// Type-variable ids to display names.
    pub type_variables: BTreeMap<u64, String>,
    /// Locally-defined or unqualified-imported value constructors.
    pub local_value_constructors: BTreeMap<(String, String), String>,
    /// Re-export aliases: `(module, name) -> (reexport_module, reexport_name)`.
    pub reexport_aliases: BTreeMap<(String, String), (String, String)>,
}

/// A warning the analyser recorded for a module. Gleam stores these in the
/// cache so an incremental build that skips recompiling a module still
/// reports its warnings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Warning {
    /// A `todo` remains in the code.
    Todo {
        /// Which `todo` spelling.
        kind: TodoKind,
        /// Span of the `todo`.
        location: SrcSpan,
        /// The type the `todo` stands in for.
        type_: Type,
        /// Pretty-printer naming context used to render the type.
        names: Box<Names>,
    },
    /// A `Result` was discarded without being handled.
    ImplicitlyDiscardedResult {
        /// Span of the expression.
        location: SrcSpan,
    },
    /// A literal is computed and thrown away.
    UnusedLiteral {
        /// Span of the literal.
        location: SrcSpan,
    },
    /// A value is computed and thrown away.
    UnusedValue {
        /// Span of the expression.
        location: SrcSpan,
    },
    /// A record update that replaces no fields.
    NoFieldsRecordUpdate {
        /// Span of the expression.
        location: SrcSpan,
    },
    /// A record update that replaces every field.
    AllFieldsRecordUpdate {
        /// Span of the expression.
        location: SrcSpan,
        /// Span of the record being updated.
        record_location: SrcSpan,
    },
    /// A declared or imported type is never used.
    UnusedType {
        /// Span of the declaration or import.
        location: SrcSpan,
        /// Whether it came from an import.
        imported: bool,
        /// The type's name.
        name: String,
    },
    /// A declared or imported constructor is never used.
    UnusedConstructor {
        /// Span of the declaration or import.
        location: SrcSpan,
        /// Whether it came from an import.
        imported: bool,
        /// The constructor's name.
        name: String,
    },
    /// An imported value is never used.
    UnusedImportedValue {
        /// Span of the import.
        location: SrcSpan,
        /// The value's name.
        name: String,
    },
    /// An imported module is never used.
    UnusedImportedModule {
        /// Span of the import.
        location: SrcSpan,
        /// The module's name.
        name: String,
    },
    /// An import alias is never used.
    UnusedImportedModuleAlias {
        /// Span of the alias.
        location: SrcSpan,
        /// The alias.
        alias: String,
        /// The module it aliases.
        module_name: String,
    },
    /// A private module constant is never used.
    UnusedPrivateModuleConstant {
        /// Span of the declaration.
        location: SrcSpan,
        /// The constant's name.
        name: String,
    },
    /// A private function is never used.
    UnusedPrivateFunction {
        /// Span of the declaration.
        location: SrcSpan,
        /// The function's name.
        name: String,
    },
    /// A bound variable is never used.
    UnusedVariable {
        /// Span of the binding.
        location: SrcSpan,
        /// How the variable was introduced.
        origin: VariableOrigin,
    },
    /// `- -x`.
    UnnecessaryDoubleIntNegation {
        /// Span of the expression.
        location: SrcSpan,
    },
    /// `!!x`.
    UnnecessaryDoubleBoolNegation {
        /// Span of the expression.
        location: SrcSpan,
    },
    /// `list.length(l) == 0` where a pattern match would do.
    InefficientEmptyListCheck {
        /// Span of the expression.
        location: SrcSpan,
        /// Which emptiness was being tested.
        kind: EmptyListCheckKind,
    },
    /// A module from a transitive dependency was imported directly.
    TransitiveDependencyImported {
        /// Span of the import.
        location: SrcSpan,
        /// The module imported.
        module: String,
        /// The package it belongs to.
        package: String,
    },
    /// A deprecated item was used.
    DeprecatedItem {
        /// Span of the use.
        location: SrcSpan,
        /// The deprecation message.
        message: String,
        /// Whether the item is a value or a type.
        layer: Layer,
    },
    /// A `case` pattern can never match.
    UnreachableCasePattern {
        /// Span of the pattern.
        location: SrcSpan,
        /// Why it cannot match.
        reason: UnreachablePatternReason,
    },
    /// An assignment pattern (`_ as name`) whose inner pattern is a
    /// discard: the assignment is redundant because the bound `name`
    /// matches the same value on its own.
    UnusedDiscardPattern {
        /// Span of the pattern.
        location: SrcSpan,
        /// The assignment's bound name.
        name: String,
    },
    /// A `case` matches on a literal collection.
    CaseMatchOnLiteralCollection {
        /// Which kind of collection.
        kind: LiteralCollectionKind,
        /// Span of the subject.
        location: SrcSpan,
    },
    /// A `case` matches on a literal value.
    CaseMatchOnLiteralValue {
        /// Span of the subject.
        location: SrcSpan,
    },
    /// An external type was declared `opaque`, which has no effect.
    OpaqueExternalType {
        /// Span of the declaration.
        location: SrcSpan,
    },
    /// `let assert` on a pattern that always matches.
    RedundantAssertAssignment {
        /// Span of the assignment.
        location: SrcSpan,
    },
    /// `let assert` on a pattern that never matches.
    AssertAssignmentOnImpossiblePattern {
        /// Span of the assignment.
        location: SrcSpan,
        /// Why the pattern cannot match.
        reason: AssertImpossiblePattern,
    },
    /// `todo` or `panic` called as if it were a function.
    TodoOrPanicUsedAsFunction {
        /// Which keyword.
        kind: TodoOrPanic,
        /// Span of the keyword.
        location: SrcSpan,
        /// Span of the argument list.
        arguments_location: Option<SrcSpan>,
        /// How many arguments were supplied.
        arguments: u64,
    },
    /// Code after a `panic` can never run.
    UnreachableCodeAfterPanic {
        /// Span of the dead code.
        location: SrcSpan,
        /// Where it sat relative to the `panic`.
        panic_position: PanicPosition,
    },
    /// `f(_)` where `f` would do.
    RedundantPipeFunctionCapture {
        /// Span of the capture.
        location: SrcSpan,
    },
    /// A feature was used that the declared version range does not allow.
    FeatureRequiresHigherGleamVersion {
        /// Span of the use.
        location: SrcSpan,
        /// The version the feature needs.
        minimum_required_version: Version,
        /// The version the package claims to support.
        wrongfully_allowed_version: Version,
        /// The feature in question.
        feature_kind: FeatureKind,
    },
    /// An integer literal exceeds JavaScript's safe integer range.
    JavaScriptIntUnsafe {
        /// Span of the literal.
        location: SrcSpan,
    },
    /// `assert` on a literal boolean.
    AssertLiteralBool {
        /// Span of the expression.
        location: SrcSpan,
    },
    /// A bit-array segment literal was truncated to fit its size.
    BitArraySegmentTruncatedValue {
        /// What was truncated, and into what.
        truncation: BitArraySegmentTruncation,
        /// Span of the segment.
        location: SrcSpan,
    },
    /// The same module was imported twice.
    ModuleImportedTwice {
        /// The module's name.
        name: String,
        /// Span of the first import.
        first: SrcSpan,
        /// Span of the second import.
        second: SrcSpan,
    },
    /// A top-level definition shadows an imported name.
    TopLevelDefinitionShadowsImport {
        /// Span of the definition.
        location: SrcSpan,
        /// The shadowed name.
        name: String,
    },
    /// A comparison whose outcome is already known.
    RedundantComparison {
        /// Span of the comparison.
        location: SrcSpan,
        /// How it always turns out.
        outcome: ComparisonOutcome,
    },
    /// A recursive function's argument is never used.
    UnusedRecursiveArgument {
        /// Span of the argument.
        location: SrcSpan,
    },
    /// A bit-array integer is unsafe on the JavaScript target.
    JavaScriptBitArrayUnsafeInt {
        /// Span of the segment.
        location: SrcSpan,
        /// The size involved.
        size: BigInt,
    },
    /// `a |> b(c)` where `b(c)` returns a function (deprecated pipe shape).
    PipeIntoCallWhichReturnsFunction {
        /// Span of the call.
        location: SrcSpan,
    },
    /// An empty string literal `""` inside a bit-array pattern segment.
    EmptyStringBitArraySegment {
        /// Span of the empty string segment.
        location: SrcSpan,
    },
}
