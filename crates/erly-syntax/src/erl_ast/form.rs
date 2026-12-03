//! Top-level forms (`Module`, `Form`) and the form-level helper types.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::erl_ast::anno::Anno;
use crate::erl_ast::expr::{Clause, RecordFieldInit};
use crate::erl_ast::type_expr::TypeExpr;

/// A parsed Erlang module: `-module/1` name plus the source-order
/// form list.
#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    /// The module name from the `-module/1` attribute.
    pub name: Atom,
    /// Every form in source order, including the `-module` attribute.
    pub forms: Vec<Form>,
}

/// A single top-level form: module attributes, exports, imports,
/// records, type and spec declarations, and function definitions.
#[derive(Debug, Clone, PartialEq)]
pub enum Form {
    /// `-module(Mod).`
    Module {
        /// The module name.
        name: Atom,
        /// Source position.
        anno: Anno,
    },
    /// `-export([f/0, ...]).`
    Export {
        /// Exported function references.
        entries: Vec<FunRef>,
        /// Source position.
        anno: Anno,
    },
    /// `-import(M, [...]).`
    Import {
        /// Module being imported from.
        module: Atom,
        /// Imported function references.
        entries: Vec<FunRef>,
        /// Source position.
        anno: Anno,
    },
    /// `-import_record(Module, [Name, ...]).`
    ImportRecord {
        /// Module being imported from.
        module: Atom,
        /// Imported native-record names.
        entries: Vec<Atom>,
        /// Source position.
        anno: Anno,
    },
    /// `-export_record([Name, ...]).`
    ExportRecord {
        /// Exported native-record names.
        entries: Vec<Atom>,
        /// Source position.
        anno: Anno,
    },
    /// `-file("path", Line).`
    File {
        /// Source file path.
        path: String,
        /// Line number associated with the file directive.
        line: i64,
        /// Source position.
        anno: Anno,
    },
    /// `-behaviour(M).` / `-behavior(M).`. Both spellings are
    /// accepted by OTP and stored as separate attribute names; we
    /// preserve the spelling actually used in `attribute_atom`.
    Behaviour {
        /// Behaviour module name.
        name: Atom,
        /// The attribute atom as written: `behaviour` or `behavior`.
        attribute_atom: Atom,
        /// Source position.
        anno: Anno,
    },
    /// `-compile(Options).` Options stay as raw `Term`s; this crate
    /// does not interpret them.
    Compile {
        /// Compile-option term as it appeared.
        options: Term,
        /// Source position.
        anno: Anno,
    },
    /// `-record(name, {field [= default] [:: type], ...}).`
    Record {
        /// Record name.
        name: Atom,
        /// Field declarations.
        fields: Vec<RecordFieldDecl>,
        /// Source position.
        anno: Anno,
    },
    /// `-type` or `-opaque` declaration.
    Type {
        /// Whether this is `-type` or `-opaque`.
        kind: TypeKind,
        /// Type alias name.
        name: Atom,
        /// Type variable parameters in declaration order.
        params: Vec<TypeVar>,
        /// Right-hand side of the alias.
        body: TypeExpr,
        /// Source position.
        anno: Anno,
    },
    /// `-spec`, `-callback`, or remote `-spec M:F/A` declaration.
    Spec {
        /// Whether this is local, remote, or a callback.
        target: SpecTarget,
        /// Function name being specified.
        name: Atom,
        /// Function arity being specified.
        arity: u32,
        /// One [`FunctionType`] per `;`-separated clause.
        clauses: Vec<FunctionType>,
        /// Source position.
        anno: Anno,
    },
    /// A top-level function definition.
    Function {
        /// Function name.
        name: Atom,
        /// Function arity (number of parameters in the head).
        arity: u32,
        /// Clauses in source order.
        clauses: Vec<Clause>,
        /// Source position.
        anno: Anno,
    },
    /// Abstract-form native record declaration. OTP 29 source syntax is
    /// `-record #name{field [= default], ...}.`; the historical
    /// `native_record` abstract tag remains a dedicated variant so
    /// callers can distinguish native records from tuple records.
    NativeRecord {
        /// Record name.
        name: Atom,
        /// Field declarations (name and optional default; no type).
        fields: Vec<RecordFieldDecl>,
        /// Source position.
        anno: Anno,
    },
    /// Any user-defined attribute `-attr(Term).` not specially
    /// recognised. Value is surfaced as a raw `Term` so callers
    /// can structurally match without us choosing a one-true-shape
    /// per attribute name.
    WildAttribute {
        /// Attribute name.
        name: Atom,
        /// Attribute value term.
        value: Term,
        /// Source position.
        anno: Anno,
    },
    /// `erl_parse`'s `{eof, Location}` sentinel. The OTP compiler stores
    /// its parser output verbatim in the `Dbgi` chunk and that output
    /// ends with this marker, so compiled form lists can contain it and
    /// `parse_form` surfaces it. It is a parser sentinel, not a form: a
    /// `Form` round-tripped through `parse_form` is total over the
    /// absform vocabulary except for `Eof`, which is not re-emitted by
    /// `print_form`.
    Eof {
        /// Source position.
        anno: Anno,
    },
}

/// `Name/Arity` reference used in `-export` / `-import`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FunRef {
    /// Function name.
    pub name: Atom,
    /// Function arity.
    pub arity: u32,
}

/// Whether a type alias declaration is `-type`, `-opaque`, or
/// `-nominal`.
///
/// `-nominal` is OTP 28+ syntax. The abstract format is
/// `{attribute, Anno, nominal, {Name, Body, [TypeVar, ...]}}`,
/// identical in shape to `-type` and `-opaque`, distinguished
/// only by the attribute atom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeKind {
    /// `-type Name(...) :: Body.`
    Type,
    /// `-opaque Name(...) :: Body.`
    Opaque,
    /// `-nominal Name(...) :: Body.` (OTP 28+).
    Nominal,
}

/// Whether a `-spec` is local, module-qualified, or a `-callback`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SpecTarget {
    /// `-spec Name(...) -> ...`: function in the same module.
    Local,
    /// `-spec Module:Name(...) -> ...`: explicit module qualifier.
    Remote {
        /// Module name from the spec's left-hand side.
        module: Atom,
    },
    /// `-callback Name(...) -> ...`: behaviour callback declaration.
    Callback,
}

/// A single record-field declaration, optionally with a default
/// value and / or a type annotation.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordFieldDecl {
    /// Field name.
    pub name: Atom,
    /// Default value expression (`= Default`).
    pub default: Option<RecordFieldInit>,
    /// Type annotation (`:: Type`).
    pub field_type: Option<TypeExpr>,
    /// Source position.
    pub anno: Anno,
}

/// One clause of a `-spec` / `-callback`. A multi-clause spec carries
/// one of these per `;`-separated clause.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionType {
    /// Parameter types.
    pub args: Vec<TypeExpr>,
    /// Return type.
    pub result: TypeExpr,
    /// `when` constraints (e.g. `is_subtype(Var, Type)`).
    pub constraints: Vec<crate::erl_ast::type_expr::TypeConstraint>,
    /// Source position.
    pub anno: Anno,
}

/// A type variable, used as a parameter on `-type` / `-opaque` and
/// on the LHS of constraints.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeVar {
    /// Variable name (an atom, by absform convention).
    pub name: Atom,
}
