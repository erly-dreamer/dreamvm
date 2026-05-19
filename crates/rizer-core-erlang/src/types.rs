//! Core Erlang typed tree nodes.
//!
//! Every type here is derived directly from the record definitions in
//! `~/github/erlang/otp/lib/compiler/src/core_parse.hrl`. Field names and
//! field order match the HRL exactly; the cerl.erl semantic dictionary was
//! consulted for any fields whose meaning was not self-evident from the name.
//!
//! # Annotation
//!
//! Every cerl node carries an `Anno` (annotation list). In OTP these are
//! arbitrary Erlang terms used for line numbers, type info, and compiler
//! metadata. v0.1 carries them as `Vec<rizer_etf::Term>`; typed projections
//! (e.g. location extraction) are deferred -- see Open question 1 in the
//! scope doc.
//!
//! # VarName polymorphism
//!
//! `c_var.name` is typed as `var_name()` in cerl.erl: either an atom
//! (regular variable), a `{Atom, Integer}` tuple (function reference /
//! fname), or an integer (compiler-generated name). We model all three
//! via `VarName`. OTP's type is `integer()`, not `non_negative_integer()`;
//! compilers use non-negative values in practice but the spec is open.

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Annotation
// ---------------------------------------------------------------------------

/// Annotation list attached to every cerl node.
///
/// v0.1 carries annotations as opaque `Term` values. Consumers that want
/// typed projections (line numbers, type info) build their own helpers over
/// this list.
pub type Anno = Vec<Term>;

// ---------------------------------------------------------------------------
// Module
// ---------------------------------------------------------------------------

/// A Core Erlang module.
///
/// Models the `c_module` record from `core_parse.hrl`. The `name` field is
/// exposed as a plain `Atom` rather than a wrapped `c_literal` because
/// `c_module` requires the name to be a literal atom -- surfacing the atom
/// directly avoids an unnecessary projection step at every call site.
///
/// Field order matches the record:
/// `#c_module{anno, name, exports, attrs, defs}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    /// Annotation list (line numbers, compiler metadata).
    pub anno: Anno,
    /// Module name atom.
    pub name: Atom,
    /// Exported function names. Each entry is a `{Name, Arity}` pair.
    pub exports: Vec<FunctionName>,
    /// Module attributes: `[(Key, Value)]`. Key is an atom; Value is a
    /// literal cerl node carrying any Erlang term.
    pub attrs: Vec<(Atom, Cerl)>,
    /// Function definitions: `[(FunctionName, c_fun)]`.
    pub defs: Vec<(FunctionName, Cerl)>,
}

// ---------------------------------------------------------------------------
// FunctionName
// ---------------------------------------------------------------------------

/// A `{Name, Arity}` function identifier.
///
/// Used in exports, defs, and c_var fname references. In cerl these are
/// represented as `c_var{name={Name, Arity}}` (the c_fname shape).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FunctionName {
    /// Function name atom.
    pub name: Atom,
    /// Arity (number of parameters). Erlang allows arity 0..255 in practice;
    /// u32 gives headroom without truncation risk.
    pub arity: u32,
}

// ---------------------------------------------------------------------------
// VarName
// ---------------------------------------------------------------------------

/// The polymorphic `var_name()` type from cerl.erl.
///
/// ```text
/// -type var_name() :: integer() | atom() | {atom(), integer()}.
/// ```
///
/// `cerl.erl` line 187. Erlang's `integer()` is unbounded; the `BigInt`
/// variant covers compiler-generated ids that exceed the `i64` range.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum VarName {
    /// Plain variable name. Cerl uses atoms for user-visible variable names
    /// (e.g. `'X'`, `'_'`).
    Atom(Atom),
    /// `{Name, Arity}` function reference (the c_fname shape). Used for
    /// module-level function references in exports and defs, and in letrec
    /// bindings.
    FunctionName(FunctionName),
    /// Compiler-generated numeric variable id that fits in i64.
    Integer(i64),
    /// Compiler-generated numeric variable id outside the i64 range.
    /// Carries the raw ETF `BigInt` so the value is preserved without
    /// lossy coercion.
    BigInt(rizer_etf::BigInt),
}

