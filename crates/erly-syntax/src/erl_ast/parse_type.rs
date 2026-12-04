//! Type-expression parser.
//!
//! `parse_type_expr` converts a single `Term` from the absform wire
//! representation into a [`TypeExpr`]. `parse_function_type` handles
//! both bounded and unbounded function-type shapes used by `-spec` and
//! `-callback` forms. `parse_type_constraint` decodes a single
//! `is_subtype` constraint from the wire.
//!
//! All three feed the form parser's
//! [`parse_forms`](crate::erl_ast::parse_forms) entry point; they are
//! also re-exported as `#[doc(hidden)]` items under `crate::erl_ast`
//! (not the crate root) so integration tests can reach them without
//! wrapping types in full form shapes.

use erly_etf::{BigInt as EtfBig, Sign as EtfSign, Term};
use erly_symbols::Atom;
use num_bigint::{BigInt as NumBig, Sign as NumSign};

use crate::erl_ast::anno::Anno;
use crate::erl_ast::decode_helpers::{
    decode_anno, describe, expect_atom, expect_integer_i64, expect_u32_arity, parse_atom_name_term,
    tuple_tag,
};
use crate::erl_ast::error::ParseError;
use crate::erl_ast::expr::{MapEntryKind, MapTypeEntry};
use crate::erl_ast::form::FunctionType;
use crate::erl_ast::type_expr::{
    FunctionTypeShape, ListKind, TypeConstraint, TypeExpr, TypeRecordName,
};
use crate::nesting::{MAX_NESTING_DEPTH, Nesting};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse a single absform type-expression term into a [`TypeExpr`].
///
/// Each call is one level of [`MAX_NESTING_DEPTH`]; a deeper input returns
/// [`ParseError::NestingTooDeep`].
#[doc(hidden)]
pub fn parse_type_expr(term: &Term) -> Result<TypeExpr, ParseError> {
    let _level = Nesting::enter().ok_or(ParseError::NestingTooDeep {
        limit: MAX_NESTING_DEPTH,
    })?;
    let tag = match tuple_tag(term) {
        Some(t) => t.as_str(),
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(term),
            });
        }
    };

    match tag {
        "var" => parse_type_var(term),
        "atom" => parse_type_atom(term),
        "integer" => parse_type_integer(term),
        "char" => parse_type_char(term),
        "op" => parse_type_op(term),
        "ann_type" => parse_ann_type(term),
        "remote_type" => parse_remote_type(term),
        "user_type" => parse_user_type(term),
        "type" => parse_type_tag(term),
        other => {
            let tag_atom: Atom = other
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Err(ParseError::UnknownTypeTag { tag: tag_atom })
        }
    }
}

/// Parse a function type (bounded or unbounded) from an absform term.
///
/// Accepts:
/// - `{type,ANNO,bounded_fun,[Fun,Constraints]}`: with `when` clause.
/// - `{type,ANNO,'fun',[{type,_,product,[Args]},Result]}`: plain.
#[doc(hidden)]
pub fn parse_function_type(term: &Term) -> Result<FunctionType, ParseError> {
    // Peek at the tag to decide which shape we have -- borrow &str to
    // avoid String allocation on the hot path.
    let tag = match tuple_tag(term) {
        Some(t) => t.as_str(),
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(term),
            });
        }
    };

    if tag != "type" {
        let tag_atom: Atom = tag
            .parse()
            .map_err(|source| ParseError::BadAtomInForm { source })?;
        return Err(ParseError::UnknownTypeTag { tag: tag_atom });
    }

    // Peek at the type name (3rd element of the tuple).
    let type_name = match term {
        Term::Tuple(elems) if elems.len() >= 3 => match &elems[2] {
            Term::Atom(a) => a.as_str(),
            _ => {
                return Err(ParseError::ExpectedAtom {
                    got: describe(&elems[2]),
                });
            }
        },
        other => {
            return Err(ParseError::ExpectedTuple {
                got: describe(other),
            });
        }
    };

    match type_name {
        "bounded_fun" => parse_bounded_fun(term),
        "fun" => parse_unbounded_fun_type(term),
        other => {
            let tag_atom: Atom = other
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Err(ParseError::UnknownTypeTag { tag: tag_atom })
        }
    }
}

/// Parse a single `is_subtype` constraint from an absform term.
///
/// Wire shape: `{type,ANNO,constraint,[{atom,ANNO,is_subtype},[Var,Type]]}`.
/// Every tag in that shape is required: the outer node must be tagged
/// `type`, the constraint name atom `is_subtype`, and the left operand a
/// `{var, ANNO, Name}` node with a concrete name. OTP's builder
/// (`erl_parse.yrl` `build_constraint`) rejects a wildcard `_` left
/// operand as a bad type variable.
#[doc(hidden)]
pub fn parse_type_constraint(term: &Term) -> Result<TypeConstraint, ParseError> {
    // {type, ANNO, constraint, [{atom, _, is_subtype}, [Var, Type]]}
    // The outer tag is validated here rather than left to dispatch:
    // this entry point is individually reachable.
    let elems = tuple_elements(term, 4, "constraint")?;
    let outer_tag = expect_atom(elems[0].clone())?;
    if outer_tag.as_str() != "type" {
        return Err(ParseError::UnknownTypeTag { tag: outer_tag });
    }
    let anno = decode_anno(elems[1].clone())?;
    let name_str = expect_atom(elems[2].clone())?;
    if name_str.as_str() != "constraint" {
        return Err(ParseError::UnknownTypeTag { tag: name_str });
    }
    let args_list = list_elements(&elems[3])?;
    if args_list.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: args_list.len(),
            form: "constraint_args",
        });
    }
    // First arg: {atom, _, is_subtype}
    let constraint_name = parse_constraint_name(&args_list[0])?;
    // Second arg: [Var, Type] -- a 2-element list
    let var_type_list = list_elements(&args_list[1])?;
    if var_type_list.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: var_type_list.len(),
            form: "is_subtype_args",
        });
    }
    // Left operand: OTP's builder emits a `{var, _, Name}` node here and
    // rejects every other node kind, and the wildcard `_` name, as a bad
    // type variable. A non-var tag has no vocabulary at this position;
    // the wildcard is reported naming the variable.
    let lhs = parse_type_expr(&var_type_list[0])?;
    let TypeExpr::Var { name: lhs_name, .. } = &lhs else {
        let tag = tuple_tag(&var_type_list[0])
            .cloned()
            .ok_or(ParseError::ExpectedTuple {
                got: describe(&var_type_list[0]),
            })?;
        return Err(ParseError::UnknownTypeTag { tag });
    };
    if lhs_name.as_str() == "_" {
        return Err(ParseError::UnknownTypeTag {
            tag: lhs_name.clone(),
        });
    }
    let rhs = parse_type_expr(&var_type_list[1])?;
    Ok(TypeConstraint {
        name: constraint_name,
        args: vec![lhs, rhs],
        anno,
    })
}

