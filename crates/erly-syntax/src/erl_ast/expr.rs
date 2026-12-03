//! Expressions, patterns, clauses, and bitstring elements.
//!
//! A single [`Expr`] enum spans both expression and pattern positions
//! (mirroring OTP's `expr_max` / `pattern` overlap in `erl_parse.yrl`).
//! Callers that want a strict pattern grammar layer their own
//! predicate on top.

use erly_etf::{BigInt, EtfFloat};
use erly_symbols::Atom;

use crate::erl_ast::anno::Anno;
use crate::erl_ast::type_expr::TypeExpr;

/// Record identity in expression and type positions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RecordName {
    /// Local record identity: `#Name{...}`.
    Local {
        /// Record name.
        name: Atom,
    },
    /// Native-record identity with an explicit module: `#Module:Name{...}`.
    Remote {
        /// Defining module.
        module: Atom,
        /// Record name.
        name: Atom,
    },
    /// Native-record wildcard identity: `#_{...}` or `Expr#_.Field`.
    Wildcard,
}

impl RecordName {
    /// Construct a local record identity.
    pub fn local(name: Atom) -> Self {
        Self::Local { name }
    }

    /// Construct a remote native-record identity.
    pub fn remote(module: Atom, name: Atom) -> Self {
        Self::Remote { module, name }
    }
}

/// The universal clause shape used by functions, lambdas,
/// `case` / `if` / `receive` / `try`, and `maybe ... else` branches.
#[derive(Debug, Clone, PartialEq)]
pub struct Clause {
    /// Patterns at the clause head. (`if` clauses carry an empty
    /// `patterns` and use guards to discriminate.)
    pub patterns: Vec<Expr>,
    /// Guard sequences. The outer `Vec` is the list of `;`-separated
    /// alternatives; the inner `Vec` is the `,`-separated tests of
    /// one alternative. Empty outer means "no guard".
    pub guards: Vec<Vec<Expr>>,
    /// Body expressions.
    pub body: Vec<Expr>,
    /// Source position.
    pub anno: Anno,
}