// ---------------------------------------------------------------------------
// Cerl: the single-category syntax tree
// ---------------------------------------------------------------------------

/// A Core Erlang syntax tree node.
///
/// cerl treats expressions, patterns, and guards as one syntactic category;
/// context is determined by position (a node under `c_clause.pats[i]` is a
/// pattern, under `c_clause.body` is an expression). We mirror cerl: one
/// enum, context by position.
///
/// 25 variants -- one per cerl record plus the `c_module` shape we expose
/// via [`Module`] at the top level. The variant list matches cerl.erl's
/// `-type cerl()` union exactly.
///
/// Records (`c_record`, `c_record_pair`) are the Erlang compiler's native
/// record IR and can appear in Core Erlang output for record expressions
/// and patterns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cerl {
    /// `c_alias` -- variable alias pattern: `Var = Pat`.
    Alias(CAlias),
    /// `c_apply` -- function application: `apply Op(Args)`.
    Apply(CApply),
    /// `c_binary` -- binary constructor or pattern: `#{Segs}#`.
    Binary(CBinary),
    /// `c_bitstr` -- a single binary segment: `#<Val>(Size,Unit,Type,Flags)`.
    Bitstr(CBitstr),
    /// `c_call` -- inter-module call: `call Mod:Name(Args)`.
    Call(CCall),
    /// `c_case` -- case expression: `case Arg of Clauses end`.
    Case(CCase),
    /// `c_catch` -- catch expression: `catch Body`.
    Catch(CCatch),
    /// `c_clause` -- a case/receive clause: `Pats when Guard -> Body`.
    Clause(CClause),
    /// `c_cons` -- list constructor: `[Hd | Tl]`.
    Cons(CCons),
    /// `c_fun` -- anonymous function: `fun (Vars) -> Body`.
    Fun(CFun),
    /// `c_let` -- local binding: `let Vars = Arg in Body`.
    Let(CLet),
    /// `c_letrec` -- recursive local bindings: `letrec Defs in Body`.
    Letrec(CLetrec),
    /// `c_literal` -- a compile-time constant.
    Literal(CLiteral),
    /// `c_map` -- map constructor or update.
    Map(CMap),
    /// `c_map_pair` -- a single map pair (`=>` or `:=`).
    MapPair(CMapPair),
    /// `c_opaque` -- an opaque compiler annotation payload.
    Opaque(COpaque),
    /// `c_primop` -- primitive operation: `primop Name(Args)`.
    Primop(CPrimop),
    /// `c_receive` -- receive expression with optional after clause.
    Receive(CReceive),
    /// `c_record` -- native Erlang record expression or pattern.
    Record(CRecord),
    /// `c_record_pair` -- a key=value pair inside a c_record.
    RecordPair(CRecordPair),
    /// `c_seq` -- sequencing: `do Arg Body`.
    Seq(CSeq),
    /// `c_try` -- try/catch: `try Arg of Vars -> Body catch Evars -> Handler`.
    Try(CTry),
    /// `c_tuple` -- tuple constructor: `{Es}`.
    Tuple(CTuple),
    /// `c_values` -- multiple-value sequence: `<Es>`.
    Values(CValues),
    /// `c_var` -- variable reference.
    Var(CVar),
}