// ---------------------------------------------------------------------------
// Var / atom / integer / char / unary-op type shapes
// ---------------------------------------------------------------------------

fn parse_type_var(term: &Term) -> Result<TypeExpr, ParseError> {
    // {var, ANNO, Name}
    let elems = untagged(term, 3, "var")?;
    let anno = decode_anno(elems[0].clone())?;
    let name = expect_atom(elems[1].clone())?;
    Ok(TypeExpr::Var { name, anno })
}

fn parse_type_atom(term: &Term) -> Result<TypeExpr, ParseError> {
    // {atom, ANNO, A}
    let elems = untagged(term, 3, "atom")?;
    let anno = decode_anno(elems[0].clone())?;
    let value = expect_atom(elems[1].clone())?;
    Ok(TypeExpr::Atom { value, anno })
}

fn parse_type_integer(term: &Term) -> Result<TypeExpr, ParseError> {
    // {integer, ANNO, N}
    let elems = untagged(term, 3, "integer")?;
    let anno = decode_anno(elems[0].clone())?;
    match &elems[1] {
        Term::BigInt(big) => Ok(TypeExpr::BigInteger {
            value: erly_etf::BigInt {
                sign: big.sign,
                digits: big.digits.clone(),
            },
            anno,
        }),
        _ => {
            let value = expect_integer_i64(&elems[1], "type_integer_literal")?;
            Ok(TypeExpr::Integer { value, anno })
        }
    }
}

fn parse_type_char(term: &Term) -> Result<TypeExpr, ParseError> {
    // {char, ANNO, C} -- a character literal in a type position.
    // Uses expect_u32_arity to reject negative codepoints, matching the
    // behaviour of parse_char_expr at the expression level.
    let elems = untagged(term, 3, "char")?;
    let anno = decode_anno(elems[0].clone())?;
    let value = expect_u32_arity(&elems[1], "type_char_literal")?;
    Ok(TypeExpr::Char { value, anno })
}

/// Handle `{op, ANNO, Op, ...}`: operator expressions in type positions.
///
/// Two arity shapes:
///
/// OTP accepts any operator expression in a type that `erl_eval:partial_eval`
/// reduces to an integer, so both shapes fold to an integer literal
/// (`TypeExpr::Integer` when it fits `i64`, else `TypeExpr::BigInteger`).
/// Operands are integer or character literals, or nested `op` expressions
/// that fold in turn.
///
/// - **Unary** (`{op, ANNO, Op, Operand}`, arity 4): `+`, `-`, and `bnot`.
///
/// - **Binary** (`{op, ANNO, Op, Left, Right}`, arity 5): `+`, `-`, `*`,
///   `div`, `rem`, `band`, `bor`, `bxor`, `bsl`, `bsr`.
///
/// Any other operator, or an operand that is not an integer, returns
/// `ParseError::UnknownTypeTag { tag: op }`.
///
/// Arithmetic semantics match Erlang exactly: `div` truncates toward
/// zero (not floor); `rem` carries the sign of the dividend; `bsl` /
/// `bsr` are arithmetic (sign-preserving); a negative right-hand shift
/// count reverses direction (`A bsl -N == A bsr N`).
///
/// Division or remainder by zero, and a result larger than the BEAM's
/// largest integer, surface as `ParseError::IntegerOverflow`: OTP's linter
/// rejects both, so no compiled module carries them.
fn parse_type_op(term: &Term) -> Result<TypeExpr, ParseError> {
    let elems = match term {
        Term::Tuple(elems) => elems,
        other => {
            return Err(ParseError::ExpectedTuple {
                got: describe(other),
            });
        }
    };
    // Unary op: {op, ANNO, Op, Operand} -- arity 4.
    if elems.len() == 4 {
        let e = untagged(term, 4, "op")?;
        let anno = decode_anno(e[0].clone())?;
        let op_atom = expect_atom(e[1].clone())?;
        let fold: fn(NumBig) -> NumBig = match op_atom.as_str() {
            "+" => |value| value,
            "-" => |value| -value,
            "bnot" => |value| !value,
            _ => return Err(ParseError::UnknownTypeTag { tag: op_atom }),
        };
        let operand_expr = parse_type_expr(&e[2])?;
        return match type_expr_as_bigint(&operand_expr) {
            Some(value) => Ok(type_expr_from_bigint(
                within_integer_limit(fold(value))?,
                anno,
            )),
            None => Err(ParseError::UnknownTypeTag { tag: op_atom }),
        };
    }
    // Binary op: {op, ANNO, Op, Left, Right} -- arity 5.
    // Folds to an integer literal when both operands reduce to integers.
    if elems.len() == 5 {
        let e = untagged(term, 5, "op")?;
        let anno = decode_anno(e[0].clone())?;
        let op_atom = expect_atom(e[1].clone())?;
        let left_term = &e[2];
        let right_term = &e[3];

        // Only fold the closed set of compile-time-integer operators.
        let op_str = op_atom.as_str();
        let is_integer_op = matches!(
            op_str,
            "+" | "-" | "*" | "div" | "rem" | "band" | "bor" | "bxor" | "bsl" | "bsr"
        );
        if !is_integer_op {
            return Err(ParseError::UnknownTypeTag { tag: op_atom });
        }

        // Recursively parse both operands.
        let left_expr = parse_type_expr(left_term)?;
        let right_expr = parse_type_expr(right_term)?;

        // Extract integer values as arbitrary-precision big integers; if
        // either operand is not an integer literal, report the op as
        // unknown (faithful: no fabrication).
        let lv = match type_expr_as_bigint(&left_expr) {
            Some(v) => v,
            None => return Err(ParseError::UnknownTypeTag { tag: op_atom }),
        };
        let rv = match type_expr_as_bigint(&right_expr) {
            Some(v) => v,
            None => return Err(ParseError::UnknownTypeTag { tag: op_atom }),
        };

        let result = fold_integer_op(op_str, lv, rv)?;
        return Ok(type_expr_from_bigint(result, anno));
    }
    Err(ParseError::WrongArity {
        expected: 4,
        expected_alt: None,
        got: elems.len(),
        form: "op",
    })
}