/// An expression or pattern. Every variant carries an [`Anno`].
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    // -- Literals ---------------------------------------------------
    /// Atom literal.
    Atom {
        /// Atom value.
        value: Atom,
        /// Source position.
        anno: Anno,
    },
    /// Integer literal that fits `i64`.
    Integer {
        /// Integer value.
        value: i64,
        /// Source position.
        anno: Anno,
    },
    /// Integer literal carried in the wire-shape `BigInt` from
    /// `erly-etf`. The variant is selected by the ETF term carrier
    /// (the value decoded as a big-integer wire form), not by
    /// magnitude, so it can hold values that also fit `i64`; callers
    /// needing arithmetic convert at the boundary.
    BigInteger {
        /// Big-integer value.
        value: BigInt,
        /// Source position.
        anno: Anno,
    },
    /// Float literal. Carries `EtfFloat`, whose `PartialEq`/`Eq`
    /// compare bit-equal per the ETF wire-shape contract. `EtfFloat`
    /// construction enforces finite values, so NaN and infinities
    /// cannot appear here.
    Float {
        /// Float value.
        value: EtfFloat,
        /// Source position.
        anno: Anno,
    },
    /// Character literal. Stored as a 32-bit codepoint. This carrier is
    /// the typed term boundary, not OTP's source scanner: `erl_scan`
    /// only produces valid Unicode scalar values (the `?UNICODE` guard
    /// in `erl_scan.erl`), but a hand-built absform term can carry any
    /// `u32`, and this field preserves it verbatim.
    Char {
        /// Codepoint value.
        value: u32,
        /// Source position.
        anno: Anno,
    },
    /// String literal. Stored as a sequence of codepoints; a source
    /// `"abc"` is a syntactic shorthand for an integer list at the
    /// AST.
    String {
        /// Codepoints in order.
        value: Vec<u32>,
        /// Source position.
        anno: Anno,
    },

    // -- Variables and structural ----------------------------------
    /// Variable reference. `_` is `Var { name: <atom "_"> }`.
    Var {
        /// Variable name.
        name: Atom,
        /// Source position.
        anno: Anno,
    },
    /// Match operator (`Pattern = Expression`).
    Match {
        /// Left-hand pattern.
        pattern: Box<Expr>,
        /// Right-hand expression.
        expr: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Empty list (`[]`).
    Nil {
        /// Source position.
        anno: Anno,
    },

    // -- Construction ----------------------------------------------
    /// Tuple construction.
    Tuple {
        /// Tuple elements.
        elements: Vec<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Cons (`[Head | Tail]`).
    Cons {
        /// List head.
        head: Box<Expr>,
        /// List tail.
        tail: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Map construction (`#{K => V, ...}`).
    Map {
        /// Map entries in source order.
        entries: Vec<MapEntry>,
        /// Source position.
        anno: Anno,
    },
    /// Map update (`Base#{K => V, ...}`).
    MapUpdate {
        /// Map being updated.
        base: Box<Expr>,
        /// Update entries.
        entries: Vec<MapEntry>,
        /// Source position.
        anno: Anno,
    },
    /// Bitstring (`<<E_1, E_2, ...>>`).
    Bin {
        /// Bin elements in source order.
        elements: Vec<BinElement>,
        /// Source position.
        anno: Anno,
    },

    // -- Records (preserved, not desugared) ------------------------
    /// Record construction or pattern (`#R{f=V}`) and record update
    /// (`Base#R{f=V}`) when `base` is `Some`.
    Record {
        /// Optional record-update base expression.
        base: Option<Box<Expr>>,
        /// Record identity.
        name: RecordName,
        /// Field initialisers / pattern bindings.
        fields: Vec<RecordFieldInit>,
        /// Source position.
        anno: Anno,
    },
    /// Record field access (`Expr#R.field`).
    RecordFieldAccess {
        /// Expression being accessed.
        base: Box<Expr>,
        /// Record identity.
        name: RecordName,
        /// Field name.
        field: Atom,
        /// Source position.
        anno: Anno,
    },
    /// Record-index expression (`#R.field`).
    RecordIndex {
        /// Record name.
        name: Atom,
        /// Field name.
        field: Atom,
        /// Source position.
        anno: Anno,
    },

    // -- Operators -------------------------------------------------
    /// Binary operator application.
    BinOp {
        /// Operator kind.
        op: BinOpKind,
        /// Left-hand operand.
        left: Box<Expr>,
        /// Right-hand operand.
        right: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Unary operator application.
    UnaryOp {
        /// Operator kind.
        op: UnaryOpKind,
        /// Operand.
        operand: Box<Expr>,
        /// Source position.
        anno: Anno,
    },

    // -- Calls -----------------------------------------------------
    /// Function call. Remote calls (`M:F(...)`) carry a
    /// [`Expr::Remote`] callee.
    Call {
        /// Callee expression.
        callee: Box<Expr>,
        /// Argument expressions.
        args: Vec<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Remote-callee position (`Module:Function`). Always wrapped in
    /// an enclosing [`Expr::Call`] in source-derived ASTs.
    Remote {
        /// Module expression.
        module: Box<Expr>,
        /// Function expression.
        function: Box<Expr>,
        /// Source position.
        anno: Anno,
    },

    // -- Funs ------------------------------------------------------
    /// `fun M:F/A` or `fun F/A` reference. `module = None` for the
    /// local-fun shape (`fun F/A`).
    ///
    /// Each position is an `Expr` rather than a bare scalar so the
    /// typed tree stays total over absform terms (a hand-built Dbgi
    /// term can carry any expression shape in these slots). The
    /// compiler's source grammar is narrower: `fun M:F/A` takes an
    /// atom or variable in the `M` and `F` slots and an integer or
    /// variable in `A`, and `fun F/A` takes a bare atom and integer
    /// (`erl_parse.yrl` `fun_expr` with `atom_or_var` /
    /// `integer_or_var`); the variable case (`fun Mod:handle_call/3`
    /// where `Mod` is a variable) appears in real OTP stdlib code.
    ///
    /// For the two-position form (`{'fun', ANNO, {function, Name, Arity}}`),
    /// OTP emits bare atoms and integers (not wrapped expression nodes),
    /// so `name` and `arity` are constructed directly as `Expr::Atom` and
    /// `Expr::Integer` by the parser.
    LocalFun {
        /// Module expression (optional; `None` for the `fun F/A` form).
        /// Typically `Expr::Atom` for `fun mod:f/n`; `Expr::Var` for
        /// `fun Mod:f/n`.
        module: Option<Box<Expr>>,
        /// Function name expression. Typically `Expr::Atom`.
        name: Box<Expr>,
        /// Arity expression. Typically `Expr::Integer`.
        arity: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Anonymous lambda (`fun(...) -> ... end`).
    LambdaFun {
        /// Clauses.
        clauses: Vec<Clause>,
        /// Source position.
        anno: Anno,
    },
    /// Named anonymous fun (`fun Name(...) -> ... end`).
    NamedFun {
        /// Self-reference name.
        name: Atom,
        /// Clauses.
        clauses: Vec<Clause>,
        /// Source position.
        anno: Anno,
    },

    // -- Control flow ---------------------------------------------
    /// `case Subject of Clauses end`.
    Case {
        /// Subject expression.
        subject: Box<Expr>,
        /// Clauses.
        clauses: Vec<Clause>,
        /// Source position.
        anno: Anno,
    },
    /// `if Clauses end`.
    If {
        /// Clauses (each with empty patterns).
        clauses: Vec<Clause>,
        /// Source position.
        anno: Anno,
    },
    /// `receive Clauses [after T -> Body] end`.
    Receive {
        /// Receive clauses.
        clauses: Vec<Clause>,
        /// Optional `after` branch.
        after_clause: Option<ReceiveAfter>,
        /// Source position.
        anno: Anno,
    },
    /// `try Body of OfClauses catch CatchClauses after AfterBody end`.
    Try {
        /// Body expressions.
        body: Vec<Expr>,
        /// `of` clauses (empty if absent).
        of_clauses: Vec<Clause>,
        /// `catch` clauses.
        catch_clauses: Vec<Clause>,
        /// `after` body (empty if absent).
        after_body: Vec<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// `catch Expr`.
    Catch {
        /// Caught expression.
        expr: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// `begin Body end`.
    Block {
        /// Body expressions.
        body: Vec<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// `maybe Body [else ElseClauses] end`. (OTP 25 opt-in feature,
    /// default-enabled in OTP 27.)
    ///
    /// The `anno` carries the `maybe` keyword's position. The `else`
    /// keyword carries its own independent annotation in absform; the
    /// reader validates it while decoding but does not retain it, so it
    /// is not projected here. The `else_clauses` clauses keep their own
    /// positions.
    Maybe {
        /// Body expressions.
        body: Vec<Expr>,
        /// Optional `else` clauses.
        else_clauses: Vec<Clause>,
        /// Source position.
        anno: Anno,
    },
    /// `Pattern ?= Expression` inside a `maybe` block.
    MaybeMatch {
        /// Pattern.
        pattern: Box<Expr>,
        /// Right-hand expression.
        expr: Box<Expr>,
        /// Source position.
        anno: Anno,
    },

    // -- Comprehensions -------------------------------------------
    /// List comprehension. Multi-valued form (OTP 29+) carries
    /// `elements.len() > 1`.
    Lc {
        /// Result expressions (single element for OTP 28 and earlier).
        elements: Vec<Expr>,
        /// Qualifiers.
        qualifiers: Vec<Qualifier>,
        /// Source position.
        anno: Anno,
    },
    /// Bitstring comprehension.
    Bc {
        /// Result expression.
        element: Box<Expr>,
        /// Qualifiers.
        qualifiers: Vec<Qualifier>,
        /// Source position.
        anno: Anno,
    },
    /// Map comprehension. Multi-valued form (OTP 29+) carries
    /// `entries.len() > 1`.
    Mc {
        /// Result map entries.
        entries: Vec<MapEntry>,
        /// Qualifiers.
        qualifiers: Vec<Qualifier>,
        /// Source position.
        anno: Anno,
    },
}

impl Expr {
    /// Return the source-position annotation of this expression.
    ///
    /// Every [`Expr`] variant carries an [`Anno`]; this accessor lets
    /// callers reach for it without pattern-matching exhaustively.
    /// Wrappers that don't have a position of their own (e.g. the
    /// filter qualifier in a comprehension) borrow this anno so the
    /// AST never carries a fabricated `Anno::new(0)` value.
    pub fn anno(&self) -> &Anno {
        match self {
            Expr::Atom { anno, .. }
            | Expr::Integer { anno, .. }
            | Expr::BigInteger { anno, .. }
            | Expr::Float { anno, .. }
            | Expr::Char { anno, .. }
            | Expr::String { anno, .. }
            | Expr::Var { anno, .. }
            | Expr::Match { anno, .. }
            | Expr::Nil { anno }
            | Expr::Tuple { anno, .. }
            | Expr::Cons { anno, .. }
            | Expr::Map { anno, .. }
            | Expr::MapUpdate { anno, .. }
            | Expr::Bin { anno, .. }
            | Expr::Record { anno, .. }
            | Expr::RecordFieldAccess { anno, .. }
            | Expr::RecordIndex { anno, .. }
            | Expr::BinOp { anno, .. }
            | Expr::UnaryOp { anno, .. }
            | Expr::Call { anno, .. }
            | Expr::Remote { anno, .. }
            | Expr::LocalFun { anno, .. }
            | Expr::LambdaFun { anno, .. }
            | Expr::NamedFun { anno, .. }
            | Expr::Case { anno, .. }
            | Expr::If { anno, .. }
            | Expr::Receive { anno, .. }
            | Expr::Try { anno, .. }
            | Expr::Catch { anno, .. }
            | Expr::Block { anno, .. }
            | Expr::Maybe { anno, .. }
            | Expr::MaybeMatch { anno, .. }
            | Expr::Lc { anno, .. }
            | Expr::Bc { anno, .. }
            | Expr::Mc { anno, .. } => anno,
        }
    }
}

/// A single map entry, used in [`Expr::Map`], [`Expr::MapUpdate`],
/// and [`Expr::Mc`].
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntry {
    /// `=>` (assoc) or `:=` (exact).
    pub kind: MapEntryKind,
    /// Key expression.
    pub key: Expr,
    /// Value expression.
    pub value: Expr,
    /// Source position.
    pub anno: Anno,
}

/// Whether a map entry uses `=>` or `:=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapEntryKind {
    /// `K => V` (association). Legal in map construction (`#{K => V}`)
    /// and map updates (`M#{K => V}`); `erl_lint` rejects it in map
    /// patterns (`illegal_map_assoc_in_pattern`).
    Assoc,
    /// `K := V` (exact). Legal in map patterns and map updates (where
    /// it requires the key to exist); `erl_lint` rejects it in map
    /// construction (`illegal_map_construction`).
    Exact,
}

/// `after T -> Body` branch on a `receive`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReceiveAfter {
    /// Timeout expression.
    pub timeout: Box<Expr>,
    /// Timeout body expressions.
    pub body: Vec<Expr>,
    /// Source position of the enclosing `receive`. The abstract format
    /// records no separate position for `after`, so the parser copies the
    /// `receive` annotation here.
    pub anno: Anno,
}

/// The target of a record field initialiser inside a `Record`
/// expression or pattern.
///
/// OTP's grammar keeps the two shapes distinct: a named field is an
/// `{atom, ANNO, Name}` term (`erl_parse.yrl` `record_field -> atom '='
/// expr`) while the "all other fields" wildcard is a variable,
/// `{var, ANNO, '_'}` (`record_field -> var '=' expr`). `erl_lint`
/// expands the wildcard over the record's remaining fields; a field
/// actually named `'_'` is a legal atom field and must not be
/// conflated with the wildcard.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordFieldInitName {
    /// A declared field name (`f = V`).
    Named(Atom),
    /// The multi-field wildcard (`_ = V`).
    Wildcard,
}

/// A field initialiser inside a `Record` expression or pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordFieldInit {
    /// Field target: a named field, or the "all other fields" wildcard.
    pub name: RecordFieldInitName,
    /// Initialiser expression.
    pub value: Expr,
    /// Source position.
    pub anno: Anno,
}

/// A bin element: `Value : Size / TypeSpecs`.
#[derive(Debug, Clone, PartialEq)]
pub struct BinElement {
    /// The value expression / pattern.
    pub value: Box<Expr>,
    /// Optional size expression.
    pub size: Option<Box<Expr>>,
    /// Type specifier list.
    pub type_specs: Vec<BinTypeSpec>,
    /// Source position.
    pub anno: Anno,
}

/// A bitstring type specifier element. The list-of-specs form on the
/// wire allows mixing primitive-name specs (`integer`, `binary`,
/// ...) with `{Unit, N}`, endianness, and sign atoms.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BinTypeSpec {
    /// Primitive type-spec atom (`integer`, `binary`, `bitstring`,
    /// `utf8`, ...).
    Type {
        /// Spec atom.
        name: Atom,
    },
    /// Endianness atom (`big`, `little`, `native`).
    Endianness {
        /// Endianness atom.
        name: Atom,
    },
    /// Sign atom (`signed`, `unsigned`).
    Sign {
        /// Sign atom.
        name: Atom,
    },
    /// `{unit, N}` shape carrying the unit size in bits.
    Unit {
        /// Unit size in bits.
        size: u32,
    },
}

/// A comprehension qualifier.
#[derive(Debug, Clone, PartialEq)]
pub enum Qualifier {
    /// `Pattern <- Expr` or `Pattern <:- Expr` (the strict variant
    /// landed in OTP 28).
    Generate {
        /// Whether this is the strict (`<:-`) variant.
        strict: bool,
        /// Left-hand pattern.
        pattern: Box<Expr>,
        /// Right-hand expression.
        expr: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// `Pattern <= Expr` or `Pattern <:= Expr` (bitstring generator;
    /// strict variant landed in OTP 28).
    BinGenerate {
        /// Whether this is the strict (`<:=`) variant.
        strict: bool,
        /// Left-hand pattern.
        pattern: Box<Expr>,
        /// Right-hand expression.
        expr: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Map generator (`K := V <- Expr`; non-strict variant landed in
    /// OTP 26, strict in OTP 28).
    MapGenerate {
        /// Whether this is the strict variant.
        strict: bool,
        /// Key pattern.
        key_pattern: Box<Expr>,
        /// Value pattern.
        value_pattern: Box<Expr>,
        /// Right-hand expression.
        expr: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
    /// Zip generator (`Q1 && Q2 && ...`; OTP 28+).
    Zip {
        /// Zipped sub-qualifiers.
        qualifiers: Vec<Qualifier>,
        /// Source position.
        anno: Anno,
    },
    /// Filter expression: any boolean expression that is not a
    /// generator.
    Filter {
        /// Filter expression.
        expr: Box<Expr>,
        /// Source position.
        anno: Anno,
    },
}

/// A binary operator. The grammar admits arithmetic, comparison,
/// list, boolean, send, and bit operators in this position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinOpKind {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `div`
    IntDiv,
    /// `rem`
    Rem,
    /// `band`
    Band,
    /// `bor`
    Bor,
    /// `bxor`
    Bxor,
    /// `bsl`
    Bsl,
    /// `bsr`
    Bsr,
    /// `and`
    And,
    /// `or`
    Or,
    /// `xor`
    Xor,
    /// `andalso`
    AndAlso,
    /// `orelse`
    OrElse,
    /// `++`
    ListAppend,
    /// `--`
    ListSubtract,
    /// `==`
    Eq,
    /// `/=`
    Ne,
    /// `=<`
    Le,
    /// `<`
    Lt,
    /// `>=`
    Ge,
    /// `>`
    Gt,
    /// `=:=`
    ExactEq,
    /// `=/=`
    ExactNe,
    /// `!` (send to pid).
    Send,
}

/// A unary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOpKind {
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `not`
    Not,
    /// `bnot`
    Bnot,
}

/// A type-level map entry, mirroring [`MapEntry`] but for type
/// expressions. Re-exported for the type-form API.
#[derive(Debug, Clone, PartialEq)]
pub struct MapTypeEntry {
    /// `=>` (assoc) or `:=` (exact).
    pub kind: MapEntryKind,
    /// Key type.
    pub key: TypeExpr,
    /// Value type.
    pub value: TypeExpr,
    /// Source position.
    pub anno: Anno,
}
