//! Match-spec compiler and interpreter for ETS.
//!
//! Implements the match-spec format used by `ets:select/2`, `ets:match/2`,
//! and `ets:match_object/2`. A match spec is a list of clauses:
//!
//! ```erlang
//! [{MatchHead, [Guard...], [ResultExpr]}]
//! ```
//!
//! This module compiles match specs into a Rust IR ([`MatchSpec`]) and
//! interprets them against candidate objects.
//!
//! # Supported match-spec language
//!
//! The interpreter covers the subset used by gen_server / supervisor /
//! Phoenix.PubSub / Phoenix.Tracker, plus the `ets:match`/`match_object`/
//! `match_delete` family and `ets:select/{1,2,3}` batched traversal.
//!
//! ## Match head patterns
//! - Atom `'_'` (wildcard): matches any term, no binding.
//! - Atoms `'$1'` .. `'$255'`: bind the matching element to variable N.
//! - Literal `Term` (integer, float, atom != `'_'` and not `'$N'`): exact match.
//! - Tuple pattern `{P1, P2, ...}`: matches a tuple element-wise.
//!
//! ## Guards (the common subset used by Phoenix.PubSub and gen_server)
//! - `{'==', Expr, Expr}` -- ARITHMETIC equality (number-coercing:
//!   `1 == 1.0` is true). Uses `Term::cmp_equiv_eq` (OTP match-spec
//!   `CMP_EQ`, `erl_db_util.h:47`).
//! - `{'/=', Expr, Expr}` -- arithmetic inequality (inverse of `==`).
//! - `{'=:=', Expr, Expr}` -- EXACT equality (no coercion: `1 =:= 1.0` is
//!   false). Delegates to `Term`'s `PartialEq` (`=:=` semantics).
//! - `{'=/=', Expr, Expr}` -- exact inequality.
//! - `{'<', Expr, Expr}`, `{'>', Expr, Expr}`, `{'=<', Expr, Expr}`, `{'>=', Expr, Expr}`
//!   -- BEAM total term order via `Term`'s `Ord` (number < atom < reference
//!   < fun < port < pid < tuple < map < nil < list < binary; arithmetic order
//!   within numbers). OTP: `erts/emulator/beam/utils.c` `compare_terms`.
//! - `{'is_integer', Expr}`, `{'is_integer', Expr, Lo, Hi}` (the RANGE form,
//!   `is_integer_3`: a non-integer `Lo`/`Hi` is guard-fail, a non-integer
//!   `Expr` is `false`, else inclusive `Lo =< Expr =< Hi`), `{'is_atom',
//!   Expr}`, `{'is_float', Expr}`, `{'is_list', Expr}`, `{'is_tuple', Expr}`,
//!   `{'is_binary', Expr}`, `{'is_bitstring', Expr}` (binary superset; agrees
//!   with `is_binary` while `Repr::Binary` is byte-granular),
//!   `{'is_pid', Expr}`, `{'is_number', Expr}`, `{'is_reference', Expr}`,
//!   `{'is_port', Expr}`, `{'is_function', Expr}`,
//!   `{'is_function', Expr, ArityExpr}`, `{'is_map', Expr}`,
//!   `{'is_map_key', Key, MapExpr}`,
//!   `{'is_boolean', Expr}`.
//! - `{'is_record', Expr, Tag, Size}` -- tuple-record test (exact arity +
//!   first-element tag), using `Term::is_tuple_record_with_arity` after
//!   OTP's argument-class checks.
//!   The ONLY is_record form in `guard_tab[]`; `{'is_record', Expr, Tag}` is
//!   a compile-time badarg even though `erlang:is_record/2` exists as a call.
//!   OTP: `erl_db_util.c` line 671; `erl_bif_op.c::is_record_3` line 325.
//! - `{'not', Expr}` -- strict boolean negation (`not_1` in `guard_tab[]`).
//! - `{'and', Expr...}`, `{'or', Expr...}` -- variadic (1+ operands), NO
//!   short-circuit: ALL operands are evaluated and any non-boolean FAILs the
//!   guard, even after the result is decided. OTP: `matchAnd`/`matchOr`
//!   (`erl_db_util.c:2679-2714`).
//! - `{'andalso', Expr...}` / `{'andthen', ...}` -- variadic short-circuit
//!   AND: `false` short-circuits, non-boolean non-last operands FAIL, the
//!   LAST operand's value flows through unchecked. OTP: `dmc_andalso` /
//!   `matchAndAlso`.
//! - `{'orelse', Expr...}` -- variadic short-circuit OR, mirror of
//!   `andalso`. OTP: `dmc_orelse` / `matchOrElse`.
//! - `{'xor', Expr, Expr}` -- exclusive OR; strict booleans, exactly 2
//!   operands. OTP: `guard_tab[]` `xor_2`.
//!
//! ## Guard elements are expressions (matchTrue)
//!
//! A guard-list element is ANY expression -- `true`, `'$1'`, and
//! `{'+',1,1}` all compile. The row passes only when the element evaluates
//! to exactly the atom `true`: OTP compiles each element with `dmc_expr`
//! and appends `matchTrue` (`compile_guard_expr`, `erl_db_util.c:5690`),
//! which FAILs on anything that is not `am_true` (lines 2675-2678). There
//! is no truthiness coercion: `[{'+',1,1}]` selects nothing.
//!
//! ## Guard/result expressions (values that may fail)
//!
//! Arithmetic and BIF calls inside guards return a value (not a bool).
//! A failing call (wrong types, div/0) silently filters the row -- the same
//! "guard-fail" semantics as a type-test that returns false. This mirrors OTP
//! match-spec semantics: a guard expression that raises badarg causes the
//! match-spec guard to fail, not the whole `select` call.
//!
//! OTP source: `guard_tab[]` lists all BIFs valid in match-spec guards
//! (`erl_db_util.c` line 572). `eval_expr` returns `Option<Term>` where
//! `None` means "guard-fail".
//!
//! ### Arithmetic (`am_Plus/Minus/Times/Div/div/rem` -- `guard_tab[]`)
//! - `{'+', Expr, Expr}` -- addition (`am_Plus` / `splus_2`).
//! - `{'-', Expr, Expr}` -- subtraction (`am_Minus` / `sminus_2`).
//! - `{'*', Expr, Expr}` -- multiplication (`am_Times` / `stimes_2`).
//! - `{'/', Expr, Expr}` -- float division (`am_Div` / `div_2`; `badarith` on
//!   non-numbers or integer-only args that would produce int result).
//! - `{'div', Expr, Expr}` -- integer division, truncates toward zero
//!   (`am_div` / `intdiv_2`). `badarith` on non-integers or div-by-zero.
//! - `{'rem', Expr, Expr}` -- integer remainder, sign follows dividend
//!   (`am_rem` / `rem_2`).
//! - `{'+', Expr}` -- unary plus (identity on numbers; `badarith` otherwise).
//! - `{'-', Expr}` -- unary minus (`sminus_1`).
//!
//! ### Bitwise (`guard_tab[]`)
//! - `{'band', Expr, Expr}`, `{'bor', Expr, Expr}`, `{'bxor', Expr, Expr}`
//!   -- bitwise AND / OR / XOR on integers; `badarith` on non-integers.
//! - `{'bnot', Expr}` -- bitwise complement; `badarith` on non-integer.
//! - `{'bsl', Expr, Expr}` -- arithmetic left shift; `system_limit` on
//!   absurdly-large shift counts.
//! - `{'bsr', Expr, Expr}` -- arithmetic right shift.
//!
//! ### BIF guard calls (`guard_tab[]`)
//! - `{'abs', Expr}` -- absolute value; `badarg` on non-number.
//! - `{'float', Expr}` -- integer-to-float coercion; `badarg` on non-number.
//! - `{'round', Expr}` -- round to nearest integer, ties away from zero.
//! - `{'trunc', Expr}` -- truncate toward zero.
//! - `{'ceil', Expr}` -- round toward +infinity.
//! - `{'floor', Expr}` -- round toward -infinity.
//! - `{'hd', Expr}` -- head of list; `badarg` on non-list or nil.
//! - `{'tl', Expr}` -- tail of list; `badarg` on non-list or nil.
//! - `{'length', Expr}` -- length of proper list; `badarg` on non-list.
//! - `{'size', Expr}` -- legacy: `tuple_size` for tuples, `byte_size` for
//!   binaries. OTP: `erl_bif_guard.c::size_1`.
//! - `{'tuple_size', Expr}` -- arity of tuple; `badarg` on non-tuple.
//! - `{'byte_size', Expr}` -- byte count of binary; `badarg` on non-binary.
//! - `{'bit_size', Expr}` -- bit count of binary; `badarg` on non-binary.
//! - `{'map_size', Expr}` -- key count of map; `badarg` on non-map.
//! - `{'element', N, Expr}` -- 1-based tuple element; `badarg` on
//!   out-of-bounds or non-tuple. N must be a positive integer literal.
//!   OTP: `element_2` / `dmc_fun` in `erl_db_util.c`.
//! - `{'map_get', Key, MapExpr}` -- value under `Key`; guard-fail on non-map
//!   (`badmap`) or absent key (`badkey`). OTP: `map_get_2`.
//! - `{'node'}` -- the local node's sysname; derived from the running
//!   process via the match env, so guard-fail under a detached run. OTP:
//!   `node_0`.
//! - `{'node', Expr}` -- the node atom of the pid/port/ref produced by `Expr`;
//!   guard-fail on a non-node-container (`badarg`). OTP: `node_1`.
//! - `{'self'}` -- the pid of the process running the match (the caller of
//!   `ets:select`); guard-fail under a detached run. OTP: `dmc_self` special
//!   form / `matchSelf`.
//! - `{'min', A, B}` / `{'max', A, B}` -- arithmetic-`CMP` min/max: on a mixed
//!   int/float numeric tie the FIRST argument wins (OTP `min_2`/`max_2` use
//!   `CMP_GT`/`CMP_LT` = arithmetic `erts_cmp`). OTP: `min_2` / `max_2`.
//! - `{'binary_part', Bin, {Pos, Len}}` / `{'binary_part', Bin, Pos, Len}` --
//!   sub-binary at `[Pos, Pos+Len)`; a negative `Len` counts backward;
//!   guard-fail on non-binary, bad `Pos`/`Len`, or out-of-bounds. OTP:
//!   `binary_part_2` / `binary_part_3` (`erts_binary_part`).
//!
//! ## Result/guard expressions
//! - `'$_'` -- the entire matched object.
//! - `'$$'` -- `[$1, $2, ...]` (the bound variables as a list).
//! - `'$N'` (N >= 1) -- the value of variable N.
//! - Literal term -- the literal.
//! - `{{E1, E2, ...}}` -- the OTP tuple CONSTRUCTOR: an arity-1 tuple whose
//!   sole element is itself a tuple builds `{E1, E2, ...}`. A bare
//!   `{E1, E2, ...}` is REJECTED (badarg), matching OTP's strict `dmc_expr`
//!   ("tuples are written {{ ... }}").
//! - `{element, N, E}` -- extract element N from the tuple produced by E.

use std::cell::RefCell;
use std::ops::Bound;
use std::rc::Rc;

use num_bigint::BigInt as NumBigInt;
use num_traits::{FromPrimitive, Signed, ToPrimitive};

use dreamvm_term::{OffHeapTerm, ReprView, Term, bigint_to_f64 as otp_bigint_to_f64};

// ---------------------------------------------------------------------------
// Pattern IR
// ---------------------------------------------------------------------------

/// A compiled match-head pattern element.
#[derive(Debug, Clone)]
pub enum Pattern {
    /// Wildcard: matches any term, no binding.
    ///
    /// OTP: atom `'_'` in match head.
    Wildcard,
    /// Variable binding: matches any term and binds to slot N (1-based).
    ///
    /// OTP: atoms `'$1'` .. `'$255'` in match head.
    Variable(u32),
    /// Literal: exact structural match.
    ///
    /// OTP: any term that is not `'_'` or `'$N'`.
    Literal(Term),
    /// Tuple pattern: matches a tuple element-wise.
    ///
    /// OTP: `{P1, P2, ...}` in match head.
    Tuple(Vec<Pattern>),
    /// Cons pattern `[Head | Tail]`: matches a non-empty list, binding the
    /// head and tail sub-patterns.
    ///
    /// ETS match heads are tuples (records), so this form only arises for
    /// TRACE match specs, whose head is the function ARGUMENT LIST
    /// (`['$1', '$2', ...]` matched against `[Arg1, Arg2, ...]`). OTP's
    /// `db_match_compile` walks the head with `dmc_one_term` which handles
    /// list cells (`erl_db_util.c`, the `is_list` arm).
    Cons(Box<Pattern>, Box<Pattern>),
    /// Map pattern `#{K1 => P1, ...}`: a SUBSET match. The object must be a
    /// map that contains every key `Ki` (a ground term, not a variable), and
    /// the value stored under `Ki` must match the sub-pattern `Pi`. Extra keys
    /// in the object are ignored; an empty map pattern matches any map.
    ///
    /// Keys are ground terms resolved at compile time: a `'$N'` variable or
    /// `'_'` wildcard in key position is a compile error
    /// (`erl_db_util.c:1790` "Variable found in map key." / "Underscore found
    /// in map key."). Values are full sub-patterns (bind variables, nest, etc.).
    /// Probed on OTP 29.0.5: `[{#{a=>'$1'},[],['$1']}]` over `#{a=>1,b=>2}`
    /// selects `1`; a missing key excludes the row; a non-map object excludes
    /// the row (no exception).
    ///
    /// OTP source: `dmc_one_term` flatmap/hashmap arm (`erl_db_util.c:1782`):
    /// emits `matchMap`/`matchKey` and recurses into each value with
    /// `dmc_one_term`. The runtime `matchKey` looks the key up in the object
    /// map and fails the clause when absent.
    Map(Vec<(Term, Pattern)>),
}

// ---------------------------------------------------------------------------
// Guard IR
// ---------------------------------------------------------------------------

/// A guard expression in the compiled match-spec.
///
/// Boolean-producing forms. Arithmetic/BIF calls that produce values live
/// in [`Expr`]; they appear here only as operands to comparison/type guards.
///
/// OTP source: `erl_db_util.c` -- boolean guard ops are the `dmc_and`,
/// `dmc_or`, `dmc_not`, `dmc_andalso`, `dmc_orelse` functions; type tests
/// are dispatched through `guard_tab[]` (line 572).
#[derive(Debug, Clone)]
pub enum Guard {
    /// `{'==', A, B}` -- arithmetic equality (number-coercing: `1 == 1.0`).
    Eq(Expr, Expr),
    /// `{'/=', A, B}` -- arithmetic inequality (inverse of `==`).
    Ne(Expr, Expr),
    /// `{'=:=', A, B}` -- exact equality (no coercion: `1 =:= 1.0` is false).
    ExactEq(Expr, Expr),
    /// `{'=/=', A, B}` -- exact inequality.
    ExactNe(Expr, Expr),
    /// `{'<', A, B}`.
    Lt(Expr, Expr),
    /// `{'>', A, B}`.
    Gt(Expr, Expr),
    /// `{'=<', A, B}`.
    Le(Expr, Expr),
    /// `{'>=', A, B}`.
    Ge(Expr, Expr),
    /// `{'is_integer', E}`.
    IsInteger(Expr),
    /// `{'is_integer', E, Lo, Hi}` -- the RANGE form (`is_integer_3`).
    ///
    /// `guard_tab[]` carries a separate arity-3 entry pointing at
    /// `is_integer_3` (`erl_db_util.c:592`). Semantics
    /// (`erl_bif_guard.c:337`): if `Lo` or `Hi` is not an integer the BIF
    /// raises `badarg` (guard-fail); if `E` is not an integer the result is
    /// `false` (NOT guard-fail); otherwise the result is
    /// `Lo =< E =< Hi` under BEAM term order via `CMP_LE`. Probed on OTP
    /// 29.0.5: `{is_integer,'$1',1,10}` selects `5`, excludes `0`/`11`, and a
    /// float `5.0` yields `false`; `{is_integer,'$1',a,10}` selects nothing
    /// (badarg bound -> guard-fail). Bounds are inclusive; bignum bounds work.
    IsIntegerRange(Expr, Expr, Expr),
    /// `{'is_atom', E}`.
    IsAtom(Expr),
    /// `{'is_bitstring', E}` -- true for any bitstring (binary superset).
    ///
    /// OTP: `guard_tab[]` `am_is_bitstring` / `is_bitstring_1`
    /// (`erl_db_util.c:649`). `is_bitstring/1` is true for non-byte-aligned
    /// bitstrings as well as byte-aligned binaries; `is_binary/1` is the
    /// byte-aligned subset. DREAM's `Repr::Binary` is byte-granular only, so
    /// `is_bitstring` and `is_binary` agree on every term DREAM can build
    /// today. When sub-byte bitstrings land, this arm must widen to include
    /// them while `is_binary` stays byte-aligned. Probed on OTP 29.0.5:
    /// `{is_bitstring,'$1'}` selects `<<1,2>>`
    /// and `<<>>`, excludes atoms and lists.
    IsBitstring(Expr),
    /// `{'is_float', E}`.
    IsFloat(Expr),
    /// `{'is_list', E}`.
    IsList(Expr),
    /// `{'is_tuple', E}`.
    IsTuple(Expr),
    /// `{'is_binary', E}`.
    IsBinary(Expr),
    /// `{'is_pid', E}`.
    IsPid(Expr),
    /// `{'is_number', E}`.
    IsNumber(Expr),
    /// `{'is_reference', E}`.
    ///
    /// OTP: `guard_tab[]` `am_is_reference` / `is_reference_1`.
    IsReference(Expr),
    /// `{'is_port', E}`.
    ///
    /// OTP: `guard_tab[]` `am_is_port` / `is_port_1`.
    IsPort(Expr),
    /// `{'is_function', E}`.
    ///
    /// OTP: `guard_tab[]` `am_is_function` / `is_function_1` (arity-1 form).
    IsFunction(Expr),
    /// `{'is_function', E, N}` -- arity-2 form.
    ///
    /// True iff `E` evaluates to a fun with exactly the arity produced by
    /// `N`. `N` is a full runtime expression. A negative, non-integer, or
    /// otherwise invalid arity raises `badarg` in OTP and therefore
    /// guard-fails in match-spec evaluation. Runtime: non-fun `E` with a
    /// valid arity -> `false` (not guard-fail). Positive bignum arities are
    /// valid but can never match any DREAM fun arity, so they return false.
    ///
    /// OTP source: `erl_bif_op.c::erl_is_function` (line 238); guard_tab[]
    /// `am_is_function` / `is_function_2`.
    IsFunctionArity(Expr, Expr),
    /// `{'is_record', E, Tag, Size}` -- the ONLY is_record form in
    /// `guard_tab[]` (the arity-3 entry; there is no arity-2 entry, so
    /// `{is_record, E, Tag}` is a compile-time badarg even though the call
    /// form `erlang:is_record/2` exists).
    ///
    /// All three arguments are runtime expressions. Evaluation shares the
    /// `Term` tuple-record predicate with `erlang:is_record/3`, matching
    /// OTP's `guard_tab[]` entry that points at `is_record_3` itself. A
    /// runtime `badarg` (non-atom Tag, or a Size that is neither a small int
    /// nor an atom) is guard-fail, not an error from `select`. Verified live
    /// against OTP 29.0.5.
    ///
    /// OTP source: `erl_db_util.c` `guard_tab[]` line 671
    /// (`am_is_record` / `is_record_3`); `erl_bif_op.c::is_record_3`
    /// (line 325): tuple arm is exact-arity + first-element-tag.
    IsRecord(Expr, Expr, Expr),
    /// `{'is_map', E}`.
    ///
    /// OTP: `guard_tab[]` `am_is_map` / `is_map_1`.
    IsMap(Expr),
    /// `{'is_map_key', Key, MapExpr}` -- true iff `MapExpr` is a map and
    /// contains the key produced by `Key`.
    ///
    /// OTP: `guard_tab[]` `am_is_map_key` / `is_map_key_2`
    /// (`erl_map.c::maps_is_key_2`). Runtime: `MapExpr` not a map -> guard-fail
    /// (OTP raises `badmap`; match-spec catches it as guard-fail). `Key` that
    /// evaluates to `None` (guard-fail) propagates as guard-fail.
    IsMapKey(Expr, Expr),
    /// `{'is_boolean', E}`.
    ///
    /// OTP: `guard_tab[]` `am_is_boolean` / `is_boolean_1`.
    IsBoolean(Expr),
    /// `{'not', E}` -- strict boolean negation.
    ///
    /// The operand is an EXPRESSION (any value-producing form, e.g. a bare
    /// `'$1'`), not a nested guard: OTP routes `not` through `guard_tab[]`
    /// to the `not_1` BIF (`erl_db_util.c` line 946), which requires an
    /// exact boolean and raises `badarg` (guard-fail) otherwise. Probed on
    /// OTP 29.0.5: guard `[{'not','$2'}]` selects only the row whose value
    /// is the atom `false`.
    Not(Box<Expr>),
    /// `{'and', E...}` -- strict AND over 1+ expression operands.
    ///
    /// OTP's `matchAnd` (`erl_db_util.c:2697-2714`) pops ALL operand values
    /// and FAILs the guard on any non-boolean -- even when a `false` operand
    /// would already decide the result (probed: guard `[{'and',false,5}]`
    /// selects nothing). `dmc_and` (line 4701) accepts 1+ operands and
    /// compiles each with `dmc_expr`; zero operands is a compile error.
    And(Vec<Expr>),
    /// `{'or', E...}` -- strict OR over 1+ expression operands.
    ///
    /// Same evaluate-all / fail-on-non-boolean model as `And`: `matchOr`
    /// (`erl_db_util.c:2679-2696`), `dmc_or` (line 4730). Probed: guard
    /// `[{'or',{is_tuple,'$1'},{hd,'$1'}}]` over a tuple row selects
    /// nothing -- `hd` of a non-list FAILs the guard even though
    /// `is_tuple` was already true.
    Or(Vec<Expr>),
    /// `{'xor', E1, E2}` -- exclusive OR; strict booleans, exactly 2 args.
    ///
    /// OTP: `guard_tab[]` `am_xor` / `xor_2` (`erl_db_util.c` line 952), a
    /// plain arity-2 BIF -- non-boolean operands are `badarg` (guard-fail),
    /// any other arity is a compile error.
    Xor(Box<Expr>, Box<Expr>),
}

// ---------------------------------------------------------------------------
// Result expression IR
// ---------------------------------------------------------------------------

/// A result/guard expression in the compiled match-spec.
///
/// Simple forms (`MatchedObject`, `AllVars`, `Var`, `Literal`, `Tuple`) are
/// infallible. Arithmetic and BIF call forms can fail (wrong types, div/0,
/// out-of-bounds element) -- `eval_expr` returns `Option<Term>` where `None`
/// means the guard-fail path.
///
/// OTP source: `erl_db_util.c::dmc_expr` and the `guard_tab[]` entry table
/// (line 572) enumerate the full set of legal expression forms.
#[derive(Debug, Clone)]
pub enum Expr {
    /// `'$_'` -- the entire matched object.
    MatchedObject,
    /// `'$$'` -- list of all bound variables `[$1, $2, ...]`.
    AllVars,
    /// `'$N'` -- value of variable N.
    Var(u32),
    /// Literal term.
    Literal(Term),
    /// Tuple constructor: `{E1, E2, ...}`.
    Tuple(Vec<Expr>),
    /// `{element, N, E}` -- 1-based element from tuple produced by E.
    ///
    /// `None` (guard-fail) when E does not produce a tuple or N is
    /// out-of-range. OTP: `element_2` / `dmc_fun` in `erl_db_util.c`.
    Element(usize, Box<Expr>),
    /// A list cons cell `[Head | Tail]` in expression position.
    ///
    /// OTP routes a LIST through `dmc_list` (`erl_db_util.c:4269`,
    /// dispatched from `dmc_expr` at line 5610), which compiles the CAR and
    /// the CDR recursively via `dmc_expr`. So each element is a full
    /// expression: a `'$N'` element substitutes its BOUND value, a call form
    /// is evaluated, and an OTP-illegal element (a bare tuple, an unsupported
    /// call, an unbound variable) fails to compile -> `badarg`. Proper lists
    /// are nested cons cells terminating in `Repr::Nil` (a literal); improper
    /// lists have a non-`Nil` tail expression. `None` (guard-fail) propagates
    /// from either side. Probed live on OTP 29.0.5: body `[['$1','$2']]` over
    /// `{a,1,2}` -> `[[1,2]]`; `[['$2'|'$3']]` -> `[[1|2]]`.
    List(Box<Expr>, Box<Expr>),

    /// A map constructor `#{K1 => V1, ...}` in expression position. BOTH the
    /// key and the value of every entry are full expressions: a `'$N'`
    /// substitutes its bound value, a call form is evaluated, a `{const, X}`
    /// embeds a literal. The resulting map has the evaluated keys and values.
    ///
    /// Unlike the head map PATTERN (where keys are ground and a variable key is
    /// a compile error), a body map key MAY be a variable or computed value:
    /// OTP's `dmc_map` (`erl_db_util.c:4411`) compiles each key and value
    /// through `dmc_expr`. Probed on OTP 29.0.5: body `[#{'$1'=>'$2'}]` over
    /// `{x,k1,9}` builds `#{k1=>9}`; `[#{{'+','$1','$2'}=>'$3'}]` builds
    /// `#{3=>9}`. A failing value substitutes `'EXIT'` in body position
    /// (matchCatch); a failing value or key is guard-fail in guard position.
    ///
    /// OTP source: `dmc_map` (`erl_db_util.c:4411`) emits `matchMkFlatMap` /
    /// `matchMkHashMap` after pushing each compiled key+value pair.
    Map(Vec<(Expr, Expr)>),

    // --- Arithmetic (OTP guard_tab[] `am_Plus/Minus/Times/Div/div/rem`) ---
    /// `{'+', A, B}` -- addition. `am_Plus` / `splus_2`.
    /// `None` on non-number arguments. OTP: `erl_arith.c::erts_mixed_plus`.
    Add(Box<Expr>, Box<Expr>),
    /// `{'-', A, B}` -- subtraction. `am_Minus` / `sminus_2`.
    Sub(Box<Expr>, Box<Expr>),
    /// `{'*', A, B}` -- multiplication. `am_Times` / `stimes_2`.
    Mul(Box<Expr>, Box<Expr>),
    /// `{'/', A, B}` -- float division. `am_Div` / `div_2` (float path).
    /// `None` on non-numbers or division by zero.
    /// OTP: `erl_arith.c::erts_mixed_div` (the float-division BIF).
    FDiv(Box<Expr>, Box<Expr>),
    /// `{'div', A, B}` -- integer division, truncates toward zero.
    /// `am_div` / `intdiv_2`. `None` on non-integers or div-by-zero.
    /// OTP: `erl_arith.c::intdiv_2`.
    IDiv(Box<Expr>, Box<Expr>),
    /// `{'rem', A, B}` -- integer remainder, sign follows dividend.
    /// `am_rem` / `rem_2`. `None` on non-integers or B == 0.
    /// OTP: `erl_arith.c::rem_2`.
    Rem(Box<Expr>, Box<Expr>),
    /// `{'+', A}` -- unary plus. Identity on numbers; `None` on non-number.
    /// OTP: `bif.c::erts_unary_plus` (`splus_1` in `guard_tab[]`).
    UnaryPlus(Box<Expr>),
    /// `{'-', A}` -- unary minus. `am_Minus` / `sminus_1`.
    /// `None` on non-number.
    UnaryMinus(Box<Expr>),

    // --- Bitwise (OTP guard_tab[] `am_band/bor/bxor/bnot/bsl/bsr`) ---
    /// `{'band', A, B}` -- bitwise AND. `None` on non-integers.
    /// OTP: `erl_arith.c::erts_band`.
    BAnd(Box<Expr>, Box<Expr>),
    /// `{'bor', A, B}` -- bitwise OR. `None` on non-integers.
    BOr(Box<Expr>, Box<Expr>),
    /// `{'bxor', A, B}` -- bitwise XOR. `None` on non-integers.
    BXor(Box<Expr>, Box<Expr>),
    /// `{'bnot', A}` -- bitwise complement. `None` on non-integer.
    BNot(Box<Expr>),
    /// `{'bsl', A, B}` -- arithmetic left shift. `None` on non-integers or
    /// absurdly-large shift count (system_limit).
    /// OTP: `erl_arith.c::erts_shift`.
    BSl(Box<Expr>, Box<Expr>),
    /// `{'bsr', A, B}` -- arithmetic right shift. `None` on non-integers.
    BSr(Box<Expr>, Box<Expr>),

    // --- BIF guard calls (OTP guard_tab[]) ---
    /// `{'abs', E}` -- absolute value. `None` on non-number.
    /// OTP: `erl_bif_misc.c::abs_1`.
    Abs(Box<Expr>),
    /// `{'float', E}` -- integer-to-float coercion. `None` on non-number.
    /// OTP: `erl_bif_guard.c::erlang_float_1`.
    Float(Box<Expr>),
    /// `{'round', E}` -- round to nearest integer, ties away from zero.
    /// `None` on non-number. OTP: `erl_bif_misc.c::round_1`.
    Round(Box<Expr>),
    /// `{'trunc', E}` -- truncate toward zero. `None` on non-number.
    /// OTP: `erl_bif_misc.c::trunc_1`.
    Trunc(Box<Expr>),
    /// `{'ceil', E}` -- round toward +infinity. `None` on non-number.
    /// OTP: `erl_bif_misc.c::ceil_1`.
    Ceil(Box<Expr>),
    /// `{'floor', E}` -- round toward -infinity. `None` on non-number.
    /// OTP: `erl_bif_misc.c::floor_1`.
    Floor(Box<Expr>),
    /// `{'hd', E}` -- head of list. `None` on nil or non-list.
    /// OTP: `bif.c::hd_1`.
    Hd(Box<Expr>),
    /// `{'tl', E}` -- tail of list. `None` on nil or non-list.
    /// OTP: `bif.c::tl_1`.
    Tl(Box<Expr>),
    /// `{'length', E}` -- length of proper list. `None` on non-list or
    /// improper list. OTP: `bif.c::length_1`.
    Length(Box<Expr>),
    /// `{'size', E}` -- legacy: `tuple_size` for tuples, `byte_size` for
    /// binaries. `None` on anything else.
    /// OTP: `erl_bif_guard.c::size_1`.
    Size(Box<Expr>),
    /// `{'tuple_size', E}` -- arity of tuple. `None` on non-tuple.
    /// OTP: `bif.c::tuple_size_1`.
    TupleSize(Box<Expr>),
    /// `{'byte_size', E}` -- byte count of binary. `None` on non-binary.
    /// OTP: `erl_bif_guard.c::byte_size_1`.
    ByteSize(Box<Expr>),
    /// `{'bit_size', E}` -- bit count of binary. `None` on non-binary.
    /// OTP: `erl_bif_guard.c::bit_size_1`.
    BitSize(Box<Expr>),
    /// `{'map_size', E}` -- key count of map. `None` on non-map.
    /// OTP: `erl_map.c::map_size_1`.
    MapSize(Box<Expr>),
    /// `{'map_get', Key, MapExpr}` -- the value stored under `Key` in the map
    /// produced by `MapExpr`. `eval_expr` returns `None` when `MapExpr` is not
    /// a map (OTP `badmap`) or the key is absent (OTP `badkey`). Probed on OTP
    /// 29.0.5: in a GUARD, a missing key or non-map excludes the row; in a
    /// BODY, OTP substitutes `'EXIT'` (the body do_catch model). DREAM matches
    /// both: the `None` excludes the row in guard position, and
    /// `eval_expr_body`'s catch-all substitutes `'EXIT'` in body position.
    /// OTP: `guard_tab[]` `am_map_get` / `map_get_2` (`erl_map.c::maps_get_2`).
    MapGet(Box<Expr>, Box<Expr>),
    /// `{'node'}` -- the local node's sysname (`node/0`).
    ///
    /// Derived from the running process's pid via [`MatchEnv`]: the caller is
    /// a local process, so its pid's node atom IS the local node. `None`
    /// (guard-fail) under a detached env (no process context). OTP:
    /// `guard_tab[]` `am_node` / `node_0` (`dist.c:6229`,
    /// `erts_this_dist_entry->sysname`).
    NodeSelf,
    /// `{'node', E}` -- the node atom of the pid/port/ref produced by `E`
    /// (`node/1`). `None` (guard-fail) when `E` is not a node container
    /// (OTP `badarg`). The node lives inside the term itself, so no env is
    /// needed. OTP: `guard_tab[]` `am_node` / `node_1` (`dist.c:6218`,
    /// `is_node_container` else badarg).
    Node(Box<Expr>),
    /// `{'self'}` -- the pid of the process running the match (`self/0`).
    ///
    /// A `dmc_self` special form, not a `guard_tab[]` BIF: `matchSelf` pushes
    /// `self->common.id` (`erl_db_util.c:2747`). In an `ets:select` the
    /// running process is the caller, threaded via [`MatchEnv`]. `None`
    /// (guard-fail) under a detached env. Probed on OTP 29.0.5: body
    /// `[{self}]` returns the calling pid; guard `[{'==','$1',{self}}]`
    /// selects the row equal to the caller's pid.
    SelfPid,
    /// `{'min', A, B}` -- the lesser of `A` and `B` under BEAM term order.
    ///
    /// `min(A, B) = CMP_GT(A, B) ? B : A` (`erl_bif_guard.c:475`): returns `A`
    /// on a tie (and when `A < B`). Total-order comparison spans all term
    /// types. Probed on OTP 29.0.5: `min(3,5)=3`, `min(5,3)=3`, `min(a,1)=1`
    /// (numbers sort before atoms), `min(1,1.0)=1` (first arg wins the tie).
    /// OTP: `guard_tab[]` `am_min` / `min_2`.
    Min(Box<Expr>, Box<Expr>),
    /// `{'max', A, B}` -- the greater of `A` and `B` under BEAM term order.
    ///
    /// `max(A, B) = CMP_LT(A, B) ? B : A` (`erl_bif_guard.c:481`): returns `A`
    /// on a tie, `B` when `A < B`. Probed on OTP 29.0.5: `max(3,5)=5`,
    /// `max(a,1)=a`, `max(1,1.0)=1` (first arg wins the tie).
    /// OTP: `guard_tab[]` `am_max` / `max_2`.
    Max(Box<Expr>, Box<Expr>),
    /// `{'binary_part', Bin, PosLen}` -- the sub-binary `{Pos, Len}` of `Bin`
    /// (`binary_part/2`). `PosLen` must evaluate to a 2-tuple `{Pos, Len}`.
    /// `None` (guard-fail) when `Bin` is not a binary, `PosLen` is not a
    /// 2-tuple, or the range is out of bounds. OTP: `guard_tab[]`
    /// `am_binary_part` / `binary_part_2` (`erl_bif_guard.c:460`).
    BinaryPart2(Box<Expr>, Box<Expr>),
    /// `{'binary_part', Bin, Pos, Len}` -- the sub-binary at byte offset `Pos`
    /// of length `Len` (`binary_part/3`). A negative `Len` counts backward
    /// from `Pos`. `None` (guard-fail) on non-binary `Bin`, non-integer
    /// `Pos`/`Len`, or an out-of-bounds range. Probed on OTP 29.0.5:
    /// `binary_part(<<1,2,3,4>>,1,2)=<<2,3>>`,
    /// `binary_part(<<1,2,3,4>>,3,-2)=<<2,3>>`, OOB -> badarg (guard-fail).
    /// OTP: `guard_tab[]` `am_binary_part` / `binary_part_3`
    /// (`erl_bif_guard.c:455`, `erts_binary_part`).
    BinaryPart3(Box<Expr>, Box<Expr>, Box<Expr>),

    /// A boolean guard form used in expression (body or operand) position,
    /// e.g. `[{is_record, '$1', foo, 3}]` as a select body returning
    /// booleans per row.
    ///
    /// OTP: every `guard_tab[]` entry carries `DBIF_ALL`
    /// (`erl_db_util.c` lines 572-975; only the trace-control-word
    /// pseudo-BIFs at lines 958-975 are `DBIF_TRACE_*`-restricted), and the
    /// logical special forms (`and`/`or`/`andalso`/`orelse`) compile
    /// context-free in `dmc_fun` (line 5460) -- so the type tests,
    /// comparisons, and logical operators are body-legal and evaluate to
    /// `true`/`false` terms. The context check is `dmc_fun` lines 5544-5552
    /// (`b->flags & (1 << (dialect + DBIF_BODY))`).
    ///
    /// Evaluation delegates to the SAME `eval_guard` arms the guard path
    /// uses; the boolean is reified as the atom `true`/`false`. A guard-fail
    /// (`None`) propagates as expression failure.
    BoolGuard(Box<Guard>),

    /// `{'andalso', E...}` -- short-circuit AND over 1+ operands.
    ///
    /// An EXPRESSION (not a boolean guard) because the LAST operand's value
    /// flows through unchecked: OTP's `dmc_andalso` (`erl_db_util.c:4760`)
    /// emits `matchAndAlso` for every operand but the last and a plain
    /// `matchJump` for the last, so its raw value is the result. Probed on
    /// OTP 29.0.5: body `[{'andalso',true,5}]` -> `5` per row. Non-last
    /// operands must be exactly `true`/`false` (`matchAndAlso`,
    /// `erl_db_util.c:2729-2742`): `false` short-circuits to `false`
    /// without evaluating the rest, a non-boolean FAILs. `andthen` is the
    /// OTP synonym (`dmc_fun`, line 5482).
    AndAlso(Vec<Expr>),
    /// `{'orelse', E...}` -- short-circuit OR over 1+ operands.
    ///
    /// Mirror of `AndAlso`: `true` short-circuits to `true`, `false`
    /// continues, non-boolean FAILs; the last operand's value flows through
    /// unchecked. OTP: `dmc_orelse` (`erl_db_util.c:4809`) + `matchOrElse`
    /// (`erl_db_util.c:2715-2728`). Probed: body `[{'orelse',false,5}]` ->
    /// `5` per row.
    OrElse(Vec<Expr>),

    // --- Trace-dialect special forms (DCOMP_TRACE only) ---------------------
    //
    // These compile ONLY when the spec is compiled for the trace dialect
    // (`compile_trace_match_spec`); in the ETS dialect they are a compile
    // error, mirroring OTP's `cflags & DCOMP_TRACE` gate in `dmc_message` /
    // `dmc_return_trace` / `dmc_exception_trace` / `dmc_silent`
    // (`erl_db_util.c:4860-5040`). Each is a body-only form (illegal in a
    // guard).  Their evaluation records a side effect in [`TraceActions`] and
    // produces the atom `true` as the expression value, exactly as OTP pushes
    // `am_true` after the action opcode (`matchSetReturnTrace` etc.,
    // `erl_db_util.c:2770-2790`).
    /// `{return_trace}` -- request a `return_from` trace on the traced call's
    /// return. Sets `MATCH_SET_RETURN_TRACE`; evaluates to `true`.
    ///
    /// OTP: `dmc_return_trace` (`erl_db_util.c:4917`) emits `matchSetReturnTrace`
    /// which `*return_flags |= MATCH_SET_RETURN_TRACE; *esp++ = am_true`
    /// (`erl_db_util.c:2770`).
    ReturnTrace,
    /// `{exception_trace}` -- request both a `return_from` and an
    /// `exception_from` trace. Sets `MATCH_SET_EXCEPTION_TRACE`; evaluates to
    /// `true`.
    ///
    /// OTP: `dmc_exception_trace` -> `matchSetExceptionTrace`
    /// (`erl_db_util.c:2774`).
    ExceptionTrace,
    /// `{silent, Bool}` -- toggle the per-process `silent` trace flag. The
    /// operand is evaluated; a `true` enables silent mode (suppress trace
    /// messages for this process), `false` disables it, any other value is a
    /// no-op. Evaluates to `true`.
    ///
    /// OTP: `dmc_silent` (`erl_db_util.c:5430`) -> `matchSilent`
    /// (`erl_db_util.c:3004`): pops the operand, sets/clears `F_TRACE_SILENT`
    /// on the calling process, and leaves `am_true` on the stack.
    Silent(Box<Expr>),

    /// `{enable_trace, Flag}` / `{enable_trace, P, Flag}` -- turn the trace flag
    /// `Flag` ON for the calling process (2-arg form) or process `P` (3-arg
    /// form, a pid / registered name / port spec). Evaluates to `true`.
    ///
    /// The `flag` operand evaluates to a flag atom (`call`, `send`, `return_to`,
    /// ...); the optional `proc` operand evaluates to the target process spec.
    /// Both are evaluated expressions (OTP `dmc_enable_trace` compiles them via
    /// `dmc_expr`), so a bound `'$1'` flag/proc is legal. Flag resolution +
    /// application to the PCB happen at the trace dispatch site (the interpreter
    /// owns the flag table and the process table), so this form only records the
    /// operand terms in [`TraceActions`].
    ///
    /// OTP: `dmc_enable_trace` (`erl_db_util.c:5157`) -> `matchEnableTrace`
    /// (`erl_db_util.c:2824`, 2-arg, on `c_p`) / `matchEnableTrace2`
    /// (`erl_db_util.c:2835`, 3-arg, on the looked-up process). An unresolvable
    /// flag atom yields `FAIL_TERM` with no flag change (probed: a normal `call`
    /// event, no flag mutation).
    EnableTrace {
        /// Expression yielding the trace-flag atom to set.
        flag: Box<Expr>,
        /// Expression yielding the target process spec; `None` is the 2-arg
        /// form, which targets the calling process.
        proc: Option<Box<Expr>>,
    },

    /// `{disable_trace, Flag}` / `{disable_trace, P, Flag}` -- turn the trace
    /// flag `Flag` OFF for the calling process / process `P`. The clearing
    /// mirror of [`Expr::EnableTrace`]; evaluates to `true`.
    ///
    /// OTP: `dmc_disable_trace` (`erl_db_util.c:5209`) -> `matchDisableTrace` /
    /// `matchDisableTrace2` (`erl_db_util.c:2850-2879`).
    DisableTrace {
        /// Expression yielding the trace-flag atom to clear.
        flag: Box<Expr>,
        /// Expression yielding the target process spec; `None` is the 2-arg
        /// form, which targets the calling process.
        proc: Option<Box<Expr>>,
    },

    /// `{trace, DisableFlags, EnableFlags}` / `{trace, P, DisableFlags,
    /// EnableFlags}` -- the batch flag-toggle body action: clear every flag in
    /// `DisableFlags` then set every flag in `EnableFlags`, on the calling
    /// process (2-arg form) or process `P` (3-arg form). It is the match-spec
    /// equivalent of `erlang:trace(P, false, DisableFlags)` followed by
    /// `erlang:trace(P, true, EnableFlags)`. Both operands are LIST expressions;
    /// each list is expanded to one [`TraceFlagAction`] per element (disables
    /// first, then enables, so an enable wins a same-call conflict). Evaluates
    /// to `true`.
    ///
    /// Unknown flag atoms in either list are a runtime no-op, not a compile
    /// error (probed against OTP 29.0.5: `{trace, [], [nonesuch]}` compiles
    /// clean); the dispatch site drops any flag atom that does not resolve to a
    /// `trace_flags` bit, mirroring `matchEnableTrace`'s `FAIL_TERM` skip.
    ///
    /// OTP: `dmc_trace` (`erl_db_util.c:5261`) -> `matchTrace2` (`c_p`,
    /// `erl_db_util.c:3023`) / `matchTrace3` (looked-up process,
    /// `erl_db_util.c:3058`). Arity 2 and 3 only; arity 1 is a compile error.
    Trace {
        /// Expression yielding the target process spec; `None` is the 2-arg
        /// form, which targets the calling process.
        proc: Option<Box<Expr>>,
        /// List expression of trace flags to clear, applied first.
        disable: Box<Expr>,
        /// List expression of trace flags to set, applied after `disable` so an
        /// enable wins a same-call conflict.
        enable: Box<Expr>,
    },

    /// `{caller}` -- the `{M, F, Arity}` of the function that CALLED the traced
    /// function, or the atom `undefined` when the caller is unknown. A
    /// VALUE-producing form (like `{self}`): it pushes the caller MFA tuple onto
    /// the value stack, which then flows on as the body's result (the
    /// `pam_result` / `{message, {caller}}` payload).
    ///
    /// Runs in the TRACED process's OWN context at the call site -- a self-read
    /// of the running caller frame, not a cross-process snapshot. DREAM
    /// pre-resolves the MFA term at the trace dispatch site (where the
    /// interpreter holds the live call stack) and threads it via [`MatchEnv`],
    /// because `dreamvm-ets` cannot reach the interpreter's call stack across
    /// the layer boundary.
    ///
    /// OTP: `dmc_caller` (`erl_db_util.c:5327`) -> `matchCaller`
    /// (`erl_db_util.c:2879`): reads `c_p->stop[0]` (the caller's return-address
    /// CP), resolves it to `{Module, Function, Arity}` via
    /// `erts_find_function_from_pc`, or pushes `am_undefined` when the slot is
    /// not a CP or the PC resolves to no function.
    Caller,

    /// `{process_dump}` -- a binary holding the text backtrace of the traced
    /// process, the same dump `process_info(P, backtrace)` produces. A
    /// VALUE-producing form: it pushes the binary onto the value stack.
    ///
    /// Runs in the traced process's own context (the running process dumping
    /// itself). DREAM pre-builds the backtrace binary at the trace dispatch
    /// site via the same builder `process_info(P, backtrace)` uses and threads
    /// it via [`MatchEnv`].
    ///
    /// OTP: `dmc_process_dump` (`erl_db_util.c:5133`) -> `matchProcessDump`
    /// (`erl_db_util.c:2756`): calls `print_process_info` on `c_p` and pushes
    /// the resulting binary.
    ProcessDump,

    /// A body sequence `[E1, E2, ..., EN]` that evaluates every element in
    /// order and returns the last value. Emitted only for a multi-element trace
    /// body so the side effects of intermediate trace forms (`{return_trace}`,
    /// `{message,_}`) fire while only `EN`'s value becomes the result. The
    /// action forms inside the wasted elements still execute on the match
    /// stack.
    Seq(Vec<Expr>),
}

/// Side effects a trace match-spec body requests while it evaluates.
///
/// The match engine collects these here and the trace dispatch site (in the
/// interpreter) applies them after the match decision.
///
/// `message`/`true`/`false`/`[]` are not actions: the body's return value is
/// the match-spec result, so they are carried by
/// [`TraceMatchResult::message`], not this struct.
#[derive(Debug, Clone, Default)]
pub struct TraceActions {
    /// `{return_trace}` seen -- emit `return_from` on the call's return.
    pub return_trace: bool,
    /// `{exception_trace}` seen -- emit `return_from`+`exception_from`.
    pub exception_trace: bool,
    /// `{silent, true}` / `{silent, false}` seen, with the resolved boolean.
    /// `None` when no `silent` action ran (leave the flag unchanged).
    pub silent: Option<bool>,
    /// `{enable_trace, _}` / `{disable_trace, _}` actions, in evaluation order
    /// (OTP applies each as the body evaluates). Each carries the raw operand
    /// terms; flag-atom resolution and PCB application happen at the trace
    /// dispatch site, which owns the flag table and the process table.
    pub flag_ops: Vec<TraceFlagAction>,
}

/// One `{enable_trace, _}` / `{disable_trace, _}` action's raw operands.
///
/// The match-spec engine records the evaluated operand terms here (the flag
/// atom and the optional target process spec) without interpreting them; the
/// interpreter resolves the flag atom to a trace-flag bit and applies the
/// set or clear to the target process. This keeps `dreamvm-ets` free of
/// trace-flag-table knowledge, mirroring how `{caller}` and `{process_dump}`
/// carry pre-resolved terms across the layer boundary.
#[derive(Debug, Clone)]
pub struct TraceFlagAction {
    /// `true` for `enable_trace` (set the bit), `false` for `disable_trace`.
    pub enable: bool,
    /// The evaluated flag operand (expected to be a flag atom such as `call`).
    pub flag: Term,
    /// The evaluated target process spec for the 3-arg form (a pid / registered
    /// name / port), or `None` for the 2-arg form (the calling process).
    pub proc: Option<Term>,
}

/// The outcome of running a trace match-spec against a traced call's argument
/// list: a match-spec result term plus the requested trace actions.
#[derive(Debug, Clone)]
pub struct TraceMatchResult {
    /// The body's return value. `true` means emit the trace message unchanged;
    /// `false` means suppress (no trace message); any other term is appended to
    /// the trace tuple as the `match_spec_result` element (the `{message, X}`
    /// path). `None` when no clause head matched the args (also suppress, same
    /// as `false`).
    pub message: Option<Term>,
    /// The trace actions the matching clause requested.
    pub actions: TraceActions,
}

impl TraceMatchResult {
    /// `true` when a trace `call` message should be emitted for this call.
    ///
    /// A head mismatch (`message == None`) and an explicit `false` body both
    /// suppress.
    pub fn should_emit(&self) -> bool {
        match self.message.as_ref().map(|t| t.view()) {
            None => false,
            Some(ReprView::Atom(a)) => a.atom().as_str() != "false",
            Some(_) => true,
        }
    }

    /// The `match_spec_result` term to append to the trace tuple, if any.
    ///
    /// OTP appends `pam_result` only when it is not `am_true`
    /// (`erl_tracer_nif.c:206`). Returns `None` for the `true` / suppress
    /// cases (suppress never reaches the append path).
    pub fn appended_message(&self) -> Option<Term> {
        match &self.message {
            Some(t) if matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true") => None,
            Some(t) if self.should_emit() => Some(t.clone()),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// MatchSpecClause
// ---------------------------------------------------------------------------

/// A single compiled match-spec clause: `{MatchHead, [Guards], ResultExpr}`.
#[derive(Debug, Clone)]
pub struct MatchSpecClause {
    /// Compiled match-head pattern.
    pub head: Pattern,
    /// Compiled guard conjunction. Each element is an expression; the row
    /// passes only when every element evaluates to exactly the atom `true`
    /// (see [`MatchSpec::run`]).
    pub guards: Vec<Expr>,
    /// Compiled result expression.
    pub result: Expr,
}

// ---------------------------------------------------------------------------
// MatchSpec
// ---------------------------------------------------------------------------

/// A compiled match specification.
///
/// The result of `compile_match_spec`. Applied to objects via [`MatchSpec::run`].
#[derive(Debug, Clone)]
pub struct MatchSpec {
    /// Ordered list of clauses. Applied left-to-right; first match wins.
    pub clauses: Vec<MatchSpecClause>,
    /// Binding slots required by the widest clause.
    ///
    /// OTP records this as `MatchProg::num_bindings` while compiling and
    /// sizes its reusable match pseudo-process from that value.
    binding_count: usize,
}

thread_local! {
    /// Scheduler-thread scratch matching OTP's reusable match pseudo-process.
    ///
    /// Taking the vector out keeps nested evaluation safe: a nested run starts
    /// with an empty cache and returns its allocation independently.
    static MATCH_BINDINGS: RefCell<Vec<Option<Term>>> = const { RefCell::new(Vec::new()) };
}

struct MatchBindings {
    slots: Vec<Option<Term>>,
}

impl MatchBindings {
    fn acquire(binding_count: usize) -> Self {
        let mut slots = MATCH_BINDINGS.with(|cached| std::mem::take(&mut *cached.borrow_mut()));
        slots.resize(binding_count, None);
        Self { slots }
    }

    fn reset(&mut self) {
        self.slots.fill(None);
    }
}

impl Drop for MatchBindings {
    fn drop(&mut self) {
        self.slots.clear();
        MATCH_BINDINGS.with(|cached| {
            let mut cached = cached.borrow_mut();
            if self.slots.capacity() > cached.capacity() {
                *cached = std::mem::take(&mut self.slots);
            }
        });
    }
}

impl MatchSpec {
    /// If every clause's head binds the key position to the SAME ground literal,
    /// return that key -- the bound-key fast path for `ets:select`/`match`.
    ///
    /// A head is a tuple pattern (`{K, ...}`); when its element at `keypos`
    /// (1-based) is a `Literal`, only objects stored under that exact key can
    /// match, so the caller can do a single keyed lookup instead of scanning
    /// the whole table (OTP's `db_select_hash`/`db_select_tree` bound-key path).
    /// Returns `None` -- i.e. fall back to a full scan -- when any clause's key
    /// element is a variable/wildcard, when the head is not a tuple, when the
    /// key index is out of range, when clauses bind DIFFERENT keys, or when the
    /// spec is empty. Soundness: a `Literal` head element matches by exact term
    /// equality, the same equality the table keys on, so the looked-up bucket is
    /// the COMPLETE candidate set; guards/body in the spec still run unchanged
    /// over those candidates.
    pub fn bound_key(&self, keypos: usize) -> Option<Term> {
        if keypos == 0 || self.clauses.is_empty() {
            return None;
        }
        let mut key: Option<&Term> = None;
        for clause in &self.clauses {
            let Pattern::Tuple(elems) = &clause.head else {
                return None;
            };
            let Some(Pattern::Literal(k)) = elems.get(keypos - 1) else {
                return None;
            };
            match key {
                None => key = Some(k),
                Some(existing) if existing == k => {}
                Some(_) => return None,
            }
        }
        key.cloned()
    }

    /// For an `ordered_set` (BTree): if this is a single-clause spec whose head
    /// binds the key position to a VARIABLE and whose guards bound that variable
    /// against literals (`>=` / `>` / `=<` / `<`, either operand order, or the
    /// explicit `{is_integer, Key, Lo, Hi}` range), return the `(lower, upper)`
    /// key bounds for a BTree range scan. `None` => full scan.
    ///
    /// SOUND because the BTree orders by `OrderedKey` (BEAM term order) and the
    /// match-spec comparison guards use the SAME term order, so `Key >= Lo` maps
    /// exactly to `range(Lo..)`. Only the FIRST bound on each side is taken; any
    /// further bounds (a tighter duplicate, an `is_integer` non-integer filter,
    /// guards on other fields) just re-filter the candidates in the spec run, so
    /// a WIDER range stays correct -- never narrower than the true match set.
    pub fn key_range(&self, keypos: usize) -> Option<(Bound<Term>, Bound<Term>)> {
        if keypos == 0 || self.clauses.len() != 1 {
            return None;
        }
        let clause = &self.clauses[0];
        let Pattern::Tuple(elems) = &clause.head else {
            return None;
        };
        let Some(Pattern::Variable(key_var)) = elems.get(keypos - 1) else {
            return None;
        };
        let key_var = *key_var;
        let is_key = |e: &Expr| matches!(e, Expr::Var(v) if *v == key_var);
        let lit = |e: &Expr| match e {
            Expr::Literal(t) => Some(t.clone()),
            _ => None,
        };

        let mut lower: Bound<Term> = Bound::Unbounded;
        let mut upper: Bound<Term> = Bound::Unbounded;
        for g in &clause.guards {
            // A comparison guard is compiled to `Expr::BoolGuard(Box<Guard>)`
            // (`compile_expr_call`); anything else (an arithmetic test, a guard
            // on a different field) is ignored here and re-filtered in the spec
            // run. Produce (lower-bound?, upper-bound?) from a guard that bounds
            // the key var against a literal. `lit OP key` is the reversed form.
            let Expr::BoolGuard(guard) = g else {
                continue;
            };
            let (lo, up): (Option<Bound<Term>>, Option<Bound<Term>>) = match &**guard {
                Guard::Ge(a, b) if is_key(a) => (lit(b).map(Bound::Included), None),
                Guard::Gt(a, b) if is_key(a) => (lit(b).map(Bound::Excluded), None),
                Guard::Le(a, b) if is_key(a) => (None, lit(b).map(Bound::Included)),
                Guard::Lt(a, b) if is_key(a) => (None, lit(b).map(Bound::Excluded)),
                // reversed: `lit >= key` <=> `key =< lit`, etc.
                Guard::Ge(a, b) if is_key(b) => (None, lit(a).map(Bound::Included)),
                Guard::Gt(a, b) if is_key(b) => (None, lit(a).map(Bound::Excluded)),
                Guard::Le(a, b) if is_key(b) => (lit(a).map(Bound::Included), None),
                Guard::Lt(a, b) if is_key(b) => (lit(a).map(Bound::Excluded), None),
                // {is_integer, key, Lo, Hi}: Lo =< key =< Hi (the non-integer
                // filter still runs in the spec, so the range is a superset).
                Guard::IsIntegerRange(e, l, h) if is_key(e) => {
                    (lit(l).map(Bound::Included), lit(h).map(Bound::Included))
                }
                _ => (None, None),
            };
            if matches!(lower, Bound::Unbounded)
                && let Some(b) = lo
            {
                lower = b;
            }
            if matches!(upper, Bound::Unbounded)
                && let Some(b) = up
            {
                upper = b;
            }
        }
        if matches!(lower, Bound::Unbounded) && matches!(upper, Bound::Unbounded) {
            None
        } else {
            Some((lower, upper))
        }
    }
}

/// Process context for evaluating a match spec.
///
/// A few match-spec guards depend on who is running the match rather than the
/// matched object alone:
///
/// - `self/0` pushes the running process's pid. In an `ets:select` the running
///   process is the caller, so DREAM threads the caller's pid here.
/// - `node/0` returns the local node's sysname. The caller is a local process,
///   so its pid's node atom is the local node (`nonode@nohost` when not
///   distributed). DREAM derives `node/0` from the same caller pid, with no
///   separate node-table read.
///
/// `node/1` extracts the node atom from its own argument (a pid/port/ref term),
/// so it needs no env. When the match runs with no process context
/// ([`MatchEnv::detached`]), `self/0` and `node/0` guard-fail because no process
/// identity is available. BEAM-facing select paths always provide a caller.
#[derive(Debug, Clone, Default)]
pub struct MatchEnv {
    /// The pid of the process running the match, as a `Term`. `None` when the
    /// match runs detached from any process (internal `match_delete` callers).
    caller_pid: Option<Term>,
    /// The `{M, F, Arity}` of the function that called the traced function, or
    /// the atom `undefined`, pre-resolved by the interpreter at the trace
    /// dispatch site for the `{caller}` trace action. `None` here means no
    /// trace context (an ETS `select`, a detached run): `{caller}` then
    /// guard-fails, but `{caller}` is a trace-dialect-only form so it never
    /// reaches an ETS run.
    ///
    /// The interpreter resolves the caller MFA term in-hand and threads it
    /// here, exactly as `caller_pid` is pre-resolved for `self/0`.
    caller_mfa: Option<Term>,
    /// The text backtrace binary for the `{process_dump}` trace action,
    /// pre-built by the interpreter from the running process's live call stack
    /// via the same builder `process_info(P, backtrace)` uses. `None` when
    /// there is no trace context.
    process_dump: Option<Term>,
}

impl MatchEnv {
    /// Context for a match run driven by a specific calling process.
    ///
    /// `caller_pid` is the running process's pid term, used by `self/0` and as
    /// the source of the local node atom for `node/0`. The trace-only context
    /// (`{caller}` / `{process_dump}`) is absent; attach it with
    /// [`MatchEnv::with_trace_context`] for a traced call.
    pub fn for_caller(caller_pid: Term) -> Self {
        Self {
            caller_pid: Some(caller_pid),
            caller_mfa: None,
            process_dump: None,
        }
    }

    /// Attach the trace-only context the `{caller}` / `{process_dump}` actions
    /// read. The interpreter pre-resolves both terms from the running
    /// process's live call stack at the trace dispatch site and threads them
    /// here, because `dreamvm-ets` cannot reach the interpreter's call stack
    /// across the layer boundary.
    ///
    /// `caller_mfa` is the `{M, F, Arity}` (or atom `undefined`) of the caller
    /// frame; `process_dump` is the text backtrace binary.
    pub fn with_trace_context(mut self, caller_mfa: Term, process_dump: Term) -> Self {
        self.caller_mfa = Some(caller_mfa);
        self.process_dump = Some(process_dump);
        self
    }

    /// Context for a match run with no associated process.
    ///
    /// `self/0` and `node/0` guard-fail under a detached env. Used by internal
    /// callers (e.g. `match_delete`) that have no caller pid to attribute the
    /// match to.
    pub fn detached() -> Self {
        Self::default()
    }

    /// The running process's pid term, if any (`self/0`).
    fn self_pid(&self) -> Option<Term> {
        self.caller_pid.clone()
    }

    /// The local node atom term, derived from the caller pid (`node/0`).
    fn local_node(&self) -> Option<Term> {
        match self.caller_pid.as_ref().map(|t| t.view()) {
            Some(ReprView::Pid(p)) => Some(Term::atom(p.node_atom())),
            _ => None,
        }
    }

    /// The caller frame's `{M, F, Arity}` (or atom `undefined`) for the
    /// `{caller}` trace action. `None` when no trace context was
    /// attached -- the action then guard-fails, but `{caller}` is a
    /// trace-dialect-only form so it never reaches a non-trace run.
    fn caller_mfa(&self) -> Option<Term> {
        self.caller_mfa.clone()
    }

    /// The text backtrace binary for the `{process_dump}` trace action.
    /// `None` when no trace context was attached.
    fn process_dump(&self) -> Option<Term> {
        self.process_dump.clone()
    }
}

impl MatchSpec {
    /// Run this match spec against a candidate object with no process context.
    ///
    /// Equivalent to [`MatchSpec::run_with_env`] under [`MatchEnv::detached`]:
    /// `self/0` and `node/0` guards fail. Used by the call sites and tests that
    /// do not need process-context guards.
    pub fn run(&self, obj: &Term) -> Option<Term> {
        self.run_with_env(obj, &MatchEnv::detached())
    }

    /// Run this match spec against a candidate object in a given process
    /// context.
    ///
    /// The `env` supplies the running process's identity for the `self/0` and
    /// `node/0` guards (see [`MatchEnv`]). Returns `Some(result_term)` if any
    /// clause matches; `None` if no clause matches (the object is excluded
    /// from the `select` result).
    pub fn run_with_env(&self, obj: &Term, env: &MatchEnv) -> Option<Term> {
        let mut bindings = MatchBindings::acquire(self.binding_count);
        for clause in &self.clauses {
            bindings.reset();

            if match_pattern(&clause.head, obj, &mut bindings.slots) {
                // Check guards. Each guard element is an expression followed
                // by OTP's matchTrue, which requires EXACTLY the atom `true`
                // (erl_db_util.c:2675-2678):
                //
                //   case matchTrue:
                //       if (*--esp != am_true)
                //           FAIL();
                //       break;
                //
                // so `[{'+',1,1}]` (evaluating to 2) fails the clause, as
                // does any guard-fail (None). Probed live on OTP 29.0.5.
                let all_guards_pass = clause.guards.iter().all(|g| {
                    matches!(eval_expr(g, obj, &bindings.slots, env),
                             Some(v) if term_as_bool(&v) == Some(true))
                });
                if all_guards_pass {
                    // eval_expr_body applies OTP's matchCatch semantics: once
                    // guard evaluation passes, body evaluation runs with
                    // do_catch=1 (erl_db_util.c:3098-3105). Any sub-expression
                    // failure substitutes the atom 'EXIT' rather than dropping
                    // the row. The row is always included in the result.
                    return Some(eval_expr_body(&clause.result, obj, &bindings.slots, env));
                }
            }
        }
        None
    }

    /// Run this match spec in the TRACE dialect against a traced call's
    /// argument list.
    ///
    /// `args` is the argument list as a proper Erlang list term (`[A1, A2,
    /// ...]`); the clause head pattern is matched against it, exactly as OTP's
    /// `erts_match_set_run_trace` matches the spec against the call arguments
    /// (`erl_trace.c:1266`, args + arity). The body's return value becomes the
    /// `pam_result`, and the trace special forms (`return_trace`,
    /// `exception_trace`, `silent`) record their effects in
    /// [`TraceActions`].
    ///
    /// Returns a [`TraceMatchResult`]; `message == None` when no clause head
    /// matched (suppress, same as `pam_result == am_false`).
    ///
    /// OTP source: `erl_db_util.c::db_prog_match` with `DCOMP_TRACE`; the
    /// same engine that backs ETS `select`, shared exactly as OTP shares
    /// `db_prog_match` between ETS and tracing.
    pub fn run_trace(&self, args: &Term, env: &MatchEnv) -> TraceMatchResult {
        let mut bindings = MatchBindings::acquire(self.binding_count);
        for clause in &self.clauses {
            bindings.reset();

            if match_pattern(&clause.head, args, &mut bindings.slots) {
                let all_guards_pass = clause.guards.iter().all(|g| {
                    matches!(eval_expr(g, args, &bindings.slots, env),
                             Some(v) if term_as_bool(&v) == Some(true))
                });
                if all_guards_pass {
                    let mut actions = TraceActions::default();
                    let message =
                        eval_trace_body(&clause.result, args, &bindings.slots, env, &mut actions);
                    return TraceMatchResult {
                        message: Some(message),
                        actions,
                    };
                }
            }
        }
        TraceMatchResult {
            message: None,
            actions: TraceActions::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Compile dialect (ETS vs TRACE)
// ---------------------------------------------------------------------------
//
// OTP compiles match specs under a "dialect" flag (`DCOMP_TABLE` vs
// `DCOMP_TRACE`, `erl_db_util.h`): the trace special forms (`message`,
// `return_trace`, `exception_trace`, `silent`, `caller`, `enable_trace`, ...)
// are legal ONLY when `cflags & DCOMP_TRACE`, and the ETS-only forms differ in
// turn. Trace targets further narrow the permitted special forms: receive
// events get the base trace dialect, send events also get process-trace
// operations, and call/on-load patterns additionally get call-only forms.
// DREAM threads that dialect through a thread-local cell for the duration of
// one (synchronous, single-threaded) compile so the recursive
// `compile_expr` / `compile_expr_call` helpers do not each need an extra
// parameter. The flag is saved/restored by [`with_trace_dialect`] so nested or
// re-entrant compiles stay correct.

thread_local! {
    /// The active trace target, or `None` for the ETS table dialect.
    static TRACE_DIALECT: std::cell::Cell<Option<dreamvm_bif_traits::TraceMatchSpecTarget>> =
        const { std::cell::Cell::new(None) };
}

struct TraceDialectGuard {
    previous: Option<dreamvm_bif_traits::TraceMatchSpecTarget>,
}

impl TraceDialectGuard {
    fn enter(target: dreamvm_bif_traits::TraceMatchSpecTarget) -> Self {
        let previous = TRACE_DIALECT.with(|dialect| dialect.replace(Some(target)));
        Self { previous }
    }
}

impl Drop for TraceDialectGuard {
    fn drop(&mut self) {
        TRACE_DIALECT.with(|dialect| dialect.set(self.previous));
    }
}

/// Run `f` with the trace dialect active, restoring the previous flag after.
fn with_trace_dialect<T>(
    target: dreamvm_bif_traits::TraceMatchSpecTarget,
    f: impl FnOnce() -> T,
) -> T {
    let _dialect = TraceDialectGuard::enter(target);
    f()
}

/// Whether the trace dialect is active for the current compile.
fn trace_dialect() -> bool {
    trace_compile_target().is_some()
}

fn trace_compile_target() -> Option<dreamvm_bif_traits::TraceMatchSpecTarget> {
    TRACE_DIALECT.with(std::cell::Cell::get)
}

/// Whether this trace target permits process-trace operations.
fn trace_operations_allowed() -> bool {
    matches!(
        trace_compile_target(),
        Some(
            dreamvm_bif_traits::TraceMatchSpecTarget::Call
                | dreamvm_bif_traits::TraceMatchSpecTarget::Send
        )
    )
}

/// Whether this trace target permits call-only inspection forms.
fn call_trace_operations_allowed() -> bool {
    matches!(
        trace_compile_target(),
        Some(dreamvm_bif_traits::TraceMatchSpecTarget::Call)
    )
}

/// Compile a trace-dialect match specification (`erlang:trace_pattern/3,4`).
///
/// Identical to [`compile_match_spec`] except the trace special forms
/// (`{message, X}`, `{return_trace}`, `{exception_trace}`, `{silent, Bool}`)
/// are accepted in body position. This public entry selects OTP's function
/// trace dialect, which also serves `erlang:match_spec_test/3`; runtime
/// validation narrows event patterns to their target-specific dialect. Run the
/// result with [`MatchSpec::run_trace`].
///
/// # Errors
///
/// Returns [`MatchSpecCompileError::Invalid`] for malformed source and
/// [`MatchSpecCompileError::SystemLimit`] at the recursion safety bound.
pub fn compile_trace_match_spec(spec: &Term) -> Result<MatchSpec, MatchSpecCompileError> {
    compile_trace_match_spec_for_target(spec, dreamvm_bif_traits::TraceMatchSpecTarget::Call)
}

fn compile_trace_match_spec_for_target(
    spec: &Term,
    target: dreamvm_bif_traits::TraceMatchSpecTarget,
) -> Result<MatchSpec, MatchSpecCompileError> {
    with_trace_dialect(target, || compile_match_spec(spec))
}

/// Validate trace-pattern source through the sole match-spec compiler.
///
/// Runtime assembly passes this function through the process-aware BIF
/// context. That keeps `trace_pattern` publication below the interpreter while
/// preserving one compiler authority and the workspace layer DAG.
#[doc(hidden)]
pub fn validate_trace_match_spec(
    spec: &Term,
    target: dreamvm_bif_traits::TraceMatchSpecTarget,
) -> Result<(), dreamvm_bif_traits::TraceMatchSpecValidationError> {
    compile_trace_match_spec_for_target(spec, target)
        .map(|_| ())
        .map_err(|error| {
            if error.is_system_limit() {
                dreamvm_bif_traits::TraceMatchSpecValidationError::SystemLimit
            } else {
                dreamvm_bif_traits::TraceMatchSpecValidationError::Invalid
            }
        })
}

// ---------------------------------------------------------------------------
// compile_match_spec
// ---------------------------------------------------------------------------

/// Compile a match specification from the BEAM term representation.
///
/// The input `spec` is a BEAM list of clauses: `[{Head, Guards, Body}]`.
///
/// # Errors
///
/// Returns [`MatchSpecCompileError::Invalid`] when the spec is not a list, a
/// clause is not a 3-tuple, or a head, guard, or body expression is malformed.
/// Returns [`MatchSpecCompileError::SystemLimit`] when recursive compilation
/// crosses the native-stack safety bound.
pub fn compile_match_spec(spec: &Term) -> Result<MatchSpec, MatchSpecCompileError> {
    let clauses_raw = term_to_list(spec).ok_or("match spec must be a list")?;
    let mut clauses = Vec::with_capacity(clauses_raw.len());
    let mut binding_count = 0;
    for (i, clause) in clauses_raw.into_iter().enumerate() {
        let ReprView::Tuple(elems) = clause.view() else {
            return Err(format!("clause {i}: must be a 3-tuple {{Head, Guards, Body}}").into());
        };
        if elems.len() != 3 {
            return Err(format!(
                "clause {i}: match-spec clause must be a 3-tuple, got arity {}",
                elems.len()
            )
            .into());
        }
        let head = compile_pattern(&elems[0])
            .map_err(|error| error.with_context(|| format!("clause {i} head")))?;
        binding_count = binding_count.max(binding_count_for_pattern(&head));
        // Collect the set of variables bound by this clause's head.  Used
        // below to detect unbound variable references in guards and body.
        //
        // OTP: `dmc_variable` (erl_db_util.c:4651) raises a compile-time
        // error when `n >= heap->vars_used || !heap->vars[n].is_bound`.
        // DREAM mirrors this check here before the guards/body are accepted.
        let bound = bound_vars_in_pattern(&head);
        let guard_list =
            term_to_list(&elems[1]).ok_or_else(|| format!("clause {i}: guards must be a list"))?;
        let mut guards = Vec::with_capacity(guard_list.len());
        // Each guard element is an EXPRESSION (a bare `true`, `'$1'`, or
        // `{const, V}` is legal); evaluation applies matchTrue (see
        // `MatchSpec::run`). OTP: `compile_guard_expr` (erl_db_util.c:5663)
        // runs `dmc_expr` on every guard-list element and pushes `matchTrue`
        // after each (line 5690).
        for g in guard_list {
            let guard = compile_expr(&g)
                .map_err(|error| error.with_context(|| format!("clause {i} guard")))?;
            check_expr_vars(&guard, &bound)
                .map_err(|error| error.with_context(|| format!("clause {i} guard")))?;
            guards.push(guard);
        }
        // OTP: match-spec body is `[Expr]` -- a list of expressions; the value
        // of the LAST expression is returned.  Most real specs use a
        // single-element list like `['$_']` or `['$2']`.
        //
        // Source: erl_db_util.c::compile_guard_expr -- iterates the body list,
        // emits matchWaste for all but the last element, then emits matchReturn
        // for the last.
        //
        // For backwards compatibility with callers that pass a bare Expr (not a
        // list), we also keep the bare-Expr path working.
        let result = compile_body(&elems[2])
            .map_err(|error| error.with_context(|| format!("clause {i} body")))?;
        check_expr_vars(&result, &bound)
            .map_err(|error| error.with_context(|| format!("clause {i} body")))?;
        clauses.push(MatchSpecClause {
            head,
            guards,
            result,
        });
    }
    Ok(MatchSpec {
        clauses,
        binding_count,
    })
}

/// Maximum distinct specs memoized per scheduler thread. Small: real callers
/// (Phoenix.Registry / PubSub, mnesia) reuse a handful of specs in tight loops;
/// the cap bounds a pathological caller that builds unique specs forever.
const SPEC_CACHE_CAP: usize = 16;

thread_local! {
    /// Per-scheduler compiled-spec memo for [`compile_match_spec_cached`].
    ///
    /// ETS stores the SOURCE spec term, not a compiled program, so `select` /
    /// `match` re-parse it on every call. Once the keyed fast path removed the
    /// O(n) scan, that re-parse became a large share of a keyed query's cost.
    /// This memo is the attempt to amortize it: MRU-ordered (hot spec at the
    /// back), keyed by STRUCTURAL spec equality (`Term: PartialEq`).
    ///
    /// # What it actually delivers, on the pattern it was built for
    ///
    /// It does not currently pay for itself on a small spec. Release build,
    /// medians of three runs, `benches/ets_ops.rs` `match_spec` group, over the
    /// Phoenix.Registry-shaped keyed spec that group uses:
    ///
    ///   compile_only         157 ns   a full re-parse
    ///   cached_compile_only  193 ns   a warm hit on this memo
    ///   keyed_select         434 ns   `select/2` end to end
    ///   lookup_floor         159 ns   `lookup/2`, the spec-free floor
    ///
    /// A hit costs 36 ns MORE than simply recompiling. The re-parse it replaces
    /// is real -- 157 ns is 36% of the 434 ns keyed query, and 57% of the 275 ns
    /// that query spends above the spec-free floor -- but this memo does not
    /// remove it, it adds to it. The hit path walks the cache comparing an
    /// `OffHeapTerm` key against the spec by structural term equality, then
    /// promotes the entry with a `Vec::remove` plus `push`; on a spec this small
    /// one such compare and the vector churn already outweigh the whole parse.
    /// Cache occupancy is not the variable: MRU means `rposition` finds the hot
    /// spec on its first compare whether the cache holds 1 entry or 16.
    ///
    /// The measurement is honest about the workload it names, not a strawman:
    /// the bench's spec IS the Phoenix.Registry / mnesia hot pattern this cache
    /// cites as its motivation. A larger spec would move the balance, since the
    /// parse grows with the spec while the compare grows with it too. Whether
    /// the memo should be reshaped (identity-keyed rather than
    /// structural-equality-keyed, or dropped for specs below a size threshold)
    /// is a design question these four numbers open and do not settle, and it is
    /// deliberately left open here rather than decided on one bench. What is
    /// settled is that the doc must not claim a saving the bars do not show.
    ///
    /// Correctness: `compile_match_spec` is a pure function of the spec term
    /// (the caller pid and keypos enter LATER, at the call site), so returning a
    /// program compiled from a structurally-equal spec is identical to a fresh
    /// compile -- and a miss always falls through to one. The only failure mode
    /// would be a false hit, which a correct structural `==` (the same equality
    /// ETS keys on) precludes.
    ///
    /// Move-safety: the key is an [`OffHeapTerm`] -- the spec `detach`ed into the
    /// table-owned off-heap arena, the SAME primitive ETS / persistent_term use
    /// so a stored term survives a process GC that relocates or reclaims the
    /// process heap. The program is then compiled FROM the off-heap key, so its
    /// `Literal` clones share only off-heap cells the cache entry keeps alive.
    /// Sound under both collector flips (a plain `clone` is NOT: under the moving
    /// flip it word-copies process-heap cells that the next GC frees -- the
    /// `detach` is what escapes that).
    ///
    /// Thread-local => no lock and no cross-scheduler contention on the hot read
    /// path; a spec is compiled at most once per scheduler that observes it.
    static SPEC_CACHE: RefCell<Vec<(OffHeapTerm, Rc<MatchSpec>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Compile a match spec, memoized in a scheduler-thread-local cache.
///
/// A drop-in, behaviour-identical alternative to [`compile_match_spec`] that
/// returns a shared [`Rc<MatchSpec>`]: the parse is meant to be amortized across
/// repeated identical specs (the Phoenix.Registry / mnesia hot pattern). A cache
/// miss compiles exactly as [`compile_match_spec`] would; a hit returns a
/// program compiled from a structurally-equal spec, which is the same program.
///
/// Measured, a hit is currently slower than a fresh compile on a small spec --
/// see the `SPEC_CACHE` doc comment for the numbers and why.
///
/// # Errors
///
/// On a cache miss, returns whatever [`compile_match_spec`] returns: the
/// spec is not a list, a clause is not a 3-tuple, or a head, guard, or body
/// expression fails to compile. A cache hit cannot fail -- see the
/// correctness note above.
pub fn compile_match_spec_cached(spec: &Term) -> Result<Rc<MatchSpec>, MatchSpecCompileError> {
    // Structural hit: return the memoized program and promote it to MRU.
    let hit = SPEC_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        cache.iter().rposition(|(k, _)| k == spec).map(|idx| {
            let entry = cache.remove(idx);
            let ms = Rc::clone(&entry.1);
            cache.push(entry);
            ms
        })
    });
    if let Some(ms) = hit {
        return Ok(ms);
    }
    // Miss: detach the spec into the table-owned off-heap arena (durable across a
    // process GC under BOTH collector flips -- the primitive ETS storage uses),
    // then compile FROM that copy so the program's literals share only off-heap
    // cells the cache entry keeps alive (see `SPEC_CACHE`).
    let key = OffHeapTerm::detach(spec);
    let ms = Rc::new(compile_match_spec(key.as_term())?);
    SPEC_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() >= SPEC_CACHE_CAP {
            cache.remove(0);
        }
        cache.push((key, Rc::clone(&ms)));
    });
    Ok(ms)
}

// ---------------------------------------------------------------------------
// Pattern compilation
// ---------------------------------------------------------------------------

fn compile_pattern(t: &Term) -> CompileResult<Pattern> {
    let _depth = CompileDepth::enter()?;
    match t.view() {
        ReprView::Atom(a) => {
            let name = a.atom().as_str();
            if name == "_" {
                Ok(Pattern::Wildcard)
            } else if let Some(n) = parse_dollar_var(name) {
                Ok(Pattern::Variable(n))
            } else {
                Ok(Pattern::Literal(t.clone()))
            }
        }
        ReprView::Tuple(elems) => {
            let pats: Result<Vec<_>, _> = elems.iter().map(compile_pattern).collect();
            Ok(Pattern::Tuple(pats?))
        }
        // List cons cell `[Head | Tail]` -- a head/tail pattern. Both sides
        // are compiled recursively so `'$N'` elements bind. The empty list
        // `[]` (Repr::Nil) falls through to the literal arm below (matches
        // exactly the empty list).
        ReprView::Cons(cell_h, cell_t) => {
            let head = compile_pattern(cell_h)?;
            let tail = compile_pattern(cell_t)?;
            Ok(Pattern::Cons(Box::new(head), Box::new(tail)))
        }
        // Map pattern `#{K => P, ...}` -- a subset match. Each key must be a
        // ground term: a `'$N'` variable or `'_'` wildcard in key position is
        // a compile error (OTP erl_db_util.c:1790). Each value is a
        // sub-pattern. Both Repr::Map (sorted) and Repr::HamtMap (large) are
        // handled; the entry order is irrelevant to a subset match.
        ReprView::Map(sm) => compile_map_pattern(sm.iter().map(|(k, v)| (k.clone(), v.clone()))),
        ReprView::HamtMap(hamt) => {
            compile_map_pattern(hamt.iter().map(|(k, v)| (k.clone(), v.clone())))
        }
        _ => Ok(Pattern::Literal(t.clone())),
    }
}

/// Compile the key/value entries of a map head pattern.
///
/// Rejects a `'$N'` variable or `'_'` wildcard in key position (OTP:
/// "Variable found in map key." / "Underscore found in map key.",
/// `erl_db_util.c:1790`); values are compiled as sub-patterns.
fn compile_map_pattern(entries: impl Iterator<Item = (Term, Term)>) -> CompileResult<Pattern> {
    let mut pairs = Vec::new();
    for (k, v) in entries {
        if let Some(name) = atom_name(&k) {
            if name == "_" {
                return Err("Underscore found in map key.".into());
            }
            if parse_dollar_var(name).is_some() {
                return Err("Variable found in map key.".into());
            }
        }
        pairs.push((k, compile_pattern(&v)?));
    }
    Ok(Pattern::Map(pairs))
}

// ---------------------------------------------------------------------------
// Guard compilation
// ---------------------------------------------------------------------------

/// The compile error a match spec nested past [`MAX_COMPILE_DEPTH`] produces.
///
/// Worded after OTP's own message so a reader who greps either source finds
/// both. `erlang:match_spec_test/3` surfaces it as an ordinary compile error.
const EXCESSIVE_NESTING: &str = "Excessive nesting; system limit reached";

/// A match-spec compilation failure.
///
/// Invalid source maps to `badarg` at the ETS BIF boundary. Excessive native
/// stack demand is distinct because OTP's `dmc_expr` reports `SYSTEM_LIMIT`
/// when its stack guard fires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchSpecCompileError {
    /// The source is not a valid match specification.
    Invalid(String),
    /// Recursive compilation crossed the native-stack safety bound.
    SystemLimit,
}

impl MatchSpecCompileError {
    /// The compiler diagnostic used by `erlang:match_spec_test/3`.
    pub fn message(&self) -> &str {
        match self {
            Self::Invalid(message) => message,
            Self::SystemLimit => EXCESSIVE_NESTING,
        }
    }

    /// Whether this failure is the native-stack resource boundary.
    pub fn is_system_limit(&self) -> bool {
        matches!(self, Self::SystemLimit)
    }

    fn with_context(self, context: impl FnOnce() -> String) -> Self {
        match self {
            Self::Invalid(message) => Self::Invalid(format!("{}: {message}", context())),
            Self::SystemLimit => Self::SystemLimit,
        }
    }
}

impl std::fmt::Display for MatchSpecCompileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for MatchSpecCompileError {}

impl From<String> for MatchSpecCompileError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl From<&str> for MatchSpecCompileError {
    fn from(message: &str) -> Self {
        Self::Invalid(message.to_string())
    }
}

type CompileResult<T> = Result<T, MatchSpecCompileError>;

/// How deep a match spec may nest before compilation refuses it.
///
/// `compile_guard` and `compile_expr` call each other once per nesting level,
/// so an unbounded spec runs the scheduler thread out of its native stack and
/// aborts the OS process. OTP 29.0.5 probes remaining C-stack headroom in
/// `dmc_expr` (`erts/emulator/beam/erl_db_util.c`, the
/// `stack_guard(context->stack_limit)` arm) and answers `SYSTEM_LIMIT` with
/// "Excessive nesting". DREAM uses an explicit depth because the recursive
/// compiler frames are bounded. A nested boolean expression alternates
/// `compile_expr` and `compile_guard` and is the largest measured recursive
/// path. The bound accepts OTP's 100-level regression while retaining ample
/// headroom on DREAM's 16 MiB debug and release scheduler stacks.
pub(crate) const MAX_COMPILE_DEPTH: u32 = 256;

thread_local! {
    static COMPILE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// One level of match-spec compilation recursion, released on any exit path.
///
/// Compilation returns `Err` from many branches, so the decrement belongs to
/// a drop guard rather than to each branch.
struct CompileDepth;

impl CompileDepth {
    fn enter() -> CompileResult<Self> {
        COMPILE_DEPTH.with(|depth| {
            let next = depth
                .get()
                .checked_add(1)
                .ok_or(MatchSpecCompileError::SystemLimit)?;
            if next > MAX_COMPILE_DEPTH {
                return Err(MatchSpecCompileError::SystemLimit);
            }
            depth.set(next);
            Ok(Self)
        })
    }
}

impl Drop for CompileDepth {
    fn drop(&mut self) {
        COMPILE_DEPTH.with(|depth| {
            let current = depth.get();
            debug_assert!(current > 0, "compile-depth guard underflow");
            depth.set(current.saturating_sub(1));
        });
    }
}

fn compile_guard(t: &Term) -> CompileResult<Guard> {
    let _depth = CompileDepth::enter()?;
    let ReprView::Tuple(elems) = t.view() else {
        return Err(format!("guard must be a tuple, got {:?}", t).into());
    };
    if elems.is_empty() {
        return Err("guard tuple is empty".into());
    }
    let op = atom_name(&elems[0]).ok_or_else(|| "guard operator must be an atom".to_string())?;
    match op {
        "==" | "=:=" => {
            check_arity(elems, 3, op)?;
            let a = compile_expr(&elems[1])?;
            let b = compile_expr(&elems[2])?;
            if op == "==" {
                Ok(Guard::Eq(a, b))
            } else {
                Ok(Guard::ExactEq(a, b))
            }
        }
        "/=" | "=/=" => {
            check_arity(elems, 3, op)?;
            let a = compile_expr(&elems[1])?;
            let b = compile_expr(&elems[2])?;
            if op == "/=" {
                Ok(Guard::Ne(a, b))
            } else {
                Ok(Guard::ExactNe(a, b))
            }
        }
        "<" => {
            check_arity(elems, 3, op)?;
            Ok(Guard::Lt(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        ">" => {
            check_arity(elems, 3, op)?;
            Ok(Guard::Gt(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        "=<" => {
            check_arity(elems, 3, op)?;
            Ok(Guard::Le(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        ">=" => {
            check_arity(elems, 3, op)?;
            Ok(Guard::Ge(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        // `is_integer` has TWO guard_tab[] entries: arity-1 (the type test)
        // and arity-3 (the range form `is_integer_3`, erl_db_util.c:592).
        "is_integer" => match elems.len() {
            2 => Ok(Guard::IsInteger(compile_expr(&elems[1])?)),
            4 => Ok(Guard::IsIntegerRange(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
                compile_expr(&elems[3])?,
            )),
            other => Err(format!("'is_integer' requires 2 or 4 elements but got {other}").into()),
        },
        "is_atom" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsAtom(compile_expr(&elems[1])?))
        }
        "is_bitstring" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsBitstring(compile_expr(&elems[1])?))
        }
        "is_float" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsFloat(compile_expr(&elems[1])?))
        }
        "is_list" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsList(compile_expr(&elems[1])?))
        }
        "is_tuple" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsTuple(compile_expr(&elems[1])?))
        }
        "is_binary" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsBinary(compile_expr(&elems[1])?))
        }
        "is_pid" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsPid(compile_expr(&elems[1])?))
        }
        "is_number" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsNumber(compile_expr(&elems[1])?))
        }
        // Type tests added to guard_tab[] -- OTP erl_db_util.c line 572.
        "is_reference" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsReference(compile_expr(&elems[1])?))
        }
        "is_port" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsPort(compile_expr(&elems[1])?))
        }
        "is_function" => match elems.len() {
            2 => Ok(Guard::IsFunction(compile_expr(&elems[1])?)),
            3 => Ok(Guard::IsFunctionArity(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            )),
            other => Err(format!("'is_function' requires 2 or 3 elements but got {other}").into()),
        },
        "is_record" => {
            // ONLY the 4-element form {is_record, E, Tag, Size} is legal:
            // guard_tab[] carries the arity-3 entry alone (erl_db_util.c
            // line 671). The 3-element form is rejected here -> badarg from
            // select, matching OTP (match_spec_test: "Function is_record/2
            // does_not_exist.") -- even though the call form
            // erlang:is_record/2 exists. All three arguments are runtime
            // expressions (a variable Tag or computed Size is legal).
            // Verified live against OTP 29.0.5.
            check_arity(elems, 4, op)?;
            Ok(Guard::IsRecord(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
                compile_expr(&elems[3])?,
            ))
        }
        "is_map" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsMap(compile_expr(&elems[1])?))
        }
        "is_map_key" => {
            // {is_map_key, Key, MapExpr} -- true iff MapExpr is a map
            // containing Key.
            // OTP: guard_tab[] am_is_map_key / is_map_key_2.
            check_arity(elems, 3, op)?;
            Ok(Guard::IsMapKey(
                compile_expr(&elems[1])?,
                compile_expr(&elems[2])?,
            ))
        }
        "is_boolean" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::IsBoolean(compile_expr(&elems[1])?))
        }
        // Logical operators take EXPRESSION operands (a bare `'$1'` or a
        // literal `5` compiles fine); boolean-ness is checked at eval time.
        // OTP: dmc_and/dmc_or (erl_db_util.c:4701/4730) run dmc_expr on every
        // operand; not/xor are guard_tab[] BIFs (not_1/xor_2, lines 946-957)
        // whose args go through the generic dmc_fun expression path.
        "not" => {
            check_arity(elems, 2, op)?;
            Ok(Guard::Not(Box::new(compile_expr(&elems[1])?)))
        }
        // Variadic: 1+ operands. Zero operands is a compile error (OTP:
        // "Special form 'and' called without arguments", dmc_and/dmc_or
        // `a < 2` check; probed badarg on 29.0.5).
        "and" | "or" => {
            if elems.len() < 2 {
                return Err(format!("special form '{op}' called without arguments").into());
            }
            let operands: Vec<Expr> = elems[1..]
                .iter()
                .map(compile_expr)
                .collect::<Result<_, _>>()?;
            if op == "and" {
                Ok(Guard::And(operands))
            } else {
                Ok(Guard::Or(operands))
            }
        }
        // xor: OTP guard_tab[] am_xor / xor_2 -- a plain arity-2 BIF, so
        // exactly two operands (probed: {'xor',true,false,false} is badarg).
        "xor" => {
            check_arity(elems, 3, op)?;
            Ok(Guard::Xor(
                Box::new(compile_expr(&elems[1])?),
                Box::new(compile_expr(&elems[2])?),
            ))
        }
        other => Err(format!(
            "unsupported boolean guard form '{other}'; OTP erl_db_util.c \
             guard_tab[] lists the full legal set. Supported here: ==, /=, \
             =:=, =/=, <, >, =<, >=, is_integer, is_integer/3, is_atom, \
             is_float, is_list, is_tuple, is_binary, is_bitstring, is_pid, \
             is_number, is_reference, is_port, is_function, is_record, \
             is_map, is_map_key, is_boolean, not, and, or, xor."
        )
        .into()),
    }
}

// ---------------------------------------------------------------------------
// Result expression compilation
// ---------------------------------------------------------------------------

fn compile_expr(t: &Term) -> CompileResult<Expr> {
    let _depth = CompileDepth::enter()?;
    match t.view() {
        ReprView::Atom(a) => {
            let name = a.atom().as_str();
            if name == "$_" {
                Ok(Expr::MatchedObject)
            } else if name == "$$" {
                Ok(Expr::AllVars)
            } else if let Some(n) = parse_dollar_var(name) {
                Ok(Expr::Var(n))
            } else {
                Ok(Expr::Literal(t.clone()))
            }
        }
        ReprView::Tuple(elems) => {
            // Match-spec EXPR position is strict, mirroring OTP's `dmc_expr`
            // tuple branching (`erts/emulator/beam/erl_db_util.c`, the
            // `TAG_PRIMARY_BOXED` / `is_tuple` arm). Exactly three shapes are
            // legal; anything else is `badarg`:
            //
            //   1. `{{E1, E2, ...}}` -- an arity-1 tuple whose sole element is
            //      itself a tuple: the constant/expression tuple CONSTRUCTOR.
            //      OTP: `p[0] == make_arityval(1) && is_tuple(p[1])` ->
            //      `dmc_tuple`. The error message is literally "tuples are
            //      written {{ ... }}". Phoenix.Tracker's `not_in/2` relies on
            //      it: `{rep}` (rep a `{name, vsn}` tuple) compiles to the
            //      constant tuple value `{name, vsn}`.
            //
            //   2. `{Fun, Args...}` -- an arity >= 1 tuple led by an atom that
            //      is NOT a `$N` variable: a function/BIF call. OTP:
            //      `arityval(*p) >= 1 && is_atom(p[1]) && !db_is_variable(p[1])`
            //      -> `dmc_fun`. DREAM supports the BIF set in guard_tab[].
            //
            //   3. Anything else (a bare `{E1, E2}` with no double brace, a
            //      tuple led by a `$N` variable, etc.) -> `badarg`. OTP:
            //      "%T is neither a function call, nor a tuple (tuples are
            //      written {{ ... }})." Accepting it (the old lenient
            //      element-wise path) silently returned a different shape than
            //      OTP for a spec missing its double brace -- the
            //      "passes while reality is broken" anti-pattern.
            if elems.len() == 1
                && let ReprView::Tuple(inner) = elems[0].view()
            {
                let sub: Result<Vec<_>, _> = inner.iter().map(compile_expr).collect();
                return Ok(Expr::Tuple(sub?));
            }
            // Function call forms: `{Op, Args...}`. Op must be a non-variable atom.
            // OTP: dmc_fun in erl_db_util.c handles all guard_tab[] entries.
            if !elems.is_empty()
                && let Some(op) = atom_name(&elems[0])
            {
                // Guard that the first element is not a $N variable.
                if parse_dollar_var(op).is_none() {
                    return compile_expr_call(op, &elems[1..], t);
                }
            }
            Err(format!(
                "{:?} is neither a function call nor a tuple in expr position \
                 (tuples are written {{{{ ... }}}}); OTP erl_db_util.c::dmc_expr \
                 rejects a bare tuple here",
                t
            )
            .into())
        }
        // A LIST is `dmc_list` (erl_db_util.c:4269, dispatched from dmc_expr
        // at line 5610): compile CAR and CDR recursively as expressions so
        // a `'$N'` element substitutes its bound value (not the literal atom),
        // and an OTP-illegal element fails to compile (-> badarg). Proper
        // lists nest cons cells down to a `Repr::Nil` literal; improper lists
        // end in any other tail expression.
        ReprView::Cons(cell_h, cell_t) => {
            let head = compile_expr(cell_h)?;
            let tail = compile_expr(cell_t)?;
            Ok(Expr::List(Box::new(head), Box::new(tail)))
        }
        // Map constructor `#{K => V, ...}` in expression position: BOTH key and
        // value are full expressions (dmc_map, erl_db_util.c:4411). Unlike a
        // head pattern, a variable key is legal here. Both Repr::Map and
        // Repr::HamtMap are handled.
        ReprView::Map(sm) => compile_map_expr(sm.iter().map(|(k, v)| (k.clone(), v.clone()))),
        ReprView::HamtMap(hamt) => {
            compile_map_expr(hamt.iter().map(|(k, v)| (k.clone(), v.clone())))
        }
        _ => Ok(Expr::Literal(t.clone())),
    }
}

/// Compile the key/value entries of a map constructor expression. Both the key
/// and the value of each entry are full expressions (OTP `dmc_map`).
fn compile_map_expr(entries: impl Iterator<Item = (Term, Term)>) -> CompileResult<Expr> {
    let mut pairs = Vec::new();
    for (k, v) in entries {
        pairs.push((compile_expr(&k)?, compile_expr(&v)?));
    }
    Ok(Expr::Map(pairs))
}

// ---------------------------------------------------------------------------
// Expression call compilation (guard_tab[] BIF set)
// ---------------------------------------------------------------------------

/// Compile a function-call form `{Op, Args...}` in expression position.
///
/// Covers the full BIF set listed in OTP's `guard_tab[]`
/// (`erl_db_util.c` line 572). Returns `Err` for unrecognised ops or
/// wrong arity; the caller wraps it in the appropriate `Expr` variant.
///
/// OTP source: `dmc_fun` in `erl_db_util.c` -- looks up the atom in
/// `guard_tab[]` and routes to the corresponding compile step.
fn compile_expr_call(op: &str, args: &[Term], full_term: &Term) -> CompileResult<Expr> {
    match (op, args.len()) {
        // `{const, Value}` -- an explicit constant in guard/body position.
        //
        // OTP: `erl_db_util.c::dmc_expr` handles `{const, Value}` as a
        // "constant wrapper" that forces the value to be treated as a literal
        // rather than as a function call or further-compiled expression. This
        // is used by Phoenix.Tracker.State's CRDT match-spec guards to embed
        // runtime values (e.g. `{:"/=", :"$1", {:const, local_replica}}`
        // where `local_replica` is a `{node, vsn}` tuple) -- without `const`,
        // the runtime tuple would be misinterpreted at compile time as a
        // function-call form.
        //
        // OTP source: `erl_db_util.c::dmc_expr` -- the `{const, Expr}` arm
        // emits `matchPushC` (push-constant) + `matchReturn`.
        ("const", 1) => Ok(Expr::Literal(args[0].clone())),
        // --- arithmetic ---
        ("+", 2) => Ok(Expr::Add(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("-", 2) => Ok(Expr::Sub(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("*", 2) => Ok(Expr::Mul(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("/", 2) => Ok(Expr::FDiv(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("div", 2) => Ok(Expr::IDiv(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("rem", 2) => Ok(Expr::Rem(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("+", 1) => Ok(Expr::UnaryPlus(Box::new(compile_expr(&args[0])?))),
        ("-", 1) => Ok(Expr::UnaryMinus(Box::new(compile_expr(&args[0])?))),
        // --- bitwise ---
        ("band", 2) => Ok(Expr::BAnd(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("bor", 2) => Ok(Expr::BOr(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("bxor", 2) => Ok(Expr::BXor(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("bnot", 1) => Ok(Expr::BNot(Box::new(compile_expr(&args[0])?))),
        ("bsl", 2) => Ok(Expr::BSl(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("bsr", 2) => Ok(Expr::BSr(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        // --- BIF guard calls ---
        ("abs", 1) => Ok(Expr::Abs(Box::new(compile_expr(&args[0])?))),
        ("float", 1) => Ok(Expr::Float(Box::new(compile_expr(&args[0])?))),
        ("round", 1) => Ok(Expr::Round(Box::new(compile_expr(&args[0])?))),
        ("trunc", 1) => Ok(Expr::Trunc(Box::new(compile_expr(&args[0])?))),
        ("ceil", 1) => Ok(Expr::Ceil(Box::new(compile_expr(&args[0])?))),
        ("floor", 1) => Ok(Expr::Floor(Box::new(compile_expr(&args[0])?))),
        ("hd", 1) => Ok(Expr::Hd(Box::new(compile_expr(&args[0])?))),
        ("tl", 1) => Ok(Expr::Tl(Box::new(compile_expr(&args[0])?))),
        ("length", 1) => Ok(Expr::Length(Box::new(compile_expr(&args[0])?))),
        ("size", 1) => Ok(Expr::Size(Box::new(compile_expr(&args[0])?))),
        ("tuple_size", 1) => Ok(Expr::TupleSize(Box::new(compile_expr(&args[0])?))),
        ("byte_size", 1) => Ok(Expr::ByteSize(Box::new(compile_expr(&args[0])?))),
        ("bit_size", 1) => Ok(Expr::BitSize(Box::new(compile_expr(&args[0])?))),
        ("map_size", 1) => Ok(Expr::MapSize(Box::new(compile_expr(&args[0])?))),
        // `{element, N, E}` -- N must be a positive integer literal.
        // OTP: element_2 / dmc_fun. N is 1-based; 0 or negative is badarg at
        // eval time (we catch it then, matching OTP's runtime-not-compile-time
        // check).
        ("element", 2) => {
            let ReprView::Int(n) = args[0].view() else {
                return Err(format!(
                    "element/2: first argument must be an integer literal, got {:?}",
                    args[0]
                )
                .into());
            };
            let n = n as usize;
            Ok(Expr::Element(n, Box::new(compile_expr(&args[1])?)))
        }
        // --- value-producing guard_tab[] BIFs (this chunk) ---
        // `{map_get, Key, Map}` -- erl_map.c::map_get_2. Key + Map are runtime
        // expressions; eval guard-fails on non-map (badmap) or missing key
        // (badkey).
        ("map_get", 2) => Ok(Expr::MapGet(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        // `{node}` -- node/0 (local node sysname, from the running process).
        ("node", 0) => Ok(Expr::NodeSelf),
        // `{node, E}` -- node/1 (the node atom inside a pid/port/ref).
        ("node", 1) => Ok(Expr::Node(Box::new(compile_expr(&args[0])?))),
        // `{self}` -- the running process's pid (dmc_self special form).
        ("self", 0) => Ok(Expr::SelfPid),
        // `{min, A, B}` / `{max, A, B}` -- term-order min/max (erl_bif_guard.c).
        ("min", 2) => Ok(Expr::Min(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("max", 2) => Ok(Expr::Max(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        // `{binary_part, Bin, PosLen}` / `{binary_part, Bin, Pos, Len}`.
        ("binary_part", 2) => Ok(Expr::BinaryPart2(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
        )),
        ("binary_part", 3) => Ok(Expr::BinaryPart3(
            Box::new(compile_expr(&args[0])?),
            Box::new(compile_expr(&args[1])?),
            Box::new(compile_expr(&args[2])?),
        )),
        // --- short-circuit special forms: andalso / orelse ---
        //
        // Expr variants (not BoolGuard) because the LAST operand's value
        // flows through unchecked (probed on OTP 29.0.5: body
        // [{'andalso',true,5}] -> 5 per row). Variadic with 1+ operands;
        // zero operands is a compile error ("Special form 'andalso' called
        // without arguments", dmc_andalso/dmc_orelse `a < 2` check).
        // `andthen` is the OTP synonym for `andalso` (dmc_fun, line 5482).
        ("andalso" | "andthen" | "orelse", n) => {
            if n < 1 {
                return Err(format!("special form '{op}' called without arguments").into());
            }
            let operands: Vec<Expr> = args.iter().map(compile_expr).collect::<Result<_, _>>()?;
            if op == "orelse" {
                Ok(Expr::OrElse(operands))
            } else {
                Ok(Expr::AndAlso(operands))
            }
        }
        // --- boolean guard forms, body-legal per OTP's DBIF_ALL ---
        //
        // Every guard_tab[] BIF carries DBIF_ALL (erl_db_util.c lines
        // 572-975), so the type tests, comparisons, and logical operators
        // are legal in body/operand position and return booleans
        // (`[{is_record,'$1',foo,3}]` as a select body yields
        // [false,false,true] on OTP 29.0.5). The and/or special forms
        // compile context-free in dmc_fun (line 5460), so they are
        // body-legal too. Delegate to compile_guard -- one home for arity
        // rules and operand compilation -- and wrap in Expr::BoolGuard so
        // eval_expr reuses the SAME eval_guard arms.
        //
        // Matching on the op name alone (any arity) keeps compile_guard the
        // single authority on per-op arity errors.
        (
            "==" | "/=" | "=:=" | "=/=" | "<" | ">" | "=<" | ">=" | "is_integer" | "is_atom"
            | "is_bitstring" | "is_float" | "is_list" | "is_tuple" | "is_binary" | "is_pid"
            | "is_number" | "is_reference" | "is_port" | "is_function" | "is_record" | "is_map"
            | "is_map_key" | "is_boolean" | "not" | "and" | "or" | "xor",
            _,
        ) => Ok(Expr::BoolGuard(Box::new(compile_guard(full_term)?))),

        // Trace-dialect special forms.
        //
        // Legal only when compiling for tracing; in the ETS dialect they fall
        // through to the catch-all error, mirroring OTP's
        // "Special form 'X' used in wrong dialect." (`dmc_message`,
        // `dmc_return_trace`, and `dmc_exception_trace`). OTP additionally
        // selects target flags in `erts_match_set_compile_trace`: receive gets
        // `DCOMP_TRACE`, send adds `DCOMP_ALLOW_TRACE_OPS`, and function plus
        // on-load patterns also add `DCOMP_CALL_TRACE`.
        //
        // `{message, X}` is NOT a distinct runtime form: OTP's `dmc_message`
        // (`erl_db_util.c:4860`) compiles to `dmc_expr(X)` + `matchReturn`,
        // i.e. the body returns X. DREAM compiles `{message, X}` to X's
        // compiled expression directly -- the body's return value IS the
        // pam_result (the `match_spec_result` appended to the trace tuple).
        ("message", 1) if trace_dialect() => compile_expr(&args[0]),
        // `{return_trace}` / `{exception_trace}` -- zero-arg side-effecting
        // body forms; evaluate to `true` and set the return-flags.
        // OTP: `dmc_return_trace` (`erl_db_util.c:4917`) requires exactly the
        // 1-tuple `{return_trace}` (no args); `dmc_exception_trace` likewise.
        ("return_trace", 0) if trace_dialect() => Ok(Expr::ReturnTrace),
        ("exception_trace", 0) if trace_dialect() => Ok(Expr::ExceptionTrace),
        // `{silent, Bool}` -- toggle F_TRACE_SILENT on the process.
        // OTP: `dmc_silent` (`erl_db_util.c:5430`) compiles the operand then
        // emits `matchSilent`; `check_trace` requires
        // `DCOMP_ALLOW_TRACE_OPS`, so receive-event patterns reject it.
        ("silent", 1) if trace_operations_allowed() => {
            Ok(Expr::Silent(Box::new(compile_expr(&args[0])?)))
        }
        // `{enable_trace, Flag}` / `{enable_trace, P, Flag}` -- set a trace flag
        // on the calling process / process P. OTP: `dmc_enable_trace`
        // (`erl_db_util.c:5157`) accepts arity 2 (flag only) and 3 (proc + flag),
        // compiling each operand via `dmc_expr`; any other arity is an error.
        ("enable_trace", 1) if trace_operations_allowed() => Ok(Expr::EnableTrace {
            flag: Box::new(compile_expr(&args[0])?),
            proc: None,
        }),
        ("enable_trace", 2) if trace_operations_allowed() => Ok(Expr::EnableTrace {
            proc: Some(Box::new(compile_expr(&args[0])?)),
            flag: Box::new(compile_expr(&args[1])?),
        }),
        // `{disable_trace, Flag}` / `{disable_trace, P, Flag}` -- clear a trace
        // flag. OTP: `dmc_disable_trace` (`erl_db_util.c:5209`), same arity rules.
        ("disable_trace", 1) if trace_operations_allowed() => Ok(Expr::DisableTrace {
            flag: Box::new(compile_expr(&args[0])?),
            proc: None,
        }),
        ("disable_trace", 2) if trace_operations_allowed() => Ok(Expr::DisableTrace {
            proc: Some(Box::new(compile_expr(&args[0])?)),
            flag: Box::new(compile_expr(&args[1])?),
        }),
        // `{trace, DisableFlags, EnableFlags}` (self) / `{trace, P,
        // DisableFlags, EnableFlags}` (process P) -- batch flag toggle. OTP:
        // `dmc_trace` (`erl_db_util.c:5261`) accepts arity 2 and 3, compiling
        // each operand via `dmc_expr`; any other arity errors (`p[0] !=
        // make_arityval(3|4)`, probed: `{trace, [call]}` -> badarg).
        ("trace", 2) if trace_operations_allowed() => Ok(Expr::Trace {
            proc: None,
            disable: Box::new(compile_expr(&args[0])?),
            enable: Box::new(compile_expr(&args[1])?),
        }),
        ("trace", 3) if trace_operations_allowed() => Ok(Expr::Trace {
            proc: Some(Box::new(compile_expr(&args[0])?)),
            disable: Box::new(compile_expr(&args[1])?),
            enable: Box::new(compile_expr(&args[2])?),
        }),
        // `{caller}` -- the caller frame's `{M, F, Arity}`. Zero-arg
        // value-producing form, call and on-load dialect only.
        // OTP: `dmc_caller` (`erl_db_util.c:5327`) requires exactly the 1-tuple
        // `{caller}` (`p[0] != make_arityval(1)` errors, `:5341`) plus both
        // `DCOMP_CALL_TRACE` and `DCOMP_ALLOW_TRACE_OPS`.
        ("caller", 0) if call_trace_operations_allowed() => Ok(Expr::Caller),
        // `{process_dump}` -- the text backtrace binary. Zero-arg
        // value-producing form for send, call, and on-load patterns.
        // OTP: `dmc_process_dump` (`erl_db_util.c:5133`) requires exactly the
        // 1-tuple `{process_dump}` (`p[0] != make_arityval(1)` errors, `:5146`)
        // and `DCOMP_ALLOW_TRACE_OPS`.
        ("process_dump", 0) if trace_operations_allowed() => Ok(Expr::ProcessDump),

        _ => Err(format!(
            "{:?} is neither a supported function call nor a tuple in expr position \
             (tuples are written {{{{ ... }}}}); OTP erl_db_util.c::dmc_fun \
             consults guard_tab[] for legal call forms.",
            full_term
        )
        .into()),
    }
}

// ---------------------------------------------------------------------------
// Body compilation
// ---------------------------------------------------------------------------

/// Compile a match-spec body.
///
/// OTP: the body element of a clause is a `[Expr]` list.  The compiled
/// program evaluates each expression in order; the value of the LAST
/// expression is the match result (all earlier results are discarded --
/// OTP emits `matchWaste` for them and `matchReturn` for the last).
///
/// For compatibility with internal callers (e.g. `build_dollar_dollar_spec`)
/// that already produce bare atoms like `'$$'` or `'$_'`, a bare (non-list)
/// term is also accepted and treated as a single-element body.
///
/// OTP source: `erl_db_util.c::compile_guard_expr` -- iterates the body
/// list, emitting `matchWaste` for intermediate elements and `matchReturn`
/// for the last.
fn compile_body(t: &Term) -> CompileResult<Expr> {
    match t.view() {
        // List form: [Expr1, Expr2, ..., ExprN] -- return value of ExprN.
        ReprView::Cons(_, _) | ReprView::Nil => {
            let exprs_raw =
                term_to_list(t).ok_or("match-spec body must be a proper list of expressions")?;
            if exprs_raw.is_empty() {
                // TRACE dialect: an empty body `[]` is the canonical
                // `dbg:tp(M,F,A,[])` form -- the match succeeds and the
                // pam_result defaults to the atom `true` (emit the trace
                // message unchanged). OTP: a trace spec with an empty body
                // compiles to a program that returns `am_true`
                // (`erl_db_util.c::db_match_compile`, the trace branch
                // synthesises `[true]`). The ETS dialect has no empty-body
                // form (`select` requires a result expression), so it stays
                // an error there.
                if trace_dialect() {
                    return Ok(Expr::Literal(crate::table::atom_term("true")));
                }
                return Err("match-spec body list is empty".into());
            }
            // ETS dialect: only the last expression's value is observable and
            // ETS bodies have no side effects, so earlier elements are
            // discarded (OTP's matchWaste). The common case is a single-element
            // list `['$_']`, handled with no allocation overhead.
            //
            // TRACE dialect: intermediate elements may be side-effecting trace
            // forms (`{return_trace}`, `{message,_}`); OTP runs matchWaste on
            // them but the action opcodes still fire. So compile EVERY element
            // into an `Expr::Seq` that evaluates all and returns the last
            // value, preserving the side effects.
            if trace_dialect() && exprs_raw.len() > 1 {
                let compiled: Vec<Expr> = exprs_raw
                    .iter()
                    .map(compile_expr)
                    .collect::<Result<_, _>>()?;
                return Ok(Expr::Seq(compiled));
            }
            let last = exprs_raw
                .into_iter()
                .last()
                .expect("non-empty checked above");
            compile_expr(&last)
        }
        // A non-list body is illegal in both ETS and trace dialects: OTP's
        // `db_match_compile` requires the body to be a proper list of
        // expressions (`erl_db_util.c` -- the body is iterated as a list and a
        // non-list term yields a compile error -> `badarg`). A bare atom,
        // integer, or tuple here is malformed user input, not a 1-element body.
        // Verified against OTP 29.0.5: `ets:select(T, [{'_',[],not_a_list}])`,
        // `[{'_',[],5}]`, and `[{'_',[],{{ok}}}]` all raise `error:badarg`.
        _ => Err("match-spec body must be a list of expressions".into()),
    }
}

// ---------------------------------------------------------------------------
// Pattern matching
// ---------------------------------------------------------------------------

fn match_pattern(pat: &Pattern, term: &Term, bindings: &mut Vec<Option<Term>>) -> bool {
    match pat {
        Pattern::Wildcard => true,
        Pattern::Variable(n) => {
            let idx = *n as usize;
            if idx >= bindings.len() {
                bindings.resize(idx + 1, None);
            }
            match &bindings[idx] {
                None => {
                    bindings[idx] = Some(term.clone());
                    true
                }
                Some(existing) => existing == term,
            }
        }
        Pattern::Literal(lit) => lit == term,
        Pattern::Tuple(pats) => {
            let ReprView::Tuple(elems) = term.view() else {
                return false;
            };
            if pats.len() != elems.len() {
                return false;
            }
            pats.iter()
                .zip(elems.iter())
                .all(|(p, e)| match_pattern(p, e, bindings))
        }
        Pattern::Cons(head_pat, tail_pat) => {
            let ReprView::Cons(cell_h, cell_t) = term.view() else {
                return false;
            };
            match_pattern(head_pat, cell_h, bindings) && match_pattern(tail_pat, cell_t, bindings)
        }
        // Map subset match: the object must be a map; every pattern key must be
        // present with a value that matches the sub-pattern. Extra object keys
        // are ignored. A non-map object fails (no exception). An empty map
        // pattern `#{}` matches any map but NOT a non-map (probed on OTP
        // 29.0.5), so the is-a-map check precedes the per-key check.
        Pattern::Map(pairs) => {
            term.is_map()
                && pairs.iter().all(|(key, val_pat)| {
                    map_lookup(term, key).is_some_and(|v| match_pattern(val_pat, &v, bindings))
                })
        }
    }
}

/// Look up `key` in a map term, returning the stored value. `None` when `term`
/// is not a map or the key is absent. Handles both `Repr::Map` (sorted) and
/// `Repr::HamtMap` (large).
fn map_lookup(term: &Term, key: &Term) -> Option<Term> {
    match term.view() {
        ReprView::Map(sm) => sm.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()),
        ReprView::HamtMap(hamt) => hamt.get(key).cloned(),
        _ => None,
    }
}

fn binding_count_for_pattern(pat: &Pattern) -> usize {
    match pat {
        Pattern::Wildcard | Pattern::Literal(_) => 0,
        Pattern::Variable(n) => (*n as usize).saturating_add(1),
        Pattern::Tuple(pats) => pats
            .iter()
            .map(binding_count_for_pattern)
            .max()
            .unwrap_or(0),
        Pattern::Cons(h, t) => binding_count_for_pattern(h).max(binding_count_for_pattern(t)),
        // Keys are ground; only the value sub-patterns bind variables.
        Pattern::Map(pairs) => pairs
            .iter()
            .map(|(_, p)| binding_count_for_pattern(p))
            .max()
            .unwrap_or(0),
    }
}

/// Collect the set of variable indices bound by a pattern.
///
/// Returns a `HashSet<u32>` of all `$N` indices that the pattern binds.
/// Wildcards and literals bind nothing.
///
/// OTP: `db_match_compile` tracks `heap.vars[n].is_bound` as it processes
/// the match head (line 4115: if n >= vars_used, bump vars_used; then the
/// bind step marks is_bound=true). We mirror this with a plain set.
fn bound_vars_in_pattern(pat: &Pattern) -> std::collections::HashSet<u32> {
    let mut set = std::collections::HashSet::new();
    collect_bound_vars(pat, &mut set);
    set
}

fn collect_bound_vars(pat: &Pattern, out: &mut std::collections::HashSet<u32>) {
    match pat {
        Pattern::Wildcard | Pattern::Literal(_) => {}
        Pattern::Variable(n) => {
            out.insert(*n);
        }
        Pattern::Tuple(pats) => {
            for p in pats {
                collect_bound_vars(p, out);
            }
        }
        Pattern::Cons(h, t) => {
            collect_bound_vars(h, out);
            collect_bound_vars(t, out);
        }
        // Keys are ground; only the value sub-patterns bind variables.
        Pattern::Map(pairs) => {
            for (_, p) in pairs {
                collect_bound_vars(p, out);
            }
        }
    }
}

/// Check that every `Expr::Var(n)` in an expression references a variable
/// that is bound by the match head.
///
/// Returns `Err` with a description if an unbound variable is referenced.
/// `'$_'` (MatchedObject) and `'$$'` (AllVars) are always valid.
///
/// OTP: `dmc_variable` in `erl_db_util.c` line 4651 raises
/// `RETURN_VAR_ERROR("Variable $%d is unbound.", ...)` at compile time
/// when `n >= heap->vars_used || !heap->vars[n].is_bound`.
fn check_expr_vars(expr: &Expr, bound: &std::collections::HashSet<u32>) -> CompileResult<()> {
    match expr {
        Expr::MatchedObject | Expr::AllVars | Expr::Literal(_) => Ok(()),
        Expr::Var(n) => {
            if bound.contains(n) {
                Ok(())
            } else {
                Err(format!(
                    "variable ${} is unbound in this clause head; \
                     OTP erl_db_util.c::dmc_variable raises badarg for \
                     unbound variable references",
                    n
                )
                .into())
            }
        }
        Expr::Tuple(exprs) => {
            for e in exprs {
                check_expr_vars(e, bound)?;
            }
            Ok(())
        }
        Expr::Element(_, inner) => check_expr_vars(inner, bound),
        Expr::List(head, tail) => {
            check_expr_vars(head, bound)?;
            check_expr_vars(tail, bound)
        }
        Expr::Map(pairs) => {
            for (k, v) in pairs {
                check_expr_vars(k, bound)?;
                check_expr_vars(v, bound)?;
            }
            Ok(())
        }
        Expr::Add(a, b)
        | Expr::Sub(a, b)
        | Expr::Mul(a, b)
        | Expr::FDiv(a, b)
        | Expr::IDiv(a, b)
        | Expr::Rem(a, b)
        | Expr::BAnd(a, b)
        | Expr::BOr(a, b)
        | Expr::BXor(a, b)
        | Expr::BSl(a, b)
        | Expr::BSr(a, b)
        | Expr::MapGet(a, b)
        | Expr::Min(a, b)
        | Expr::Max(a, b)
        | Expr::BinaryPart2(a, b) => {
            check_expr_vars(a, bound)?;
            check_expr_vars(b, bound)
        }
        Expr::BinaryPart3(a, b, c) => {
            check_expr_vars(a, bound)?;
            check_expr_vars(b, bound)?;
            check_expr_vars(c, bound)
        }
        // node/0 and self/0 take no operand; node/1 takes one.
        Expr::NodeSelf | Expr::SelfPid => Ok(()),
        Expr::Node(a) => check_expr_vars(a, bound),
        Expr::UnaryPlus(a)
        | Expr::UnaryMinus(a)
        | Expr::BNot(a)
        | Expr::Abs(a)
        | Expr::Float(a)
        | Expr::Round(a)
        | Expr::Trunc(a)
        | Expr::Ceil(a)
        | Expr::Floor(a)
        | Expr::Hd(a)
        | Expr::Tl(a)
        | Expr::Length(a)
        | Expr::Size(a)
        | Expr::TupleSize(a)
        | Expr::ByteSize(a)
        | Expr::BitSize(a)
        | Expr::MapSize(a) => check_expr_vars(a, bound),
        Expr::BoolGuard(g) => check_guard_vars(g, bound),
        Expr::AndAlso(operands) | Expr::OrElse(operands) => {
            for e in operands {
                check_expr_vars(e, bound)?;
            }
            Ok(())
        }
        // Trace special forms: `return_trace`/`exception_trace`/`caller`/
        // `process_dump` take no operand; `{silent, Bool}` checks its operand.
        Expr::ReturnTrace | Expr::ExceptionTrace | Expr::Caller | Expr::ProcessDump => Ok(()),
        Expr::Silent(a) => check_expr_vars(a, bound),
        Expr::EnableTrace { flag, proc } | Expr::DisableTrace { flag, proc } => {
            check_expr_vars(flag, bound)?;
            if let Some(p) = proc {
                check_expr_vars(p, bound)?;
            }
            Ok(())
        }
        Expr::Trace {
            proc,
            disable,
            enable,
        } => {
            if let Some(p) = proc {
                check_expr_vars(p, bound)?;
            }
            check_expr_vars(disable, bound)?;
            check_expr_vars(enable, bound)
        }
        Expr::Seq(exprs) => {
            for e in exprs {
                check_expr_vars(e, bound)?;
            }
            Ok(())
        }
    }
}

/// Check that every `Expr::Var(n)` inside a guard references a bound var.
fn check_guard_vars(guard: &Guard, bound: &std::collections::HashSet<u32>) -> CompileResult<()> {
    match guard {
        Guard::Eq(a, b)
        | Guard::Ne(a, b)
        | Guard::ExactEq(a, b)
        | Guard::ExactNe(a, b)
        | Guard::Lt(a, b)
        | Guard::Gt(a, b)
        | Guard::Le(a, b)
        | Guard::Ge(a, b)
        | Guard::IsMapKey(a, b) => {
            check_expr_vars(a, bound)?;
            check_expr_vars(b, bound)
        }
        Guard::IsRecord(e, tag, size) => {
            check_expr_vars(e, bound)?;
            check_expr_vars(tag, bound)?;
            check_expr_vars(size, bound)
        }
        Guard::IsIntegerRange(e, lo, hi) => {
            check_expr_vars(e, bound)?;
            check_expr_vars(lo, bound)?;
            check_expr_vars(hi, bound)
        }
        Guard::IsFunctionArity(e, arity) => {
            check_expr_vars(e, bound)?;
            check_expr_vars(arity, bound)
        }
        Guard::IsInteger(e)
        | Guard::IsAtom(e)
        | Guard::IsBitstring(e)
        | Guard::IsFloat(e)
        | Guard::IsList(e)
        | Guard::IsTuple(e)
        | Guard::IsBinary(e)
        | Guard::IsPid(e)
        | Guard::IsNumber(e)
        | Guard::IsReference(e)
        | Guard::IsPort(e)
        | Guard::IsFunction(e)
        | Guard::IsMap(e)
        | Guard::IsBoolean(e) => check_expr_vars(e, bound),
        Guard::Not(e) => check_expr_vars(e, bound),
        Guard::And(operands) | Guard::Or(operands) => {
            for e in operands {
                check_expr_vars(e, bound)?;
            }
            Ok(())
        }
        Guard::Xor(a, b) => {
            check_expr_vars(a, bound)?;
            check_expr_vars(b, bound)
        }
    }
}

// ---------------------------------------------------------------------------
// Guard evaluation
// ---------------------------------------------------------------------------

/// The ARITHMETIC ordering of two terms, matching OTP's match-spec
/// comparators (`erts_cmp(a, b, 0, 0)` -- the `exact = 0` form).
///
/// This differs from DREAM's `Term: Ord` (the BEAM EXACT order) on EVERY
/// mixed int/float pair, not merely on numeric ties. The exact order
/// segregates numbers by type -- every integer before every float, whatever
/// the magnitude -- while `erts_cmp(exact=0)` compares them by VALUE, so `1`
/// and `1.0` are EQUAL and `1.5` precedes `2`. Falling through to `Ord` for
/// non-tied pairs (which this helper used to do) therefore mis-ordered every
/// guard comparing an integer against an unequal float.
///
/// [`Term::cmp_arith`] is the arithmetic order itself, so the comparators and
/// the `min/2`/`max/2` arms share one home for these semantics.
///
/// OTP source: `erl_db_util.c` `guard_tab[]` points `<`/`>`/`=<`/`>=` at
/// `slt_2`/`sgt_2`/`sle_2`/`sge_2` (`erl_bif_guard.c`), each of which is
/// `CMP_LT`/`CMP_GT`/`CMP_LE`/`CMP_GE` (`erl_utils.h:125-130`) over the
/// arithmetic `erts_cmp(A, B, 0, 0)`. Probed live on OTP 29.0.5:
/// `[{'<','$1',1.0}]` over `{1}` selects nothing; `[{'=<','$1',1.0}]`
/// selects `1`.
fn arith_cmp(a: &Term, b: &Term) -> std::cmp::Ordering {
    a.cmp_arith(b)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FunctionArityArg {
    Exact(u32),
    TooLarge,
}

fn function_arity_arg(term: &Term) -> Option<FunctionArityArg> {
    match term.view() {
        ReprView::Int(n) if n < 0 => None,
        ReprView::Int(n) => match u32::try_from(n) {
            Ok(n) => Some(FunctionArityArg::Exact(n)),
            Err(_) => Some(FunctionArityArg::TooLarge),
        },
        ReprView::BigInt(n) if n.sign() == num_bigint::Sign::Minus => None,
        ReprView::BigInt(n) => match n.to_u32() {
            Some(n) => Some(FunctionArityArg::Exact(n)),
            None => Some(FunctionArityArg::TooLarge),
        },
        _ => None,
    }
}

fn eval_guard(g: &Guard, obj: &Term, bindings: &[Option<Term>], env: &MatchEnv) -> Option<bool> {
    use std::cmp::Ordering;
    match g {
        // `==` / `/=` are ARITHMETIC (number-coercing): `1 == 1.0` is true.
        // Reuse `Term::cmp_equiv_eq`, the canonical OTP `==` helper in
        // `dreamvm-term` (exact integer-vs-float comparison via
        // `compare_i64_to_float`, no f64 precision loss). This mirrors OTP's
        // match-spec `CMP_EQ` -- `erl_db_util.h:47`
        // (`(erts_cmp_proc(P, A, B, 0) == 0)`), the loose `==` with numeric
        // coercion used by `matchEq` / `matchEqualEq`.
        //
        // All binary comparison guards propagate `None` (guard-fail) when
        // either sub-expression fails. OTP: a badarg in a guard expression
        // fails the guard, it does not raise -- matchTrue after an expression
        // that errored becomes false (erl_db_util.c::db_prog_match error path).
        Guard::Eq(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(av.cmp_equiv_eq(&bv))
        }
        Guard::Ne(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(!av.cmp_equiv_eq(&bv))
        }
        // `=:=` / `=/=` are EXACT (no coercion): `1 =:= 1.0` is false. These
        // delegate to `Term`'s `PartialEq`, which implements `=:=` semantics.
        // OTP: match-spec `matchEqual` uses `eq` (exact), `utils.c`.
        Guard::ExactEq(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(av == bv)
        }
        Guard::ExactNe(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(av != bv)
        }
        // Ordering comparators use ARITHMETIC order (erts_cmp exact=0), NOT
        // the BEAM total order: a mixed int/float numeric tie (`1` vs `1.0`)
        // is EQUAL, so `1 < 1.0` is false and `1 =< 1.0` is true. Cross-type
        // and unequal-value pairs fall through to the total order. See
        // `arith_cmp` for the full citation.
        Guard::Lt(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(arith_cmp(&av, &bv) == Ordering::Less)
        }
        Guard::Gt(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(arith_cmp(&av, &bv) == Ordering::Greater)
        }
        Guard::Le(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(arith_cmp(&av, &bv) != Ordering::Greater)
        }
        Guard::Ge(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(arith_cmp(&av, &bv) != Ordering::Less)
        }
        // Type-test guards delegate to Term::is_* helpers -- the single source
        // of truth for type predicates, shared with the erlang:is_*/1 BIFs.
        // is_integer/is_number include Repr::BigInt (regression guard for #57):
        // OTP match-spec is_integer/is_number are true for bignums; verified
        // live on OTP 29.0.5 (`is_integer(1 bsl 65)` is `true`).
        // A future Repr variant only needs handling in Term::is_*, not here
        // AND in type_tests.rs.
        Guard::IsInteger(e) => Some(eval_expr(e, obj, bindings, env)?.is_integer()),
        // `is_integer/3` RANGE form (is_integer_3, erl_bif_guard.c:337):
        //   - Lo or Hi not an integer -> badarg (guard-fail / None)
        //   - E not an integer -> false (NOT guard-fail)
        //   - else Lo =< E =< Hi under BEAM term order (CMP_LE, inclusive)
        // Bounds compare via Term's Ord (the same total order matchTrue uses).
        Guard::IsIntegerRange(e, lo, hi) => {
            let ev = eval_expr(e, obj, bindings, env)?;
            let lov = eval_expr(lo, obj, bindings, env)?;
            let hiv = eval_expr(hi, obj, bindings, env)?;
            if !lov.is_integer() || !hiv.is_integer() {
                return None; // badarg bound -> guard-fail
            }
            if !ev.is_integer() {
                return Some(false); // non-integer X -> false (row kept evaluating)
            }
            Some(lov <= ev && ev <= hiv)
        }
        Guard::IsAtom(e) => Some(eval_expr(e, obj, bindings, env)?.is_atom()),
        // `is_bitstring/1`: superset of is_binary. Accepts both byte-aligned
        // binaries (`Repr::Binary`) and sub-byte bitstrings (`Repr::BitBinary`).
        // `is_binary/1` (below) accepts only `Repr::Binary`.
        // OTP source: `erl_db_util.c` `guard_tab[]` `am_is_bitstring` entry;
        // delegates to `is_bitstring_1` which checks both `BIN_REF_SUBTAG` and
        // `SUB_BITS_SUBTAG` (DREAM: `Repr::Binary | Repr::BitBinary`).
        Guard::IsBitstring(e) => Some(eval_expr(e, obj, bindings, env)?.is_bitstring()),
        Guard::IsFloat(e) => Some(eval_expr(e, obj, bindings, env)?.is_float()),
        Guard::IsList(e) => Some(eval_expr(e, obj, bindings, env)?.is_list()),
        Guard::IsTuple(e) => Some(eval_expr(e, obj, bindings, env)?.is_tuple()),
        Guard::IsBinary(e) => Some(eval_expr(e, obj, bindings, env)?.is_binary()),
        Guard::IsPid(e) => Some(eval_expr(e, obj, bindings, env)?.is_pid()),
        Guard::IsNumber(e) => Some(eval_expr(e, obj, bindings, env)?.is_number()),
        // New type-test guards. OTP: guard_tab[] entries (erl_db_util.c:572).
        Guard::IsReference(e) => Some(eval_expr(e, obj, bindings, env)?.is_reference()),
        Guard::IsPort(e) => Some(eval_expr(e, obj, bindings, env)?.is_port()),
        Guard::IsFunction(e) => Some(eval_expr(e, obj, bindings, env)?.is_function()),
        Guard::IsFunctionArity(e, arity_expr) => {
            // `{is_function, E, N}` -- true iff E is a fun with arity N.
            // OTP: `erl_bif_op.c::erl_is_function` (line 238). The arity
            // operand is a normal runtime expression. Negative or non-integer
            // arities raise badarg in the BIF and therefore guard-fail under
            // match-spec evaluation; a valid but non-matching arity returns
            // false.
            let v = eval_expr(e, obj, bindings, env)?;
            let expected_arity = function_arity_arg(&eval_expr(arity_expr, obj, bindings, env)?)?;
            Some(match v.view() {
                ReprView::Fun(closure) => match expected_arity {
                    FunctionArityArg::Exact(n) => closure.arity == n,
                    FunctionArityArg::TooLarge => false,
                },
                _ => false,
            })
        }
        Guard::IsRecord(e, tag_expr, size_expr) => {
            // `{is_record, E, Tag, Size}`. All three args are runtime
            // expressions. Share the Term-level tuple-record predicate with
            // erlang:is_record/3, while keeping match-spec guard-fail
            // handling for runtime badarg cases.
            // Verified live against OTP 29.0.5:
            //   {is_record,'$1',42,3} -> [] ; {is_record,'$1',foo,3.0} -> [].
            let term = eval_expr(e, obj, bindings, env)?;
            let tag = eval_expr(tag_expr, obj, bindings, env)?;
            let size = eval_expr(size_expr, obj, bindings, env)?;
            if !tag.is_atom() {
                None
            } else {
                match size.view() {
                    ReprView::Atom(_) => Some(false),
                    ReprView::Int(arity) => Some(term.is_tuple_record_with_arity(&tag, arity)),
                    _ => None,
                }
            }
        }
        Guard::IsMap(e) => Some(eval_expr(e, obj, bindings, env)?.is_map()),
        Guard::IsMapKey(key_expr, map_expr) => {
            // `{is_map_key, Key, MapExpr}` -- true iff MapExpr is a map
            // containing Key. Guard-fails if MapExpr is not a map (OTP raises
            // badmap; match-spec semantics treat it as guard-fail).
            // OTP: `erl_map.c::maps_is_key_2`.
            let key = eval_expr(key_expr, obj, bindings, env)?;
            let map = eval_expr(map_expr, obj, bindings, env)?;
            match map.view() {
                ReprView::Map(sm) => Some(sm.iter().any(|(k, _)| k == &key)),
                ReprView::HamtMap(hamt) => Some(hamt.contains_key(&key)),
                _ => None, // not a map -> guard-fail (badmap in OTP)
            }
        }
        Guard::IsBoolean(e) => {
            // is_boolean: true iff the term is atom 'true' or atom 'false'.
            // OTP: guard_tab[] am_is_boolean / is_boolean_1.
            let v = eval_expr(e, obj, bindings, env)?;
            Some(v.as_boolean().is_some())
        }
        // `not`: the strict-boolean BIF not_1 (guard_tab[], erl_db_util.c
        // line 946) -- a non-boolean operand is badarg -> guard-fail.
        Guard::Not(e) => {
            let v = eval_expr(e, obj, bindings, env)?;
            term_as_bool(&v).map(|b| !b)
        }
        // `and`/`or`: NO short-circuit. OTP evaluates every operand's code
        // before matchAnd/matchOr fold the values, and the fold FAILs on any
        // non-boolean even after the result is decided (a `false` operand
        // does not save a later `5`; probed: guard [{'and',false,5}] and
        // [{'or',true,5}] both select nothing). OTP erl_db_util.c:2679-2714.
        //
        // OTP compiles operands last-to-first (dmc_and/dmc_or iterate
        // `i = a; i > 1; --i`), so its eval order is reversed; match-spec
        // expressions are pure, so DREAM's left-to-right order is
        // unobservable.
        Guard::And(operands) => {
            let mut acc = true;
            for e in operands {
                let v = eval_expr(e, obj, bindings, env)?;
                acc &= term_as_bool(&v)?;
            }
            Some(acc)
        }
        Guard::Or(operands) => {
            let mut acc = false;
            for e in operands {
                let v = eval_expr(e, obj, bindings, env)?;
                acc |= term_as_bool(&v)?;
            }
            Some(acc)
        }
        // xor: OTP guard_tab[] am_xor / xor_2. Both operands evaluated;
        // non-boolean is badarg -> guard-fail.
        Guard::Xor(a, b) => {
            let av = term_as_bool(&eval_expr(a, obj, bindings, env)?)?;
            let bv = term_as_bool(&eval_expr(b, obj, bindings, env)?)?;
            Some(av ^ bv)
        }
    }
}

// ---------------------------------------------------------------------------
// Expr evaluation
// ---------------------------------------------------------------------------

/// Evaluate a match-spec expression.
///
/// Returns `Some(term)` on success. Returns `None` on any error that would
/// cause a guard-fail in OTP: wrong argument types (badarith/badarg), division
/// by zero, out-of-bounds element index, etc.
///
/// The infallible forms (`MatchedObject`, `AllVars`, `Var`, `Literal`,
/// `Tuple`) still wrap their result in `Some`.
///
/// OTP source: `erl_db_util.c::db_prog_match` -- the match-spec interpreter
/// runs inside a `matchCatch`/matchRaise frame; any exception raised by a guard
/// BIF causes the guard to fail (not the whole select call). DREAM mirrors
/// this by returning `None` instead of panicking.
fn eval_expr(e: &Expr, obj: &Term, bindings: &[Option<Term>], env: &MatchEnv) -> Option<Term> {
    match e {
        Expr::MatchedObject => Some(obj.clone()),
        Expr::AllVars => {
            // Collect all bound variables as a list [$1, $2, ...].
            let mut list = Term::nil();
            // Iterate bound slots in reverse to build a proper list.
            for t in bindings.iter().rev().flatten() {
                list = Term::cons(t.clone(), list);
            }
            Some(list)
        }
        // `'$N'` -- look up the bound value for variable N.
        //
        // OTP: `matchPushV` / `matchPushVResult` in `db_prog_match` contains
        // `ASSERT(is_value(variables[n].term))` -- the variable MUST be bound
        // because `dmc_variable` (compile time, line 4651) rejects unbound
        // references with `RETURN_VAR_ERROR`. DREAM mirrors the compile-time
        // check in `compile_match_spec` (`check_expr_vars`). The runtime arm
        // returns `None` (guard-fail) as a safety net for any caller that
        // builds a `MatchSpec` directly without going through
        // `compile_match_spec`.
        Expr::Var(n) => bindings.get(*n as usize).and_then(|s| s.clone()),
        Expr::Literal(t) => Some(t.clone()),
        Expr::Tuple(exprs) => {
            let elems: Vec<Term> = exprs
                .iter()
                .map(|ex| eval_expr(ex, obj, bindings, env))
                .collect::<Option<Vec<_>>>()?;
            Some(Term::tuple(elems))
        }
        // `[Head | Tail]` -- build a cons cell from the evaluated CAR and CDR.
        // OTP's `dmc_list` emits matchConsA/matchConsB; the result is the same
        // cons as `[eval(Head) | eval(Tail)]`. A guard-fail (None) on either
        // side propagates. Improper tails fall out naturally: the tail
        // expression evaluates to whatever non-list value it produces.
        Expr::List(head, tail) => {
            let h = eval_expr(head, obj, bindings, env)?;
            let t = eval_expr(tail, obj, bindings, env)?;
            Some(Term::cons(h, t))
        }
        // `#{K => V, ...}` -- map constructor. Evaluate every key and value;
        // a guard-fail (None) on any sub-expression propagates. `map_from_pairs`
        // applies OTP's last-value-wins rule on duplicate keys and the
        // sorted/HAMT split. OTP: dmc_map / matchMkFlatMap (erl_db_util.c:4411).
        Expr::Map(pairs) => {
            let mut kvs = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                let kv = eval_expr(k, obj, bindings, env)?;
                let vv = eval_expr(v, obj, bindings, env)?;
                kvs.push((kv, vv));
            }
            Some(Term::map_from_pairs(kvs))
        }
        // `{element, N, E}` -- 1-based tuple element.
        // `None` when E is not a tuple or N is out of range.
        // OTP: `element_2` raises badarg; match-spec guard catches it.
        Expr::Element(n, inner) => {
            let v = eval_expr(inner, obj, bindings, env)?;
            if let ReprView::Tuple(elems) = v.view() {
                elems.get(n.wrapping_sub(1)).cloned()
            } else {
                None
            }
        }

        // --- Arithmetic ---
        Expr::Add(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            arith_add(av, bv)
        }
        Expr::Sub(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            arith_sub(av, bv)
        }
        Expr::Mul(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            arith_mul(av, bv)
        }
        Expr::FDiv(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            arith_fdiv(av, bv)
        }
        Expr::IDiv(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            arith_idiv(av, bv)
        }
        Expr::Rem(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            arith_rem(av, bv)
        }
        Expr::UnaryPlus(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Int(_) | ReprView::BigInt(_) | ReprView::Float(_) => Some(av),
                _ => None,
            }
        }
        Expr::UnaryMinus(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            arith_neg(av)
        }

        // --- Bitwise ---
        Expr::BAnd(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            bitwise_band(av, bv)
        }
        Expr::BOr(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            bitwise_bor(av, bv)
        }
        Expr::BXor(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            bitwise_bxor(av, bv)
        }
        Expr::BNot(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            bitwise_bnot(av)
        }
        Expr::BSl(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            bitwise_shift(av, bv, false)
        }
        Expr::BSr(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            bitwise_shift(av, bv, true)
        }

        // --- BIF guard calls ---
        Expr::Abs(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            bif_abs(av)
        }
        Expr::Float(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            bif_float(av)
        }
        Expr::Round(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            bif_round(av)
        }
        Expr::Trunc(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            bif_trunc(av)
        }
        Expr::Ceil(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            bif_ceil(av)
        }
        Expr::Floor(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            bif_floor(av)
        }
        Expr::Hd(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Cons(cell_h, _cell_t) => Some(cell_h.clone()),
                _ => None,
            }
        }
        Expr::Tl(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Cons(_cell_h, cell_t) => Some(cell_t.clone()),
                _ => None,
            }
        }
        Expr::Length(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let mut count: i64 = 0;
            let mut cur = av;
            loop {
                match cur.clone().view() {
                    ReprView::Nil => return Some(Term::int(count)),
                    ReprView::Cons(_cell_h, cell_t) => {
                        count += 1;
                        cur = cell_t.clone();
                    }
                    _ => return None, // improper list or non-list
                }
            }
        }
        Expr::Size(a) => {
            // Legacy `size/1`: tuple_size for tuples, byte_size for binaries.
            // OTP: erl_bif_guard.c::size_1.
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Tuple(elems) => Some(Term::int(elems.len() as i64)),
                ReprView::Binary(bytes) => Some(Term::int(bytes.len() as i64)),
                _ => None,
            }
        }
        Expr::TupleSize(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Tuple(elems) => Some(Term::int(elems.len() as i64)),
                _ => None,
            }
        }
        Expr::ByteSize(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Binary(bytes) => Some(Term::int(bytes.len() as i64)),
                _ => None,
            }
        }
        Expr::BitSize(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Binary(bytes) => Some(Term::int(bytes.len() as i64 * 8)),
                _ => None,
            }
        }
        Expr::MapSize(a) => {
            let av = eval_expr(a, obj, bindings, env)?;
            match av.view() {
                ReprView::Map(m) => Some(Term::int(m.len() as i64)),
                ReprView::HamtMap(h) => Some(Term::int(h.len() as i64)),
                _ => None,
            }
        }

        // `{map_get, Key, Map}` -- the value under Key. None (guard-fail) on
        // non-map (badmap) or absent key (badkey). Mirrors the IsMapKey arm's
        // SortedMap-iter / HamtMap-probe split. OTP: erl_map.c::maps_get_2.
        Expr::MapGet(key, map) => {
            let key = eval_expr(key, obj, bindings, env)?;
            let map = eval_expr(map, obj, bindings, env)?;
            match map.view() {
                ReprView::Map(sm) => sm.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()),
                ReprView::HamtMap(hamt) => hamt.get(&key).cloned(),
                _ => None, // not a map -> guard-fail (badmap in OTP)
            }
        }
        // `{node}` -- node/0: the local node atom, derived from the running
        // process via the env. None (guard-fail) when detached (no process
        // context). OTP: node_0 (dist.c:6229).
        Expr::NodeSelf => env.local_node(),
        // `{node, E}` -- node/1: the node atom inside a pid/port/ref. None
        // (guard-fail) when E is not a node container. The node lives in the
        // term, so no env is needed. OTP: node_1 (dist.c:6218).
        Expr::Node(e) => {
            let v = eval_expr(e, obj, bindings, env)?;
            match v.view() {
                ReprView::Pid(p) => Some(Term::atom(p.node_atom())),
                ReprView::Port(p) => Some(Term::atom(p.node_atom())),
                ReprView::Ref(r) => Some(Term::atom(r.node_atom())),
                _ => None, // not a node container -> guard-fail (badarg in OTP)
            }
        }
        // `{self}` -- self/0: the running process's pid. None (guard-fail)
        // when detached. OTP: dmc_self / matchSelf (erl_db_util.c:2747).
        Expr::SelfPid => env.self_pid(),
        // `{caller}` -- the caller frame's `{M, F, Arity}` (or `undefined`),
        // pre-resolved by the interpreter and threaded via the env. None
        // (guard-fail) when no trace context is attached -- `{caller}` is a
        // trace-only form so this only happens in a misuse path.
        // OTP: matchCaller reads `c_p->stop[0]` live (erl_db_util.c:2879);
        // DREAM threads the resolved term instead (layer boundary).
        Expr::Caller => env.caller_mfa(),
        // `{process_dump}` -- the text backtrace binary, pre-built by the
        // interpreter's backtrace builder and threaded via the env. None
        // (guard-fail) when no trace context is attached.
        // OTP: matchProcessDump dumps `c_p` itself (erl_db_util.c:2756).
        Expr::ProcessDump => env.process_dump(),
        // `{min, A, B}` -- `CMP_GT(A,B) ? B : A` (returns A on tie / A < B).
        // `{max, A, B}` -- `CMP_LT(A,B) ? B : A` (returns A on tie, B on A < B).
        //
        // OTP: min_2/max_2 (erl_bif_guard.c:475/481) use `CMP_GT`/`CMP_LT`
        // (erl_utils.h:125-130), which wrap `erts_cmp(A,B,0,0)` -- the
        // ARITHMETIC comparison where `1` and `1.0` are EQUAL (probed: OTP
        // `min(1,1.0)` is `1`, the first arg). So the FIRST arg wins on a
        // numeric tie. This is the SAME arithmetic order the `<`/`>`/`=<`/`>=`
        // comparator guards use; `arith_cmp` is the shared home for it
        // (`min(A,B) = A` unless `A > B` arithmetically; `max(A,B) = A`
        // unless `A < B`).
        Expr::Min(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(if arith_cmp(&av, &bv) == std::cmp::Ordering::Greater {
                bv
            } else {
                av
            })
        }
        Expr::Max(a, b) => {
            let av = eval_expr(a, obj, bindings, env)?;
            let bv = eval_expr(b, obj, bindings, env)?;
            Some(if arith_cmp(&av, &bv) == std::cmp::Ordering::Less {
                bv
            } else {
                av
            })
        }
        // `{binary_part, Bin, {Pos, Len}}` -- binary_part/2. PosLen must be a
        // 2-tuple. OTP: binary_part_2 (erl_bif_guard.c:460).
        Expr::BinaryPart2(bin, poslen) => {
            let binv = eval_expr(bin, obj, bindings, env)?;
            let plv = eval_expr(poslen, obj, bindings, env)?;
            let ReprView::Tuple(elems) = plv.view() else {
                return None; // not a tuple -> badarg
            };
            if elems.len() != 2 {
                return None; // wrong arity -> badarg
            }
            binary_part(&binv, &elems[0], &elems[1])
        }
        // `{binary_part, Bin, Pos, Len}` -- binary_part/3. OTP: binary_part_3
        // (erl_bif_guard.c:455, erts_binary_part); negative Len counts back.
        Expr::BinaryPart3(bin, pos, len) => {
            let binv = eval_expr(bin, obj, bindings, env)?;
            let posv = eval_expr(pos, obj, bindings, env)?;
            let lenv = eval_expr(len, obj, bindings, env)?;
            binary_part(&binv, &posv, &lenv)
        }

        // Boolean guard form in expression position: reuse the guard
        // evaluator verbatim and reify the boolean as an atom. A guard-fail
        // (None) propagates as expression failure. OTP: DBIF_ALL body
        // legality, erl_db_util.c guard_tab[] (line 572) + dmc_fun context
        // check (lines 5544-5552).
        Expr::BoolGuard(g) => {
            let b = eval_guard(g, obj, bindings, env)?;
            Some(crate::table::atom_term(if b { "true" } else { "false" }))
        }

        // Short-circuit special forms. Non-last operands must be exact
        // booleans: for `andalso`, `false` short-circuits to `false` and
        // `true` continues; for `orelse`, `true` short-circuits to `true`
        // and `false` continues; anything else FAILs
        // (matchAndAlso/matchOrElse, erl_db_util.c:2715-2742). The LAST
        // operand's value flows through unchecked (dmc_andalso emits a
        // plain matchJump for it) -- probed on OTP 29.0.5: body
        // [{'andalso',true,5}] -> 5, [{'orelse',false,5}] -> 5.
        //
        // The compiler guarantees 1+ operands; `split_last()?` is a
        // guard-fail safety net for callers that build a `MatchSpec`
        // directly without going through `compile_match_spec` (same
        // pattern as the `Expr::Var` arm above).
        Expr::AndAlso(operands) => {
            let (last, init) = operands.split_last()?;
            for e in init {
                let v = eval_expr(e, obj, bindings, env)?;
                if !term_as_bool(&v)? {
                    return Some(crate::table::atom_term("false"));
                }
            }
            eval_expr(last, obj, bindings, env)
        }
        Expr::OrElse(operands) => {
            let (last, init) = operands.split_last()?;
            for e in init {
                let v = eval_expr(e, obj, bindings, env)?;
                if term_as_bool(&v)? {
                    return Some(crate::table::atom_term("true"));
                }
            }
            eval_expr(last, obj, bindings, env)
        }
        // Trace special forms in non-trace-body position: produce their value
        // (`true`) without the side effect. These are only reachable via
        // `eval_trace_body`, which intercepts them BEFORE delegating here, so
        // this arm is a defensive value-only fallback (e.g. a `{return_trace}`
        // nested inside a tuple constructor, which OTP allows and which
        // contributes only its `true` value).
        Expr::ReturnTrace | Expr::ExceptionTrace => Some(crate::table::atom_term("true")),
        Expr::Silent(_)
        | Expr::EnableTrace { .. }
        | Expr::DisableTrace { .. }
        | Expr::Trace { .. } => Some(crate::table::atom_term("true")),
        // Body sequence: evaluate all, return last (guard-mode: no side
        // effects collected; trace bodies go through `eval_trace_body`).
        Expr::Seq(exprs) => {
            let (last, init) = exprs.split_last()?;
            for e in init {
                eval_expr(e, obj, bindings, env)?;
            }
            eval_expr(last, obj, bindings, env)
        }
    }
}

// ---------------------------------------------------------------------------
// Body-position expression evaluation (OTP matchCatch / do_catch semantics)
// ---------------------------------------------------------------------------

/// The 'EXIT' atom substituted for a failing body sub-expression.
///
/// OTP: `FAIL_TERM = am_EXIT` (`erl_db_util.c` line 2241). Set as the stack
/// result whenever a BIF call fails and `do_catch != 0` (i.e. inside body
/// evaluation).
#[inline]
fn exit_atom() -> Term {
    crate::table::atom_term("EXIT")
}

/// Evaluate a match-spec expression in BODY position.
///
/// Differs from [`eval_expr`] (guard mode) in one key way: per OTP's
/// `matchCatch` semantics (`erl_db_util.c` lines 3098-3105), once the body
/// is entered `do_catch` is set to 1, and any subsequent BIF call failure
/// substitutes `FAIL_TERM` (= `am_EXIT`) on the evaluation stack rather than
/// jumping to `fail:`. The row is still included in the result; `'EXIT'`
/// appears where the failing sub-expression's value would have been.
///
/// Compound forms (`Tuple`, `List`) are handled explicitly so that their
/// elements also get `'EXIT'` substitution on failure, matching OTP's
/// per-instruction `do_catch` behaviour. All other forms delegate to
/// [`eval_expr`] and substitute `'EXIT'` if that returns `None`.
///
/// Guard evaluation is UNCHANGED: failing guards drop the row (`do_catch`
/// is 0 during guard evaluation in OTP; `eval_guard` is not called from
/// here). The `BoolGuard` form below calls `eval_guard` exactly as
/// [`eval_expr`] does; if the guard form raises, 'EXIT' is the body result.
fn eval_expr_body(e: &Expr, obj: &Term, bindings: &[Option<Term>], env: &MatchEnv) -> Term {
    match e {
        // Tuple constructor `{{E1, E2, ...}}`: build the tuple even when some
        // elements fail. Each element is evaluated with body-catch mode so
        // that 'EXIT' appears in the slot where a failing expression would have
        // produced a value. OTP: matchCons/matchTuple instructions proceed
        // through all elements after do_catch is set.
        Expr::Tuple(exprs) => {
            let elems: Vec<Term> = exprs
                .iter()
                .map(|ex| eval_expr_body(ex, obj, bindings, env))
                .collect();
            Term::tuple(elems)
        }
        // Cons cell `[Head | Tail]`: build the cons even when head or tail
        // fails. OTP: matchConsA/matchConsB proceed through both sides with
        // do_catch set.
        Expr::List(head, tail) => {
            let h = eval_expr_body(head, obj, bindings, env);
            let t = eval_expr_body(tail, obj, bindings, env);
            Term::cons(h, t)
        }
        // Map constructor `#{K => V, ...}`: build the map even when some key or
        // value fails. Each sub-expression evaluates in body-catch mode so
        // 'EXIT' appears where a failing expression would have produced a
        // value/key. Probed on OTP 29.0.5: body `[#{k=>{hd,'$1'}}]` over an
        // atom builds `#{k => 'EXIT'}`. OTP: matchMkFlatMap proceeds through all
        // pairs after do_catch is set.
        Expr::Map(pairs) => {
            let kvs: Vec<(Term, Term)> = pairs
                .iter()
                .map(|(k, v)| {
                    (
                        eval_expr_body(k, obj, bindings, env),
                        eval_expr_body(v, obj, bindings, env),
                    )
                })
                .collect();
            Term::map_from_pairs(kvs)
        }
        // All other forms: delegate to guard-mode eval_expr and substitute
        // 'EXIT' on failure. This covers BIF calls (Hd, Tl, Add, ...), BoolGuard
        // forms (not/and/or/is_record/... in body position), AndAlso/OrElse, and
        // the infallible forms (Var, Literal, MatchedObject, etc.).
        _ => eval_expr(e, obj, bindings, env).unwrap_or_else(exit_atom),
    }
}

// ---------------------------------------------------------------------------
// Trace-body evaluation (DCOMP_TRACE; collects TraceActions side effects)
// ---------------------------------------------------------------------------

/// Evaluate a trace match-spec body expression, returning its value (the
/// `pam_result`) and recording any trace special-form side effects in
/// `actions`.
///
/// Trace bodies are top-level expressions; the trace special forms
/// (`return_trace`, `exception_trace`, `silent`) appear here and set their
/// flags on `actions` while evaluating to the atom `true` (OTP pushes
/// `am_true` after the action opcode). Every non-trace form delegates to
/// [`eval_expr_body`] so the matchCatch / 'EXIT'-substitution semantics are
/// identical to the ETS body path -- one evaluator, two entry points.
///
/// OTP source: `db_prog_match` action opcodes `matchSetReturnTrace` /
/// `matchSetExceptionTrace` / `matchSilent` (`erl_db_util.c:2770-3010`).
fn eval_trace_body(
    e: &Expr,
    args: &Term,
    bindings: &[Option<Term>],
    env: &MatchEnv,
    actions: &mut TraceActions,
) -> Term {
    match e {
        Expr::ReturnTrace => {
            actions.return_trace = true;
            crate::table::atom_term("true")
        }
        Expr::ExceptionTrace => {
            // `exception_trace` implies the return_from trace too (OTP sets
            // MATCH_SET_EXCEPTION_TRACE, and erts_call_trace treats it as a
            // superset of return tracing).
            actions.exception_trace = true;
            crate::table::atom_term("true")
        }
        Expr::Silent(operand) => {
            // Evaluate the operand; `true` enables silent, `false` disables,
            // any other value leaves the flag unchanged (a no-op), matching
            // OTP's `matchSilent` (`erl_db_util.c:3004`).
            if let Some(v) = eval_expr(operand, args, bindings, env)
                && let Some(b) = term_as_bool(&v)
            {
                actions.silent = Some(b);
            }
            crate::table::atom_term("true")
        }
        Expr::EnableTrace { flag, proc } | Expr::DisableTrace { flag, proc } => {
            // Record the action's evaluated operands; the interpreter resolves
            // the flag atom to a `trace_flags` bit and applies the set/clear to
            // the target PCB after the match decision (it owns the flag table +
            // process table). OTP's `matchEnableTrace`/`matchDisableTrace`
            // (`erl_db_util.c:2824-2879`) mutate the process flags inline and
            // push `am_true`; an unresolvable flag pushes `FAIL_TERM` with no
            // change, which the dispatch site mirrors by skipping the op.
            let enable = matches!(e, Expr::EnableTrace { .. });
            if let Some(flag_term) = eval_expr(flag, args, bindings, env) {
                let proc_term = proc
                    .as_ref()
                    .and_then(|p| eval_expr(p, args, bindings, env));
                actions.flag_ops.push(TraceFlagAction {
                    enable,
                    flag: flag_term,
                    proc: proc_term,
                });
            }
            crate::table::atom_term("true")
        }
        Expr::Trace {
            proc,
            disable,
            enable,
        } => {
            // `{trace, DisableFlags, EnableFlags}` (self) / `{trace, P,
            // DisableFlags, EnableFlags}`. Evaluate the optional proc target and
            // both flag LISTS, then expand each list into per-flag
            // `TraceFlagAction`s the dispatch site resolves + applies (same path
            // as `enable_trace`/`disable_trace`). Disables are recorded before
            // enables so that a flag named in both lists ends up ENABLED, which
            // is OTP's `matchTrace` order (`erl_db_util.c:3023`: it clears the
            // disable mask then ORs the enable mask). An unresolvable flag atom
            // is dropped by the dispatch site (no-op), matching OTP's runtime
            // `FAIL_TERM` skip for a bad flag. Evaluates to `true` (OTP pushes
            // `am_true` when the trace op is applied to a live process).
            let proc_term = proc
                .as_ref()
                .and_then(|p| eval_expr(p, args, bindings, env));
            let mut record = |list_expr: &Expr, enable: bool| {
                // A non-list operand records no ops (a runtime no-op), mirroring
                // `matchTrace`'s handling of a malformed flag list.
                if let Some(flags) =
                    eval_expr(list_expr, args, bindings, env).and_then(|l| term_to_list(&l))
                {
                    for flag in flags {
                        actions.flag_ops.push(TraceFlagAction {
                            enable,
                            flag,
                            proc: proc_term.clone(),
                        });
                    }
                }
            };
            record(disable, false);
            record(enable, true);
            crate::table::atom_term("true")
        }
        // A body LIST of trace exprs: OTP evaluates each, the last is the
        // pam_result; intermediate trace forms still fire their side effects.
        // `compile_body` already reduces a body list to its LAST expression,
        // so a multi-statement body with a leading `{return_trace}` arrives
        // here pre-reduced. The tuple/cons constructors recurse so a
        // `{return_trace}` nested in a constructed result still fires.
        Expr::Tuple(exprs) => {
            let elems: Vec<Term> = exprs
                .iter()
                .map(|ex| eval_trace_body(ex, args, bindings, env, actions))
                .collect();
            Term::tuple(elems)
        }
        Expr::List(head, tail) => {
            let h = eval_trace_body(head, args, bindings, env, actions);
            let t = eval_trace_body(tail, args, bindings, env, actions);
            Term::cons(h, t)
        }
        // Map constructor: recurse so a trace special form nested in a key or
        // value still fires its side effect; the map is built from the results.
        Expr::Map(pairs) => {
            let kvs: Vec<(Term, Term)> = pairs
                .iter()
                .map(|(k, v)| {
                    (
                        eval_trace_body(k, args, bindings, env, actions),
                        eval_trace_body(v, args, bindings, env, actions),
                    )
                })
                .collect();
            Term::map_from_pairs(kvs)
        }
        // Body sequence: run every element (so intermediate trace forms fire
        // their actions), return the last value as the pam_result.
        Expr::Seq(exprs) => {
            let mut last = crate::table::atom_term("true");
            for ex in exprs {
                last = eval_trace_body(ex, args, bindings, env, actions);
            }
            last
        }
        // Everything else: the ETS body evaluator (one shared engine).
        _ => eval_expr_body(e, args, bindings, env),
    }
}

// ---------------------------------------------------------------------------
// Arithmetic mini-evaluator (guard_tab[] arithmetic operators)
//
// These mirror the logic in dreamvm-bif-erlang/src/arith.rs but return
// Option<Term> instead of Result<Term, Exception> -- None is guard-fail.
// OTP source: erts/emulator/beam/erl_arith.c (erts_mixed_plus, etc.)
// ---------------------------------------------------------------------------

/// Extract an integer term as a `NumBigInt`, or `None` if not an integer.
/// Accepts `Repr::Int` (small) and `Repr::BigInt`. Mirrors `as_bigint` from
/// `dreamvm-bif-erlang/src/numeric.rs`.
#[inline]
fn as_bigint_opt(t: &Term) -> Option<NumBigInt> {
    match t.view() {
        ReprView::Int(n) => Some(NumBigInt::from(n)),
        ReprView::BigInt(n) => Some((*n).clone()),
        _ => None,
    }
}

/// Convert a `NumBigInt` to `f64`, saturating to +/- infinity for
/// out-of-range values. Mirrors `int_to_f64` in `arith.rs`.
#[inline]
fn bigint_to_f64(n: &NumBigInt) -> f64 {
    otp_bigint_to_f64(n).unwrap_or_else(|| {
        if *n < NumBigInt::ZERO {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }
    })
}

/// `+/2` -- OTP `erts_mixed_plus` (`erl_arith.c` line 314).
fn arith_add(a: Term, b: Term) -> Option<Term> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(r) = x.checked_add(y) {
                Some(Term::int(r))
            } else {
                Some(Term::bigint_or_int(NumBigInt::from(x) + NumBigInt::from(y)))
            }
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => Some(Term::float(fa + fb)),
        (ReprView::Float(fa), _) => {
            let bi = as_bigint_opt(&b)?;
            Some(Term::float(fa + bigint_to_f64(&bi)))
        }
        (_, ReprView::Float(fb)) => {
            let ai = as_bigint_opt(&a)?;
            Some(Term::float(bigint_to_f64(&ai) + fb))
        }
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai + bi))
        }
    }
}

/// `-/2` -- OTP `erts_mixed_minus` (`erl_arith.c` line 80).
fn arith_sub(a: Term, b: Term) -> Option<Term> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(r) = x.checked_sub(y) {
                Some(Term::int(r))
            } else {
                Some(Term::bigint_or_int(NumBigInt::from(x) - NumBigInt::from(y)))
            }
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => Some(Term::float(fa - fb)),
        (ReprView::Float(fa), _) => {
            let bi = as_bigint_opt(&b)?;
            Some(Term::float(fa - bigint_to_f64(&bi)))
        }
        (_, ReprView::Float(fb)) => {
            let ai = as_bigint_opt(&a)?;
            Some(Term::float(bigint_to_f64(&ai) - fb))
        }
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai - bi))
        }
    }
}

/// `*/2` -- OTP `erts_mixed_times` (`erl_arith.c` line 85).
fn arith_mul(a: Term, b: Term) -> Option<Term> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(r) = x.checked_mul(y) {
                Some(Term::int(r))
            } else {
                Some(Term::bigint_or_int(NumBigInt::from(x) * NumBigInt::from(y)))
            }
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => Some(Term::float(fa * fb)),
        (ReprView::Float(fa), _) => {
            let bi = as_bigint_opt(&b)?;
            Some(Term::float(fa * bigint_to_f64(&bi)))
        }
        (_, ReprView::Float(fb)) => {
            let ai = as_bigint_opt(&a)?;
            Some(Term::float(bigint_to_f64(&ai) * fb))
        }
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai * bi))
        }
    }
}

/// `//2` (float division) -- OTP `erts_mixed_div` (`erl_arith.c`).
/// Raises badarith on division-by-zero even for floats (OTP behaviour).
fn arith_fdiv(a: Term, b: Term) -> Option<Term> {
    // OTP's `/` BIF (am_Div): both args coerced to float, result is float.
    // Non-number args -> badarith (None).
    let af = term_to_f64(&a)?;
    let bf = term_to_f64(&b)?;
    if bf == 0.0 {
        return None; // badarith on division-by-zero
    }
    Some(Term::float(af / bf))
}

/// `div/2` -- integer division, truncates toward zero.
/// OTP: `erl_arith.c::intdiv_2` (line 95). Float args -> badarith (None).
fn arith_idiv(a: Term, b: Term) -> Option<Term> {
    if !a.is_integer() || !b.is_integer() {
        return None;
    }
    let b_zero = matches!(b.view(), ReprView::Int(0))
        || matches!(b.view(), ReprView::BigInt(n) if *n == NumBigInt::ZERO);
    if b_zero {
        return None;
    }
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            Some(Term::int(x.checked_div(y).unwrap_or_else(|| {
                // i64::MIN / -1 overflows; BigInt handles it correctly.
                (NumBigInt::from(x) / NumBigInt::from(y))
                    .to_i64()
                    .unwrap_or(i64::MIN)
            })))
        }
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai / bi))
        }
    }
}

/// `rem/2` -- integer remainder, sign follows dividend.
/// OTP: `erl_arith.c::rem_2` (line 108). Float args -> badarith (None).
fn arith_rem(a: Term, b: Term) -> Option<Term> {
    if !a.is_integer() || !b.is_integer() {
        return None;
    }
    let b_zero = matches!(b.view(), ReprView::Int(0))
        || matches!(b.view(), ReprView::BigInt(n) if *n == NumBigInt::ZERO);
    if b_zero {
        return None;
    }
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            Some(Term::int(x.checked_rem(y).unwrap_or_else(|| {
                // i64::MIN % -1 is defined as 0.
                (NumBigInt::from(x) % NumBigInt::from(y))
                    .to_i64()
                    .unwrap_or(0)
            })))
        }
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai % bi))
        }
    }
}

/// `-/1` -- unary negation. OTP: `bif.c::minus_1`.
fn arith_neg(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Int(x) => {
            if let Some(r) = x.checked_neg() {
                Some(Term::int(r))
            } else {
                Some(Term::bigint_or_int(-NumBigInt::from(x)))
            }
        }
        ReprView::BigInt(n) => Some(Term::bigint_or_int(-(*n).clone())),
        ReprView::Float(f) => Some(Term::float(-f)),
        _ => None,
    }
}

/// Convert a number term to `f64` for float-division. Non-numbers -> `None`.
fn term_to_f64(t: &Term) -> Option<f64> {
    match t.view() {
        ReprView::Int(n) => Some(n as f64),
        ReprView::BigInt(n) => Some(bigint_to_f64(n)),
        ReprView::Float(f) => Some(f),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Bitwise mini-evaluator (guard_tab[] bitwise operators)
//
// Mirror of dreamvm-bif-erlang/src/bitwise.rs with Option<Term> returns.
// OTP source: erts/emulator/beam/erl_arith.c (erts_band, erts_bor, etc.)
// ---------------------------------------------------------------------------

/// Maximum shift count (defensive cap). Mirrors `MAX_SHIFT_BITS` in
/// `dreamvm-bif-erlang/src/bitwise.rs`. ~16 million bits; any larger shift
/// on a non-zero value would require a multi-MiB bignum allocation.
const MAX_SHIFT_BITS: i64 = 1 << 24;

fn bitwise_band(a: Term, b: Term) -> Option<Term> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => Some(Term::int(x & y)),
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai & bi))
        }
    }
}

fn bitwise_bor(a: Term, b: Term) -> Option<Term> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => Some(Term::int(x | y)),
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai | bi))
        }
    }
}

fn bitwise_bxor(a: Term, b: Term) -> Option<Term> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => Some(Term::int(x ^ y)),
        _ => {
            let ai = as_bigint_opt(&a)?;
            let bi = as_bigint_opt(&b)?;
            Some(Term::bigint_or_int(ai ^ bi))
        }
    }
}

fn bitwise_bnot(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Int(x) => Some(Term::int(!x)),
        ReprView::BigInt(n) => Some(Term::bigint_or_int(!(*n).clone())),
        _ => None,
    }
}

/// Shared shift implementation. `right_shift = true` for `bsr`.
/// Mirrors `shift()` in `dreamvm-bif-erlang/src/bitwise.rs`.
/// Returns `None` on non-integer args or system_limit (huge left-shift).
/// OTP: `erl_arith.c::erts_shift` (line 138).
fn bitwise_shift(a: Term, b: Term, right_shift: bool) -> Option<Term> {
    let value = as_bigint_opt(&a)?;
    let count_big = as_bigint_opt(&b)?;
    let signed_count: i64 = match count_big.to_i64() {
        Some(c) => c,
        None => {
            // Bignum count: approximate OTP collapse.
            if value.bits() == 0 {
                return Some(Term::int(0));
            }
            if count_big.sign() == num_bigint::Sign::Plus {
                if right_shift {
                    return Some(if value.sign() == num_bigint::Sign::Minus {
                        Term::int(-1)
                    } else {
                        Term::int(0)
                    });
                }
                return None; // system_limit -> guard-fail
            }
            if right_shift {
                return None; // system_limit -> guard-fail
            }
            return Some(if value.sign() == num_bigint::Sign::Minus {
                Term::int(-1)
            } else {
                Term::int(0)
            });
        }
    };

    let effective_left = if right_shift {
        -signed_count
    } else {
        signed_count
    };

    if effective_left == 0 {
        return Some(Term::bigint_or_int(value));
    }
    if effective_left > 0 {
        if value.bits() == 0 {
            return Some(Term::int(0));
        }
        if effective_left > MAX_SHIFT_BITS {
            return None; // system_limit -> guard-fail
        }
        Some(Term::bigint_or_int(value << effective_left as usize))
    } else {
        let amount = (-effective_left) as usize;
        Some(Term::bigint_or_int(value >> amount))
    }
}

// ---------------------------------------------------------------------------
// BIF guard call mini-evaluator
//
// Mirrors the corresponding BIF functions in dreamvm-bif-erlang/src/arith.rs.
// All return Option<Term> (None = guard-fail / badarg).
// ---------------------------------------------------------------------------

/// `abs/1` -- OTP `erl_bif_misc.c::abs_1`.
/// `binary_part/2,3` -- OTP `erl_bif_binary.c::erts_binary_part` (line 1954).
///
/// `bin` must be a binary; `pos` a non-negative integer (`term_to_Uint`);
/// `len` a signed integer (`term_to_Sint`). A negative `len` counts backward:
/// `len = -len`, badarg if `len > pos`, else `pos -= len`. The window
/// `[pos, pos+len)` must fit within the binary. Any violation is `badarg`,
/// which in match-spec context is guard-fail (`None`).
///
/// DREAM binaries are `Vec<u8>` (byte-granular), so the bit arithmetic in OTP
/// collapses to byte indexing. A `pos`/`len` that exceeds `usize` (only via a
/// bignum) cannot index a real binary -> out of bounds -> `None`.
fn binary_part(bin: &Term, pos: &Term, len: &Term) -> Option<Term> {
    let ReprView::Binary(bytes) = bin.view() else {
        return None; // not a binary -> badarg
    };
    // pos: term_to_Uint -- non-negative integer only (negative -> badarg).
    let pos = term_to_usize_nonneg(pos)?;
    // len: term_to_Sint -- any signed integer.
    let len = term_to_isize(len)?;

    let (start, length) = if len < 0 {
        let mag = len.unsigned_abs();
        // badarg if the backward window underflows the start.
        if mag > pos {
            return None;
        }
        (pos - mag, mag)
    } else {
        (pos, len as usize)
    };

    // Window must fit: start + length <= byte_size. `checked_add` guards the
    // (start + length) overflow OTP checks explicitly.
    let end = start.checked_add(length)?;
    if end > bytes.len() {
        return None; // out of bounds -> badarg
    }
    Some(Term::binary(bytes[start..end].to_vec()))
}

/// Extract a non-negative `usize` from an integer term (OTP `term_to_Uint`):
/// `None` for non-integers, negatives, or values exceeding `usize`.
fn term_to_usize_nonneg(t: &Term) -> Option<usize> {
    match t.view() {
        ReprView::Int(n) if n >= 0 => usize::try_from(n).ok(),
        ReprView::BigInt(n) if !n.is_negative() => n.to_usize(),
        _ => None,
    }
}

/// Extract a signed `isize` from an integer term (OTP `term_to_Sint`):
/// `None` for non-integers or values exceeding `isize`.
fn term_to_isize(t: &Term) -> Option<isize> {
    match t.view() {
        ReprView::Int(n) => isize::try_from(n).ok(),
        ReprView::BigInt(n) => n.to_isize(),
        _ => None,
    }
}

fn bif_abs(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Int(n) => {
            if n == i64::MIN {
                Some(Term::bigint_or_int(-NumBigInt::from(n)))
            } else {
                Some(Term::int(n.abs()))
            }
        }
        ReprView::BigInt(n) => Some(Term::bigint_or_int(n.abs())),
        ReprView::Float(f) => Some(Term::float(f.abs())),
        _ => None,
    }
}

/// `float/1` -- OTP `erl_bif_guard.c::erlang_float_1`.
fn bif_float(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Float(_) => Some(a),
        ReprView::Int(n) => Some(Term::float(n as f64)),
        ReprView::BigInt(n) => otp_bigint_to_f64(n).map(Term::float),
        _ => None,
    }
}

/// `round/1` -- OTP `erl_bif_misc.c::round_1`.
fn bif_round(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Some(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return None;
            }
            let rounded = f.round();
            if rounded >= i64::MIN as f64 && rounded <= i64::MAX as f64 {
                Some(Term::int(rounded as i64))
            } else {
                let big = NumBigInt::from_f64(rounded)?;
                Some(Term::bigint_or_int(big))
            }
        }
        _ => None,
    }
}

/// `trunc/1` -- OTP `erl_bif_misc.c::trunc_1`.
fn bif_trunc(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Some(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return None;
            }
            let truncated = f.trunc();
            if truncated >= i64::MIN as f64 && truncated <= i64::MAX as f64 {
                Some(Term::int(truncated as i64))
            } else {
                let big = NumBigInt::from_f64(truncated)?;
                Some(Term::bigint_or_int(big))
            }
        }
        _ => None,
    }
}

/// `ceil/1` -- OTP `erl_bif_misc.c::ceil_1`.
fn bif_ceil(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Some(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return None;
            }
            let v = f.ceil();
            if v >= i64::MIN as f64 && v <= i64::MAX as f64 {
                Some(Term::int(v as i64))
            } else {
                let big = NumBigInt::from_f64(v)?;
                Some(Term::bigint_or_int(big))
            }
        }
        _ => None,
    }
}

/// `floor/1` -- OTP `erl_bif_misc.c::floor_1`.
fn bif_floor(a: Term) -> Option<Term> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Some(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return None;
            }
            let v = f.floor();
            if v >= i64::MIN as f64 && v <= i64::MAX as f64 {
                Some(Term::int(v as i64))
            } else {
                let big = NumBigInt::from_f64(v)?;
                Some(Term::bigint_or_int(big))
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Boolean helpers
// ---------------------------------------------------------------------------

/// Read a term as an exact Erlang boolean: `Some(true)` for the atom `true`,
/// `Some(false)` for the atom `false`, `None` for everything else.
///
/// `None` is the guard-fail path: every match-spec site that consumes a
/// boolean (matchTrue, matchAnd/matchOr, matchAndAlso/matchOrElse, not_1,
/// xor_2) FAILs on a non-boolean rather than coercing. The authoritative
/// shape is matchTrue (`erl_db_util.c:2675-2678`):
///
/// ```c
/// case matchTrue:
///     if (*--esp != am_true)
///         FAIL();
///     break;
/// ```
///
/// Probed on OTP 29.0.5: guard `[{'+',1,1}]` (evaluating to 2) selects
/// nothing -- there is no truthiness coercion anywhere in match-spec
/// evaluation.
#[inline]
fn term_as_bool(t: &Term) -> Option<bool> {
    t.as_boolean()
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse `'$N'` variable syntax. Returns `Some(N)` or `None`.
fn parse_dollar_var(name: &str) -> Option<u32> {
    let rest = name.strip_prefix('$')?;
    rest.parse::<u32>().ok()
}

/// Extract the atom name from a `Term::Atom`, or `None`.
fn atom_name(t: &Term) -> Option<&str> {
    if let ReprView::Atom(a) = t.view() {
        Some(a.atom().as_str())
    } else {
        None
    }
}

fn check_arity(elems: &[Term], expected: usize, op: &str) -> CompileResult<()> {
    if elems.len() != expected {
        Err(format!(
            "'{op}' requires {expected} elements but got {}",
            elems.len()
        )
        .into())
    } else {
        Ok(())
    }
}

/// Convert a BEAM list `Term` to a `Vec<Term>`.
///
/// Returns `None` if `t` is not a proper list.
pub fn term_to_list(t: &Term) -> Option<Vec<Term>> {
    let mut result = Vec::new();
    let mut current = t;
    loop {
        match current.view() {
            ReprView::Nil => return Some(result),
            ReprView::Cons(cell_h, cell_t) => {
                result.push(cell_h.clone());
                current = cell_t;
            }
            _ => return None,
        }
    }
}

/// Convert a `Vec<Term>` to a BEAM proper list.
pub fn vec_to_list(v: Vec<Term>) -> Term {
    let mut list = Term::nil();
    for t in v.into_iter().rev() {
        list = Term::cons(t, list);
    }
    list
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_bif_traits::TraceMatchSpecTarget;

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn float(f: f64) -> Term {
        Term::float(f)
    }

    fn atom(s: &str) -> Term {
        Term::atom_indexed(dreamvm_term::AtomIndex::pack(
            s.parse::<erly_symbols::Atom>().unwrap(),
            0,
            0,
        ))
    }

    /// Excessive nesting in every recursive compiler arm is a typed compile
    /// failure rather than a native-stack overflow. The source stays borrowed,
    /// and the thread-local depth is released before the next compilation.
    ///
    /// OTP 29.0.5's `trace_SUITE:ms_excessive_nesting` first compiles 100
    /// nested `or` expressions and then submits one million levels. It accepts
    /// `system_limit` or successful explicit-stack compilation, never a dead
    /// emulator. DREAM's compiler returns the same named refusal once its
    /// explicit active-frame bound is crossed.
    #[test]
    fn excessive_nesting_is_bounded_across_head_guard_and_body_compilation() {
        std::thread::Builder::new()
            // This is the production BEAM scheduler stack. A larger helper
            // stack would mask the exact abort this test guards against.
            .stack_size(16 * 1024 * 1024)
            .spawn(excessive_nesting_body)
            .expect("spawn a deep-term fixture thread")
            .join()
            .expect("the compile-depth cap must keep the fixture thread alive");
    }

    fn excessive_nesting_body() {
        fn nested_singleton_lists(depth: u32, leaf: Term) -> Term {
            let mut nested = leaf;
            for _ in 0..depth {
                nested = list(vec![nested]);
            }
            nested
        }

        fn nested_or(depth: u32) -> Term {
            let mut cond = atom("true");
            for n in 0..depth {
                cond = tuple(vec![
                    atom("or"),
                    tuple(vec![atom("=:="), int(i64::from(n)), atom("$1")]),
                    cond,
                ]);
            }
            cond
        }

        fn assert_refused_without_consuming_source(label: &str, source: Term) {
            let source_before = source.clone();
            let error = compile_match_spec(&source).expect_err("past the cap must not compile");
            assert_eq!(
                error,
                MatchSpecCompileError::SystemLimit,
                "{label} refusal must retain the system-limit error class"
            );
            assert!(
                matches!(
                    compile_match_spec_cached(&source),
                    Err(MatchSpecCompileError::SystemLimit)
                ),
                "{label} cached refusal must retain the error class"
            );
            SPEC_CACHE.with(|cache| {
                assert!(
                    cache.borrow().is_empty(),
                    "{label} refusal published a cache entry"
                );
            });
            assert_eq!(
                source, source_before,
                "{label} compile must borrow its source"
            );
            COMPILE_DEPTH
                .with(|depth| assert_eq!(depth.get(), 0, "{label} refusal leaked compile depth"));

            let recovery = build_spec(atom("_"), vec![], atom("true"));
            assert!(
                compile_match_spec(&recovery).is_ok(),
                "{label} refusal must not poison the next compilation"
            );
        }

        let reasonable = build_spec(list(vec![atom("$1")]), vec![nested_or(100)], atom("$1"));
        assert!(
            compile_match_spec(&reasonable).is_ok(),
            "the substantial nesting accepted by OTP must remain legal"
        );

        let excessive = MAX_COMPILE_DEPTH + 16;
        assert_refused_without_consuming_source(
            "head",
            build_spec(
                nested_singleton_lists(excessive, atom("_")),
                vec![],
                atom("true"),
            ),
        );
        assert_refused_without_consuming_source(
            "guard",
            build_spec(
                list(vec![atom("$1")]),
                vec![nested_or(excessive)],
                atom("$1"),
            ),
        );
        assert_refused_without_consuming_source(
            "body",
            build_spec(
                atom("_"),
                vec![],
                list(vec![nested_singleton_lists(excessive, atom("true"))]),
            ),
        );
    }

    #[test]
    fn trace_dialect_and_compile_depth_restore_after_unwind() {
        assert_eq!(trace_compile_target(), None);
        COMPILE_DEPTH.with(|depth| assert_eq!(depth.get(), 0));

        let unwind = std::panic::catch_unwind(|| {
            with_trace_dialect(TraceMatchSpecTarget::Call, || {
                let _depth = CompileDepth::enter().expect("first depth");
                assert_eq!(trace_compile_target(), Some(TraceMatchSpecTarget::Call));
                panic!("injected compile panic");
            });
        });
        assert!(unwind.is_err());
        assert_eq!(
            trace_compile_target(),
            None,
            "panic leaked trace dialect state"
        );
        COMPILE_DEPTH.with(|depth| assert_eq!(depth.get(), 0, "panic leaked compile depth"));

        with_trace_dialect(TraceMatchSpecTarget::Call, || {
            assert_eq!(trace_compile_target(), Some(TraceMatchSpecTarget::Call));
            with_trace_dialect(TraceMatchSpecTarget::Send, || {
                assert_eq!(trace_compile_target(), Some(TraceMatchSpecTarget::Send));
            });
            assert_eq!(
                trace_compile_target(),
                Some(TraceMatchSpecTarget::Call),
                "nested compile lost the outer dialect"
            );
        });
        assert_eq!(trace_compile_target(), None);
    }

    #[test]
    fn trace_targets_apply_otp_special_form_permissions() {
        let message = build_spec(
            atom("_"),
            vec![],
            list(vec![tuple(vec![atom("message"), atom("true")])]),
        );
        let process_dump = build_spec(
            atom("_"),
            vec![],
            list(vec![tuple(vec![
                atom("message"),
                tuple(vec![atom("process_dump")]),
            ])]),
        );
        let caller = build_spec(
            atom("_"),
            vec![],
            list(vec![tuple(vec![
                atom("message"),
                tuple(vec![atom("caller")]),
            ])]),
        );

        assert!(
            compile_trace_match_spec_for_target(&message, TraceMatchSpecTarget::Receive).is_ok(),
            "receive patterns retain base trace forms"
        );
        assert!(
            compile_trace_match_spec_for_target(&process_dump, TraceMatchSpecTarget::Receive)
                .is_err(),
            "receive patterns reject process-trace operations"
        );
        assert!(
            compile_trace_match_spec_for_target(&process_dump, TraceMatchSpecTarget::Send).is_ok(),
            "send patterns permit process-trace operations"
        );
        assert!(
            compile_trace_match_spec_for_target(&caller, TraceMatchSpecTarget::Send).is_err(),
            "send patterns reject call-only inspection"
        );
        assert!(
            compile_trace_match_spec_for_target(&caller, TraceMatchSpecTarget::Call).is_ok(),
            "function and on-load patterns permit call inspection"
        );
    }

    #[test]
    fn atom_name_borrows_the_term_atom() {
        let value = atom("borrowed_name");
        let ReprView::Atom(atom) = value.view() else {
            panic!("expected atom");
        };

        assert!(std::ptr::eq(
            atom_name(&value).expect("atom name"),
            atom.atom().as_str(),
        ));
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term::tuple(elems)
    }

    fn nil() -> Term {
        Term::nil()
    }

    fn list(v: Vec<Term>) -> Term {
        vec_to_list(v)
    }

    // Build an improper list `[head | tail]` (a single cons cell).
    fn cons(head: Term, tail: Term) -> Term {
        Term::cons(head, tail)
    }

    // Build a match spec term: [{Head, Guards, Body}]
    fn build_spec(head: Term, guards: Vec<Term>, body: Term) -> Term {
        // OTP match-spec bodies are always `[Expr]` lists. For test readability
        // many call sites pass a bare expression (e.g. `atom("$1")`); wrap it so
        // the resulting spec is the OTP-legal single-element-body form. A body
        // that is already a list (cons or nil) is passed through unchanged so
        // tests exercising the literal `[]` / `[E1,E2]` / improper-list cases
        // keep their exact shape.
        let body = match body.view() {
            ReprView::Cons(_, _) | ReprView::Nil => body,
            _ => list(vec![body]),
        };
        let guards_list = list(guards);
        let clause = tuple(vec![head, guards_list, body]);
        list(vec![clause])
    }

    // -----------------------------------------------------------------------
    // Per-scheduler compiled-spec memo (compile_match_spec_cached)
    // -----------------------------------------------------------------------

    /// A repeated identical spec is a cache HIT: the second call returns the
    /// SAME `Rc<MatchSpec>` allocation (proving no re-parse), and a structurally
    /// DIFFERENT spec never aliases it. Both programs must also run correctly --
    /// the memo is transparent, not just fast.
    #[test]
    fn cached_compile_hits_on_identical_spec_and_never_aliases_a_different_one() {
        // Spec A: bind first element of a 2-tuple, return it. Use a distinctive
        // literal so this test's entries do not collide with other tests sharing
        // the worker thread's cache (a collision would be a correct hit anyway).
        let a1 = build_spec(tuple(vec![atom("$1"), int(777_001)]), vec![], atom("$1"));
        let first = compile_match_spec_cached(&a1).unwrap();
        // A freshly-built but structurally-identical spec term must hit.
        let a2 = build_spec(tuple(vec![atom("$1"), int(777_001)]), vec![], atom("$1"));
        let second = compile_match_spec_cached(&a2).unwrap();
        assert!(
            Rc::ptr_eq(&first, &second),
            "identical spec must return the memoized program (a cache hit)"
        );

        // A different spec must compile to its OWN program, never aliasing A.
        let b = build_spec(tuple(vec![int(777_002), atom("$1")]), vec![], atom("$1"));
        let b_prog = compile_match_spec_cached(&b).unwrap();
        assert!(
            !Rc::ptr_eq(&first, &b_prog),
            "a structurally-different spec must not alias another's program"
        );

        // Both programs run correctly (transparency, not just identity).
        assert_eq!(
            first.run(&tuple(vec![int(5), int(777_001)])),
            Some(int(5)),
            "spec A binds+returns the first element"
        );
        assert_eq!(
            b_prog.run(&tuple(vec![int(777_002), int(9)])),
            Some(int(9)),
            "spec B binds+returns the second element"
        );
    }

    /// Interleaving two distinct specs many times (MRU churn) never cross-
    /// contaminates: each always yields its own correct result. Then blow past
    /// `SPEC_CACHE_CAP` with unique throwaway specs to force eviction and prove
    /// a re-queried evicted spec recompiles correctly (miss falls through).
    #[test]
    fn cached_compile_interleaved_and_evicted_specs_stay_correct() {
        let a = build_spec(tuple(vec![atom("$1"), atom("_")]), vec![], atom("$1"));
        let b = build_spec(tuple(vec![atom("_"), atom("$1")]), vec![], atom("$1"));
        let obj = tuple(vec![int(11), int(22)]);
        for _ in 0..64 {
            assert_eq!(
                compile_match_spec_cached(&a).unwrap().run(&obj),
                Some(int(11))
            );
            assert_eq!(
                compile_match_spec_cached(&b).unwrap().run(&obj),
                Some(int(22))
            );
        }
        // Overflow the cache with unique specs (each pins a unique literal key),
        // evicting A, then re-query A: a miss recompiles it correctly.
        for k in 0..(SPEC_CACHE_CAP as i64 + 8) {
            let junk = build_spec(
                tuple(vec![int(900_000 + k), atom("$1")]),
                vec![],
                atom("$1"),
            );
            let _ = compile_match_spec_cached(&junk).unwrap();
        }
        assert_eq!(
            compile_match_spec_cached(&a).unwrap().run(&obj),
            Some(int(11)),
            "an evicted spec recompiles to the correct program on re-query"
        );
    }

    // -----------------------------------------------------------------------
    // Wildcard match
    // -----------------------------------------------------------------------

    #[test]
    fn wildcard_matches_any_object_returns_matched_object() {
        // [{_, [], '$_'}] -- match anything, return the object itself.
        let spec_term = build_spec(atom("_"), vec![], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![int(1), int(2)]);
        let result = spec.run(&obj);
        assert_eq!(result, Some(obj));
    }

    // -----------------------------------------------------------------------
    // Variable binding and result
    // -----------------------------------------------------------------------

    #[test]
    fn variable_binding_returns_variable() {
        // [{{'$1', '_'}, [], '$1'}] -- bind first element, return it.
        let head = tuple(vec![atom("$1"), atom("_")]);
        let spec_term = build_spec(head, vec![], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![int(42), int(0)]);
        let result = spec.run(&obj);
        assert_eq!(result, Some(int(42)));
    }

    // -----------------------------------------------------------------------
    // Literal match
    // -----------------------------------------------------------------------

    #[test]
    fn literal_match_succeeds_on_equal_value() {
        let head = tuple(vec![int(5), atom("_")]);
        let spec_term = build_spec(head, vec![], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(5), int(99)]);
        assert!(spec.run(&matching).is_some());

        let non_matching = tuple(vec![int(6), int(99)]);
        assert!(spec.run(&non_matching).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: ==
    // -----------------------------------------------------------------------

    #[test]
    fn guard_eq_passes_when_variable_equals_literal() {
        // [{{'$1', '_'}, [{'==', '$1', 42}], '$1'}]
        let head = tuple(vec![atom("$1"), atom("_")]);
        let guard = tuple(vec![atom("=="), atom("$1"), int(42)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(42), int(0)]);
        assert_eq!(spec.run(&matching), Some(int(42)));

        let non_matching = tuple(vec![int(1), int(0)]);
        assert!(spec.run(&non_matching).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: is_integer
    // -----------------------------------------------------------------------

    #[test]
    fn guard_is_integer_passes_for_int() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_integer"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(99)]);
        assert!(spec.run(&matching).is_some());

        let non_matching = tuple(vec![atom("foo")]);
        assert!(spec.run(&non_matching).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: is_atom
    // -----------------------------------------------------------------------

    #[test]
    fn guard_is_atom_passes_for_atom() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_atom"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![atom("hello")])).is_some());
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: <
    // -----------------------------------------------------------------------

    #[test]
    fn guard_lt_filters_correctly() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("<"), atom("$1"), int(10)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(5)])).is_some());
        assert!(spec.run(&tuple(vec![int(10)])).is_none());
        assert!(spec.run(&tuple(vec![int(15)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Ordering comparators use arithmetic order (erts_cmp(exact=0)), NOT the
    // BEAM total order. The difference is ONLY on a mixed int/float numeric
    // tie: under the total order an equal-value int sorts before an equal-
    // value float, so `1 < 1.0` would be true; OTP's `sgt_2`/`slt_2`/... wrap
    // `erts_cmp(A, B, 0, 0)` where `1` and `1.0` are EQUAL, so `1 < 1.0` is
    // false and `1 =< 1.0` is true. Cross-type ordering (number vs atom)
    // still follows the standard term order. Every expected value probed live
    // on OTP 29.0.5 (escript over `ets:match_spec_run`).
    //
    // OTP source: `erl_db_util.c` `guard_tab[]` points the comparators at
    // `sgt_2`/`slt_2`/`sge_2`/`sle_2` (`erl_bif_guard.c`), each of which is
    // `CMP_GT`/`CMP_LT`/`CMP_GE`/`CMP_LE` (`erl_utils.h:125-130`) wrapping the
    // arithmetic `erts_cmp(A, B, 0, 0)` (the `exact=0` form).
    // -----------------------------------------------------------------------

    /// Run a single-comparator spec `[{ {'$1'}, [{Op, '$1', Rhs}], ['$1'] }]`
    /// against row `{V}`; `true` iff the row is selected.
    fn cmp_row(op: &str, v: Term, rhs: Term) -> bool {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom(op), atom("$1"), rhs]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();
        spec.run(&tuple(vec![v])).is_some()
    }

    #[test]
    fn cmp_int_vs_equal_float_is_arithmetic() {
        // OTP 29.0.5, row {1}, RHS 1.0 (and the float-LHS mirror, row {1.0},
        // RHS 1): the two numbers are arithmetically equal, so the strict
        // comparators are false and the non-strict ones are true.
        assert!(!cmp_row("<", int(1), float(1.0)), "1 < 1.0 must be false");
        assert!(!cmp_row(">", int(1), float(1.0)), "1 > 1.0 must be false");
        assert!(cmp_row("=<", int(1), float(1.0)), "1 =< 1.0 must be true");
        assert!(cmp_row(">=", int(1), float(1.0)), "1 >= 1.0 must be true");

        assert!(!cmp_row("<", float(1.0), int(1)), "1.0 < 1 must be false");
        assert!(!cmp_row(">", float(1.0), int(1)), "1.0 > 1 must be false");
        assert!(cmp_row("=<", float(1.0), int(1)), "1.0 =< 1 must be true");
        assert!(cmp_row(">=", float(1.0), int(1)), "1.0 >= 1 must be true");
    }

    #[test]
    fn cmp_int_vs_unequal_float_orders_by_value() {
        // OTP 29.0.5: unequal numeric values order by arithmetic value
        // regardless of int/float type.
        assert!(cmp_row("<", int(1), float(2.0)), "1 < 2.0");
        assert!(!cmp_row("<", int(2), float(1.0)), "not 2 < 1.0");
        assert!(cmp_row(">", int(2), float(1.0)), "2 > 1.0");
        assert!(cmp_row("=<", int(1), float(2.0)), "1 =< 2.0");
        assert!(cmp_row(">=", int(2), float(1.0)), "2 >= 1.0");
    }

    #[test]
    fn cmp_cross_type_preserves_term_order() {
        // OTP 29.0.5: number < atom under the standard term order; the
        // arithmetic tie only applies between two NUMBERS, so cross-type
        // ordering is unchanged.
        assert!(cmp_row("<", int(1), atom("a")), "1 < a (number < atom)");
        assert!(!cmp_row("<", atom("a"), int(1)), "not a < 1");
        assert!(cmp_row(">", atom("a"), int(1)), "a > 1");
        assert!(cmp_row("=<", int(1), atom("a")), "1 =< a");
        assert!(!cmp_row(">=", int(1), atom("a")), "not 1 >= a");
        // Equal atoms: non-strict true, strict false.
        assert!(cmp_row("=<", atom("a"), atom("a")), "a =< a");
        assert!(cmp_row(">=", atom("a"), atom("a")), "a >= a");
        assert!(!cmp_row("<", atom("a"), atom("a")), "not a < a");
    }

    #[test]
    fn cmp_same_type_unchanged() {
        // Same-type comparisons are untouched by the numeric-tie handling.
        assert!(cmp_row("<", int(1), int(2)), "1 < 2");
        assert!(!cmp_row("<", int(2), int(1)), "not 2 < 1");
        assert!(cmp_row("<", float(1.0), float(2.0)), "1.0 < 2.0");
        assert!(cmp_row("=<", int(1), int(1)), "1 =< 1");
        assert!(!cmp_row("<", int(1), int(1)), "not 1 < 1");
    }

    // -----------------------------------------------------------------------
    // List construction in expr position (dmc_list)
    //
    // OTP routes a LIST in a match-spec body/guard through `dmc_list`
    // (erl_db_util.c:4269), which compiles CAR and CDR recursively via
    // `dmc_expr` (dispatched at line 5610). A list element that is a
    // variable must therefore resolve to its BOUND value, not the literal
    // `'$N'` atom. All expected values probed live on OTP 29.0.5.
    // -----------------------------------------------------------------------

    #[test]
    fn body_flat_list_substitutes_bound_vars() {
        // OTP 29.0.5: body ['$1','$2'] over row {a,1,2} -> [a,1]
        //   [{{'$1','$2','$3'}, [], [['$1','$2']]}]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let body_list = list(vec![atom("$1"), atom("$2")]);
        let spec_term = build_spec(head, vec![], list(vec![body_list]));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(list(vec![atom("a"), int(1)])));
    }

    #[test]
    fn body_nested_list_substitutes_bound_vars() {
        // OTP 29.0.5: body [['$2','$3']] over row {a,1,2} -> [[1,2]]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let inner = list(vec![atom("$2"), atom("$3")]);
        let spec_term = build_spec(head, vec![], list(vec![inner]));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(list(vec![int(1), int(2)])));
    }

    #[test]
    fn body_improper_list_substitutes_both_ends() {
        // OTP 29.0.5: body [['$2'|'$3']] over row {a,1,2} -> [[1|2]]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let improper = cons(atom("$2"), atom("$3"));
        let spec_term = build_spec(head, vec![], list(vec![improper.clone()]));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        // Expected: [1 | 2] (improper).
        assert_eq!(spec.run(&obj), Some(cons(int(1), int(2))));
    }

    #[test]
    fn body_list_mixes_bound_vars_and_literals() {
        // OTP 29.0.5: body [['$2',foo]] over row {a,1,2} -> [[1,foo]]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let body_list = list(vec![atom("$2"), atom("foo")]);
        let spec_term = build_spec(head, vec![], list(vec![body_list]));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(list(vec![int(1), atom("foo")])));
    }

    #[test]
    fn body_list_element_evaluates_calls() {
        // OTP 29.0.5: body [[{'+','$2',1}]] over row {a,1,2} -> [[2]]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let plus = tuple(vec![atom("+"), atom("$2"), int(1)]);
        let inner = list(vec![plus]);
        let spec_term = build_spec(head, vec![], list(vec![inner]));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(list(vec![int(2)])));
    }

    #[test]
    fn guard_list_construction_compares_values() {
        // OTP 29.0.5: guard [{'==',['$2'],[1]}] over row {a,1,2} -> selects.
        //   [{{'$1','$2','$3'}, [{'==',['$2'],[1]}], ['$1']}]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let guard = tuple(vec![atom("=="), list(vec![atom("$2")]), list(vec![int(1)])]);
        let spec_term = build_spec(head, vec![guard], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();

        // Row {a,1,2}: ['$2'] -> [1], equals [1] -> selects, body '$1' -> a.
        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(atom("a")));
        // Row {a,9,2}: [9] /= [1] -> excluded.
        let obj2 = tuple(vec![atom("a"), int(9), int(2)]);
        assert_eq!(spec.run(&obj2), None);
    }

    #[test]
    fn body_empty_list_is_literal_nil() {
        // OTP 29.0.5: body [[]] over row {a,1,2} -> [[]]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let spec_term = build_spec(head, vec![], list(vec![nil()]));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(nil()));
    }

    #[test]
    fn body_list_with_bare_tuple_element_is_badarg() {
        // OTP 29.0.5: body [[{'$1','$2'}]] -> error:badarg (bare tuple in
        // expr position; tuples are written {{ ... }}). dmc_list recurses
        // into dmc_expr which rejects the bare tuple.
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let bare = tuple(vec![atom("$1"), atom("$2")]);
        let inner = list(vec![bare]);
        let spec_term = build_spec(head, vec![], list(vec![inner]));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "a bare tuple inside a list must raise badarg like OTP's dmc_list"
        );
    }

    #[test]
    fn body_list_with_unbound_var_is_badarg() {
        // OTP 29.0.5: body [['$5']] over a head binding $1..$3 -> error:badarg.
        // check_expr_vars must recurse into list elements.
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let inner = list(vec![atom("$5")]);
        let spec_term = build_spec(head, vec![], list(vec![inner]));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "an unbound variable inside a list must raise badarg"
        );
    }

    #[test]
    fn body_improper_list_with_bare_tuple_tail_is_badarg() {
        // OTP 29.0.5: body [['$2'|{'$3','$1'}]] -> error:badarg. The improper
        // tail is a bare tuple; dmc_list recurses CDR into dmc_expr -> reject.
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let bad_tail = tuple(vec![atom("$3"), atom("$1")]);
        let improper = cons(atom("$2"), bad_tail);
        let spec_term = build_spec(head, vec![], list(vec![improper]));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "a bare-tuple improper tail must raise badarg"
        );
    }

    #[test]
    fn guard_list_with_failing_element_fails_guard() {
        // A guard-fail (None) inside a list element propagates out of the
        // list build, failing the guard (the row is excluded). Probed on OTP
        // 29.0.5: guard [{'==', [{element,99,'$1'}], [foo]}] over {a,1,2}
        // -> [] (the out-of-range element/2 fails the guard).
        //   [{{'$1','$2','$3'}, [{'==',[{element,99,'$1'}],[foo]}], ['$1']}]
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let bad_elem = tuple(vec![atom("element"), int(99), atom("$1")]);
        let guard = tuple(vec![
            atom("=="),
            list(vec![bad_elem]),
            list(vec![atom("foo")]),
        ]);
        let spec_term = build_spec(head, vec![guard], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("a"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), None);
    }

    // -----------------------------------------------------------------------
    // Guard: not
    // -----------------------------------------------------------------------

    #[test]
    fn guard_not_inverts_result() {
        let head = tuple(vec![atom("$1")]);
        let inner = tuple(vec![atom("is_integer"), atom("$1")]);
        let guard = tuple(vec![atom("not"), inner]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // non-integer should pass (not(is_integer) = true)
        assert!(spec.run(&tuple(vec![atom("x")])).is_some());
        // integer should fail
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: and
    // -----------------------------------------------------------------------

    #[test]
    fn guard_and_requires_both() {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let g1 = tuple(vec![atom("is_integer"), atom("$1")]);
        let g2 = tuple(vec![atom("is_atom"), atom("$2")]);
        let guard = tuple(vec![atom("and"), g1, g2]);
        let spec_term = build_spec(head, vec![guard], atom("$$"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(1), atom("ok")])).is_some());
        assert!(spec.run(&tuple(vec![atom("x"), atom("ok")])).is_none());
        assert!(spec.run(&tuple(vec![int(1), int(2)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Result: $$ (all vars)
    // -----------------------------------------------------------------------

    #[test]
    fn result_all_vars_returns_list_of_bindings() {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let spec_term = build_spec(head, vec![], atom("$$"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![int(10), int(20)]);
        let result = spec.run(&obj);
        // Result should be a list containing the bound variables.
        assert!(result.is_some());
        let r = result.unwrap();
        // The list should contain int(10) and int(20) in some order.
        let elems = term_to_list(&r).unwrap();
        assert!(elems.contains(&int(10)));
        assert!(elems.contains(&int(20)));
    }

    // -----------------------------------------------------------------------
    // Multiple clauses: first match wins
    // -----------------------------------------------------------------------

    #[test]
    fn first_matching_clause_wins() {
        let head1 = tuple(vec![int(1)]);
        let clause1 = tuple(vec![head1, nil(), list(vec![int(100)])]);
        let head2 = tuple(vec![atom("_")]);
        let clause2 = tuple(vec![head2, nil(), list(vec![int(999)])]);
        let spec_term = list(vec![clause1, clause2]);
        let spec = compile_match_spec(&spec_term).unwrap();

        // First clause matches int(1): returns 100.
        let obj1 = tuple(vec![int(1)]);
        assert_eq!(spec.run(&obj1), Some(int(100)));

        // First clause doesn't match int(2); second clause (wildcard) matches.
        let obj2 = tuple(vec![int(2)]);
        assert_eq!(spec.run(&obj2), Some(int(999)));
    }

    // -----------------------------------------------------------------------
    // Compile errors
    // -----------------------------------------------------------------------

    #[test]
    fn compile_error_on_non_list_spec() {
        let result = compile_match_spec(&int(42));
        assert!(result.is_err());
    }

    #[test]
    fn compile_error_on_non_3tuple_clause() {
        let bad_clause = tuple(vec![atom("_"), nil()]); // only 2 elements
        let spec_term = list(vec![bad_clause]);
        let result = compile_match_spec(&spec_term);
        assert!(result.is_err());
    }

    #[test]
    fn compile_error_on_unknown_guard_op() {
        // Use an op that is genuinely not in the guard_tab[] set.
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("frobnicate"), atom("$1"), atom("foo")]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let result = compile_match_spec(&spec_term);
        assert!(
            result.is_err(),
            "frobnicate should not be a supported guard op"
        );
    }

    // -----------------------------------------------------------------------
    // Tuple result expression
    // -----------------------------------------------------------------------

    #[test]
    fn result_tuple_constructs_result() {
        // OTP-canonical tuple constructor: `{{'$2','$1'}}` (double brace).
        // A bare `{'$2','$1'}` is rejected in expr position (see
        // bare_tuple_in_expr_position_is_rejected).
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let body = tuple(vec![tuple(vec![atom("$2"), atom("$1")])]); // {{$2,$1}} swap
        let spec_term = build_spec(head, vec![], body);
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![int(1), int(2)]);
        let result = spec.run(&obj).unwrap();
        assert_eq!(result, tuple(vec![int(2), int(1)]));
    }

    // -----------------------------------------------------------------------
    // Strict expr position: bare tuple rejected (OTP dmc_expr semantics)
    // -----------------------------------------------------------------------

    #[test]
    fn bare_tuple_in_expr_position_is_rejected() {
        // OTP rejects a bare `{'$2','$1'}` in expr position with badarg
        // ("tuples are written {{ ... }}"). DREAM must too -- silently
        // element-constructing it returns a different shape than OTP.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let body = tuple(vec![atom("$2"), atom("$1")]); // bare, no double brace
        let spec_term = build_spec(head, vec![], body);
        let result = compile_match_spec(&spec_term);
        assert!(
            result.is_err(),
            "bare tuple in expr position must be rejected"
        );
    }

    #[test]
    fn arithmetic_eq_coerces_int_and_float() {
        // `{'==', '$1', 1.0}` matches int 1 (arithmetic: 1 == 1.0 is true).
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("=="), atom("$1"), Term::float(1.0)]);
        let spec = compile_match_spec(&build_spec(head, vec![guard], atom("$1"))).unwrap();
        assert!(spec.run(&tuple(vec![int(1)])).is_some());
        assert!(spec.run(&tuple(vec![int(2)])).is_none());
    }

    #[test]
    fn exact_eq_does_not_coerce_int_and_float() {
        // `{'=:=', '$1', 1.0}` does NOT match int 1 (exact: 1 =:= 1.0 is false).
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("=:="), atom("$1"), Term::float(1.0)]);
        let spec = compile_match_spec(&build_spec(head, vec![guard], atom("$1"))).unwrap();
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
        // But it does match an exact float 1.0.
        assert!(spec.run(&tuple(vec![Term::float(1.0)])).is_some());
    }

    // -----------------------------------------------------------------------
    // Guard: or
    // -----------------------------------------------------------------------

    #[test]
    fn guard_or_passes_when_either_succeeds() {
        let head = tuple(vec![atom("$1")]);
        let g1 = tuple(vec![atom("is_integer"), atom("$1")]);
        let g2 = tuple(vec![atom("is_atom"), atom("$1")]);
        let guard = tuple(vec![atom("or"), g1, g2]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(1)])).is_some());
        assert!(spec.run(&tuple(vec![atom("x")])).is_some());
        // float: neither int nor atom
        assert!(spec.run(&tuple(vec![Term::float(1.0)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Body: list form -- [Expr] -- OTP canonical body syntax
    // -----------------------------------------------------------------------

    #[test]
    fn list_body_returns_value_of_last_expr() {
        // OTP: match-spec body is [Expr]; most real specs use ['$_'] or ['$2'].
        // Spec: [{{'$1','$2'}, [{'==','$1',1}], ['$2']}]
        // Applied to {1, foo} -> foo.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let guard = tuple(vec![atom("=="), atom("$1"), int(1)]);
        let body = list(vec![atom("$2")]); // list body -- the OTP-canonical form
        let clause = tuple(vec![head, list(vec![guard]), body]);
        let spec_term = list(vec![clause]);
        let spec = compile_match_spec(&spec_term).unwrap();

        let matching = tuple(vec![int(1), atom("foo")]);
        assert_eq!(spec.run(&matching), Some(atom("foo")));

        // Non-matching: guard fails ($1 != 1).
        let non_matching = tuple(vec![int(2), atom("bar")]);
        assert!(spec.run(&non_matching).is_none());
    }

    #[test]
    fn list_body_dollar_underscore_returns_whole_object() {
        // OTP: ['$_'] is the idiomatic way to return the matched object.
        let head = tuple(vec![atom("$1"), atom("_")]);
        let body = list(vec![atom("$_")]); // ['$_']
        let spec_term = build_spec(head, vec![], body);
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![int(42), int(99)]);
        assert_eq!(spec.run(&obj), Some(obj.clone()));
    }

    // -----------------------------------------------------------------------
    // Guard: >=
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Constant-tuple constructor `{{...}}` in guard Expr position
    //
    // SPIKE: Phoenix.Tracker.State's `not_in/2` guard builds
    // `[{'not', {'=:=', '$3', {rep}}}]` where `rep` is a `{name, vsn}` tuple,
    // so `{rep}` compiles to `{{name, vsn}}` -- the OTP constant-tuple form.
    // The compiler must unwrap the outer arity-1 tuple and compare against the
    // inner `{name, vsn}` value. Verified against OTP 29.0.5 (see oracle).
    // -----------------------------------------------------------------------

    #[test]
    fn guard_constant_tuple_constructor_compares_against_inner_tuple() {
        // Head: {{'_','_','$1'}, '_', {'$3','_'}}  (Tracker tracked_values shape)
        // Guard: [{'not', {'=:=', '$3', {{nodea, 111}}}}]
        // Body: [{{'$1'}}]  (return key var)
        let rep_a = tuple(vec![atom("nodea"), int(111)]);
        let rep_b = tuple(vec![atom("nodeb"), int(222)]);
        let key_pat = tuple(vec![atom("_"), atom("_"), atom("$1")]);
        let head = tuple(vec![key_pat, atom("_"), tuple(vec![atom("$3"), atom("_")])]);
        // {rep} where rep is a tuple == the constant-tuple constructor {{...}}.
        let const_rep = tuple(vec![rep_a.clone()]);
        let eq = tuple(vec![atom("=:="), atom("$3"), const_rep]);
        let guard = tuple(vec![atom("not"), eq]);
        let body = list(vec![atom("$1")]);
        let clause = tuple(vec![head, list(vec![guard]), body]);
        let spec = compile_match_spec(&list(vec![clause])).unwrap();

        // Object with replica nodeb -> '$3' = nodeb != nodea -> not(...) true -> matches.
        let obj_b = tuple(vec![
            tuple(vec![atom("t2"), atom("p2"), atom("k2")]),
            atom("m2"),
            tuple(vec![rep_b.clone(), int(0)]),
        ]);
        assert_eq!(spec.run(&obj_b), Some(atom("k2")));

        // Object with replica nodea -> '$3' = nodea =:= nodea -> not(...) false -> filtered.
        let obj_a = tuple(vec![
            tuple(vec![atom("t1"), atom("p1"), atom("k1")]),
            atom("m1"),
            tuple(vec![rep_a.clone(), int(0)]),
        ]);
        assert!(spec.run(&obj_a).is_none());
    }

    #[test]
    fn guard_const_wrapper_treats_value_as_literal() {
        // OTP: `{const, V}` in expr position forces V to be a literal
        // (rather than re-compiled as a function call). Phoenix.Tracker.State's
        // `observe_removes` guard is `[{'/=', '$1', {const, local_replica}}]`
        // where `local_replica` is a runtime `{node, vsn}` tuple. Without the
        // `const` arm, the tuple is misinterpreted as a function call, the
        // compile fails, and `ets:select/3` raises badarg -- crashing
        // Phoenix.Tracker.Shard on every cross-node heartbeat.
        //
        // OTP source: `erl_db_util.c::dmc_expr` `am_const` arm.
        let rep_a = tuple(vec![atom("n1"), int(101)]);
        let rep_b = tuple(vec![atom("n2"), int(202)]);
        // Head: `{_, _, {'$1', _}}` matches Phoenix.Tracker.State.values shape.
        let head = tuple(vec![
            atom("_"),
            atom("_"),
            tuple(vec![atom("$1"), atom("_")]),
        ]);
        // Guard: `{'/=', '$1', {const, rep_a}}` -- "$1 must not equal rep_a".
        let const_rep = tuple(vec![atom("const"), rep_a.clone()]);
        let guard = tuple(vec![atom("/="), atom("$1"), const_rep]);
        let body = list(vec![atom("$_")]);
        let clause = tuple(vec![head, list(vec![guard]), body]);
        let spec = compile_match_spec(&list(vec![clause])).unwrap();

        // Object whose replica is rep_a -> guard `/=` is false -> filtered out.
        let obj_a = tuple(vec![
            atom("topic"),
            atom("pid"),
            tuple(vec![rep_a.clone(), int(0)]),
        ]);
        assert!(spec.run(&obj_a).is_none());

        // Object whose replica is rep_b -> guard `/=` is true -> returned.
        let obj_b = tuple(vec![
            atom("topic"),
            atom("pid"),
            tuple(vec![rep_b.clone(), int(0)]),
        ]);
        assert_eq!(spec.run(&obj_b), Some(obj_b.clone()));
    }

    #[test]
    fn body_constant_tuple_constructor_builds_inner_tuple() {
        // Body `[{{'$1','$2'}}]` constructs the 2-tuple {$1,$2} (Tracker form),
        // not a 1-tuple wrapping it.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let body = list(vec![tuple(vec![tuple(vec![atom("$1"), atom("$2")])])]);
        let clause = tuple(vec![head, nil(), body]);
        let spec = compile_match_spec(&list(vec![clause])).unwrap();
        let obj = tuple(vec![atom("k"), int(7)]);
        assert_eq!(spec.run(&obj), Some(tuple(vec![atom("k"), int(7)])));
    }

    #[test]
    fn guard_ge_passes_on_equal_and_greater() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom(">="), atom("$1"), int(5)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(5)])).is_some());
        assert!(spec.run(&tuple(vec![int(10)])).is_some());
        assert!(spec.run(&tuple(vec![int(4)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: is_integer -- BigInt coverage (regression guard for #57)
    //
    // OTP's is_integer/1 returns true for both small integers (is_small) and
    // bignums (is_big). The ETS guard must agree with the BIF on all inputs.
    // -----------------------------------------------------------------------

    fn bigint(n: num_bigint::BigInt) -> Term {
        Term::bigint(n)
    }

    #[test]
    fn guard_is_integer_passes_for_bigint() {
        // is_integer must return true for Repr::BigInt, not just Repr::Int.
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_integer"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // A value guaranteed outside i64 range -- Term::bigint cannot demote it.
        let big = bigint(num_bigint::BigInt::from(i64::MAX) + 1u64);
        let obj = tuple(vec![big.clone()]);
        assert!(
            spec.run(&obj).is_some(),
            "is_integer guard must match BigInt terms (bignum integers)"
        );
    }

    #[test]
    fn guard_is_number_passes_for_bigint() {
        // is_number must return true for Repr::BigInt as well as Int and Float.
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_number"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let big = bigint(num_bigint::BigInt::from(i64::MAX) + 1u64);
        let obj = tuple(vec![big.clone()]);
        assert!(
            spec.run(&obj).is_some(),
            "is_number guard must match BigInt terms"
        );
    }

    // -----------------------------------------------------------------------
    // Guard/BIF agreement: each Term::is_* helper must agree with its
    // corresponding erlang:is_*/1 BIF on all term shapes.
    //
    // This test is the "single source of truth" regression net: if a helper
    // diverges from the BIF, this catches it without needing a full VM run.
    // -----------------------------------------------------------------------

    #[test]
    fn ets_guard_is_integer_agrees_with_term_is_integer_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (int(0), true),
            (int(i64::MAX), true),
            (int(i64::MIN), true),
            // BigInt: must be true per OTP is_integer/1
            (bigint(num_bigint::BigInt::from(i64::MAX) + 1u64), true),
            (atom("foo"), false),
            (Term::float(1.0), false),
            (nil(), false),
            (tuple(vec![int(1)]), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_integer"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(
                result.is_some(),
                *expected,
                "is_integer guard result mismatch for {:?}: expected {}, got {}",
                term,
                expected,
                result.is_some()
            );
            // The Term::is_integer() helper must agree with the guard.
            assert_eq!(
                term.is_integer(),
                *expected,
                "Term::is_integer() disagrees with ETS guard for {:?}",
                term
            );
        }
    }

    #[test]
    fn ets_guard_is_number_agrees_with_term_is_number_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (int(0), true),
            (int(i64::MAX), true),
            (bigint(num_bigint::BigInt::from(i64::MAX) + 1u64), true),
            (Term::float(1.0), true),
            (atom("foo"), false),
            (nil(), false),
            (tuple(vec![int(1)]), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_number"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(
                result.is_some(),
                *expected,
                "is_number guard result mismatch for {:?}: expected {}, got {}",
                term,
                expected,
                result.is_some()
            );
            assert_eq!(
                term.is_number(),
                *expected,
                "Term::is_number() disagrees with ETS guard for {:?}",
                term
            );
        }
    }

    #[test]
    fn ets_guard_is_atom_agrees_with_term_is_atom_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (atom("foo"), true),
            (atom("true"), true),
            (int(1), false),
            (nil(), false),
            (tuple(vec![atom("a")]), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_atom"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_atom(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_float_agrees_with_term_is_float_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (Term::float(1.0), true),
            (Term::float(0.0), true),
            (int(1), false),
            (bigint(num_bigint::BigInt::from(i64::MAX) + 1u64), false),
            (atom("foo"), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_float"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_float(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_list_agrees_with_term_is_list_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (nil(), true),
            (list(vec![int(1)]), true),
            (list(vec![int(1), int(2)]), true),
            (int(1), false),
            (tuple(vec![int(1)]), false),
            (atom("foo"), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_list"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_list(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_tuple_agrees_with_term_is_tuple_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (tuple(vec![]), true),
            (tuple(vec![int(1), int(2)]), true),
            (int(1), false),
            (nil(), false),
            (atom("foo"), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_tuple"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_tuple(), *expected);
        }
    }

    #[test]
    fn ets_guard_is_binary_agrees_with_term_is_binary_on_all_shapes() {
        let cases: &[(Term, bool)] = &[
            (Term::binary(b"hello".to_vec()), true),
            (Term::binary(Vec::new()), true),
            (int(1), false),
            (atom("foo"), false),
            (nil(), false),
        ];
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_binary"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        for (term, expected) in cases {
            let result = spec.run(&tuple(vec![term.clone()]));
            assert_eq!(result.is_some(), *expected);
            assert_eq!(term.is_binary(), *expected);
        }
    }

    // -----------------------------------------------------------------------
    // New type-test guards: is_reference, is_port, is_function, is_map,
    // is_boolean.
    //
    // OTP: guard_tab[] entries in erl_db_util.c (line 572). These were
    // These share the ordinary expression evaluation path.
    // -----------------------------------------------------------------------

    #[test]
    fn guard_is_boolean_passes_for_true_and_false_atoms() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_boolean"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![atom("true")])).is_some());
        assert!(spec.run(&tuple(vec![atom("false")])).is_some());
        // other atoms, integers, floats are not booleans.
        assert!(spec.run(&tuple(vec![atom("maybe")])).is_none());
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
        assert!(spec.run(&tuple(vec![Term::float(1.0)])).is_none());
    }

    #[test]
    fn guard_is_map_passes_for_map_term() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_map"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let map = Term::map_from_pairs(vec![(atom("k"), int(1))]);
        assert!(spec.run(&tuple(vec![map])).is_some());
        assert!(spec.run(&tuple(vec![tuple(vec![int(1)])])).is_none());
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
    }

    // -----------------------------------------------------------------------
    // andalso / orelse / xor guards
    //
    // OTP: dmc_andalso / dmc_orelse in erl_db_util.c; xor in guard_tab[].
    // -----------------------------------------------------------------------

    #[test]
    fn guard_andalso_short_circuits_on_false_left_branch() {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let g1 = tuple(vec![atom("is_integer"), atom("$1")]);
        let g2 = tuple(vec![atom("is_atom"), atom("$2")]);
        let guard = tuple(vec![atom("andalso"), g1, g2]);
        let spec_term = build_spec(head, vec![guard], atom("$$"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // Both sides pass.
        assert!(spec.run(&tuple(vec![int(1), atom("ok")])).is_some());
        // Left side fails: short-circuit, right side not evaluated.
        assert!(spec.run(&tuple(vec![atom("x"), atom("ok")])).is_none());
        // Left side passes, right side fails.
        assert!(spec.run(&tuple(vec![int(1), int(2)])).is_none());
    }

    #[test]
    fn guard_orelse_short_circuits_on_true_left_branch() {
        let head = tuple(vec![atom("$1")]);
        let g1 = tuple(vec![atom("is_integer"), atom("$1")]);
        let g2 = tuple(vec![atom("is_atom"), atom("$1")]);
        let guard = tuple(vec![atom("orelse"), g1, g2]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // Integer: left branch true, right not evaluated.
        assert!(spec.run(&tuple(vec![int(1)])).is_some());
        // Atom: left false, right true.
        assert!(spec.run(&tuple(vec![atom("x")])).is_some());
        // Float: both false.
        assert!(spec.run(&tuple(vec![Term::float(1.0)])).is_none());
    }

    #[test]
    fn guard_xor_passes_when_exactly_one_is_true() {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let g1 = tuple(vec![atom("is_integer"), atom("$1")]);
        let g2 = tuple(vec![atom("is_atom"), atom("$2")]);
        let guard = tuple(vec![atom("xor"), g1, g2]);
        let spec_term = build_spec(head, vec![guard], atom("$$"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // true xor false = true.
        assert!(spec.run(&tuple(vec![int(1), int(1)])).is_some());
        // false xor true = true.
        assert!(spec.run(&tuple(vec![atom("x"), atom("y")])).is_some());
        // true xor true = false.
        assert!(spec.run(&tuple(vec![int(1), atom("y")])).is_none());
        // false xor false = false.
        assert!(spec.run(&tuple(vec![atom("x"), int(1)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Arithmetic guard sub-expressions
    //
    // These cover the {'+', A, B} family as sub-expressions inside comparison
    // guards. OTP: guard_tab[] am_Plus/Minus/Times/Div/div/rem.
    // -----------------------------------------------------------------------

    #[test]
    fn arithmetic_add_in_guard_subexpr_passes() {
        // [{{'$1'}, [{'>', {'+', '$1', 3}, 10}], '$1'}]
        // $1 + 3 > 10 -- matches when $1 > 7.
        let head = tuple(vec![atom("$1")]);
        let add = tuple(vec![atom("+"), atom("$1"), int(3)]);
        let guard = tuple(vec![atom(">"), add, int(10)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(8)])).is_some()); // 8 + 3 = 11 > 10
        assert!(spec.run(&tuple(vec![int(7)])).is_none()); // 7 + 3 = 10, not > 10
    }

    #[test]
    fn arithmetic_sub_in_guard_subexpr() {
        // {'-', '$1', 5} > 0 -- matches when $1 > 5.
        let head = tuple(vec![atom("$1")]);
        let sub = tuple(vec![atom("-"), atom("$1"), int(5)]);
        let guard = tuple(vec![atom(">"), sub, int(0)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(6)])).is_some()); // 6-5=1 > 0
        assert!(spec.run(&tuple(vec![int(5)])).is_none()); // 5-5=0, not > 0
        assert!(spec.run(&tuple(vec![int(4)])).is_none()); // 4-5=-1
    }

    #[test]
    fn arithmetic_mul_in_guard_subexpr() {
        // {'*', '$1', 2} == 6 -- matches when $1 == 3.
        let head = tuple(vec![atom("$1")]);
        let mul = tuple(vec![atom("*"), atom("$1"), int(2)]);
        let guard = tuple(vec![atom("=="), mul, int(6)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(3)])).is_some());
        assert!(spec.run(&tuple(vec![int(4)])).is_none());
    }

    #[test]
    fn arithmetic_idiv_in_guard_subexpr() {
        // {'div', '$1', 3} == 2 -- matches when $1 in [6,7,8].
        let head = tuple(vec![atom("$1")]);
        let d = tuple(vec![atom("div"), atom("$1"), int(3)]);
        let guard = tuple(vec![atom("=="), d, int(2)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(6)])).is_some());
        assert!(spec.run(&tuple(vec![int(7)])).is_some());
        assert!(spec.run(&tuple(vec![int(8)])).is_some());
        assert!(spec.run(&tuple(vec![int(9)])).is_none());
        assert!(spec.run(&tuple(vec![int(5)])).is_none());
    }

    #[test]
    fn arithmetic_rem_in_guard_subexpr() {
        // {'rem', '$1', 2} == 0 -- matches even integers.
        let head = tuple(vec![atom("$1")]);
        let r = tuple(vec![atom("rem"), atom("$1"), int(2)]);
        let guard = tuple(vec![atom("=="), r, int(0)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(0)])).is_some());
        assert!(spec.run(&tuple(vec![int(2)])).is_some());
        assert!(spec.run(&tuple(vec![int(4)])).is_some());
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
        assert!(spec.run(&tuple(vec![int(3)])).is_none());
    }

    #[test]
    fn arithmetic_badarg_in_guard_subexpr_causes_guard_fail() {
        // OTP: a badarg inside a guard expression causes the guard to fail
        // (filter out the row), not raise an exception. DREAM mirrors this
        // via Option<Term> -- None propagates as guard-fail.
        //
        // {'+', '$1', atom} tries to add an atom to a number; badarg.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let add = tuple(vec![atom("+"), atom("$1"), atom("$2")]);
        let guard = tuple(vec![atom(">"), add, int(0)]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // $1=1, $2=2: 1+2=3 > 0 passes.
        assert!(spec.run(&tuple(vec![int(1), int(2)])).is_some());
        // $1=1, $2=atom: 1+atom -> badarg -> guard-fail.
        assert!(spec.run(&tuple(vec![int(1), atom("oops")])).is_none());
    }

    #[test]
    fn arithmetic_div_by_zero_causes_guard_fail() {
        // {'div', '$1', 0} -> badarith -> guard-fail.
        let head = tuple(vec![atom("$1")]);
        let d = tuple(vec![atom("div"), atom("$1"), int(0)]);
        let guard = tuple(vec![atom("=="), d, int(0)]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // All rows filtered regardless of $1.
        assert!(spec.run(&tuple(vec![int(0)])).is_none());
        assert!(spec.run(&tuple(vec![int(5)])).is_none());
    }

    // -----------------------------------------------------------------------
    // Unary arithmetic: +/1 and -/1
    // -----------------------------------------------------------------------

    #[test]
    fn unary_plus_passes_numbers_through() {
        // {'+', '$1'} == '$1' for any number.
        let head = tuple(vec![atom("$1")]);
        let uplus = tuple(vec![atom("+"), atom("$1")]);
        let guard = tuple(vec![atom("=="), uplus, atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(42)])).is_some());
        assert!(spec.run(&tuple(vec![Term::float(1.5)])).is_some());
    }

    #[test]
    fn unary_minus_negates_integer() {
        // {'-', '$1'} == -5 matches when $1 == 5.
        let head = tuple(vec![atom("$1")]);
        let neg = tuple(vec![atom("-"), atom("$1")]);
        let guard = tuple(vec![atom("=="), neg, int(-5)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(5)])).is_some());
        assert!(spec.run(&tuple(vec![int(-5)])).is_none()); // -(-5) == 5, not -5
    }

    // -----------------------------------------------------------------------
    // Bitwise guard sub-expressions
    //
    // OTP: guard_tab[] am_band/bor/bxor/bnot/bsl/bsr.
    // -----------------------------------------------------------------------

    #[test]
    fn bitwise_band_filters_by_mask() {
        // {'band', '$1', 0xFF} == 0xAB -- matches when low byte of $1 is 0xAB.
        let head = tuple(vec![atom("$1")]);
        let mask = tuple(vec![atom("band"), atom("$1"), int(0xFF)]);
        let guard = tuple(vec![atom("=="), mask, int(0xAB)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(0xAB)])).is_some());
        assert!(spec.run(&tuple(vec![int(0x1AB)])).is_some()); // 0x1AB & 0xFF == 0xAB
        assert!(spec.run(&tuple(vec![int(0xAC)])).is_none());
    }

    #[test]
    fn bitwise_bor_combines_flags() {
        // {'bor', '$1', 0x10} -- set bit 4; result == 0x1F.
        let head = tuple(vec![atom("$1")]);
        let bor = tuple(vec![atom("bor"), atom("$1"), int(0x10)]);
        let guard = tuple(vec![atom("=="), bor, int(0x1F)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(0x0F)])).is_some()); // 0x0F | 0x10 = 0x1F
        assert!(spec.run(&tuple(vec![int(0xFF)])).is_none()); // 0xFF | 0x10 = 0xFF, not 0x1F
    }

    #[test]
    fn bitwise_bnot_in_guard() {
        // {'bnot', 0} == -1 (always true literal guard).
        let head = tuple(vec![atom("$1")]);
        let not = tuple(vec![atom("bnot"), int(0)]);
        let guard = tuple(vec![atom("=="), not, int(-1)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // The guard is always true (literal), so any object passes.
        assert!(spec.run(&tuple(vec![int(42)])).is_some());
    }

    #[test]
    fn bitwise_bsl_shifts_left() {
        // {'bsl', '$1', 2} == 20 -- matches when $1 == 5 (5 << 2 = 20).
        let head = tuple(vec![atom("$1")]);
        let bsl = tuple(vec![atom("bsl"), atom("$1"), int(2)]);
        let guard = tuple(vec![atom("=="), bsl, int(20)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(5)])).is_some());
        assert!(spec.run(&tuple(vec![int(4)])).is_none());
    }

    #[test]
    fn bitwise_bsr_shifts_right() {
        // {'bsr', '$1', 3} == 1 -- matches when $1 in [8, 9, 10, 11, 12, 13, 14, 15].
        let head = tuple(vec![atom("$1")]);
        let bsr = tuple(vec![atom("bsr"), atom("$1"), int(3)]);
        let guard = tuple(vec![atom("=="), bsr, int(1)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(8)])).is_some()); // 8 >> 3 = 1
        assert!(spec.run(&tuple(vec![int(15)])).is_some()); // 15 >> 3 = 1
        assert!(spec.run(&tuple(vec![int(7)])).is_none()); // 7 >> 3 = 0
        assert!(spec.run(&tuple(vec![int(16)])).is_none()); // 16 >> 3 = 2
    }

    #[test]
    fn bitwise_on_non_integer_causes_guard_fail() {
        // OTP: band/2 raises badarith on non-integer args; match-spec guard
        // fails silently. DREAM: None propagates as guard-fail.
        let head = tuple(vec![atom("$1")]);
        let band = tuple(vec![atom("band"), atom("$1"), int(0xFF)]);
        let guard = tuple(vec![atom("=="), band, int(0xAB)]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // atom argument -> badarith -> guard-fail.
        assert!(spec.run(&tuple(vec![atom("not_an_int")])).is_none());
        // integer argument works normally.
        assert!(spec.run(&tuple(vec![int(0xAB)])).is_some());
    }

    // -----------------------------------------------------------------------
    // BIF guard calls: abs, float, round, trunc, ceil, floor, hd, tl,
    // length, size, tuple_size, byte_size, bit_size, map_size.
    //
    // OTP: guard_tab[] entries in erl_db_util.c (line 572).
    // -----------------------------------------------------------------------

    #[test]
    fn bif_abs_in_guard_subexpr() {
        // {'abs', '$1'} == 5 -- matches both 5 and -5.
        let head = tuple(vec![atom("$1")]);
        let abs_expr = tuple(vec![atom("abs"), atom("$1")]);
        let guard = tuple(vec![atom("=="), abs_expr, int(5)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(5)])).is_some());
        assert!(spec.run(&tuple(vec![int(-5)])).is_some());
        assert!(spec.run(&tuple(vec![int(3)])).is_none());
    }

    #[test]
    fn bif_abs_on_non_number_causes_guard_fail() {
        let head = tuple(vec![atom("$1")]);
        let abs_expr = tuple(vec![atom("abs"), atom("$1")]);
        let guard = tuple(vec![atom("=="), abs_expr, int(5)]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![atom("not_a_number")])).is_none());
    }

    #[test]
    fn bif_float_coerces_integer_to_float() {
        // {'float', '$1'} == 3.0 -- matches int(3) (coerced).
        let head = tuple(vec![atom("$1")]);
        let f = tuple(vec![atom("float"), atom("$1")]);
        let guard = tuple(vec![atom("=="), f, Term::float(3.0)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![int(3)])).is_some());
        assert!(spec.run(&tuple(vec![int(4)])).is_none());
    }

    #[test]
    fn bif_round_rounds_to_nearest_integer() {
        // {'round', '$1'} == 2 -- matches floats that round to 2.
        // OTP: round(2.0) = 2, round(2.4) = 2, round(1.6) = 2, round(2.5) = 3.
        // (tie-breaking: half rounds away from zero per OTP fd_rint).
        let head = tuple(vec![atom("$1")]);
        let r = tuple(vec![atom("round"), atom("$1")]);
        let guard = tuple(vec![atom("=="), r, int(2)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![Term::float(2.0)])).is_some());
        assert!(spec.run(&tuple(vec![Term::float(2.4)])).is_some());
        assert!(spec.run(&tuple(vec![Term::float(1.6)])).is_some()); // rounds to 2
        // 2.5 rounds away from zero to 3 (not 2).
        assert!(spec.run(&tuple(vec![Term::float(2.5)])).is_none());
        assert!(spec.run(&tuple(vec![Term::float(1.4)])).is_none()); // rounds to 1
    }

    #[test]
    fn bif_trunc_truncates_toward_zero() {
        // {'trunc', '$1'} == 3 -- matches floats that truncate to 3.
        let head = tuple(vec![atom("$1")]);
        let t = tuple(vec![atom("trunc"), atom("$1")]);
        let guard = tuple(vec![atom("=="), t, int(3)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![Term::float(3.9)])).is_some());
        assert!(spec.run(&tuple(vec![Term::float(3.0)])).is_some());
        assert!(spec.run(&tuple(vec![Term::float(2.9)])).is_none());
        assert!(spec.run(&tuple(vec![Term::float(4.0)])).is_none());
    }

    #[test]
    fn bif_hd_and_tl_extract_list_parts() {
        // head: [{'==', {'hd', '$1'}, 1}] body ['$1'] -- matches list starting with 1.
        let head = tuple(vec![atom("$1")]);
        let hd_expr = tuple(vec![atom("hd"), atom("$1")]);
        let guard = tuple(vec![atom("=="), hd_expr, int(1)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let l1 = list(vec![int(1), int(2)]);
        let l2 = list(vec![int(2), int(3)]);
        assert!(spec.run(&tuple(vec![l1])).is_some());
        assert!(spec.run(&tuple(vec![l2])).is_none());
        // Non-list -> guard-fail.
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
    }

    #[test]
    fn bif_tl_extracts_tail() {
        // [{'==', {'tl', '$1'}, []}] -- matches single-element list.
        let head = tuple(vec![atom("$1")]);
        let tl_expr = tuple(vec![atom("tl"), atom("$1")]);
        let guard = tuple(vec![atom("=="), tl_expr, nil()]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let single = list(vec![int(42)]);
        let two = list(vec![int(1), int(2)]);
        assert!(spec.run(&tuple(vec![single])).is_some());
        assert!(spec.run(&tuple(vec![two])).is_none());
        // nil itself: tl([]) -> badarg -> guard-fail.
        assert!(spec.run(&tuple(vec![nil()])).is_none());
    }

    #[test]
    fn bif_length_matches_list_length() {
        // [{'==', {'length', '$1'}, 3}] -- matches 3-element lists.
        let head = tuple(vec![atom("$1")]);
        let len_expr = tuple(vec![atom("length"), atom("$1")]);
        let guard = tuple(vec![atom("=="), len_expr, int(3)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let l3 = list(vec![int(1), int(2), int(3)]);
        let l2 = list(vec![int(1), int(2)]);
        assert!(spec.run(&tuple(vec![l3])).is_some());
        assert!(spec.run(&tuple(vec![l2])).is_none());
        // Non-list -> guard-fail.
        assert!(spec.run(&tuple(vec![int(3)])).is_none());
    }

    #[test]
    fn bif_tuple_size_matches_arity() {
        // [{'==', {'tuple_size', '$1'}, 2}] -- matches 2-tuples.
        let head = tuple(vec![atom("$1")]);
        let ts = tuple(vec![atom("tuple_size"), atom("$1")]);
        let guard = tuple(vec![atom("=="), ts, int(2)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(
            spec.run(&tuple(vec![tuple(vec![int(1), int(2)])]))
                .is_some()
        );
        assert!(spec.run(&tuple(vec![tuple(vec![int(1)])])).is_none());
        assert!(spec.run(&tuple(vec![int(2)])).is_none()); // not a tuple
    }

    #[test]
    fn bif_byte_size_matches_binary_length() {
        // [{'==', {'byte_size', '$1'}, 5}] -- matches 5-byte binaries.
        let head = tuple(vec![atom("$1")]);
        let bs = tuple(vec![atom("byte_size"), atom("$1")]);
        let guard = tuple(vec![atom("=="), bs, int(5)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let b5 = Term::binary(b"hello".to_vec());
        let b3 = Term::binary(b"hi!".to_vec());
        assert!(spec.run(&tuple(vec![b5])).is_some());
        assert!(spec.run(&tuple(vec![b3])).is_none());
        assert!(spec.run(&tuple(vec![int(5)])).is_none()); // not a binary
    }

    #[test]
    fn bif_bit_size_is_byte_size_times_eight() {
        // [{'==', {'bit_size', '$1'}, 24}] -- matches 3-byte binaries.
        let head = tuple(vec![atom("$1")]);
        let bs = tuple(vec![atom("bit_size"), atom("$1")]);
        let guard = tuple(vec![atom("=="), bs, int(24)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let b3 = Term::binary(b"abc".to_vec());
        assert!(spec.run(&tuple(vec![b3])).is_some());
        assert!(
            spec.run(&tuple(vec![Term::binary(b"ab".to_vec())]))
                .is_none()
        );
    }

    #[test]
    fn bif_map_size_matches_key_count() {
        // [{'==', {'map_size', '$1'}, 2}] -- matches maps with 2 keys.
        let head = tuple(vec![atom("$1")]);
        let ms = tuple(vec![atom("map_size"), atom("$1")]);
        let guard = tuple(vec![atom("=="), ms, int(2)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let m2 = Term::map_from_pairs(vec![(atom("a"), int(1)), (atom("b"), int(2))]);
        let m1 = Term::map_from_pairs(vec![(atom("a"), int(1))]);
        assert!(spec.run(&tuple(vec![m2])).is_some());
        assert!(spec.run(&tuple(vec![m1])).is_none());
        assert!(spec.run(&tuple(vec![int(2)])).is_none()); // not a map
    }

    #[test]
    fn bif_size_works_on_tuples_and_binaries() {
        // Legacy size/1: tuple arity for tuples, byte_size for binaries.
        // OTP: erl_bif_guard.c::size_1.
        let head = tuple(vec![atom("$1")]);
        let s = tuple(vec![atom("size"), atom("$1")]);
        let guard = tuple(vec![atom("=="), s, int(3)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // 3-tuple.
        assert!(
            spec.run(&tuple(vec![tuple(vec![int(1), int(2), int(3)])]))
                .is_some()
        );
        // 3-byte binary.
        assert!(
            spec.run(&tuple(vec![Term::binary(b"abc".to_vec())]))
                .is_some()
        );
        // wrong sizes.
        assert!(
            spec.run(&tuple(vec![tuple(vec![int(1), int(2)])]))
                .is_none()
        );
        // atom: guard-fail.
        assert!(spec.run(&tuple(vec![atom("three")])).is_none());
    }

    // -----------------------------------------------------------------------
    // Nested arithmetic in result body
    //
    // eval_expr now returns Option<Term>; a failing body expression is treated
    // as guard-fail (the row is excluded). Verify the happy path works.
    // -----------------------------------------------------------------------

    #[test]
    fn arithmetic_add_in_result_body() {
        // Body: {'+', '$1', '$2'} -- add two variables and return the sum.
        // [{{'$1','$2'}, [], [{'+','$1','$2'}]}]
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let body = list(vec![tuple(vec![atom("+"), atom("$1"), atom("$2")])]);
        let clause = tuple(vec![head, nil(), body]);
        let spec_term = list(vec![clause]);
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![int(3), int(4)]);
        assert_eq!(spec.run(&obj), Some(int(7)));
    }

    // -----------------------------------------------------------------------
    // Guard: is_function/2 (arity-2 form)
    //
    // OTP: guard_tab[] am_is_function / is_function_2.
    // erl_bif_op.c::erl_is_function -- true iff arg1 is a fun with arity N.
    // -----------------------------------------------------------------------

    fn make_fun(arity: u32) -> Term {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind};
        let mk = |s: &str| AtomIndex::pack(s.parse::<erly_symbols::Atom>().unwrap(), 0, 0);
        Term::fun(FunClosure {
            module: mk("m"),
            function: mk("f"),
            arity,
            fun_label: 0,
            env: vec![],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        })
    }

    #[test]
    fn guard_is_function_arity2_matches_exact_arity() {
        let closure_arity2 = make_fun(2);
        let closure_arity3 = make_fun(3);

        let head = tuple(vec![atom("$1")]);
        // Guard: {is_function, '$1', 2}
        let guard = tuple(vec![atom("is_function"), atom("$1"), int(2)]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // arity-2 fun: matches.
        assert!(
            spec.run(&tuple(vec![closure_arity2])).is_some(),
            "is_function/2 with N=2 must match arity-2 fun"
        );
        // arity-3 fun: does not match.
        assert!(
            spec.run(&tuple(vec![closure_arity3])).is_none(),
            "is_function/2 with N=2 must not match arity-3 fun"
        );
        // non-fun (integer): false, not guard-fail.
        assert!(
            spec.run(&tuple(vec![int(42)])).is_none(),
            "is_function/2 on non-fun must return false"
        );
    }

    #[test]
    fn guard_is_function_arity2_accepts_runtime_arity_expr() {
        // OTP 29.0.5:
        //   F2 = fun(A, B) -> {A, B} end,
        //   MS = [{{'$1','$2'}, [{is_function,'$1','$2'}], ['$2']}],
        //   ets:match_spec_run([{F2,2},{F2,1},{foo,2},{F2,-1},{F2,a}],
        //                      ets:match_spec_compile(MS)).
        // returns [2]. The arity operand is a normal runtime expression:
        // non-matching, negative, and non-integer values guard-fail per row.
        let closure_arity2 = make_fun(2);

        let head = tuple(vec![atom("$1"), atom("$2")]);
        let guard = tuple(vec![atom("is_function"), atom("$1"), atom("$2")]);
        let spec_term = build_spec(head, vec![guard], atom("$2"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert_eq!(
            spec.run(&tuple(vec![closure_arity2.clone(), int(2)])),
            Some(int(2))
        );
        assert_eq!(spec.run(&tuple(vec![closure_arity2.clone(), int(1)])), None);
        assert_eq!(spec.run(&tuple(vec![atom("foo"), int(2)])), None);
        assert_eq!(
            spec.run(&tuple(vec![closure_arity2.clone(), int(-1)])),
            None
        );
        assert_eq!(spec.run(&tuple(vec![closure_arity2, atom("a")])), None);
    }

    #[test]
    fn guard_is_function_arity2_negative_arity_guard_fails() {
        // OTP 29.0.5: a negative arity expression compiles, then the
        // `is_function/2` BIF raises badarg during evaluation. Match-spec
        // catches that as guard-fail, so the row is excluded.
        let closure = make_fun(2);
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_function"), atom("$1"), int(-1)]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert_eq!(spec.run(&tuple(vec![closure])), None);
    }

    #[test]
    fn guard_is_function_arity2_invalid_arity_is_not_false() {
        // OTP 29.0.5: [{'==',{is_function,'$1',a},false}] selects nothing.
        // The invalid arity guard-fails; it does not produce the boolean
        // `false` that the outer equality could match.
        let closure = make_fun(2);
        let head = tuple(vec![atom("$1")]);
        let is_function = tuple(vec![atom("is_function"), atom("$1"), atom("a")]);
        let guard = tuple(vec![atom("=="), is_function, atom("false")]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert_eq!(spec.run(&tuple(vec![closure])), None);
        assert_eq!(spec.run(&tuple(vec![atom("foo")])), None);
    }

    #[test]
    fn guard_is_function_arity1_still_works() {
        // Arity-1 form is unchanged; test it still compiles and runs.
        let closure = make_fun(0);
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_function"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        assert!(spec.run(&tuple(vec![closure])).is_some());
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
        assert!(spec.run(&tuple(vec![atom("foo")])).is_none());
    }

    // -----------------------------------------------------------------------
    // Guard: is_record/3 (the only is_record form in guard_tab[])
    //
    // OTP: guard_tab[] am_is_record / is_record_3 (erl_db_util.c line 671).
    // The match-spec form is the 4-element tuple {is_record, E, Tag, Size};
    // all three arguments are runtime expressions. There is NO arity-2
    // guard_tab[] entry: {is_record, E, Tag} is rejected at compile time
    // (badarg from ets:select) even though the call-form BIF
    // erlang:is_record/2 exists -- erlang:match_spec_test reports
    // "Function is_record/2 does_not_exist.".
    //
    // Empirically verified against OTP 29.0.5 (escript probe over a set
    // table holding {foo,1,2}, {bar,1}, {baz}):
    //   {is_record,'$1',foo,3}         -> [{foo,1,2}]
    //   {is_record,'$1',foo,2}         -> []
    //   {is_record,'$1',baz,1}         -> [{baz}]
    //   {is_record,'$1',foo}           -> badarg (select raises)
    //   {is_record,'$1',foo,3,x}       -> badarg (select raises)
    //   {is_record,'$1',foo,bar}       -> []  (native-record arm: false)
    //   {is_record,'$1',42,3}          -> []  (runtime badarg -> guard-fail)
    //   {is_record,'$1',foo,{'+',2,1}} -> [{foo,1,2}] (Size is an expression)
    //   {is_record,'$1',foo,3.0}       -> []  (runtime badarg -> guard-fail)
    //   {is_record,'$1',foo,1 bsl 70}  -> []  (runtime badarg -> guard-fail)
    //   {is_record,'$1',foo,-3}        -> []  (false: no negative arity)
    //   {is_record,'$_','$1',3}        -> [{foo,1,2}] (Tag from a variable)
    // -----------------------------------------------------------------------

    /// Build `[{ {'$1'}, [{is_record, '$1', Tag, Size}], ['$1'] }]` and
    /// compile it.
    fn is_record_spec(tag: Term, size: Term) -> MatchSpec {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_record"), atom("$1"), tag, size]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        compile_match_spec(&spec_term).unwrap()
    }

    #[test]
    fn guard_is_record_3_matches_tag_and_exact_size() {
        let spec = is_record_spec(atom("foo"), int(3));
        // {foo,1,2}: tag foo, arity 3 -> match.
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_some(),
            "{{foo,1,2}} must match {{is_record,'$1',foo,3}}"
        );
        // {bar,1}: wrong tag -> no match.
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("bar"), int(1)])]))
                .is_none(),
            "{{bar,1}} must not match tag foo"
        );
        // Non-tuple: false (not a record), row excluded.
        assert!(
            spec.run(&tuple(vec![int(42)])).is_none(),
            "a non-tuple must not match is_record"
        );
    }

    #[test]
    fn guard_is_record_3_size_mismatch_no_match() {
        // {is_record,'$1',foo,2} on {foo,1,2} (arity 3): exact-size test fails.
        let spec = is_record_spec(atom("foo"), int(2));
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_none(),
            "is_record size test is exact: arity 3 must not match Size=2"
        );
        // {baz} (arity 1) with Size=1 matches.
        let spec1 = is_record_spec(atom("baz"), int(1));
        assert!(
            spec1.run(&tuple(vec![tuple(vec![atom("baz")])])).is_some(),
            "{{baz}} must match {{is_record,'$1',baz,1}}"
        );
    }

    #[test]
    fn guard_is_record_2arity_form_is_compile_error() {
        // {is_record, '$1', foo} -- no arity-2 entry in guard_tab[]; OTP's
        // ets:select raises badarg. This differs from the call form
        // erlang:is_record/2, which exists and succeeds.
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_record"), atom("$1"), atom("foo")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "the 3-element {{is_record,E,Tag}} guard form must be rejected \
             at compile time (no is_record/2 in guard_tab[])"
        );
    }

    #[test]
    fn guard_is_record_5_element_form_is_compile_error() {
        // {is_record, '$1', foo, 3, x} -- no arity-4 entry; badarg.
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![
            atom("is_record"),
            atom("$1"),
            atom("foo"),
            int(3),
            atom("x"),
        ]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "a 5-element is_record guard form must be rejected at compile time"
        );
    }

    #[test]
    fn guard_is_record_3_atom_size_native_arm_is_false() {
        // An atom Size selects OTP's native-record arm (is_record_3,
        // erl_bif_op.c line 325). DREAM has no native records, so the test
        // is false for every term -- which matches OTP for tuple inputs.
        let spec = is_record_spec(atom("foo"), atom("bar"));
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_none(),
            "atom Size (native-record arm) must be false for a tuple record"
        );
    }

    #[test]
    fn guard_is_record_3_nonatom_tag_guard_fails_not_raises() {
        // {is_record,'$1',42,3}: runtime badarg in is_record_3 -> guard-fail
        // (the row is excluded), NOT an error from select. Verified on OTP
        // 29.0.5: select returns [].
        let spec = is_record_spec(int(42), int(3));
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_none(),
            "non-atom Tag is a runtime badarg -> guard-fail, row excluded"
        );
    }

    #[test]
    fn guard_is_record_3_float_size_guard_fails() {
        // 3.0 is neither a small int nor an atom: is_record_3 raises badarg
        // at runtime -> guard-fail. Verified on OTP 29.0.5: select returns [].
        let spec = is_record_spec(atom("foo"), Term::float(3.0));
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_none(),
            "float Size is a runtime badarg -> guard-fail"
        );
    }

    #[test]
    fn guard_is_record_3_bignum_size_guard_fails() {
        // OTP's is_small rejects a bignum Size with badarg -> guard-fail.
        // Verified on OTP 29.0.5 with 1 bsl 70: select returns [].
        let big = Term::bigint(num_bigint::BigInt::from(1) << 70);
        let spec = is_record_spec(atom("foo"), big);
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_none(),
            "bignum Size is a runtime badarg -> guard-fail"
        );
    }

    #[test]
    fn guard_is_record_3_negative_size_is_false() {
        // A negative small Size takes the tuple arm and can never equal a
        // tuple arity: false, not badarg. Verified on OTP 29.0.5.
        let spec = is_record_spec(atom("foo"), int(-3));
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_none(),
            "negative Size never matches a tuple arity"
        );
    }

    #[test]
    fn guard_is_record_3_size_is_an_expression() {
        // Size is a full guard expression: {'+',2,1} == 3. Verified on OTP
        // 29.0.5: {is_record,'$1',foo,{'+',2,1}} matches {foo,1,2}.
        let size_expr = tuple(vec![atom("+"), int(2), int(1)]);
        let spec = is_record_spec(atom("foo"), size_expr);
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("foo"), int(1), int(2)])]))
                .is_some(),
            "Size must be evaluated as a runtime expression"
        );
    }

    #[test]
    fn guard_is_record_3_tag_from_bound_variable() {
        // Tag from a bound variable: head {'$1','$2','$3'} binds $1=foo for
        // {foo,1,2}; guard {is_record,'$_','$1',3}. Verified on OTP 29.0.5.
        let head = tuple(vec![atom("$1"), atom("$2"), atom("$3")]);
        let guard = tuple(vec![atom("is_record"), atom("$_"), atom("$1"), int(3)]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![atom("foo"), int(1), int(2)]);
        assert_eq!(
            spec.run(&obj),
            Some(obj.clone()),
            "Tag bound from '$1' must match the object's own record tag"
        );
    }

    // -----------------------------------------------------------------------
    // Guard: is_map_key/2
    //
    // OTP: guard_tab[] am_is_map_key / is_map_key_2.
    // erl_map.c::maps_is_key_2 -- true iff map contains key; guard-fails if
    // second arg is not a map (OTP raises badmap).
    // -----------------------------------------------------------------------

    #[test]
    fn guard_is_map_key_passes_when_key_present() {
        let head = tuple(vec![atom("$1")]);
        // Guard: {is_map_key, key_a, '$1'} -- does $1 contain key_a?
        let guard = tuple(vec![atom("is_map_key"), atom("key_a"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let m_with_key =
            Term::map_from_pairs(vec![(atom("key_a"), int(1)), (atom("key_b"), int(2))]);
        let m_without_key = Term::map_from_pairs(vec![(atom("key_b"), int(2))]);

        assert!(
            spec.run(&tuple(vec![m_with_key])).is_some(),
            "is_map_key should pass when key is present"
        );
        assert!(
            spec.run(&tuple(vec![m_without_key])).is_none(),
            "is_map_key should fail when key is absent"
        );
        // Empty map: key absent.
        let m_empty = Term::map_from_pairs(vec![]);
        assert!(spec.run(&tuple(vec![m_empty])).is_none());
    }

    #[test]
    fn guard_is_map_key_guard_fails_on_non_map() {
        // OTP: is_map_key raises badmap when arg2 is not a map; in match-spec
        // context badmap is treated as guard-fail (the row is excluded).
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_map_key"), atom("k"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        // Non-map args: guard-fail, row excluded.
        assert!(spec.run(&tuple(vec![int(1)])).is_none());
        assert!(spec.run(&tuple(vec![atom("not_a_map")])).is_none());
        assert!(
            spec.run(&tuple(vec![tuple(vec![atom("k"), int(1)])]))
                .is_none()
        );
    }

    #[test]
    fn guard_is_map_key_with_variable_key() {
        // Guard: {is_map_key, '$2', '$1'} -- is $2 a key in $1?
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let guard = tuple(vec![atom("is_map_key"), atom("$2"), atom("$1")]);
        let spec_term = build_spec(head, vec![guard], atom("$_"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let m = Term::map_from_pairs(vec![(atom("x"), int(10))]);
        // $1 = map with x, $2 = x -> present.
        assert!(spec.run(&tuple(vec![m.clone(), atom("x")])).is_some());
        // $1 = map with x, $2 = y -> absent.
        assert!(spec.run(&tuple(vec![m, atom("y")])).is_none());
    }

    // -----------------------------------------------------------------------
    // Unbound variable: $N not bound in head raises badarg.
    //
    // OTP: `dmc_variable` in `erl_db_util.c` line 4651 calls
    // `RETURN_VAR_ERROR("Variable $%d is unbound.", n, ...)` at compile
    // time when `n >= heap->vars_used || !heap->vars[n].is_bound`.
    // DREAM raises the error at `compile_match_spec` time (the check in
    // `check_expr_vars` / `check_guard_vars`) and additionally returns
    // `None` (guard-fail) at runtime for any unbound slot that reaches
    // `eval_expr` via a hand-built `MatchSpec`.
    // -----------------------------------------------------------------------

    /// Body references $99 which is never bound in the head -> compile error.
    #[test]
    fn unbound_var_in_body_is_compile_error() {
        // [{{'$1'}, [], '$99'}]
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], atom("$99"));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "body referencing unbound $99 must fail at compile time"
        );
    }

    /// Body references $1 which IS bound in the head -> succeeds and returns
    /// the bound value.
    #[test]
    fn bound_var_in_body_returns_bound_value() {
        // [{{'$1'}, [], '$1'}]
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], atom("$1"));
        let spec = compile_match_spec(&spec_term).unwrap();

        let obj = tuple(vec![int(42)]);
        assert_eq!(
            spec.run(&obj),
            Some(int(42)),
            "$1 in body must return the value bound from the head"
        );
    }

    /// Guard references $1 which is NOT bound in the head -> compile error.
    #[test]
    fn unbound_var_in_guard_is_compile_error() {
        // Head binds only $2; guard uses $1 -> unbound.
        // [{ {'$2'}, [{'==', '$1', 0}], '$2' }]
        let head = tuple(vec![atom("$2")]);
        let guard = tuple(vec![atom("=="), atom("$1"), int(0)]);
        let spec_term = build_spec(head, vec![guard], atom("$2"));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "guard referencing unbound $1 (not in head) must fail at compile time"
        );
    }

    // -----------------------------------------------------------------------
    // Body-position guard BIFs (the DBIF_ALL lift).
    //
    // OTP: every `guard_tab[]` entry carries DBIF_ALL (erl_db_util.c lines
    // 572-975; only the three trace-control-word pseudo-BIFs at lines
    // 958-975 are DBIF_TRACE_*-restricted), and `dmc_fun` (line 5460)
    // admits a BIF in body position whenever the DBIF_TABLE_BODY bit is
    // set (the context check at lines 5544-5552). So the type tests,
    // comparisons, and logical forms are all legal in body position and
    // return booleans. Probed live against OTP 29.0.5, e.g.:
    //   ets:select(T, [{'$1', [], [{is_record, '$1', foo, 3}]}])
    //     -> [false,false,true]   (rows {bar,1}, {baz}, {foo,1,2})
    // -----------------------------------------------------------------------

    /// Body `[{is_record, '$1', foo, 3}]` returns a boolean per row.
    /// OTP 29.0.5 probe: [false,false,true] over {bar,1}, {baz}, {foo,1,2}.
    #[test]
    fn body_is_record_returns_boolean_per_row() {
        let run_body = |t: &Term| {
            let body = list(vec![tuple(vec![
                atom("is_record"),
                atom("$1"),
                atom("foo"),
                int(3),
            ])]);
            let spec_term = build_spec(atom("$1"), vec![], body);
            let spec = compile_match_spec(&spec_term).expect("is_record is body-legal (DBIF_ALL)");
            spec.run(t)
        };
        assert_eq!(
            run_body(&tuple(vec![atom("foo"), int(1), int(2)])),
            Some(atom("true"))
        );
        assert_eq!(
            run_body(&tuple(vec![atom("bar"), int(1)])),
            Some(atom("false"))
        );
        assert_eq!(run_body(&tuple(vec![atom("baz")])), Some(atom("false")));
    }

    /// Type tests in body position return booleans.
    /// OTP 29.0.5 probe:
    ///   [{'$1', [], [{is_atom, {element, 1, '$1'}}]}] -> [true,true,true]
    ///   [{'$1', [], [{is_tuple, '$1'}]}]              -> [true,true,true]
    ///   [{'$1', [], [{is_list, '$1'}]}]               -> [false,false,false]
    ///   [{{'_','$2','_'}, [], [{is_integer, '$2'}]}]  -> [true]
    #[test]
    fn body_type_tests_return_booleans() {
        let obj = tuple(vec![atom("foo"), int(1), int(2)]);
        let run_body = |body_expr: Term| {
            let spec_term = build_spec(atom("$1"), vec![], list(vec![body_expr]));
            let spec = compile_match_spec(&spec_term).expect("type test is body-legal (DBIF_ALL)");
            spec.run(&obj)
        };
        let elem1 = tuple(vec![atom("element"), int(1), atom("$1")]);
        assert_eq!(
            run_body(tuple(vec![atom("is_atom"), elem1])),
            Some(atom("true"))
        );
        assert_eq!(
            run_body(tuple(vec![atom("is_tuple"), atom("$1")])),
            Some(atom("true"))
        );
        assert_eq!(
            run_body(tuple(vec![atom("is_list"), atom("$1")])),
            Some(atom("false"))
        );

        // is_integer over a positional variable.
        let head = tuple(vec![atom("_"), atom("$2"), atom("_")]);
        let body = list(vec![tuple(vec![atom("is_integer"), atom("$2")])]);
        let spec = compile_match_spec(&build_spec(head, vec![], body)).unwrap();
        assert_eq!(spec.run(&obj), Some(atom("true")));
    }

    /// Comparisons in body position return booleans, with the same
    /// arithmetic-vs-exact split as guard position.
    /// OTP 29.0.5 probe:
    ///   [{{'$1','_','_'}, [], [{'==', '$1', foo}]}] -> [true]
    ///   [{'$1', [], [{'=:=', 1, 1.0}]}]             -> [false,false,false]
    ///   [{{'$1','_','_'}, [], [{'<', 1, '$1'}]}]    -> [true]  (number < atom)
    ///   [{{'_','$2','_'}, [], [{'>=', '$2', 1}]}]   -> [true]
    #[test]
    fn body_comparisons_return_booleans() {
        let obj = tuple(vec![atom("foo"), int(1), int(2)]);
        let head = tuple(vec![atom("$1"), atom("_"), atom("_")]);
        let run_body = |head: Term, body_expr: Term| {
            let spec_term = build_spec(head, vec![], list(vec![body_expr]));
            let spec = compile_match_spec(&spec_term).expect("comparison is body-legal (DBIF_ALL)");
            spec.run(&obj)
        };
        assert_eq!(
            run_body(
                head.clone(),
                tuple(vec![atom("=="), atom("$1"), atom("foo")])
            ),
            Some(atom("true"))
        );
        // Exact equality does not coerce: 1 =:= 1.0 is false.
        assert_eq!(
            run_body(
                atom("$1"),
                tuple(vec![atom("=:="), int(1), Term::float(1.0)])
            ),
            Some(atom("false"))
        );
        // BEAM total term order: number < atom.
        assert_eq!(
            run_body(head, tuple(vec![atom("<"), int(1), atom("$1")])),
            Some(atom("true"))
        );
        let head2 = tuple(vec![atom("_"), atom("$2"), atom("_")]);
        assert_eq!(
            run_body(head2, tuple(vec![atom(">="), atom("$2"), int(1)])),
            Some(atom("true"))
        );
    }

    /// Logical forms in body position return booleans, including the
    /// short-circuit forms.
    /// OTP 29.0.5 probe (rows {bar,1}, {baz}, {foo,1,2}):
    ///   [{'not', {is_atom, '$1'}}]                                -> [true,true,true]
    ///   [{'andalso', {is_tuple,'$1'}, {is_record,'$1',foo,3}}]    -> [false,false,true]
    ///   [{'orelse', {is_record,'$1',foo,3}, {is_record,'$1',baz,1}}] -> [false,true,true]
    ///   [{'xor', {is_record,'$1',foo,3}, {is_record,'$1',bar,2}}] -> [true,false,true]
    #[test]
    fn body_logical_forms_return_booleans() {
        let run_body = |obj: &Term, body_expr: Term| {
            let spec_term = build_spec(atom("$1"), vec![], list(vec![body_expr]));
            let spec =
                compile_match_spec(&spec_term).expect("logical form is body-legal (DBIF_ALL)");
            spec.run(obj)
        };
        let foo = tuple(vec![atom("foo"), int(1), int(2)]);
        let bar = tuple(vec![atom("bar"), int(1)]);
        let baz = tuple(vec![atom("baz")]);

        let is_rec =
            |tag: &str, size: i64| tuple(vec![atom("is_record"), atom("$1"), atom(tag), int(size)]);

        let not_atom = tuple(vec![atom("not"), tuple(vec![atom("is_atom"), atom("$1")])]);
        assert_eq!(run_body(&foo, not_atom), Some(atom("true")));

        let andalso = tuple(vec![
            atom("andalso"),
            tuple(vec![atom("is_tuple"), atom("$1")]),
            is_rec("foo", 3),
        ]);
        assert_eq!(run_body(&foo, andalso.clone()), Some(atom("true")));
        assert_eq!(run_body(&bar, andalso), Some(atom("false")));

        let orelse = tuple(vec![atom("orelse"), is_rec("foo", 3), is_rec("baz", 1)]);
        assert_eq!(run_body(&baz, orelse.clone()), Some(atom("true")));
        assert_eq!(run_body(&bar, orelse), Some(atom("false")));

        // Probe rows {bar,1}, {baz}, {foo,1,2} -> [true,false,true]:
        // bar matches is_record(bar,2) only, foo matches is_record(foo,3)
        // only (true), baz matches neither (false).
        let xor = tuple(vec![atom("xor"), is_rec("foo", 3), is_rec("bar", 2)]);
        assert_eq!(run_body(&foo, xor.clone()), Some(atom("true")));
        assert_eq!(run_body(&bar, xor.clone()), Some(atom("true")));
        assert_eq!(run_body(&baz, xor), Some(atom("false")));
    }

    /// A boolean form is also legal as a comparison OPERAND in guard
    /// position (compile_expr is shared between guard operands and body).
    /// OTP 29.0.5 probe:
    ///   [{'$1', [{'==', {is_tuple, '$1'}, true}], ['$1']}] -> all rows.
    #[test]
    fn boolean_form_as_comparison_operand_in_guard() {
        let guard = tuple(vec![
            atom("=="),
            tuple(vec![atom("is_tuple"), atom("$1")]),
            atom("true"),
        ]);
        let spec_term = build_spec(atom("$1"), vec![guard], list(vec![atom("$1")]));
        let spec =
            compile_match_spec(&spec_term).expect("boolean form is legal as a comparison operand");
        let obj = tuple(vec![atom("foo"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(obj));
    }

    /// OTP matchCatch semantics: a runtime failure in a body sub-expression
    /// produces `'EXIT'` rather than dropping the row.
    ///
    /// OTP 29.0.5 probe: `[{'$1', [], [{is_record,'$1',42,3}]}]` over
    /// `{foo,1,2}` -> `['EXIT']`.
    #[test]
    fn body_runtime_failure_substitutes_exit() {
        let body = list(vec![tuple(vec![
            atom("is_record"),
            atom("$1"),
            int(42),
            int(3),
        ])]);
        let spec_term = build_spec(atom("$1"), vec![], body);
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("foo"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(atom("EXIT")));
    }

    /// Trace-only guard_tab[] entries and trace special forms stay rejected
    /// in body position for the table dialect: OTP's `message/1` carries no
    /// DBIF_TABLE_* bit (dmc_message rejects DCOMP_TABLE), so ets:select
    /// raises badarg. OTP 29.0.5 probe: {'EXIT', {badarg, ...}}.
    #[test]
    fn body_trace_only_form_stays_rejected() {
        let body = list(vec![tuple(vec![atom("message"), atom("$1")])]);
        let spec_term = build_spec(atom("$1"), vec![], body);
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "trace-only message/1 must stay body-illegal in the table dialect"
        );
    }

    // --- {caller} / {process_dump} trace actions ----------------------------

    /// `{caller}` returns the caller MFA the interpreter pre-resolved into
    /// the trace context. The body `[{message, {caller}}]` yields the caller MFA
    /// as the pam_result; with a trace context attached, that is the threaded
    /// `{m, f, 0}`.
    #[test]
    fn body_caller_returns_threaded_caller_mfa() {
        let body = list(vec![tuple(vec![
            atom("message"),
            tuple(vec![atom("caller")]),
        ])]);
        let spec_term = build_spec(atom("_"), vec![], body);
        let spec = compile_trace_match_spec(&spec_term).unwrap();

        let caller_mfa = tuple(vec![atom("trace_matchspec"), atom("run_classify"), int(0)]);
        let dump = Term::binary(b"trace_matchspec:run_classify/0\n".to_vec());
        let env = MatchEnv::for_caller(pid_on("nonode@nohost", 7))
            .with_trace_context(caller_mfa.clone(), dump);

        let res = spec.run_trace(&list(vec![int(5)]), &env);
        assert_eq!(res.message, Some(caller_mfa));
    }

    /// `{process_dump}` returns the backtrace binary the interpreter
    /// pre-built into the trace context.
    #[test]
    fn body_process_dump_returns_threaded_binary() {
        let body = list(vec![tuple(vec![
            atom("message"),
            tuple(vec![atom("process_dump")]),
        ])]);
        let spec_term = build_spec(atom("_"), vec![], body);
        let spec = compile_trace_match_spec(&spec_term).unwrap();

        let caller_mfa = tuple(vec![atom("m"), atom("f"), int(1)]);
        let dump = Term::binary(b"m:f/1\nm:g/0\n".to_vec());
        let env = MatchEnv::for_caller(pid_on("nonode@nohost", 7))
            .with_trace_context(caller_mfa, dump.clone());

        let res = spec.run_trace(&list(vec![int(5)]), &env);
        assert_eq!(res.message, Some(dump));
    }

    /// `{trace, DisableFlags, EnableFlags}` (2-arg, self): each flag list is
    /// expanded to per-flag `TraceFlagAction`s -- disables first, then enables
    /// (OTP `matchTrace` clears the disable mask then ORs the enable mask,
    /// `erl_db_util.c:3023`). The body value is `true`, so the call is emitted.
    #[test]
    fn body_trace_2_expands_disable_then_enable_ops() {
        // [{'_', [], [{trace, [return_to], [call]}]}]
        let body = list(vec![tuple(vec![
            atom("trace"),
            list(vec![atom("return_to")]),
            list(vec![atom("call")]),
        ])]);
        let spec_term = build_spec(atom("_"), vec![], body);
        let spec = compile_trace_match_spec(&spec_term).unwrap();

        let env = MatchEnv::for_caller(pid_on("nonode@nohost", 7));
        let res = spec.run_trace(&list(vec![int(5)]), &env);

        // Body value `true` -> emit.
        assert_eq!(res.message, Some(atom("true")));
        // Disable(return_to) recorded before enable(call).
        assert_eq!(res.actions.flag_ops.len(), 2);
        assert!(!res.actions.flag_ops[0].enable);
        assert_eq!(res.actions.flag_ops[0].flag, atom("return_to"));
        assert_eq!(res.actions.flag_ops[0].proc, None);
        assert!(res.actions.flag_ops[1].enable);
        assert_eq!(res.actions.flag_ops[1].flag, atom("call"));
        assert_eq!(res.actions.flag_ops[1].proc, None);
    }

    /// `{trace, P, DisableFlags, EnableFlags}` (3-arg): the resolved proc rides
    /// every recorded flag op so the dispatch site applies them to `P`, not the
    /// caller. Here `P` is the bound `'$1'` (arg1 = a pid).
    #[test]
    fn body_trace_3_targets_bound_proc() {
        // [{['$1'], [], [{trace, '$1', [], [call]}]}]
        let body = list(vec![tuple(vec![
            atom("trace"),
            atom("$1"),
            Term::nil(),
            list(vec![atom("call")]),
        ])]);
        let spec_term = build_spec(list(vec![atom("$1")]), vec![], body);
        let spec = compile_trace_match_spec(&spec_term).unwrap();

        let target = pid_on("nonode@nohost", 42);
        let env = MatchEnv::for_caller(pid_on("nonode@nohost", 7));
        let res = spec.run_trace(&list(vec![target.clone()]), &env);

        assert_eq!(res.actions.flag_ops.len(), 1);
        assert!(res.actions.flag_ops[0].enable);
        assert_eq!(res.actions.flag_ops[0].flag, atom("call"));
        assert_eq!(res.actions.flag_ops[0].proc, Some(target));
    }

    /// `{trace, _, _}` is trace-dialect ONLY; body-illegal in the table dialect.
    #[test]
    fn trace_action_stays_table_illegal() {
        let body = list(vec![tuple(vec![
            atom("trace"),
            Term::nil(),
            list(vec![atom("call")]),
        ])]);
        let spec_term = build_spec(atom("$1"), vec![], body);
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "trace-only {{trace,_,_}} must stay body-illegal in the table dialect"
        );
    }

    /// `{trace}` (arity 0) and `{trace, X}` (arity 1) are compile errors even in
    /// the trace dialect: OTP `dmc_trace` accepts arity 2 and 3 ONLY (probed
    /// against OTP 29.0.5: `{trace, [call]}` -> badarg at `trace_pattern`).
    #[test]
    fn trace_action_bad_arity_is_compile_error() {
        let one = list(vec![tuple(vec![atom("trace"), list(vec![atom("call")])])]);
        let spec_one = build_spec(atom("_"), vec![], one);
        assert!(
            compile_trace_match_spec(&spec_one).is_err(),
            "{{trace, X}} (arity 1) must be a compile error"
        );
    }

    /// `{caller}` / `{process_dump}` are trace-dialect ONLY: in the table
    /// dialect they are body-illegal, mirroring OTP's DCOMP_ALLOW_TRACE_OPS
    /// gate (`dmc_caller`/`dmc_process_dump`, `erl_db_util.c:5327`/`:5133`).
    #[test]
    fn caller_and_process_dump_stay_table_illegal() {
        for form in ["caller", "process_dump"] {
            let body = list(vec![tuple(vec![atom("message"), tuple(vec![atom(form)])])]);
            let spec_term = build_spec(atom("$1"), vec![], body);
            assert!(
                compile_match_spec(&spec_term).is_err(),
                "trace-only {form} must stay body-illegal in the table dialect"
            );
        }
    }

    /// Unbound-variable checking covers the lifted boolean forms in body
    /// position (check_expr_vars must recurse into BoolGuard).
    #[test]
    fn unbound_var_inside_body_boolean_form_is_compile_error() {
        let body = list(vec![tuple(vec![atom("is_atom"), atom("$99")])]);
        let spec_term = build_spec(atom("$1"), vec![], body);
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "unbound $99 inside a body-position boolean form must fail at compile time"
        );
    }

    // -----------------------------------------------------------------------
    // matchTrue truth semantics + strict and/or/not/xor + andalso/orelse
    // passthrough.
    //
    // All expected values probed live on OTP 29.0.5 (escript; ordered_set
    // rows {k1,true}, {k2,false}, {k3,5}, {k4,[1,2]}):
    //
    //   guard [{'+',1,1}]             -> []                (matchTrue: not 'true')
    //   guard [true]                  -> all rows
    //   guard [5]                     -> []
    //   guard ['$2']                  -> [true]            (only the true row)
    //   guard [{hd,{const,[true]}}]   -> all rows
    //   guard [{'not','$2'}]          -> [false]           (only the false row)
    //   guard [{'and',true,5}]        -> []                (compile OK, eval FAIL)
    //   guard [{'and',false,5}]       -> []                (FAIL overrides false)
    //   guard [{'or',true,5}]         -> []                (FAIL overrides true)
    //   guard [{'or',{is_tuple,'$1'},{hd,'$1'}}] -> []     (no short-circuit)
    //   guard [{'and','$2',true}]     -> [true]
    //   guard [{'and',true,true,true}] / [{'and',true}]   -> all rows (variadic)
    //   guard [{'and'}]               -> badarg            (zero operands)
    //   guard [{'andalso',false,{hd,'$2'}}] -> []          (short-circuit, no FAIL)
    //   guard [{'orelse',true,{hd,'$2'}}]   -> all rows    (short-circuit)
    //   guard [{'andalso',5,true}]    -> []                (non-last must be bool)
    //   guard [{'andalso',true,5}]    -> []                (passthrough 5 != 'true')
    //   body  [{'andalso',true,5}]    -> [5,5,5,5]         (last-operand passthrough)
    //   body  [{'orelse',false,5}]    -> [5,5,5,5]
    //   body  [{'andalso',false,5}]   -> [false x4]
    //   body  [{'orelse',true,5}]     -> [true x4]
    //   body  [{'andalso',true,true,42}] -> [42 x4]        (variadic passthrough)
    //   body  [{'orelse',false}]      -> [false x4]        (single operand)
    //   guard [{'xor','$2',true}]     -> [false]           (strict-boolean BIF)
    //   guard [{'xor',true,false,false}] -> badarg         (xor is arity-2 only)
    //
    // OTP sources: matchTrue (erl_db_util.c:2675-2678) requires exactly
    // am_true; matchAnd/matchOr (2679-2714) pop ALL operands and FAIL on any
    // non-boolean; matchAndAlso/matchOrElse (2715-2742) short-circuit on
    // exact booleans and let the last operand's value flow through;
    // dmc_and/dmc_or/dmc_andalso/dmc_orelse (4701-4860) accept 1+ operands
    // and compile every operand with dmc_expr (expressions, not guards);
    // not/xor are the strict-boolean BIFs not_1/xor_2 in guard_tab[]
    // (lines 946-957).
    // -----------------------------------------------------------------------

    /// Helper: spec `[{{'$1','$2'}, Guards, ['$2']}]` run against `{k, V}`.
    fn run_kv_guard(guards: Vec<Term>, value: Term) -> Option<Term> {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let spec_term = build_spec(head, guards, list(vec![atom("$2")]));
        let spec = compile_match_spec(&spec_term).expect("guard must compile");
        spec.run(&tuple(vec![atom("k"), value]))
    }

    /// Helper: spec `[{{'$1','$2'}, [], [BodyExpr]}]` run against `{k, V}`.
    fn run_kv_body(body_expr: Term, value: Term) -> Option<Term> {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let spec_term = build_spec(head, vec![], list(vec![body_expr]));
        let spec = compile_match_spec(&spec_term).expect("body must compile");
        spec.run(&tuple(vec![atom("k"), value]))
    }

    #[test]
    fn guard_element_requires_exactly_true_not_truthiness() {
        // matchTrue: a bare value-producing guard expression passes only when
        // it evaluates to exactly the atom 'true'. {'+',1,1} -> 2 -> FAIL.
        let arith = tuple(vec![atom("+"), int(1), int(1)]);
        assert_eq!(run_kv_guard(vec![arith], int(1)), None);

        // A bare literal guard element is legal; 'true' passes, 5 fails.
        assert_eq!(run_kv_guard(vec![atom("true")], int(7)), Some(int(7)));
        assert_eq!(run_kv_guard(vec![int(5)], int(7)), None);

        // A bare {const, V} guard element is legal too (probed:
        // [{const,true}] selects all rows).
        let const_true = tuple(vec![atom("const"), atom("true")]);
        assert_eq!(run_kv_guard(vec![const_true], int(7)), Some(int(7)));

        // A bare variable guard element: passes only the row whose value is
        // exactly 'true'.
        assert_eq!(
            run_kv_guard(vec![atom("$2")], atom("true")),
            Some(atom("true"))
        );
        assert_eq!(run_kv_guard(vec![atom("$2")], atom("false")), None);
        assert_eq!(run_kv_guard(vec![atom("$2")], int(5)), None);

        // A value expression that evaluates to exactly 'true' passes:
        // {hd, {const, [true]}} -> 'true'.
        let hd_true = tuple(vec![
            atom("hd"),
            tuple(vec![atom("const"), list(vec![atom("true")])]),
        ]);
        assert_eq!(run_kv_guard(vec![hd_true], int(7)), Some(int(7)));
    }

    #[test]
    fn guard_not_operand_is_an_expression_strict_boolean() {
        // {'not', '$2'}: OTP compiles the operand as an expression and not_1
        // requires an exact boolean at eval time. Probed: selects only the
        // row whose value is 'false'.
        let not_var = tuple(vec![atom("not"), atom("$2")]);
        assert_eq!(
            run_kv_guard(vec![not_var.clone()], atom("false")),
            Some(atom("false"))
        );
        assert_eq!(run_kv_guard(vec![not_var.clone()], atom("true")), None);
        assert_eq!(run_kv_guard(vec![not_var], int(5)), None);
    }

    #[test]
    fn guard_and_or_compile_permissive_eval_strict() {
        // {'and', true, 5} / {'or', true, 5}: compile-time legal (operands
        // are expressions), eval-time FAIL on the non-boolean operand even
        // though the other operand alone would decide the result.
        let and_true_5 = tuple(vec![atom("and"), atom("true"), int(5)]);
        assert_eq!(run_kv_guard(vec![and_true_5], int(7)), None);

        let and_false_5 = tuple(vec![atom("and"), atom("false"), int(5)]);
        assert_eq!(run_kv_guard(vec![and_false_5], int(7)), None);

        let or_true_5 = tuple(vec![atom("or"), atom("true"), int(5)]);
        assert_eq!(run_kv_guard(vec![or_true_5], int(7)), None);

        // Boolean-valued variable operand works: {'and', '$2', true}.
        let and_var = tuple(vec![atom("and"), atom("$2"), atom("true")]);
        assert_eq!(
            run_kv_guard(vec![and_var.clone()], atom("true")),
            Some(atom("true"))
        );
        assert_eq!(run_kv_guard(vec![and_var.clone()], atom("false")), None);
        assert_eq!(run_kv_guard(vec![and_var], int(5)), None);
    }

    #[test]
    fn guard_or_evaluates_all_operands_no_short_circuit() {
        // The headline probe: {'or', {is_tuple,'$1'}, {hd,'$1'}} over a tuple
        // row. is_tuple is true, but OTP still evaluates hd('$1'), which
        // FAILs on a non-list -- the whole guard fails. Contrast orelse below.
        let or_guard = tuple(vec![
            atom("or"),
            tuple(vec![atom("is_tuple"), atom("$1")]),
            tuple(vec![atom("hd"), atom("$1")]),
        ]);
        let spec_term = build_spec(atom("$1"), vec![or_guard], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(spec.run(&tuple(vec![atom("a"), int(1)])), None);

        // orelse DOES short-circuit: the same shape selects the row.
        let orelse_guard = tuple(vec![
            atom("orelse"),
            tuple(vec![atom("is_tuple"), atom("$1")]),
            tuple(vec![atom("hd"), atom("$1")]),
        ]);
        let spec_term = build_spec(atom("$1"), vec![orelse_guard], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("a"), int(1)]);
        assert_eq!(spec.run(&obj), Some(obj));
    }

    #[test]
    fn guard_and_or_are_variadic() {
        // dmc_and/dmc_or/dmc_andalso/dmc_orelse accept 1+ operands (tuple
        // arity >= 2); zero operands is a compile error ("Special form 'and'
        // called without arguments", the `a < 2` checks). Probed on OTP
        // 29.0.5: {'and'}, {'andalso'}, and {'orelse'} guards all badarg.
        let and3 = tuple(vec![atom("and"), atom("true"), atom("true"), atom("true")]);
        assert_eq!(run_kv_guard(vec![and3], int(7)), Some(int(7)));

        let and1 = tuple(vec![atom("and"), atom("true")]);
        assert_eq!(run_kv_guard(vec![and1], int(7)), Some(int(7)));

        let or3 = tuple(vec![atom("or"), atom("false"), atom("false"), atom("true")]);
        assert_eq!(run_kv_guard(vec![or3], int(7)), Some(int(7)));

        let head = tuple(vec![atom("$1"), atom("$2")]);
        for op in ["and", "or", "andalso", "orelse"] {
            let spec_term = build_spec(
                head.clone(),
                vec![tuple(vec![atom(op)])],
                list(vec![atom("$2")]),
            );
            assert!(
                compile_match_spec(&spec_term).is_err(),
                "zero-operand '{op}' must be a compile error"
            );
        }
    }

    #[test]
    fn guard_andalso_orelse_nonlast_strict_last_passes_through() {
        // Non-last operands must be exactly boolean; a non-boolean FAILs.
        let andalso_5_first = tuple(vec![atom("andalso"), int(5), atom("true")]);
        assert_eq!(run_kv_guard(vec![andalso_5_first], int(7)), None);

        // The LAST operand's value flows through unchecked; matchTrue then
        // requires exactly 'true', so {'andalso', true, 5} compiles but never
        // matches.
        let andalso_5_last = tuple(vec![atom("andalso"), atom("true"), int(5)]);
        assert_eq!(run_kv_guard(vec![andalso_5_last], int(7)), None);

        // Short-circuit really skips the rest: a failing hd behind a false
        // first operand does not FAIL the clause (it simply yields false).
        let andalso_sc = tuple(vec![
            atom("andalso"),
            atom("false"),
            tuple(vec![atom("hd"), atom("$2")]),
        ]);
        assert_eq!(run_kv_guard(vec![andalso_sc], int(5)), None);

        let orelse_sc = tuple(vec![
            atom("orelse"),
            atom("true"),
            tuple(vec![atom("hd"), atom("$2")]),
        ]);
        assert_eq!(run_kv_guard(vec![orelse_sc], int(5)), Some(int(5)));
    }

    #[test]
    fn body_andalso_orelse_pass_last_operand_value_through() {
        // Probed: body {'andalso',true,5} -> 5 per row; {'orelse',false,5}
        // -> 5; the short-circuit value is the deciding boolean.
        let andalso = tuple(vec![atom("andalso"), atom("true"), int(5)]);
        assert_eq!(run_kv_body(andalso, int(0)), Some(int(5)));

        let orelse = tuple(vec![atom("orelse"), atom("false"), int(5)]);
        assert_eq!(run_kv_body(orelse, int(0)), Some(int(5)));

        let andalso_sc = tuple(vec![atom("andalso"), atom("false"), int(5)]);
        assert_eq!(run_kv_body(andalso_sc, int(0)), Some(atom("false")));

        let orelse_sc = tuple(vec![atom("orelse"), atom("true"), int(5)]);
        assert_eq!(run_kv_body(orelse_sc, int(0)), Some(atom("true")));

        // Variadic: every non-last operand checked, last passes through.
        let andalso3 = tuple(vec![atom("andalso"), atom("true"), atom("true"), int(42)]);
        assert_eq!(run_kv_body(andalso3, int(0)), Some(int(42)));

        // Single operand: its value IS the result.
        let orelse1 = tuple(vec![atom("orelse"), atom("false")]);
        assert_eq!(run_kv_body(orelse1, int(0)), Some(atom("false")));
    }

    #[test]
    fn guard_xor_operands_are_expressions_strict_boolean() {
        // xor_2 is a strict-boolean BIF: {'xor','$2',true} selects only the
        // row whose value is 'false' (false xor true = true); a non-boolean
        // operand FAILs; arity other than 2 is a compile error (no xor/3 in
        // guard_tab[]).
        let xor_var = tuple(vec![atom("xor"), atom("$2"), atom("true")]);
        assert_eq!(
            run_kv_guard(vec![xor_var.clone()], atom("false")),
            Some(atom("false"))
        );
        assert_eq!(run_kv_guard(vec![xor_var.clone()], atom("true")), None);
        assert_eq!(run_kv_guard(vec![xor_var], int(5)), None);

        let head = tuple(vec![atom("$1"), atom("$2")]);
        let xor3 = tuple(vec![
            atom("xor"),
            atom("true"),
            atom("false"),
            atom("false"),
        ]);
        let spec_term = build_spec(head, vec![xor3], list(vec![atom("$2")]));
        assert!(
            compile_match_spec(&spec_term).is_err(),
            "xor with three operands must be a compile error"
        );
    }

    /// Body-position non-boolean inside strict and/or substitutes 'EXIT' per
    /// OTP matchCatch. Previously tracked as a divergence; now fixed.
    ///
    /// OTP 29.0.5 probe: body `[{'and',true,5}]` -> `['EXIT' x4]`.
    #[test]
    fn body_strict_and_failure_substitutes_exit() {
        let and_body = tuple(vec![atom("and"), atom("true"), int(5)]);
        assert_eq!(run_kv_body(and_body, int(0)), Some(atom("EXIT")));

        // The all-boolean case produces a boolean result normally.
        let and_ok = tuple(vec![atom("and"), atom("true"), atom("false")]);
        assert_eq!(run_kv_body(and_ok, int(0)), Some(atom("false")));
    }

    // =======================================================================
    // Additional guard_tab[] entries. Every expected value below was probed
    // live against OTP 29.0.5 via ets:match_spec_run.
    // =======================================================================

    fn binary(bytes: &[u8]) -> Term {
        Term::binary(bytes.to_vec())
    }

    /// A pid Term on the given node atom with the given id.
    fn pid_on(node: &str, id: u32) -> Term {
        let node_atom = node.parse::<erly_symbols::Atom>().unwrap();
        Term::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
            node_atom, id, 0, 0,
        )))
    }

    /// Run a single-var spec `[{{'$1'}, Guards, [Body]}]` against `{V}` under a
    /// caller-context env (so self/0 and node/0 resolve).
    fn run_v_env(guards: Vec<Term>, body: Term, value: Term, caller: &Term) -> Option<Term> {
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, guards, list(vec![body]));
        let spec = compile_match_spec(&spec_term).expect("spec must compile");
        spec.run_with_env(&tuple(vec![value]), &MatchEnv::for_caller(caller.clone()))
    }

    // --- is_integer/3 (RANGE form) -----------------------------------------

    #[test]
    fn guard_is_integer3_range_inclusive_and_excludes_out_of_range() {
        // OTP: {is_integer,'$1',1,10} selects 5, excludes 0 and 11; bounds are
        // inclusive (5 in [1,10], [5,10], [1,5] all pass).
        let g = |lo, hi| {
            vec![tuple(vec![
                atom("is_integer"),
                atom("$1"),
                int(lo),
                int(hi),
            ])]
        };
        assert!(run_kv_present(g(1, 10), int(5)).is_some());
        assert!(run_kv_present(g(1, 10), int(0)).is_none());
        assert!(run_kv_present(g(1, 10), int(11)).is_none());
        assert!(run_kv_present(g(5, 10), int(5)).is_some()); // lo bound inclusive
        assert!(run_kv_present(g(1, 5), int(5)).is_some()); // hi bound inclusive
    }

    #[test]
    fn guard_is_integer3_non_integer_x_is_false_not_guardfail() {
        // OTP: a float X yields `false` (NOT badarg) -> row excluded, but the
        // result is a real `false`, observable in body position.
        let g = vec![tuple(vec![atom("is_integer"), atom("$1"), int(1), int(10)])];
        assert!(run_kv_present(g, Term::float(5.0)).is_none());
        // In body position {is_integer,'$1',1,10} over 5.0 returns the atom
        // false (not guard-fail).
        let body = tuple(vec![atom("is_integer"), atom("$1"), int(1), int(10)]);
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], list(vec![body]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(
            spec.run(&tuple(vec![Term::float(5.0)])),
            Some(atom("false"))
        );
    }

    #[test]
    fn guard_is_integer3_badarg_bound_is_guardfail() {
        // OTP: {is_integer,'$1',a,10} -- non-integer bound raises badarg ->
        // guard-fail (row excluded), even for an in-range integer X.
        let g = vec![tuple(vec![
            atom("is_integer"),
            atom("$1"),
            atom("a"),
            int(10),
        ])];
        assert!(run_kv_present(g, int(5)).is_none());
    }

    #[test]
    fn guard_is_integer3_bignum_bound_works() {
        // OTP: a bignum upper bound is a valid integer bound; 5 is in range.
        let big = bigint(num_bigint::BigInt::from(10u8).pow(20));
        let g = vec![tuple(vec![atom("is_integer"), atom("$1"), int(1), big])];
        assert!(run_kv_present(g, int(5)).is_some());
    }

    // --- is_bitstring/1 -----------------------------------------------------

    #[test]
    fn guard_is_bitstring_matches_binaries_including_empty() {
        // OTP: {is_bitstring,'$1'} selects <<1,2>> and <<>>, excludes atoms
        // and lists. (DREAM has no sub-byte bitstrings, so it agrees with
        // is_binary on every term DREAM can build.)
        let g = vec![tuple(vec![atom("is_bitstring"), atom("$1")])];
        assert!(run_kv_present(g.clone(), binary(&[1, 2])).is_some());
        assert!(run_kv_present(g.clone(), binary(&[])).is_some());
        assert!(run_kv_present(g.clone(), atom("a")).is_none());
        assert!(run_kv_present(g, list(vec![int(1)])).is_none());
    }

    // --- map_get/2 ----------------------------------------------------------

    #[test]
    fn body_map_get_returns_value_for_present_key() {
        // OTP: body [{map_get, k, '$1'}] over {#{k=>42}} -> [42].
        let m = Term::map_from_pairs(vec![(atom("k"), int(42))]);
        let body = tuple(vec![atom("map_get"), atom("k"), atom("$1")]);
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], list(vec![body]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(spec.run(&tuple(vec![m])), Some(int(42)));
    }

    #[test]
    fn guard_map_get_missing_key_or_non_map_is_guardfail() {
        // OTP: in a guard, map_get on a missing key (badkey) or non-map
        // (badmap) excludes the row.
        // {'==', {map_get, k, '$1'}, 42}
        let guard = |key: &str| {
            vec![tuple(vec![
                atom("=="),
                tuple(vec![atom("map_get"), atom(key), atom("$1")]),
                int(42),
            ])]
        };
        let m = Term::map_from_pairs(vec![(atom("k"), int(42))]);
        assert!(run_kv_present(guard("k"), m.clone()).is_some());
        assert!(run_kv_present(guard("nope"), m).is_none()); // missing key
        assert!(run_kv_present(guard("k"), atom("notamap")).is_none()); // non-map
    }

    /// Run `[{{'$1'}, Guards, [ok]}]` against `{V}`.
    fn run_kv_present(guards: Vec<Term>, value: Term) -> Option<Term> {
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, guards, list(vec![atom("ok")]));
        let spec = compile_match_spec(&spec_term).expect("guard must compile");
        spec.run(&tuple(vec![value]))
    }

    // --- node/0, node/1 -----------------------------------------------------

    #[test]
    fn body_node0_returns_caller_node_under_env() {
        // OTP: body [{node}] returns the local node (the caller's node).
        let caller = pid_on("nonode@nohost", 7);
        let body = tuple(vec![atom("node")]);
        assert_eq!(
            run_v_env(vec![], body, int(1), &caller),
            Some(atom("nonode@nohost"))
        );
    }

    #[test]
    fn body_node0_guardfails_when_detached() {
        // No process context -> node/0 returns None internally.
        // Under body matchCatch semantics, this substitutes 'EXIT' rather than
        // dropping the row. In OTP, ets:select always has a calling process so
        // node/0 can't fail there; DREAM's detached mode (used for match_delete
        // internal calls) follows the same do_catch model.
        let body = tuple(vec![atom("node")]);
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], list(vec![body]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(spec.run(&tuple(vec![int(1)])), Some(atom("EXIT")));
    }

    #[test]
    fn body_node1_returns_node_of_pid() {
        // OTP: body [{node, '$1'}] over a pid returns the pid's node atom.
        let p = pid_on("a@host", 3);
        let body = tuple(vec![atom("node"), atom("$1")]);
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], list(vec![body]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(spec.run(&tuple(vec![p])), Some(atom("a@host")));
    }

    #[test]
    fn guard_node1_on_non_pid_is_guardfail() {
        // OTP: node/1 on a non-node-container raises badarg -> guard-fail.
        let guard = vec![tuple(vec![
            atom("=="),
            tuple(vec![atom("node"), atom("$1")]),
            atom("nonode@nohost"),
        ])];
        assert!(run_kv_present(guard, int(42)).is_none());
    }

    // --- self/0 -------------------------------------------------------------

    #[test]
    fn body_self_returns_caller_pid_under_env() {
        // OTP: body [{self}] returns the calling pid.
        let caller = pid_on("nonode@nohost", 11);
        let body = tuple(vec![atom("self")]);
        assert_eq!(
            run_v_env(vec![], body, int(1), &caller),
            Some(caller.clone())
        );
    }

    #[test]
    fn guard_self_equality_filters_to_caller_pid() {
        // OTP: guard [{'==','$1',{self}}] selects only the row equal to the
        // caller's pid.
        let caller = pid_on("nonode@nohost", 5);
        let guard = vec![tuple(vec![
            atom("=="),
            atom("$1"),
            tuple(vec![atom("self")]),
        ])];
        // $1 == caller -> match
        assert_eq!(
            run_v_env(guard.clone(), atom("ok"), caller.clone(), &caller),
            Some(atom("ok"))
        );
        // $1 == other pid -> no match
        let other = pid_on("nonode@nohost", 99);
        assert!(run_v_env(guard, atom("ok"), other, &caller).is_none());
    }

    #[test]
    fn body_self_guardfails_when_detached() {
        // No process context -> self/0 returns None internally.
        // Under body matchCatch semantics, this substitutes 'EXIT' rather than
        // dropping the row (same reasoning as body_node0_guardfails_when_detached).
        let body = tuple(vec![atom("self")]);
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], list(vec![body]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(spec.run(&tuple(vec![int(1)])), Some(atom("EXIT")));
    }

    // --- min/2, max/2 -------------------------------------------------------

    #[test]
    fn body_min_max_term_order_and_tie_returns_first_arg() {
        // OTP: min(3,5)=3, min(5,3)=3, min(a,1)=1 (numbers < atoms);
        //      max(3,5)=5, max(5,3)=5, max(a,1)=a.
        let run2 = |op: &str, a: Term, b: Term| {
            let head = tuple(vec![atom("$1"), atom("$2")]);
            let body = tuple(vec![atom(op), atom("$1"), atom("$2")]);
            let spec_term = build_spec(head, vec![], list(vec![body]));
            let spec = compile_match_spec(&spec_term).unwrap();
            spec.run(&tuple(vec![a, b]))
        };
        assert_eq!(run2("min", int(3), int(5)), Some(int(3)));
        assert_eq!(run2("min", int(5), int(3)), Some(int(3)));
        assert_eq!(run2("min", atom("a"), int(1)), Some(int(1)));
        assert_eq!(run2("max", int(3), int(5)), Some(int(5)));
        assert_eq!(run2("max", int(5), int(3)), Some(int(5)));
        assert_eq!(run2("max", atom("a"), int(1)), Some(atom("a")));
        // Tie under == (1 vs 1.0): min/max return the FIRST argument.
        assert_eq!(run2("min", int(1), Term::float(1.0)), Some(int(1)));
        assert_eq!(
            run2("min", Term::float(1.0), int(1)),
            Some(Term::float(1.0))
        );
        assert_eq!(run2("max", int(1), Term::float(1.0)), Some(int(1)));
    }

    // --- binary_part/2,3 ----------------------------------------------------

    #[test]
    fn body_binary_part3_slices_forward_and_backward() {
        // OTP: binary_part(<<1,2,3,4>>,1,2)=<<2,3>>;
        //      binary_part(<<1,2,3,4>>,3,-2)=<<2,3>> (negative len counts back);
        //      binary_part(<<1,2,3,4>>,0,4)=<<1,2,3,4>>.
        let bp3 = |pos: i64, len: i64| {
            let head = tuple(vec![atom("$1")]);
            let body = tuple(vec![atom("binary_part"), atom("$1"), int(pos), int(len)]);
            let spec_term = build_spec(head, vec![], list(vec![body]));
            let spec = compile_match_spec(&spec_term).unwrap();
            spec.run(&tuple(vec![binary(&[1, 2, 3, 4])]))
        };
        assert_eq!(bp3(1, 2), Some(binary(&[2, 3])));
        assert_eq!(bp3(3, -2), Some(binary(&[2, 3])));
        assert_eq!(bp3(0, 4), Some(binary(&[1, 2, 3, 4])));
        // len=0 at pos=size is valid (empty slice).
        assert_eq!(bp3(4, 0), Some(binary(&[])));
    }

    #[test]
    fn body_binary_part3_out_of_bounds_substitutes_exit() {
        // OTP: OOB / negative-pos / over-long backward window raise badarg ->
        // in body position under matchCatch, 'EXIT' is substituted rather than
        // dropping the row. OTP 29.0.5 probe: body [{binary_part,'$1',1,99}]
        // over {<<1,2,3,4>>} -> ['EXIT'].
        let bp3 = |pos: i64, len: i64| {
            let head = tuple(vec![atom("$1")]);
            let body = tuple(vec![atom("binary_part"), atom("$1"), int(pos), int(len)]);
            let spec_term = build_spec(head, vec![], list(vec![body]));
            let spec = compile_match_spec(&spec_term).unwrap();
            spec.run(&tuple(vec![binary(&[1, 2, 3, 4])]))
        };
        assert_eq!(bp3(1, 99), Some(atom("EXIT"))); // len too long
        assert_eq!(bp3(5, 0), Some(atom("EXIT"))); // pos > size
        assert_eq!(bp3(-1, 2), Some(atom("EXIT"))); // negative pos
        assert_eq!(bp3(1, -2), Some(atom("EXIT"))); // backward window underflows start
    }

    #[test]
    fn body_binary_part2_takes_poslen_tuple() {
        // OTP: binary_part(<<1,2,3,4>>, {1,2}) = <<2,3>>. The PosLen is a
        // constant 2-tuple, written {{1,2}} in match-spec expr position.
        let head = tuple(vec![atom("$1")]);
        let poslen = tuple(vec![tuple(vec![int(1), int(2)])]); // {{1,2}} constructor
        let body = tuple(vec![atom("binary_part"), atom("$1"), poslen]);
        let spec_term = build_spec(head, vec![], list(vec![body]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(
            spec.run(&tuple(vec![binary(&[1, 2, 3, 4])])),
            Some(binary(&[2, 3]))
        );
    }

    #[test]
    fn guard_binary_part_on_non_binary_is_guardfail() {
        // OTP: binary_part on a non-binary raises badarg -> guard-fail.
        let guard = vec![tuple(vec![
            atom("=="),
            tuple(vec![atom("binary_part"), atom("$1"), int(0), int(1)]),
            binary(&[1]),
        ])];
        assert!(run_kv_present(guard, atom("notbin")).is_none());
    }

    // =======================================================================
    // Body do_catch: OTP matchCatch semantics (erl_db_util.c:3098-3105).
    //
    // When a body sub-expression raises, OTP substitutes the atom 'EXIT'
    // (FAIL_TERM = am_EXIT, erl_db_util.c:2241) rather than dropping the row.
    // The row is always included in the result; 'EXIT' appears where the
    // failing sub-expression's value would have been.
    //
    // OTP source: matchCatch sets do_catch=1 before body evaluation;
    // subsequent BIF call instructions check do_catch and push FAIL_TERM
    // instead of jumping to the fail label (erl_db_util.c:2573-2613).
    //
    // Guards are UNCHANGED: a failing guard still drops the row (do_catch
    // is 0 during guard evaluation).
    //
    // All shapes below were probed live against OTP 29.0.5 and are the
    // authoritative oracle.
    // =======================================================================

    /// Helper: run a body expression against a single-element table object.
    ///
    /// Builds the spec `[{ {'$1'}, [], [BodyExpr] }]` and runs it against
    /// `{'$1' = value}`.
    fn run_body_expr(body_expr: Term, value: Term) -> Option<Term> {
        let head = tuple(vec![atom("$1")]);
        let spec_term = build_spec(head, vec![], list(vec![body_expr]));
        let spec = compile_match_spec(&spec_term).expect("body spec must compile");
        spec.run(&tuple(vec![value]))
    }

    /// Helper: run a body expression against a 2-element table object binding
    /// both `$1` and `$2`.
    fn run_body_expr_2(body_expr: Term, v1: Term, v2: Term) -> Option<Term> {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let spec_term = build_spec(head, vec![], list(vec![body_expr]));
        let spec = compile_match_spec(&spec_term).expect("body spec must compile");
        spec.run(&tuple(vec![v1, v2]))
    }

    /// Probe 1 (OTP 29.0.5): body `[{is_record,'$1',42,3}]` over 3 atom rows
    /// yields `['EXIT','EXIT','EXIT']`.
    ///
    /// `is_record/4` in body position applies the record test and returns a
    /// boolean per row when the arguments are well-typed. Here the Size arg is
    /// `42`, a non-atom non-tuple tag, so `is_record_3` raises `badarg` for
    /// every row -> 'EXIT' per OTP matchCatch.
    ///
    /// OTP probe: `ets:select(T, [{ '$1', [], [{is_record,'$1',42,3}] }])`
    /// over rows `{a}`, `{b}`, `{c}` -> `['EXIT','EXIT','EXIT']`.
    #[test]
    fn body_is_record_raises_substitutes_exit() {
        // is_record('$1', 42, 3): Size=42 is a non-atom tag -> badarg in
        // bif_is_record_3 -> 'EXIT' substituted per matchCatch.
        let body = tuple(vec![
            atom("is_record"),
            atom("$1"),
            int(42), // non-atom tag -> badarg
            int(3),
        ]);
        assert_eq!(run_body_expr(body.clone(), atom("a")), Some(atom("EXIT")));
        assert_eq!(run_body_expr(body.clone(), atom("b")), Some(atom("EXIT")));
        assert_eq!(run_body_expr(body, atom("c")), Some(atom("EXIT")));
    }

    /// Probe 2 (OTP 29.0.5): body `[{{a,{hd,'$1'}}}]` over a non-list row
    /// yields `[{a,'EXIT'}]`.
    ///
    /// The inner `{hd,'$1'}` raises because `'$1'` is not a list; 'EXIT' is
    /// substituted for that sub-expression. The surrounding tuple constructor
    /// `{{a,...}}` still builds `{a,'EXIT'}`.
    ///
    /// OTP probe: `ets:select(T, [{ '$1', [], [{{a,{hd,'$1'}}}] }])`
    /// over `{not_a_list}` -> `[{a,'EXIT'}]`.
    #[test]
    fn body_nested_failure_substitutes_exit_in_outer_tuple() {
        // {{a, {hd, '$1'}}} -- double-brace tuple constructor with inner hd.
        // The hd fails for a non-list $1; the outer tuple is still built.
        let inner_hd = tuple(vec![atom("hd"), atom("$1")]);
        // Double-brace: tuple(vec![tuple(vec![literal_a, inner_hd])])
        let body = tuple(vec![tuple(vec![atom("a"), inner_hd])]);
        assert_eq!(
            run_body_expr(body, atom("not_a_list")),
            Some(tuple(vec![atom("a"), atom("EXIT")]))
        );
    }

    /// Probe 3a (OTP 29.0.5): body `[{'and',true,5}]` over 4 rows yields
    /// `['EXIT','EXIT','EXIT','EXIT']`.
    ///
    /// `{'and',true,5}`: the operand `5` is not a boolean, so `matchAnd`
    /// fails; under matchCatch this substitutes 'EXIT'.
    ///
    /// OTP probe: `ets:select(T, [{ {'$1'}, [], [{'and',true,5}] }])` -> EXIT
    /// for each of the 4 rows.
    #[test]
    fn body_and_with_nonbool_operand_substitutes_exit() {
        let body = tuple(vec![atom("and"), atom("true"), int(5)]);
        for val in [int(1), int(2), int(3), int(4)] {
            assert_eq!(
                run_body_expr(body.clone(), val.clone()),
                Some(atom("EXIT")),
                "body and(true,5) over {:?} must yield EXIT",
                val
            );
        }
    }

    /// Probe 3b (OTP 29.0.5): body `[{'or',true,5}]` over 4 rows yields
    /// `['EXIT','EXIT','EXIT','EXIT']`.
    #[test]
    fn body_or_with_nonbool_operand_substitutes_exit() {
        let body = tuple(vec![atom("or"), atom("true"), int(5)]);
        for val in [int(1), int(2), int(3), int(4)] {
            assert_eq!(
                run_body_expr(body.clone(), val.clone()),
                Some(atom("EXIT")),
                "body or(true,5) over {:?} must yield EXIT",
                val
            );
        }
    }

    /// Probe 3c (OTP 29.0.5): body `[{'xor',true,5}]` over 4 rows yields
    /// `['EXIT','EXIT','EXIT','EXIT']`.
    #[test]
    fn body_xor_with_nonbool_operand_substitutes_exit() {
        let body = tuple(vec![atom("xor"), atom("true"), int(5)]);
        for val in [int(1), int(2), int(3), int(4)] {
            assert_eq!(
                run_body_expr(body.clone(), val.clone()),
                Some(atom("EXIT")),
                "body xor(true,5) over {:?} must yield EXIT",
                val
            );
        }
    }

    /// Probe 4 (OTP 29.0.5): body `[{'not','$2'}]` over rows binding '$2' to
    /// `true`, `false`, `5`, `[1,2]` yields `[false, true, 'EXIT', 'EXIT']`
    /// (sorted: `'EXIT' < false < true` in BEAM term order).
    ///
    /// `not` of a boolean inverts it; `not` of a non-boolean raises -> 'EXIT'.
    ///
    /// OTP probe: `ets:select(T, [{ {'$1','$2'}, [], [{'not','$2'}] }])` with
    /// the four rows above -> `['EXIT','EXIT',false,true]` (sorted).
    #[test]
    fn body_not_of_nonbool_substitutes_exit() {
        let body = tuple(vec![atom("not"), atom("$2")]);
        // Boolean operands: logical negation, no EXIT.
        assert_eq!(
            run_body_expr_2(body.clone(), int(1), atom("true")),
            Some(atom("false"))
        );
        assert_eq!(
            run_body_expr_2(body.clone(), int(2), atom("false")),
            Some(atom("true"))
        );
        // Non-boolean operands: EXIT.
        assert_eq!(
            run_body_expr_2(body.clone(), int(3), int(5)),
            Some(atom("EXIT"))
        );
        assert_eq!(
            run_body_expr_2(body, int(4), list(vec![int(1), int(2)])),
            Some(atom("EXIT"))
        );
    }

    /// Guard pinning: a failing guard STILL drops the row.
    ///
    /// The body do_catch must NOT bleed into guard evaluation. A guard `not`
    /// on a non-boolean must produce no match (row excluded), not 'EXIT'.
    ///
    /// OTP probe: `ets:select(T, [{ {'$1','$2'}, [{'not','$2'}], ['$_'] }])`
    /// over {1,true}/{2,false}/{3,5}/{4,[1,2]} -> `[{2,false}]` only
    /// (the row where `not(false) = true` passes the guard).
    #[test]
    fn guard_failure_still_drops_row_not_exit() {
        // {1, true}: not(true) = false -> guard fails -> row excluded.
        assert_eq!(
            run_body_expr_2(
                atom("$_"), // body: return whole object
                int(1),
                atom("true"),
            ),
            // No guard here, just confirming body works for baseline.
            Some(tuple(vec![int(1), atom("true")]))
        );

        // Now test with the guard properly.
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let spec_term = build_spec(
            head,
            vec![tuple(vec![atom("not"), atom("$2")])],
            list(vec![atom("$_")]),
        );
        let spec = compile_match_spec(&spec_term).expect("guard spec must compile");

        // not(true) = false -> guard = false -> row excluded.
        assert_eq!(
            spec.run(&tuple(vec![int(1), atom("true")])),
            None,
            "guard not(true) must exclude the row"
        );
        // not(false) = true -> guard passes -> row included.
        assert_eq!(
            spec.run(&tuple(vec![int(2), atom("false")])),
            Some(tuple(vec![int(2), atom("false")])),
            "guard not(false) must include the row"
        );
        // not(5) -> non-boolean -> guard-fail -> row excluded (not EXIT).
        assert_eq!(
            spec.run(&tuple(vec![int(3), int(5)])),
            None,
            "guard not(5) must drop the row (guard-fail), not produce EXIT"
        );
        // not([1,2]) -> non-boolean -> guard-fail -> row excluded.
        assert_eq!(
            spec.run(&tuple(vec![int(4), list(vec![int(1), int(2)])])),
            None,
            "guard not([1,2]) must drop the row, not produce EXIT"
        );
    }

    /// Guard `is_record/4` failure still drops the row.
    ///
    /// OTP: is_record in guard position with a non-atom tag -> guard-fail ->
    /// row excluded. This is unchanged by the body do_catch fix.
    #[test]
    fn guard_is_record_failure_drops_row() {
        let head = tuple(vec![atom("$1")]);
        let guard = tuple(vec![atom("is_record"), atom("$1"), int(42), int(3)]);
        let spec_term = build_spec(head, vec![guard], list(vec![atom("$_")]));
        let spec = compile_match_spec(&spec_term).expect("is_record guard must compile");
        // Non-atom tag -> badarg -> guard-fail -> row excluded.
        assert_eq!(
            spec.run(&tuple(vec![atom("a")])),
            None,
            "guard is_record with non-atom tag must drop the row"
        );
    }

    // -----------------------------------------------------------------------
    // dmc_list + do_catch interaction
    //
    // A failing sub-expression INSIDE a body list element must produce 'EXIT'
    // for that element (body do_catch model), not drop the whole row.
    //
    // OTP 29.0.5 probes (all confirmed live):
    //   body [[{hd,'$1'}, foo]] over {not_a_list}   -> [['EXIT', foo]]
    //   body [[{hd,'$1'}]]      over {not_a_list}   -> [['EXIT']]
    //   body [['$1', {'+','$1',1}]] over {not_a_num} -> [[not_a_num, 'EXIT']]
    //
    // Each case: the list is constructed element-by-element via the
    // eval_expr_body path; a failing element is substituted with 'EXIT' while
    // the surrounding list cons cell is still built.
    // -----------------------------------------------------------------------

    /// OTP 29.0.5: body `[[{hd,'$1'}, foo]]` over `{not_a_list}` ->
    /// `[['EXIT', foo]]`.
    ///
    /// `{hd,'$1'}` raises because `$1 = not_a_list` is not a list.  Under body
    /// do_catch the failing element is substituted with `'EXIT'`; the second
    /// element `foo` (a literal) is kept.  The row is included in the result.
    #[test]
    fn body_list_failing_element_substitutes_exit() {
        // head = {'$1'}, guard = [], body = [[{hd,'$1'}, foo]]
        let hd_call = tuple(vec![atom("hd"), atom("$1")]);
        let inner = list(vec![hd_call, atom("foo")]);
        let spec_term = build_spec(tuple(vec![atom("$1")]), vec![], list(vec![inner]));
        let spec = compile_match_spec(&spec_term).expect("spec must compile");
        // $1 = not_a_list; hd fails -> 'EXIT', foo -> foo
        assert_eq!(
            spec.run(&tuple(vec![atom("not_a_list")])),
            Some(list(vec![atom("EXIT"), atom("foo")])),
            "failing hd inside body list must yield 'EXIT' for that element"
        );
    }

    /// OTP 29.0.5: body `[[{hd,'$1'}]]` over `{not_a_list}` -> `[['EXIT']]`.
    ///
    /// Single-element list; the only element fails -> `['EXIT']`.
    #[test]
    fn body_list_single_failing_element_substitutes_exit() {
        let hd_call = tuple(vec![atom("hd"), atom("$1")]);
        let inner = list(vec![hd_call]);
        let spec_term = build_spec(tuple(vec![atom("$1")]), vec![], list(vec![inner]));
        let spec = compile_match_spec(&spec_term).expect("spec must compile");
        assert_eq!(
            spec.run(&tuple(vec![atom("not_a_list")])),
            Some(list(vec![atom("EXIT")])),
            "single failing element inside body list must yield ['EXIT']"
        );
    }

    /// OTP 29.0.5: body `[['$1', {'+','$1',1}]]` over `{not_a_number}` ->
    /// `[[not_a_number, 'EXIT']]`.
    ///
    /// `$1` evaluates to the bound atom (infallible); `{'+','$1',1}` raises
    /// because the atom is not a number.  The bound value is kept in slot 0;
    /// `'EXIT'` appears in slot 1.
    #[test]
    fn body_list_partial_failure_mixes_bound_value_and_exit() {
        let plus_call = tuple(vec![atom("+"), atom("$1"), int(1)]);
        let inner = list(vec![atom("$1"), plus_call]);
        let spec_term = build_spec(tuple(vec![atom("$1")]), vec![], list(vec![inner]));
        let spec = compile_match_spec(&spec_term).expect("spec must compile");
        assert_eq!(
            spec.run(&tuple(vec![atom("not_a_number")])),
            Some(list(vec![atom("not_a_number"), atom("EXIT")])),
            "bound value kept; failing arith yields 'EXIT' in the list"
        );
    }

    // -----------------------------------------------------------------------
    // Map patterns (head) and map constructors (body)
    //
    // Differential battery against OTP 29.0.5 (`ets:test_ms`). Maps in
    // match-spec heads do a SUBSET match binding value sub-patterns; in body
    // position maps are constructed with both keys and values as expressions.
    // -----------------------------------------------------------------------

    fn map(pairs: Vec<(Term, Term)>) -> Term {
        Term::map_from_pairs(pairs)
    }

    /// OTP 29.0.5: `[{#{a=>'$1'},[],['$1']}]` over `#{a=>1,b=>2}` -> `{ok,1}`.
    /// A map head pattern binds the value sub-pattern; extra keys are ignored.
    #[test]
    fn map_head_pattern_binds_value_and_ignores_extra_keys() {
        let head = map(vec![(atom("a"), atom("$1"))]);
        let spec_term = build_spec(head, vec![], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = map(vec![(atom("a"), int(1)), (atom("b"), int(2))]);
        assert_eq!(spec.run(&obj), Some(int(1)));
    }

    /// OTP 29.0.5: a map pattern key absent from the object -> `{ok,false}`
    /// (the clause does not match), NOT an exception.
    #[test]
    fn map_head_pattern_absent_key_no_match() {
        let head = map(vec![(atom("z"), atom("$1"))]);
        let spec_term = build_spec(head, vec![], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = map(vec![(atom("a"), int(1))]);
        assert_eq!(spec.run(&obj), None);
    }

    /// OTP 29.0.5: `[{#{a=>1},[],[matched]}]` matches `#{a=>1}` but excludes
    /// `#{a=>2}` -- a literal value in a map pattern is matched exactly.
    #[test]
    fn map_head_pattern_literal_value_matches_exactly() {
        let head = map(vec![(atom("a"), int(1))]);
        let spec_term = build_spec(head, vec![], list(vec![atom("matched")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(
            spec.run(&map(vec![(atom("a"), int(1))])),
            Some(atom("matched"))
        );
        assert_eq!(spec.run(&map(vec![(atom("a"), int(2))])), None);
    }

    /// OTP 29.0.5: an empty map pattern `#{}` matches any map (`{ok,matched}`)
    /// but excludes a non-map object (`{ok,false}`).
    #[test]
    fn map_head_empty_pattern_matches_any_map_only() {
        let spec_term = build_spec(map(vec![]), vec![], list(vec![atom("matched")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(
            spec.run(&map(vec![(atom("a"), int(1))])),
            Some(atom("matched"))
        );
        // Non-map object: no match.
        assert_eq!(spec.run(&tuple(vec![atom("a"), int(1)])), None);
    }

    /// OTP 29.0.5: a map pattern nested inside a tuple head still binds:
    /// `[{{row,#{k=>'$1'}},[],['$1']}]` over `{row,#{k=>9}}` -> `{ok,9}`.
    #[test]
    fn map_head_pattern_nested_in_tuple_binds() {
        let head = tuple(vec![atom("row"), map(vec![(atom("k"), atom("$1"))])]);
        let spec_term = build_spec(head, vec![], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("row"), map(vec![(atom("k"), int(9))])]);
        assert_eq!(spec.run(&obj), Some(int(9)));
    }

    /// OTP 29.0.5: a value bound by a map pattern flows into a guard:
    /// `[{#{a=>'$1'},[{'>','$1',3}],['$1']}]` over `#{a=>5}` -> `{ok,5}`.
    #[test]
    fn map_head_bound_value_usable_in_guard() {
        let head = map(vec![(atom("a"), atom("$1"))]);
        let guard = tuple(vec![atom(">"), atom("$1"), int(3)]);
        let spec_term = build_spec(head, vec![guard], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        assert_eq!(spec.run(&map(vec![(atom("a"), int(5))])), Some(int(5)));
        assert_eq!(spec.run(&map(vec![(atom("a"), int(1))])), None);
    }

    /// OTP 29.0.5: a `'$N'` variable in a map head KEY is a compile error
    /// ("Variable found in map key."); `'_'` is "Underscore found in map key.".
    #[test]
    fn map_head_variable_or_underscore_key_is_compile_error() {
        let var_key = map(vec![(atom("$1"), atom("v"))]);
        let spec_term = build_spec(var_key, vec![], list(vec![atom("ok")]));
        let err = compile_match_spec(&spec_term).unwrap_err();
        assert!(
            err.message().contains("Variable found in map key"),
            "got: {err}"
        );

        let underscore_key = map(vec![(atom("_"), atom("v"))]);
        let spec_term = build_spec(underscore_key, vec![], list(vec![atom("ok")]));
        let err = compile_match_spec(&spec_term).unwrap_err();
        assert!(
            err.message().contains("Underscore found in map key"),
            "got: {err}"
        );
    }

    /// OTP 29.0.5: body `[#{first=>'$1',second=>'$2'}]` over `{x,1,2}` builds
    /// `#{first=>1,second=>2}` -- map construction substitutes bound values.
    #[test]
    fn map_body_construct_substitutes_bound_values() {
        let head = tuple(vec![atom("_"), atom("$1"), atom("$2")]);
        let body_map = map(vec![
            (atom("first"), atom("$1")),
            (atom("second"), atom("$2")),
        ]);
        let spec_term = build_spec(head, vec![], list(vec![body_map]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("x"), int(1), int(2)]);
        assert_eq!(
            spec.run(&obj),
            Some(map(vec![(atom("first"), int(1)), (atom("second"), int(2))]))
        );
    }

    /// OTP 29.0.5: body `[#{sum=>{'+','$1','$2'}}]` over `{x,1,2}` builds
    /// `#{sum=>3}` -- a map value is a full expression (evaluated call).
    #[test]
    fn map_body_value_is_evaluated_expression() {
        let head = tuple(vec![atom("_"), atom("$1"), atom("$2")]);
        let plus = tuple(vec![atom("+"), atom("$1"), atom("$2")]);
        let body_map = map(vec![(atom("sum"), plus)]);
        let spec_term = build_spec(head, vec![], list(vec![body_map]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("x"), int(1), int(2)]);
        assert_eq!(spec.run(&obj), Some(map(vec![(atom("sum"), int(3))])));
    }

    /// OTP 29.0.5: body `[#{'$1'=>'$2'}]` over `{x,k1,9}` builds `#{k1=>9}` --
    /// a map body KEY is also a full expression (variable substitution legal,
    /// unlike head keys).
    #[test]
    fn map_body_key_is_evaluated_expression() {
        let head = tuple(vec![atom("_"), atom("$1"), atom("$2")]);
        let body_map = map(vec![(atom("$1"), atom("$2"))]);
        let spec_term = build_spec(head, vec![], list(vec![body_map]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("x"), atom("k1"), int(9)]);
        assert_eq!(spec.run(&obj), Some(map(vec![(atom("k1"), int(9))])));
    }

    /// OTP 29.0.5: body `[#{k=>{hd,'$1'}}]` over `{x,a}` builds `#{k=>'EXIT'}`
    /// -- a failing map VALUE substitutes 'EXIT' under matchCatch, the map is
    /// still produced.
    #[test]
    fn map_body_failing_value_substitutes_exit() {
        let head = tuple(vec![atom("_"), atom("$1")]);
        let hd_call = tuple(vec![atom("hd"), atom("$1")]);
        let body_map = map(vec![(atom("k"), hd_call)]);
        let spec_term = build_spec(head, vec![], list(vec![body_map]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("x"), atom("a")]);
        assert_eq!(spec.run(&obj), Some(map(vec![(atom("k"), atom("EXIT"))])));
    }

    /// OTP 29.0.5: body `[#{outer=>#{inner=>'$1'}}]` over `{x,1}` builds
    /// `#{outer=>#{inner=>1}}` -- nested map construction.
    #[test]
    fn map_body_nested_construction() {
        let head = tuple(vec![atom("_"), atom("$1")]);
        let inner = map(vec![(atom("inner"), atom("$1"))]);
        let body_map = map(vec![(atom("outer"), inner)]);
        let spec_term = build_spec(head, vec![], list(vec![body_map]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![atom("x"), int(1)]);
        let expected = map(vec![(atom("outer"), map(vec![(atom("inner"), int(1))]))]);
        assert_eq!(spec.run(&obj), Some(expected));
    }

    /// OTP 29.0.5: body `[{map_get,y,'$_'}]` over `#{x=>1}` -> `{ok,'EXIT'}`
    /// (badkey under matchCatch in body position). The row is kept; 'EXIT' is
    /// the result. (In guard position the same failure excludes the row.)
    #[test]
    fn map_get_body_missing_key_yields_exit() {
        let body = list(vec![tuple(vec![atom("map_get"), atom("y"), atom("$_")])]);
        let spec_term = build_spec(atom("$1"), vec![], body);
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = map(vec![(atom("x"), int(1))]);
        assert_eq!(spec.run(&obj), Some(atom("EXIT")));
    }

    /// Guard-position counterpart: `[{'$1',[{'==',{map_get,y,'$1'},1}],['$1']}]`
    /// over `#{x=>1}` -> `{ok,false}` (the missing-key failure excludes the row,
    /// no 'EXIT'). Probed on OTP 29.0.5.
    #[test]
    fn map_get_guard_missing_key_excludes_row() {
        let map_get = tuple(vec![atom("map_get"), atom("y"), atom("$1")]);
        let guard = tuple(vec![atom("=="), map_get, int(1)]);
        let spec_term = build_spec(atom("$1"), vec![guard], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = map(vec![(atom("x"), int(1))]);
        assert_eq!(spec.run(&obj), None);
    }

    /// A `{const, Map}` value compares key-order-independently in a guard:
    /// `[{{'$1','$2'},[{'==','$2',{const,#{b=>2,a=>1}}}],['$1']}]` over
    /// `{x,#{a=>1,b=>2}}` -> `{ok,x}`. The const-wrapped map is a literal whose
    /// `==` uses BEAM term equality (sorted-key invariant), so it matches even
    /// though the literal was written in a different key order. Probed on OTP
    /// 29.0.5.
    #[test]
    fn map_const_value_compares_key_order_independently() {
        let head = tuple(vec![atom("$1"), atom("$2")]);
        let lit_map = map(vec![(atom("b"), int(2)), (atom("a"), int(1))]);
        let const_wrap = tuple(vec![atom("const"), lit_map]);
        let guard = tuple(vec![atom("=="), atom("$2"), const_wrap]);
        let spec_term = build_spec(head, vec![guard], list(vec![atom("$1")]));
        let spec = compile_match_spec(&spec_term).unwrap();
        let obj = tuple(vec![
            atom("x"),
            map(vec![(atom("a"), int(1)), (atom("b"), int(2))]),
        ]);
        assert_eq!(spec.run(&obj), Some(atom("x")));
    }
}