impl Cerl {
    /// Return the annotation list of this node.
    pub fn anno(&self) -> &Anno {
        match self {
            Cerl::Alias(n) => &n.anno,
            Cerl::Apply(n) => &n.anno,
            Cerl::Binary(n) => &n.anno,
            Cerl::Bitstr(n) => &n.anno,
            Cerl::Call(n) => &n.anno,
            Cerl::Case(n) => &n.anno,
            Cerl::Catch(n) => &n.anno,
            Cerl::Clause(n) => &n.anno,
            Cerl::Cons(n) => &n.anno,
            Cerl::Fun(n) => &n.anno,
            Cerl::Let(n) => &n.anno,
            Cerl::Letrec(n) => &n.anno,
            Cerl::Literal(n) => &n.anno,
            Cerl::Map(n) => &n.anno,
            Cerl::MapPair(n) => &n.anno,
            Cerl::Opaque(n) => &n.anno,
            Cerl::Primop(n) => &n.anno,
            Cerl::Receive(n) => &n.anno,
            Cerl::Record(n) => &n.anno,
            Cerl::RecordPair(n) => &n.anno,
            Cerl::Seq(n) => &n.anno,
            Cerl::Try(n) => &n.anno,
            Cerl::Tuple(n) => &n.anno,
            Cerl::Values(n) => &n.anno,
            Cerl::Var(n) => &n.anno,
        }
    }
}

// ---------------------------------------------------------------------------
// Per-node structs (alphabetical; matching core_parse.hrl record order)
// ---------------------------------------------------------------------------

/// `#c_alias{anno, var, pat}` -- variable alias pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CAlias {
    /// Annotation list.
    pub anno: Anno,
    /// The variable being bound.
    pub var: Box<Cerl>,
    /// The pattern the variable is aliased to.
    pub pat: Box<Cerl>,
}

/// `#c_apply{anno, op, args}` -- function application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CApply {
    /// Annotation list.
    pub anno: Anno,
    /// The function to apply. Usually a `c_var` with a fname name.
    pub op: Box<Cerl>,
    /// Argument list.
    pub args: Vec<Cerl>,
}

/// `#c_binary{anno, segments}` -- binary constructor or pattern.
///
/// In expression position this builds a binary; in pattern position it
/// matches one. Segments are `CBitstr` values stored as `Cerl::Bitstr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CBinary {
    /// Annotation list.
    pub anno: Anno,
    /// The binary segments. Stored as `Vec<CBitstr>` (not `Vec<Cerl>`)
    /// because `c_binary.segments` is typed `[cerl:c_bitstr()]` in the HRL.
    pub segments: Vec<CBitstr>,
}

/// `#c_bitstr{anno, val, size, unit, type, flags}` -- a single binary segment.
///
/// Field `type` is renamed `type_` to avoid the Rust keyword.
/// `core_parse.hrl` line 42-46.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CBitstr {
    /// Annotation list.
    pub anno: Anno,
    /// The value being packed into (or matched from) this segment.
    pub val: Box<Cerl>,
    /// Bit-size expression. Usually a `c_literal` carrying an integer or
    /// the atom `all`.
    pub size: Box<Cerl>,
    /// Unit multiplier (bits per unit). Usually a `c_literal` integer.
    pub unit: Box<Cerl>,
    /// Type atom (`integer`, `float`, `binary`, `utf8`, etc.).
    pub type_: Box<Cerl>,
    /// Flags list (`[unsigned, big]`, etc.).
    pub flags: Box<Cerl>,
}

/// `#c_call{anno, module, name, args}` -- inter-module call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CCall {
    /// Annotation list.
    pub anno: Anno,
    /// Module expression (usually a `c_literal` atom).
    pub module: Box<Cerl>,
    /// Function name expression (usually a `c_literal` atom).
    pub name: Box<Cerl>,
    /// Argument list.
    pub args: Vec<Cerl>,
}

/// `#c_case{anno, arg, clauses}` -- case expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CCase {
    /// Annotation list.
    pub anno: Anno,
    /// The discriminant expression.
    pub arg: Box<Cerl>,
    /// The clauses. Each element is a `Cerl::Clause`.
    pub clauses: Vec<Cerl>,
}

/// `#c_catch{anno, body}` -- catch expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CCatch {
    /// Annotation list.
    pub anno: Anno,
    /// The body expression wrapped by catch.
    pub body: Box<Cerl>,
}