// ---------------------------------------------------------------------------
// Compile-time integer fold helpers
// ---------------------------------------------------------------------------
//
// Arithmetic runs on `num_bigint::BigInt` (aliased `NumBig`) so there is no
// overflow ceiling: a `2^200` range bound folds to a faithful big integer
// rather than wrapping into wrong (negative) data. The wire-carried
// `erly_etf::BigInt` (aliased `EtfBig`, base-256 sign-magnitude) is
// converted to/from `NumBig` at the boundary, exactly as the `EtfBig` doc
// comment prescribes. `num_bigint`'s `/` truncates toward zero and `%`
// follows the dividend's sign, matching Erlang `div` / `rem`; its shifts
// and bitwise ops use two's-complement semantics on negatives, matching the
// BEAM. All four were verified against Erlang before adoption.

/// Extract the integer value of a `TypeExpr::Integer`,
/// `TypeExpr::BigInteger`, or `TypeExpr::Char` (a character is its
/// codepoint, as in `erl_eval`) as a [`NumBig`]. Returns `None` for any
/// other variant, so a type variable or call operand makes the fold bail
/// out cleanly rather than fabricate a value.
fn type_expr_as_bigint(expr: &TypeExpr) -> Option<NumBig> {
    match expr {
        TypeExpr::Integer { value, .. } => Some(NumBig::from(*value)),
        TypeExpr::BigInteger { value, .. } => Some(etf_to_num(value)),
        TypeExpr::Char { value, .. } => Some(NumBig::from(*value)),
        _ => None,
    }
}

/// Convert a wire-carried [`EtfBig`] (base-256 sign-magnitude) to a
/// [`NumBig`].
fn etf_to_num(big: &EtfBig) -> NumBig {
    let sign = match big.sign {
        EtfSign::Positive => NumSign::Plus,
        EtfSign::Negative => NumSign::Minus,
    };
    // `from_bytes_le` normalises an all-zero / empty magnitude to zero
    // regardless of the sign byte, so this round-trips zero correctly.
    NumBig::from_bytes_le(sign, &big.digits)
}

/// Convert a [`NumBig`] back to a wire-carried [`EtfBig`] (base-256
/// sign-magnitude), matching the shape `erly-etf` decodes from the wire.
fn num_to_etf(value: &NumBig) -> EtfBig {
    let (num_sign, digits) = value.to_bytes_le();
    // `to_bytes_le` returns `Sign::NoSign` for zero with a single `0` byte;
    // normalise to the canonical empty-magnitude positive zero that the
    // rest of the crate (e.g. the printer) expects.
    let sign = match num_sign {
        NumSign::Minus => EtfSign::Negative,
        NumSign::Plus | NumSign::NoSign => EtfSign::Positive,
    };
    if matches!(num_sign, NumSign::NoSign) {
        return EtfBig {
            sign: EtfSign::Positive,
            digits: Vec::new(),
        };
    }
    EtfBig { sign, digits }
}

/// Produce a `TypeExpr` from a folded [`NumBig`]: `Integer` when the value
/// fits `i64`, `BigInteger` (carrying the wire-shape `EtfBig`) otherwise.
fn type_expr_from_bigint(value: NumBig, anno: Anno) -> TypeExpr {
    match i64::try_from(&value) {
        Ok(v) => TypeExpr::Integer { value: v, anno },
        Err(_) => TypeExpr::BigInteger {
            value: num_to_etf(&value),
            anno,
        },
    }
}

