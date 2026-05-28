//! Type expressions used by `-type`, `-opaque`, `-spec`, and
//! `-callback` forms.

use erly_etf::BigInt;
use erly_symbols::Atom;

use crate::anno::Anno;
use crate::expr::MapTypeEntry;

/// Record identity in type positions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeRecordName {
    /// Local record type identity: `#Name{...}`.
    Local {
        /// Record name.
        name: Atom,
    },
    /// Native-record type identity with an explicit module: `#Module:Name{...}`.
    Remote {
        /// Defining module.
        module: Atom,
        /// Record name.
        name: Atom,
    },
}

impl TypeRecordName {
    /// Construct a local record type identity.
    pub fn local(name: Atom) -> Self {
        Self::Local { name }
    }

    /// Construct a remote native-record type identity.
    pub fn remote(module: Atom, name: Atom) -> Self {
        Self::Remote { module, name }
    }
}

/// A type expression. Mirrors the absform `Type` grammar.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeExpr {
    /// Type variable (`Name :: ...` LHS).
    Var {
        /// Variable name.
        name: Atom,
        /// Source position.
        anno: Anno,
    },
    /// Atom literal type (`'foo'`).
    Atom {
        /// Atom value.
        value: Atom,
        /// Source position.
        anno: Anno,
    },
    /// Integer literal type that fits `i64`.
    Integer {
        /// Integer value.
        value: i64,
        /// Source position.
        anno: Anno,
    },
    /// Character literal type (`$a`, `$\n`, etc.) in a type position.
    /// Mirrors `Expr::Char` at the expression level. The wire shape is
    /// `{char, ANNO, C}` where `C` is a non-negative integer codepoint.
    Char {
        /// Codepoint value.
        value: u32,
        /// Source position.
        anno: Anno,
    },
    /// Integer literal type that exceeds `i64::MAX`.
    BigInteger {
        /// Big-integer value.
        value: BigInt,
        /// Source position.
        anno: Anno,
    },
    /// Integer range (`Lo..Hi`).
    Range {
        /// Low bound (inclusive).
        low: Box<TypeExpr>,
        /// High bound (inclusive).
        high: Box<TypeExpr>,
        /// Source position.
        anno: Anno,
    },
    /// Binary type spec (`<<_:M, _:_*N>>`).
    Binary {
        /// Base size `M`.
        base_size: Box<TypeExpr>,
        /// Unit size `N`.
        unit: Box<TypeExpr>,
        /// Source position.
        anno: Anno,
    },
    /// Type union (`A | B | ...`).
    Union {
        /// Variants.
        variants: Vec<TypeExpr>,
        /// Source position.
        anno: Anno,
    },
    /// Annotated type (`Name :: Type`).
    Annotated {
        /// Variable name.
        name: Atom,
        /// Annotated body.
        body: Box<TypeExpr>,
        /// Source position.
        anno: Anno,
    },
    /// Tuple type (`{T1, T2, ...}`).
    Tuple {
        /// Element types.
        elements: Vec<TypeExpr>,
        /// Source position.
        anno: Anno,
    },
    /// Map type (`#{...}`).
    Map {
        /// Map type entries.
        entries: Vec<MapTypeEntry>,
        /// Source position.
        anno: Anno,
    },
    /// Record type (`#R{f :: T, ...}`).
    Record {
        /// Record identity.
        name: TypeRecordName,
        /// Per-field type overrides.
        field_overrides: Vec<MapTypeEntry>,
        /// Source position.
        anno: Anno,
    },
    /// List type (`[T]`, `[T, ...]`, `maybe_improper_list(T, U)`).
    List {
        /// Element type.
        element: Box<TypeExpr>,
        /// What kind of list shape this is.
        list_kind: ListKind,
        /// Source position.
        anno: Anno,
    },
    /// Type call (local or remote): `Name(...)` / `Module:Name(...)`.
    /// Built-in types (`any`, `none`, `pid`, ...) appear with
    /// `module = None` and the canonical built-in atom name.
    Call {
        /// Module name (optional for local calls).
        module: Option<Atom>,
        /// Type alias name.
        name: Atom,
        /// Type arguments.
        args: Vec<TypeExpr>,
        /// Source position.
        anno: Anno,
    },
    /// Function type (`fun((...) -> R)`).
    Fun {
        /// The function-type shape.
        spec: FunctionTypeShape,
        /// Source position.
        anno: Anno,
    },
}

/// The shape of a list type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListKind {
    /// `[T]` -- proper list, possibly empty.
    Proper,
    /// `[T, ...]` -- proper list, non-empty.
    Nonempty,
}

/// The body of a function type. Either fully specified (`fun((Args)
/// -> Result)`) or wildcarded (`fun()` / `fun((...) -> Result)`).
#[derive(Debug, Clone, PartialEq)]
pub enum FunctionTypeShape {
    /// `fun()` -- arity and result both wildcarded.
    Any,
    /// `fun((...) -> Result)` -- arity wildcarded, result specified.
    AnyArity {
        /// Result type.
        result: Box<TypeExpr>,
    },
    /// `fun((Arg1, Arg2, ...) -> Result)` -- both specified.
    Fixed {
        /// Parameter types.
        args: Vec<TypeExpr>,
        /// Result type.
        result: Box<TypeExpr>,
    },
}

/// A `-spec` constraint (`when` clause). v0.1 surfaces both the
/// classic `is_subtype(Var, Type)` shape and the OTP-26+ shorthand
/// `Var :: Type` as the same variant; the wire shape is structurally
/// equivalent.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeConstraint {
    /// Constraint name on the wire (`is_subtype` for both shapes per
    /// absform.md).
    pub name: Atom,
    /// Constraint arguments. For `is_subtype` this is a `[Var, Type]`
    /// pair.
    pub args: Vec<TypeExpr>,
    /// Source position.
    pub anno: Anno,
}