/// `#c_clause{anno, pats, guard, body}` -- a case or receive clause.
///
/// `core_parse.hrl` line 57-59.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CClause {
    /// Annotation list.
    pub anno: Anno,
    /// Pattern list. The number of patterns must match the arity of the
    /// enclosing case discriminant.
    pub pats: Vec<Cerl>,
    /// Guard expression. Trivially `c_literal{val=true}` for clauses without
    /// a guard.
    pub guard: Box<Cerl>,
    /// Body expression.
    pub body: Box<Cerl>,
}

/// `#c_cons{anno, hd, tl}` -- list constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CCons {
    /// Annotation list.
    pub anno: Anno,
    /// The head of the list.
    pub hd: Box<Cerl>,
    /// The tail of the list.
    pub tl: Box<Cerl>,
}

/// `#c_fun{anno, vars, body}` -- anonymous function (lambda).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CFun {
    /// Annotation list.
    pub anno: Anno,
    /// Parameter list. Each element is a `Cerl::Var`.
    pub vars: Vec<Cerl>,
    /// The function body expression.
    pub body: Box<Cerl>,
}

/// `#c_let{anno, vars, arg, body}` -- local binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CLet {
    /// Annotation list.
    pub anno: Anno,
    /// Variables being bound. Each element is a `Cerl::Var`.
    pub vars: Vec<Cerl>,
    /// The value expression.
    pub arg: Box<Cerl>,
    /// The body expression (the "in" part).
    pub body: Box<Cerl>,
}

/// `#c_letrec{anno, defs, body}` -- recursive local bindings.
///
/// `core_parse.hrl` line 71-73.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CLetrec {
    /// Annotation list.
    pub anno: Anno,
    /// Binding pairs: `(c_var-with-fname, c_fun)`. Key is a `Cerl::Var`
    /// carrying a `VarName::FunctionName`; value is a `Cerl::Fun`.
    pub defs: Vec<(Cerl, Cerl)>,
    /// The body expression evaluated in the scope of the bindings.
    pub body: Box<Cerl>,
}

/// `#c_literal{anno, val}` -- a compile-time constant.
///
/// The value is any Erlang term. We carry it as `rizer_etf::Term` because
/// that is the natural encoded form and covers all possible literal shapes
/// without requiring a separate constant-value enum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CLiteral {
    /// Annotation list.
    pub anno: Anno,
    /// The Erlang value.
    pub val: Term,
}

/// `#c_map{anno, arg, es, is_pat}` -- map constructor or update.
///
/// `core_parse.hrl` line 77-80.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CMap {
    /// Annotation list.
    pub anno: Anno,
    /// Base map. For construction this is a `c_literal` carrying the empty
    /// map `#{}`. For update this is the variable holding the map to update.
    pub arg: Box<Cerl>,
    /// The map pairs. Each element is a `Cerl::MapPair`.
    pub es: Vec<Cerl>,
    /// True when this node appears in pattern position. Controls whether
    /// pairs use `:=` (exact match) or `=>` (assoc).
    pub is_pat: bool,
}

/// `#c_map_pair{anno, op, key, val}` -- a single map pair.
///
/// `core_parse.hrl` line 82-85. The `op` field is one of the atoms
/// `assoc` (for `=>`) or `exact` (for `:=`), wrapped in a `c_literal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CMapPair {
    /// Annotation list.
    pub anno: Anno,
    /// Operation: `c_literal{val=assoc}` or `c_literal{val=exact}`.
    pub op: Box<Cerl>,
    /// Map key expression.
    pub key: Box<Cerl>,
    /// Map value expression.
    pub val: Box<Cerl>,
}

/// `#c_opaque{anno, val}` -- opaque compiler annotation payload.
///
/// The value is an arbitrary Erlang term. Dialyzer-format type annotations
/// can appear here. v0.1 carries the raw value; typed projection is out of
/// domain (see scope doc Out of scope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct COpaque {
    /// Annotation list.
    pub anno: Anno,
    /// The opaque annotation value (arbitrary Erlang term).
    pub val: Term,
}