/// Apply a compile-time integer binary operator, returning the folded
/// [`NumBig`].
///
/// Semantics match Erlang exactly: `div` truncates toward zero; `rem` sign
/// follows the dividend; `bsl` / `bsr` are arithmetic (sign-preserving);
/// a negative shift count reverses direction (`A bsl -N == A bsr N`).
/// Division or remainder by zero, and a result wider than
/// [`MAX_INTEGER_BITS`], surface as `ParseError::IntegerOverflow`.
fn fold_integer_op(op: &str, lv: NumBig, rv: NumBig) -> Result<NumBig, ParseError> {
    use num_bigint::Sign;
    let result = match op {
        "+" => Ok(lv + rv),
        "-" => Ok(lv - rv),
        "*" => Ok(lv * rv),
        "div" => {
            if rv.sign() == Sign::NoSign {
                return Err(ParseError::IntegerOverflow {
                    context: "type_op_div_by_zero",
                });
            }
            // num-bigint `/` truncates toward zero -- matches Erlang `div`.
            Ok(lv / rv)
        }
        "rem" => {
            if rv.sign() == Sign::NoSign {
                return Err(ParseError::IntegerOverflow {
                    context: "type_op_rem_by_zero",
                });
            }
            // num-bigint `%` sign follows the dividend -- matches Erlang `rem`.
            Ok(lv % rv)
        }
        "band" => Ok(lv & rv),
        "bor" => Ok(lv | rv),
        "bxor" => Ok(lv ^ rv),
        "bsl" => shift_left(lv, rv),
        "bsr" => shift_left(lv, -rv),
        // Unreachable: is_integer_op guards the call site.
        _ => unreachable!("fold_integer_op called with non-integer op: {op}"),
    }?;
    within_integer_limit(result)
}

/// Reject a folded value wider than [`MAX_INTEGER_BITS`], where the BEAM
/// raises `system_limit` and `erl_eval:partial_eval` leaves the expression
/// unevaluated.
fn within_integer_limit(value: NumBig) -> Result<NumBig, ParseError> {
    if value.bits() > MAX_INTEGER_BITS {
        return Err(ParseError::IntegerOverflow {
            context: "type_op_system_limit",
        });
    }
    Ok(value)
}

/// Bit length of the BEAM's largest integer magnitude: `1 bsl 4194239`
/// evaluates and `1 bsl 4194240` raises `system_limit`, so OTP's linter
/// rejects a type constant past it.
const MAX_INTEGER_BITS: u64 = 4_194_240;

/// Arithmetic left shift by an arbitrary-precision count. A negative count
/// shifts right instead (`A bsl -N == A bsr N`, and symmetrically for the
/// `bsr` caller, which passes `-rv`). num-bigint's `>>` is an arithmetic
/// (sign-preserving) right shift, matching Erlang `bsr`.
///
/// A left shift of a nonzero value whose result would be wider than
/// [`MAX_INTEGER_BITS`] is rejected before any work is done.
fn shift_left(value: NumBig, count: NumBig) -> Result<NumBig, ParseError> {
    use num_bigint::Sign;
    // A count too large for `u64` saturates: shifting right by it leaves
    // 0 or -1, and shifting a nonzero value left by it is past the limit.
    let shift = u64::try_from(count.magnitude()).unwrap_or(u64::MAX);
    match count.sign() {
        Sign::NoSign => Ok(value),
        Sign::Plus if value.sign() == Sign::NoSign => Ok(value),
        Sign::Plus => match value.bits().checked_add(shift) {
            Some(bits) if bits <= MAX_INTEGER_BITS => Ok(value << shift),
            _ => Err(ParseError::IntegerOverflow {
                context: "type_op_system_limit",
            }),
        },
        Sign::Minus => Ok(value >> shift),
    }
}

// ---------------------------------------------------------------------------
// ann_type
// ---------------------------------------------------------------------------

fn parse_ann_type(term: &Term) -> Result<TypeExpr, ParseError> {
    // {ann_type, ANNO, [{var, _, Name}, T_0]}
    let elems = untagged(term, 3, "ann_type")?;
    let anno = decode_anno(elems[0].clone())?;
    let pair = list_elements(&elems[1])?;
    if pair.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: pair.len(),
            form: "ann_type_pair",
        });
    }
    // First element must be {var, _, Name}
    let name = parse_var_name(&pair[0])?;
    let body = Box::new(parse_type_expr(&pair[1])?);
    Ok(TypeExpr::Annotated { name, body, anno })
}

/// Extract the atom name from a `{var, ANNO, Name}` term.
///
/// The `var` tag is required: this helper also runs outside the
/// tag-dispatching entry points (e.g. an `ann_type` pair's variable), so
/// a differently-tagged node must not decode as a variable.
fn parse_var_name(term: &Term) -> Result<Atom, ParseError> {
    let elems = tuple_elements(term, 3, "var")?;
    let tag = expect_atom(elems[0].clone())?;
    if tag.as_str() != "var" {
        return Err(ParseError::UnknownTypeTag { tag });
    }
    expect_atom(elems[2].clone())
}

// ---------------------------------------------------------------------------
// remote_type
// ---------------------------------------------------------------------------

fn parse_remote_type(term: &Term) -> Result<TypeExpr, ParseError> {
    // {remote_type, ANNO, [Rep(M), Rep(N), [Rep(T_1), ..., Rep(T_k)]]}
    // M and N are themselves expression nodes ({atom, ANNO, _}); the OTP
    // wire form does NOT pass bare atoms here, even though `user_type`
    // (the local-type sibling) does.
    let elems = untagged(term, 3, "remote_type")?;
    let anno = decode_anno(elems[0].clone())?;
    let components = list_elements(&elems[1])?;
    if components.len() != 3 {
        return Err(ParseError::WrongArity {
            expected: 3,
            expected_alt: None,
            got: components.len(),
            form: "remote_type_components",
        });
    }
    let module = parse_atom_name_term(components[0].clone())?;
    let name = parse_atom_name_term(components[1].clone())?;
    let arg_terms = list_elements(&components[2])?;
    let args = parse_type_expr_list(arg_terms)?;
    Ok(TypeExpr::Call {
        module: Some(module),
        name,
        args,
        anno,
    })
}

// ---------------------------------------------------------------------------
// user_type
// ---------------------------------------------------------------------------

fn parse_user_type(term: &Term) -> Result<TypeExpr, ParseError> {
    // {user_type, ANNO, Name, [Args]}
    let elems = untagged(term, 4, "user_type")?;
    let anno = decode_anno(elems[0].clone())?;
    let name = expect_atom(elems[1].clone())?;
    let arg_terms = list_elements(&elems[2])?;
    let args = parse_type_expr_list(arg_terms)?;
    Ok(TypeExpr::Call {
        module: None,
        name,
        args,
        anno,
    })
}

// ---------------------------------------------------------------------------
// {type, ANNO, Name, Body} -- the main dispatch for built-in type tags
// ---------------------------------------------------------------------------

fn parse_type_tag(term: &Term) -> Result<TypeExpr, ParseError> {
    // Inspect the 3rd element (index 2) for the type name -- borrow &str
    // to avoid a String allocation on every type dispatch.
    let type_name = match term {
        Term::Tuple(elems) if elems.len() >= 3 => match &elems[2] {
            Term::Atom(a) => a.as_str(),
            other => {
                return Err(ParseError::ExpectedAtom {
                    got: describe(other),
                });
            }
        },
        other => {
            return Err(ParseError::ExpectedTuple {
                got: describe(other),
            });
        }
    };

    match type_name {
        "range" => parse_type_range(term),
        "binary" => parse_type_binary(term),
        "union" => parse_type_union(term),
        "tuple" => parse_type_tuple(term),
        "map" => parse_type_map(term),
        "record" => parse_type_record(term),
        "list" => parse_type_list_proper(term),
        "nil" => parse_type_nil(term),
        "nonempty_list" => parse_type_nonempty_list(term),
        // `maybe_improper_list` carries TWO type arguments (element and
        // tail). Routing it through the generic built-in path preserves
        // both as `TypeExpr::Call { name: "maybe_improper_list", args:
        // vec![Element, Tail] }`. The earlier shape that mapped to
        // `TypeExpr::List { list_kind: MaybeImproper }` silently dropped
        // the tail type -- a lossy decode for a real two-parameter type.
        "fun" => parse_type_fun(term),
        // map association types (only reached when parsing map entries)
        "map_field_assoc" | "map_field_exact" => {
            // These should not appear at the top-level type position;
            // they are parsed via parse_map_type_entry. Surface as an error.
            let tag_atom: Atom = type_name
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Err(ParseError::UnknownTypeTag { tag: tag_atom })
        }
        // bounded_fun / constraint / product -- only valid in function-type
        // context; reject here.
        "bounded_fun" | "constraint" | "product" | "field_type" => {
            let tag_atom: Atom = type_name
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Err(ParseError::UnknownTypeTag { tag: tag_atom })
        }
        // Any other name (pid, port, reference, any, none, term, boolean, ...) --
        // treat as a built-in type call.
        _ => parse_type_call_builtin(term),
    }
}

// ---------------------------------------------------------------------------
// {type, ANNO, range, [Lo, Hi]}
// ---------------------------------------------------------------------------

fn parse_type_range(term: &Term) -> Result<TypeExpr, ParseError> {
    let elems = tuple_elements(term, 4, "range")?;
    let anno = decode_anno(elems[1].clone())?;
    let args = list_elements(&elems[3])?;
    if args.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: args.len(),
            form: "range",
        });
    }
    let low = Box::new(parse_type_expr(&args[0])?);
    let high = Box::new(parse_type_expr(&args[1])?);
    Ok(TypeExpr::Range { low, high, anno })
}

// ---------------------------------------------------------------------------
// {type, ANNO, binary, [BaseSize, Unit]}
// ---------------------------------------------------------------------------

fn parse_type_binary(term: &Term) -> Result<TypeExpr, ParseError> {
    // Two shapes share the `{type, ANNO, binary, Args}` wire form:
    //
    // 1. `binary()` the built-in type (any binary): `Args = []`.
    //    Both OTP and the Elixir compiler emit this for the `binary()`
    //    built-in type. Decoded as `TypeExpr::Call { name: "binary", args: [] }`.
    //
    // 2. Bit-string type `<<_:M, _:_*N>>`: `Args = [BaseSize, Unit]`.
    //    Decoded as `TypeExpr::Binary { base_size, unit }`.
    let elems = tuple_elements(term, 4, "binary")?;
    let anno = decode_anno(elems[1].clone())?;
    let name_atom = expect_atom(elems[2].clone())?;
    let args = list_elements(&elems[3])?;
    match args.len() {
        0 => {
            // binary() built-in: treat as a zero-arg built-in type call.
            Ok(TypeExpr::Call {
                module: None,
                name: name_atom,
                args: Vec::new(),
                anno,
            })
        }
        2 => {
            let base_size = Box::new(parse_type_expr(&args[0])?);
            let unit = Box::new(parse_type_expr(&args[1])?);
            Ok(TypeExpr::Binary {
                base_size,
                unit,
                anno,
            })
        }
        n => Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: n,
            form: "binary",
        }),
    }
}

// ---------------------------------------------------------------------------
// {type, ANNO, union, [Variants...]}
// ---------------------------------------------------------------------------

fn parse_type_union(term: &Term) -> Result<TypeExpr, ParseError> {
    let elems = tuple_elements(term, 4, "union")?;
    let anno = decode_anno(elems[1].clone())?;
    let variant_terms = list_elements(&elems[3])?;
    let variants = parse_type_expr_list(variant_terms)?;
    Ok(TypeExpr::Union { variants, anno })
}

// ---------------------------------------------------------------------------
// {type, ANNO, tuple, any | [Elements...]}
// ---------------------------------------------------------------------------

fn parse_type_tuple(term: &Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, tuple, any}  or  {type, ANNO, tuple, [Elements...]}
    let elems = tuple_elements(term, 4, "tuple")?;
    let anno = decode_anno(elems[1].clone())?;
    let body = &elems[3];
    match body {
        Term::Atom(a) if a.as_str() == "any" => {
            // tuple() with no shape -- surface as Call { name: "tuple", args: [] }
            let name: Atom = "tuple"
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Ok(TypeExpr::Call {
                module: None,
                name,
                args: vec![],
                anno,
            })
        }
        other => {
            let elem_terms = list_elements(other)?;
            let elements = parse_type_expr_list(elem_terms)?;
            Ok(TypeExpr::Tuple { elements, anno })
        }
    }
}