/// `#c_primop{anno, name, args}` -- primitive operation.
///
/// Primops are compiler-internal operations (e.g. `match_fail`, `raise`,
/// `debug_line`). The `name` is a `c_literal` carrying an atom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CPrimop {
    /// Annotation list.
    pub anno: Anno,
    /// The primop name (a `c_literal` atom).
    pub name: Box<Cerl>,
    /// Argument list.
    pub args: Vec<Cerl>,
}

/// `#c_receive{anno, clauses, timeout, action}` -- receive expression.
///
/// `core_parse.hrl` line 106-108.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CReceive {
    /// Annotation list.
    pub anno: Anno,
    /// The receive clauses.
    pub clauses: Vec<Cerl>,
    /// After-timeout expression. A `c_literal{val=infinity}` for receive
    /// blocks without an `after` clause.
    pub timeout: Box<Cerl>,
    /// After-timeout action expression.
    pub action: Box<Cerl>,
}

/// `#c_record{anno, arg, id, es}` -- native Erlang record expression/pattern.
///
/// `core_parse.hrl` line 87-90. The `arg` field is `ok` (literal atom) for
/// patterns and `empty` for new-record expressions; for record update it is
/// the expression being updated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CRecord {
    /// Annotation list.
    pub anno: Anno,
    /// Base value: `c_literal{val=ok}` for pattern, `c_literal{val=empty}`
    /// for construction, or the variable for update.
    pub arg: Box<Cerl>,
    /// Record type id (a `c_literal` carrying the record-name atom or a
    /// `{Module, Name}` tuple for cross-module records).
    pub id: Box<Cerl>,
    /// Field pairs. Each element is a `Cerl::RecordPair`.
    pub es: Vec<Cerl>,
}

/// `#c_record_pair{anno, key, val}` -- a key=value pair inside a c_record.
///
/// `core_parse.hrl` line 92-94.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CRecordPair {
    /// Annotation list.
    pub anno: Anno,
    /// The field key (a `c_literal` carrying the field-name atom).
    pub key: Box<Cerl>,
    /// The field value expression.
    pub val: Box<Cerl>,
}

/// `#c_seq{anno, arg, body}` -- sequencing (`do`).
///
/// `core_parse.hrl` line 110-111.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CSeq {
    /// Annotation list.
    pub anno: Anno,
    /// The first expression (evaluated for side effects).
    pub arg: Box<Cerl>,
    /// The second expression (result).
    pub body: Box<Cerl>,
}

/// `#c_try{anno, arg, vars, body, evars, handler}` -- try/catch.
///
/// `core_parse.hrl` line 113-117. Six fields:
/// - `arg`: the expression to try.
/// - `vars`: variables bound on success (like let-vars).
/// - `body`: success continuation.
/// - `evars`: exception variables (class, reason, stacktrace).
/// - `handler`: exception handler body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CTry {
    /// Annotation list.
    pub anno: Anno,
    /// The expression to try.
    pub arg: Box<Cerl>,
    /// Variables bound on success.
    pub vars: Vec<Cerl>,
    /// Success continuation body.
    pub body: Box<Cerl>,
    /// Exception variables (class, reason, stacktrace).
    pub evars: Vec<Cerl>,
    /// Exception handler body.
    pub handler: Box<Cerl>,
}

/// `#c_tuple{anno, es}` -- tuple constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CTuple {
    /// Annotation list.
    pub anno: Anno,
    /// The tuple elements.
    pub es: Vec<Cerl>,
}

/// `#c_values{anno, es}` -- multiple-value sequence (`<Es>`).
///
/// Used for multi-valued results in let and try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CValues {
    /// Annotation list.
    pub anno: Anno,
    /// The values in the sequence.
    pub es: Vec<Cerl>,
}

/// `#c_var{anno, name}` -- variable reference.
///
/// `core_parse.hrl` line 123. The `name` field is `var_name()` which covers
/// atoms, integer ids, and fname tuples -- see [`VarName`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CVar {
    /// Annotation list.
    pub anno: Anno,
    /// The variable name (atom, integer id, or fname tuple).
    pub name: VarName,
}