// ---------------------------------------------------------------------------
// {type, ANNO, map, any | [Entries...]}
// ---------------------------------------------------------------------------

fn parse_type_map(term: &Term) -> Result<TypeExpr, ParseError> {
    let elems = tuple_elements(term, 4, "map")?;
    let anno = decode_anno(elems[1].clone())?;
    let body = &elems[3];
    match body {
        Term::Atom(a) if a.as_str() == "any" => {
            let name: Atom = "map"
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Ok(TypeExpr::Call {
                module: None,
                name,
                args: vec![],
                anno,
            })
        }
        other => {
            let entry_terms = list_elements(other)?;
            let entries = entry_terms
                .iter()
                .map(parse_map_type_entry)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TypeExpr::Map { entries, anno })
        }
    }
}

/// Parse a `{type, ANNO, map_field_assoc, [K, V]}` or
/// `{type, ANNO, map_field_exact, [K, V]}` association type.
fn parse_map_type_entry(term: &Term) -> Result<MapTypeEntry, ParseError> {
    let kind = match tuple_tag(term) {
        Some(t) => match t.as_str() {
            "type" => {
                // Peek at the 3rd element for "map_field_assoc" / "map_field_exact"
                match term {
                    Term::Tuple(elems) if elems.len() >= 3 => match &elems[2] {
                        Term::Atom(a) => match a.as_str() {
                            "map_field_assoc" => MapEntryKind::Assoc,
                            "map_field_exact" => MapEntryKind::Exact,
                            other => {
                                let tag_atom: Atom = other
                                    .parse()
                                    .map_err(|source| ParseError::BadAtomInForm { source })?;
                                return Err(ParseError::UnknownTypeTag { tag: tag_atom });
                            }
                        },
                        other => {
                            return Err(ParseError::ExpectedAtom {
                                got: describe(other),
                            });
                        }
                    },
                    other => {
                        return Err(ParseError::ExpectedTuple {
                            got: describe(other),
                        });
                    }
                }
            }
            other => {
                let tag_atom: Atom = other
                    .parse()
                    .map_err(|source| ParseError::BadAtomInForm { source })?;
                return Err(ParseError::UnknownTypeTag { tag: tag_atom });
            }
        },
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(term),
            });
        }
    };

    // {type, ANNO, map_field_assoc|exact, [K, V]}
    let elems = tuple_elements(term, 4, "map_field_entry")?;
    let anno = decode_anno(elems[1].clone())?;
    let kv_terms = list_elements(&elems[3])?;
    if kv_terms.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: kv_terms.len(),
            form: "map_field_entry_args",
        });
    }
    let key = parse_type_expr(&kv_terms[0])?;
    let value = parse_type_expr(&kv_terms[1])?;
    Ok(MapTypeEntry {
        kind,
        key,
        value,
        anno,
    })
}

// ---------------------------------------------------------------------------
// {type, ANNO, record, [{atom, _, Name}, FieldOverride...]}
// ---------------------------------------------------------------------------

fn parse_type_record(term: &Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, record, [Rep(Name), Rep(F_1), ..., Rep(F_k)]}
    let elems = tuple_elements(term, 4, "record")?;
    let anno = decode_anno(elems[1].clone())?;
    let parts = list_elements(&elems[3])?;
    if parts.is_empty() {
        let name = "record"
            .parse()
            .map_err(|source| ParseError::BadAtomInForm { source })?;
        return Ok(TypeExpr::Call {
            module: None,
            name,
            args: vec![],
            anno,
        });
    }
    let name = parse_type_record_name(&parts[0])?;
    let field_overrides = parts[1..]
        .iter()
        .map(parse_record_field_type)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TypeExpr::Record {
        name,
        field_overrides,
        anno,
    })
}

fn parse_type_record_name(term: &Term) -> Result<TypeRecordName, ParseError> {
    match tuple_tag(term).map(|tag| tag.as_str()) {
        Some("atom") => Ok(TypeRecordName::Local {
            name: parse_atom_name_term(term.clone())?,
        }),
        Some("tuple") => {
            let elems = tuple_elements(term, 3, "tuple")?;
            let parts = list_elements(&elems[2])?;
            if parts.len() != 2 {
                return Err(ParseError::WrongArity {
                    expected: 2,
                    expected_alt: None,
                    got: parts.len(),
                    form: "record_name",
                });
            }
            let module = parse_atom_name_term(parts[0].clone())?;
            let name = parse_atom_name_term(parts[1].clone())?;
            Ok(TypeRecordName::Remote { module, name })
        }
        _ => Err(ParseError::ExpectedAtom {
            got: describe(term),
        }),
    }
}

/// Parse a `{type, ANNO, field_type, [Rep(Name), Rep(Type)]}` record
/// field override.  Surfaces as a `MapTypeEntry` with `kind: Assoc`.
fn parse_record_field_type(term: &Term) -> Result<MapTypeEntry, ParseError> {
    // {type, ANNO, field_type, [{atom, _, FieldName}, FieldType]}
    let elems = tuple_elements(term, 4, "field_type")?;
    let anno = decode_anno(elems[1].clone())?;
    let type_name = expect_atom(elems[2].clone())?;
    if type_name.as_str() != "field_type" {
        return Err(ParseError::UnknownTypeTag { tag: type_name });
    }
    let kv_terms = list_elements(&elems[3])?;
    if kv_terms.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: kv_terms.len(),
            form: "field_type_args",
        });
    }
    // The field name is wrapped in an {atom, ANNO, Name} expression node.
    let field_name = parse_atom_name_term(kv_terms[0].clone())?;
    let key = TypeExpr::Atom {
        value: field_name,
        anno: anno.clone(),
    };
    let value = parse_type_expr(&kv_terms[1])?;
    Ok(MapTypeEntry {
        kind: MapEntryKind::Assoc,
        key,
        value,
        anno,
    })
}

// ---------------------------------------------------------------------------
// List types
// ---------------------------------------------------------------------------

fn parse_type_list_proper(term: &Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, list, [Element]}  or  {type, ANNO, list, []}
    let elems = tuple_elements(term, 4, "list")?;
    let anno = decode_anno(elems[1].clone())?;
    let args = list_elements(&elems[3])?;
    let element = if args.is_empty() {
        // list() with no element type -- use `any()` as the element type.
        let any_name: Atom = "any"
            .parse()
            .map_err(|source| ParseError::BadAtomInForm { source })?;
        Box::new(TypeExpr::Call {
            module: None,
            name: any_name,
            args: vec![],
            anno: anno.clone(),
        })
    } else if args.len() == 1 {
        Box::new(parse_type_expr(&args[0])?)
    } else {
        return Err(ParseError::WrongArity {
            expected: 1,
            expected_alt: None,
            got: args.len(),
            form: "list",
        });
    };
    Ok(TypeExpr::List {
        element,
        list_kind: ListKind::Proper,
        anno,
    })
}

fn parse_type_nil(term: &Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, nil, []} -- the empty list type `[]`
    let elems = tuple_elements(term, 4, "nil")?;
    let anno = decode_anno(elems[1].clone())?;
    let args = list_elements(&elems[3])?;
    if !args.is_empty() {
        return Err(ParseError::WrongArity {
            expected: 0,
            expected_alt: None,
            got: args.len(),
            form: "nil",
        });
    }
    let name: Atom = "nil"
        .parse()
        .map_err(|source| ParseError::BadAtomInForm { source })?;
    Ok(TypeExpr::Call {
        module: None,
        name,
        args: vec![],
        anno,
    })
}

fn parse_type_nonempty_list(term: &Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, nonempty_list, [Element]}  or  {type, ANNO, nonempty_list, []}
    // `erl_internal:is_type(nonempty_list, 0)` admits the zero-argument
    // builtin, and `erl_parse` emits an empty argument list for it, so
    // `nonempty_list()` decodes like `list()`: the unconstrained element
    // becomes `any()`.
    let elems = tuple_elements(term, 4, "nonempty_list")?;
    let anno = decode_anno(elems[1].clone())?;
    let args = list_elements(&elems[3])?;
    let element = if args.is_empty() {
        let any_name: Atom = "any"
            .parse()
            .map_err(|source| ParseError::BadAtomInForm { source })?;
        Box::new(TypeExpr::Call {
            module: None,
            name: any_name,
            args: vec![],
            anno: anno.clone(),
        })
    } else if args.len() == 1 {
        Box::new(parse_type_expr(&args[0])?)
    } else {
        return Err(ParseError::WrongArity {
            expected: 1,
            expected_alt: None,
            got: args.len(),
            form: "nonempty_list",
        });
    };
    Ok(TypeExpr::List {
        element,
        list_kind: ListKind::Nonempty,
        anno,
    })
}

// ---------------------------------------------------------------------------
// {type, ANNO, 'fun', [...]} -- fun type at the TypeExpr level
// ---------------------------------------------------------------------------

fn parse_type_fun(term: &Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, 'fun', []}
    //   -> FunctionTypeShape::Any
    // {type, ANNO, 'fun', [{type, _, any}, Result]}
    //   -> FunctionTypeShape::AnyArity { result }
    // {type, ANNO, 'fun', [{type, _, product, [Args]}, Result]}
    //   -> FunctionTypeShape::Fixed { args, result }
    let elems = tuple_elements(term, 4, "fun")?;
    let anno = decode_anno(elems[1].clone())?;
    let body = list_elements(&elems[3])?;

    let spec = match body.len() {
        0 => FunctionTypeShape::Any,
        2 => {
            let head = &body[0];
            let result = Box::new(parse_type_expr(&body[1])?);
            // head is either {type, _, any} or {type, _, product, [Args]}
            match head_is_any(head) {
                true => FunctionTypeShape::AnyArity { result },
                false => {
                    let args = parse_product_args(head)?;
                    FunctionTypeShape::Fixed { args, result }
                }
            }
        }
        other => {
            return Err(ParseError::WrongArity {
                expected: 2,
                expected_alt: None,
                got: other,
                form: "fun_type_body",
            });
        }
    };

    Ok(TypeExpr::Fun { spec, anno })
}

/// Return true if the term is `{type, _, any}`.
fn head_is_any(term: &Term) -> bool {
    if let Term::Tuple(elems) = term
        && elems.len() == 3
        && let (Term::Atom(tag), Term::Atom(name)) = (&elems[0], &elems[2])
    {
        return tag.as_str() == "type" && name.as_str() == "any";
    }
    false
}

/// Parse `{type, ANNO, product, [Args]}` and return the arg type list.
///
/// The leading `type` tag is required: this helper also runs outside the
/// tag-dispatching entry points (a fixed `fun` body), so a differently
/// tagged tuple must not decode as a product.
fn parse_product_args(term: &Term) -> Result<Vec<TypeExpr>, ParseError> {
    let elems = tuple_elements(term, 4, "product")?;
    let tag = expect_atom(elems[0].clone())?;
    if tag.as_str() != "type" {
        return Err(ParseError::UnknownTypeTag { tag });
    }
    let prod_name = expect_atom(elems[2].clone())?;
    if prod_name.as_str() != "product" {
        return Err(ParseError::UnknownTypeTag { tag: prod_name });
    }
    let arg_terms = list_elements(&elems[3])?;
    parse_type_expr_list(arg_terms)
}

// ---------------------------------------------------------------------------
// Generic built-in type call: {type, ANNO, Name, [Args]}
// ---------------------------------------------------------------------------

fn parse_type_call_builtin(term: &Term) -> Result<TypeExpr, ParseError> {
    let elems = tuple_elements(term, 4, "type_call")?;
    let anno = decode_anno(elems[1].clone())?;
    let name = expect_atom(elems[2].clone())?;
    let arg_terms = list_elements(&elems[3])?;
    let args = parse_type_expr_list(arg_terms)?;
    Ok(TypeExpr::Call {
        module: None,
        name,
        args,
        anno,
    })
}

// ---------------------------------------------------------------------------
// FunctionType helpers
// ---------------------------------------------------------------------------

/// Parse `{type, ANNO, bounded_fun, [Fun, Constraints]}`.
fn parse_bounded_fun(term: &Term) -> Result<FunctionType, ParseError> {
    let elems = tuple_elements(term, 4, "bounded_fun")?;
    let anno = decode_anno(elems[1].clone())?;
    let body = list_elements(&elems[3])?;
    if body.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: body.len(),
            form: "bounded_fun",
        });
    }
    let fun_term = &body[0];
    let constraints_term = &body[1];

    // fun_term must be {type, _, 'fun', [{type, _, product, [Args]}, Result]}
    let (args, result, fun_anno) = parse_fixed_fun_term(fun_term)?;
    let constraint_terms = list_elements(constraints_term)?;
    let constraints = constraint_terms
        .iter()
        .map(parse_type_constraint)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(FunctionType {
        args,
        result,
        constraints,
        anno: fun_anno.unwrap_or(anno),
    })
}

/// Parse an unbounded `{type, ANNO, 'fun', [...]}` into a `FunctionType`
/// with empty constraints. Must be the Fixed shape (product args present).
fn parse_unbounded_fun_type(term: &Term) -> Result<FunctionType, ParseError> {
    let (args, result, anno) = parse_fixed_fun_term(term)?;
    let anno = anno.unwrap_or_else(|| Anno::new(0));
    Ok(FunctionType {
        args,
        result,
        constraints: vec![],
        anno,
    })
}

/// Parse `{type, ANNO, 'fun', [{type, _, product, [Args]}, Result]}`.
/// Returns (args, result, Some(anno)). The leading `type` tag is
/// required: this helper also runs outside the tag-dispatching entry
/// points (a `bounded_fun` body).
fn parse_fixed_fun_term(
    term: &Term,
) -> Result<(Vec<TypeExpr>, TypeExpr, Option<Anno>), ParseError> {
    let elems = tuple_elements(term, 4, "fun")?;
    let tag = expect_atom(elems[0].clone())?;
    if tag.as_str() != "type" {
        return Err(ParseError::UnknownTypeTag { tag });
    }
    let anno = decode_anno(elems[1].clone())?;
    let fun_name = expect_atom(elems[2].clone())?;
    if fun_name.as_str() != "fun" {
        return Err(ParseError::UnknownTypeTag { tag: fun_name });
    }
    let body = list_elements(&elems[3])?;
    if body.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: body.len(),
            form: "fun_fixed",
        });
    }
    let args = parse_product_args(&body[0])?;
    let result = parse_type_expr(&body[1])?;
    Ok((args, result, Some(anno)))
}

/// Parse the constraint name from `{atom, ANNO, is_subtype}`.
///
/// OTP's builder (`erl_parse.yrl` `build_constraint`/`build_compat_constraint`)
/// emits `is_subtype` from an `atom` node and rejects every other
/// constraint name ("unsupported constraint") and every non-variable left
/// operand ("bad type variable"), so no valid absform carries another tag
/// or name here.
fn parse_constraint_name(term: &Term) -> Result<Atom, ParseError> {
    let elems = tuple_elements(term, 3, "atom")?;
    let tag = expect_atom(elems[0].clone())?;
    if tag.as_str() != "atom" {
        return Err(ParseError::UnknownTypeTag { tag });
    }
    let name = expect_atom(elems[2].clone())?;
    if name.as_str() != "is_subtype" {
        return Err(ParseError::UnknownTypeTag { tag: name });
    }
    Ok(name)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Parse a list of type-expression terms.
fn parse_type_expr_list(terms: &[Term]) -> Result<Vec<TypeExpr>, ParseError> {
    terms.iter().map(parse_type_expr).collect()
}

/// Strip the tag atom from a tagged tuple and return the remaining elements.
/// `total_arity` includes the tag.
fn untagged<'a>(
    term: &'a Term,
    total_arity: usize,
    form: &'static str,
) -> Result<&'a [Term], ParseError> {
    match term {
        Term::Tuple(elems) => {
            if elems.len() != total_arity {
                return Err(ParseError::WrongArity {
                    expected: total_arity,
                    expected_alt: None,
                    got: elems.len(),
                    form,
                });
            }
            Ok(&elems[1..])
        }
        other => Err(ParseError::ExpectedTuple {
            got: describe(other),
        }),
    }
}

fn tuple_elements<'a>(
    term: &'a Term,
    expected_arity: usize,
    form: &'static str,
) -> Result<&'a [Term], ParseError> {
    match term {
        Term::Tuple(elems) if elems.len() == expected_arity => Ok(elems),
        Term::Tuple(elems) => Err(ParseError::WrongArity {
            expected: expected_arity,
            expected_alt: None,
            got: elems.len(),
            form,
        }),
        other => Err(ParseError::ExpectedTuple {
            got: describe(other),
        }),
    }
}

fn list_elements(term: &Term) -> Result<&[Term], ParseError> {
    match term {
        Term::Nil => Ok(&[]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => Ok(elements),
        other => Err(ParseError::ExpectedList {
            got: describe(other),
        }),
    }
}
