//! Type-expression parser.
//!
//! `parse_type_expr` converts a single `Term` from the absform wire
//! representation into a [`TypeExpr`]. `parse_function_type` handles
//! both bounded and unbounded function-type shapes used by `-spec` and
//! `-callback` forms. `parse_type_constraint` decodes a single
//! `is_subtype` constraint from the wire.
//!
//! All three feed the form parser's [`parse_forms`](crate::parse_forms)
//! entry point and are re-exported from the crate root so callers
//! building their own form dispatch can reach them at the same path.

use erly_etf::{BigInt as EtfBig, Sign as EtfSign, Term};
use erly_symbols::Atom;
use num_bigint::{BigInt as NumBig, Sign as NumSign};

use crate::anno::Anno;
use crate::decode_helpers::{
    decode_anno, describe, expect_atom, expect_integer_i64, expect_list_proper, expect_tuple_arity,
    expect_u32_arity, parse_atom_name_term, tuple_tag,
};
use crate::error::ParseError;
use crate::expr::{MapEntryKind, MapTypeEntry};
use crate::form::FunctionType;
use crate::type_expr::{FunctionTypeShape, ListKind, TypeConstraint, TypeExpr, TypeRecordName};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse a single absform type-expression term into a [`TypeExpr`].
#[doc(hidden)]
pub fn parse_type_expr(term: Term) -> Result<TypeExpr, ParseError> {
    let tag = match tuple_tag(&term) {
        Some(t) => t.as_str(),
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(&term),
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
pub fn parse_function_type(term: Term) -> Result<FunctionType, ParseError> {
    // Peek at the tag to decide which shape we have -- borrow &str to
    // avoid String allocation on the hot path.
    let tag = match tuple_tag(&term) {
        Some(t) => t.as_str(),
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(&term),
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
    let type_name = match &term {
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
/// Wire shape: `{type,ANNO,constraint,[{atom,ANNO,is_subtype},[Var,Type]]}`
#[doc(hidden)]
pub fn parse_type_constraint(term: Term) -> Result<TypeConstraint, ParseError> {
    // {type, ANNO, constraint, [{atom, _, is_subtype}, [Var, Type]]}
    let mut elems = untagged(term, 4, "constraint")?;
    let anno = decode_anno(elems.remove(0))?;
    let name_str = expect_atom(elems.remove(0))?;
    if name_str.as_str() != "constraint" {
        return Err(ParseError::UnknownTypeTag { tag: name_str });
    }
    let args_term = elems.remove(0);
    let mut args_list = expect_list_proper(args_term)?;
    if args_list.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: args_list.len(),
            form: "constraint_args",
        });
    }
    // First arg: {atom, _, is_subtype}
    let constraint_name_term = args_list.remove(0);
    let constraint_name = parse_constraint_name(constraint_name_term)?;
    // Second arg: [Var, Type] -- a 2-element list
    let var_type_term = args_list.remove(0);
    let var_type_list = expect_list_proper(var_type_term)?;
    if var_type_list.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: var_type_list.len(),
            form: "is_subtype_args",
        });
    }
    let type_args = parse_type_expr_list(var_type_list)?;
    Ok(TypeConstraint {
        name: constraint_name,
        args: type_args,
        anno,
    })
}

// ---------------------------------------------------------------------------
// Var / atom / integer / char / unary-op type shapes
// ---------------------------------------------------------------------------

fn parse_type_var(term: Term) -> Result<TypeExpr, ParseError> {
    // {var, ANNO, Name}
    let mut elems = untagged(term, 3, "var")?;
    let anno = decode_anno(elems.remove(0))?;
    let name = expect_atom(elems.remove(0))?;
    Ok(TypeExpr::Var { name, anno })
}

fn parse_type_atom(term: Term) -> Result<TypeExpr, ParseError> {
    // {atom, ANNO, A}
    let mut elems = untagged(term, 3, "atom")?;
    let anno = decode_anno(elems.remove(0))?;
    let value = expect_atom(elems.remove(0))?;
    Ok(TypeExpr::Atom { value, anno })
}

fn parse_type_integer(term: Term) -> Result<TypeExpr, ParseError> {
    // {integer, ANNO, N}
    let mut elems = untagged(term, 3, "integer")?;
    let anno = decode_anno(elems.remove(0))?;
    let mut n_term = elems.remove(0);
    match &mut n_term {
        Term::BigInt(big) => Ok(TypeExpr::BigInteger {
            value: erly_etf::BigInt {
                sign: big.sign,
                digits: std::mem::take(&mut big.digits),
            },
            anno,
        }),
        _ => {
            let value = expect_integer_i64(n_term, "type_integer_literal")?;
            Ok(TypeExpr::Integer { value, anno })
        }
    }
}

fn parse_type_char(term: Term) -> Result<TypeExpr, ParseError> {
    // {char, ANNO, C} -- a character literal in a type position.
    // Uses expect_u32_arity to reject negative codepoints, matching the
    // behaviour of parse_char_expr at the expression level.
    let mut elems = untagged(term, 3, "char")?;
    let anno = decode_anno(elems.remove(0))?;
    let value = expect_u32_arity(elems.remove(0), "type_char_literal")?;
    Ok(TypeExpr::Char { value, anno })
}

/// Handle `{op, ANNO, Op, ...}`: operator expressions in type positions.
///
/// Two arity shapes:
///
/// - **Unary** (`{op, ANNO, Op, Operand}`, arity 4): only `'-'` is
///   supported. Folds `{op, _, '-', <integer>}` to the negated integer
///   literal (`TypeExpr::Integer` when it fits `i64`, else
///   `TypeExpr::BigInteger`). The operand may itself be a nested `op`
///   expression that recursively folds.
///
/// - **Binary** (`{op, ANNO, Op, Left, Right}`, arity 5): folds when
///   both operands recursively parse to integer literals (Integer or
///   BigInteger). Supported operators: `+`, `-`, `*`, `div`, `rem`,
///   `band`, `bor`, `bxor`, `bsl`, `bsr`. The result is
///   `TypeExpr::Integer` when the value fits `i64`, or
///   `TypeExpr::BigInteger` when it does not. If either operand is
///   not an integer literal, or the operator is not in the supported
///   set, returns `ParseError::UnknownTypeTag { tag: op }`.
///
/// Arithmetic semantics match Erlang exactly: `div` truncates toward
/// zero (not floor); `rem` carries the sign of the dividend; `bsl` /
/// `bsr` are arithmetic (sign-preserving); a negative right-hand shift
/// count reverses direction (`A bsl -N == A bsr N`).
///
/// Division or remainder by zero surfaces as
/// `ParseError::IntegerOverflow` (the fold produces malformed input).
fn parse_type_op(term: Term) -> Result<TypeExpr, ParseError> {
    let elems = match &term {
        Term::Tuple(elems) => elems,
        other => {
            return Err(ParseError::ExpectedTuple {
                got: describe(other),
            });
        }
    };
    // Unary op: {op, ANNO, Op, Operand} -- arity 4.
    if elems.len() == 4 {
        let mut e = untagged(term, 4, "op")?;
        let anno = decode_anno(e.remove(0))?;
        let op_atom = expect_atom(e.remove(0))?;
        let operand_term = e.remove(0);
        if op_atom.as_str() == "-" {
            // Fold {op, _, '-', <integer-expr>} -> negated integer literal.
            // The operand may be a bare integer term or a nested `op`
            // expression that recursively folds; either way we extract its
            // value as a big integer, negate, and narrow back. Arbitrary
            // precision means a negated 2^200 stays exact.
            let operand_expr = parse_type_expr(operand_term)?;
            return match type_expr_as_bigint(&operand_expr) {
                Some(value) => Ok(type_expr_from_bigint(-value, anno)),
                None => Err(ParseError::UnknownTypeTag { tag: op_atom }),
            };
        }
        return Err(ParseError::UnknownTypeTag { tag: op_atom });
    }
    // Binary op: {op, ANNO, Op, Left, Right} -- arity 5.
    // Folds to an integer literal when both operands reduce to integers.
    if elems.len() == 5 {
        let mut e = untagged(term, 5, "op")?;
        let anno = decode_anno(e.remove(0))?;
        let op_atom = expect_atom(e.remove(0))?;
        let left_term = e.remove(0);
        let right_term = e.remove(0);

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

/// Extract the integer value of a `TypeExpr::Integer` or
/// `TypeExpr::BigInteger` as a [`NumBig`]. Returns `None` for any other
/// variant (so a type variable or call operand makes the fold bail out
/// cleanly rather than fabricate a value).
fn type_expr_as_bigint(expr: &TypeExpr) -> Option<NumBig> {
    match expr {
        TypeExpr::Integer { value, .. } => Some(NumBig::from(*value)),
        TypeExpr::BigInteger { value, .. } => Some(etf_to_num(value)),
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
/// Division or remainder by zero surfaces as `ParseError::IntegerOverflow`
/// (a malformed compile-time expression). There is no value-overflow path:
/// `NumBig` is arbitrary precision.
fn fold_integer_op(op: &str, lv: NumBig, rv: NumBig) -> Result<NumBig, ParseError> {
    use num_bigint::Sign;
    match op {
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
        "bsl" => Ok(shift_left(lv, rv)),
        "bsr" => Ok(shift_left(lv, -rv)),
        // Unreachable: is_integer_op guards the call site.
        _ => unreachable!("fold_integer_op called with non-integer op: {op}"),
    }
}

/// Arithmetic left shift by an arbitrary-precision count. A negative count
/// shifts right instead (`A bsl -N == A bsr N`, and symmetrically for the
/// `bsr` caller, which passes `-rv`). num-bigint's `>>` is an arithmetic
/// (sign-preserving) right shift, matching Erlang `bsr`.
fn shift_left(value: NumBig, count: NumBig) -> NumBig {
    use num_bigint::Sign;
    // A shift count never legitimately exceeds u128 in real type
    // annotations; if it somehow does, saturate the magnitude. The result
    // for a left shift is astronomically large but still exact-by-intent,
    // and for a right shift collapses to 0 / -1 as the arithmetic demands.
    let magnitude: u128 = count
        .iter_u64_digits()
        .take(2)
        .enumerate()
        .fold(0u128, |acc, (i, d)| acc | (u128::from(d) << (i * 64)));
    let shift = usize::try_from(magnitude).unwrap_or(usize::MAX);
    match count.sign() {
        Sign::NoSign => value,
        Sign::Plus => value << shift,
        Sign::Minus => value >> shift,
    }
}

// ---------------------------------------------------------------------------
// ann_type
// ---------------------------------------------------------------------------

fn parse_ann_type(term: Term) -> Result<TypeExpr, ParseError> {
    // {ann_type, ANNO, [{var, _, Name}, T_0]}
    let mut elems = untagged(term, 3, "ann_type")?;
    let anno = decode_anno(elems.remove(0))?;
    let pair_term = elems.remove(0);
    let mut pair = expect_list_proper(pair_term)?;
    if pair.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: pair.len(),
            form: "ann_type_pair",
        });
    }
    // First element must be {var, _, Name}
    let var_term = pair.remove(0);
    let name = parse_var_name(var_term)?;
    let body = Box::new(parse_type_expr(pair.remove(0))?);
    Ok(TypeExpr::Annotated { name, body, anno })
}

/// Extract the atom name from a `{var, ANNO, Name}` term.
fn parse_var_name(term: Term) -> Result<Atom, ParseError> {
    let mut elems = untagged(term, 3, "var")?;
    let _anno = elems.remove(0); // discard
    let name = expect_atom(elems.remove(0))?;
    Ok(name)
}

// ---------------------------------------------------------------------------
// remote_type
// ---------------------------------------------------------------------------

fn parse_remote_type(term: Term) -> Result<TypeExpr, ParseError> {
    // {remote_type, ANNO, [Rep(M), Rep(N), [Rep(T_1), ..., Rep(T_k)]]}
    // M and N are themselves expression nodes ({atom, ANNO, _}); the OTP
    // wire form does NOT pass bare atoms here, even though `user_type`
    // (the local-type sibling) does.
    let mut elems = untagged(term, 3, "remote_type")?;
    let anno = decode_anno(elems.remove(0))?;
    let components = expect_list_proper(elems.remove(0))?;
    if components.len() != 3 {
        return Err(ParseError::WrongArity {
            expected: 3,
            got: components.len(),
            form: "remote_type_components",
        });
    }
    let mut it = components.into_iter();
    let module = parse_atom_name_term(it.next().unwrap())?;
    let name = parse_atom_name_term(it.next().unwrap())?;
    let arg_list_term = it.next().unwrap();
    let arg_terms = expect_list_proper(arg_list_term)?;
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

fn parse_user_type(term: Term) -> Result<TypeExpr, ParseError> {
    // {user_type, ANNO, Name, [Args]}
    let mut elems = untagged(term, 4, "user_type")?;
    let anno = decode_anno(elems.remove(0))?;
    let name = expect_atom(elems.remove(0))?;
    let arg_terms = expect_list_proper(elems.remove(0))?;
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

fn parse_type_tag(term: Term) -> Result<TypeExpr, ParseError> {
    // Inspect the 3rd element (index 2) for the type name -- borrow &str
    // to avoid a String allocation on every type dispatch.
    let type_name = match &term {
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

fn parse_type_range(term: Term) -> Result<TypeExpr, ParseError> {
    let mut elems = expect_tuple_arity(term, 4, "range")?;
    elems.remove(0); // tag
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "range" atom
    let args = expect_list_proper(elems.remove(0))?;
    if args.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: args.len(),
            form: "range",
        });
    }
    let mut it = args.into_iter();
    let low = Box::new(parse_type_expr(it.next().unwrap())?);
    let high = Box::new(parse_type_expr(it.next().unwrap())?);
    Ok(TypeExpr::Range { low, high, anno })
}

// ---------------------------------------------------------------------------
// {type, ANNO, binary, [BaseSize, Unit]}
// ---------------------------------------------------------------------------

fn parse_type_binary(term: Term) -> Result<TypeExpr, ParseError> {
    // Two shapes share the `{type, ANNO, binary, Args}` wire form:
    //
    // 1. `binary()` the built-in type (any binary): `Args = []`.
    //    Both OTP and the Elixir compiler emit this for the `binary()`
    //    built-in type. Decoded as `TypeExpr::Call { name: "binary", args: [] }`.
    //
    // 2. Bit-string type `<<_:M, _:_*N>>`: `Args = [BaseSize, Unit]`.
    //    Decoded as `TypeExpr::Binary { base_size, unit }`.
    let mut elems = expect_tuple_arity(term, 4, "binary")?;
    elems.remove(0); // tag
    let anno = decode_anno(elems.remove(0))?;
    let name_atom = expect_atom(elems.remove(0))?; // "binary"
    let args = expect_list_proper(elems.remove(0))?;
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
            let mut it = args.into_iter();
            let base_size = Box::new(parse_type_expr(it.next().unwrap())?);
            let unit = Box::new(parse_type_expr(it.next().unwrap())?);
            Ok(TypeExpr::Binary {
                base_size,
                unit,
                anno,
            })
        }
        n => Err(ParseError::WrongArity {
            expected: 2,
            got: n,
            form: "binary",
        }),
    }
}

// ---------------------------------------------------------------------------
// {type, ANNO, union, [Variants...]}
// ---------------------------------------------------------------------------

fn parse_type_union(term: Term) -> Result<TypeExpr, ParseError> {
    let mut elems = expect_tuple_arity(term, 4, "union")?;
    elems.remove(0); // tag
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "union" atom
    let variant_terms = expect_list_proper(elems.remove(0))?;
    let variants = parse_type_expr_list(variant_terms)?;
    Ok(TypeExpr::Union { variants, anno })
}

// ---------------------------------------------------------------------------
// {type, ANNO, tuple, any | [Elements...]}
// ---------------------------------------------------------------------------

fn parse_type_tuple(term: Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, tuple, any}  or  {type, ANNO, tuple, [Elements...]}
    let mut elems = expect_tuple_arity(term, 4, "tuple")?;
    elems.remove(0); // tag
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "tuple" atom
    let body = elems.remove(0);
    match body {
        Term::Atom(ref a) if a.as_str() == "any" => {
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
            let elem_terms = expect_list_proper(other)?;
            let elements = parse_type_expr_list(elem_terms)?;
            Ok(TypeExpr::Tuple { elements, anno })
        }
    }
}

// ---------------------------------------------------------------------------
// {type, ANNO, map, any | [Entries...]}
// ---------------------------------------------------------------------------

fn parse_type_map(term: Term) -> Result<TypeExpr, ParseError> {
    let mut elems = expect_tuple_arity(term, 4, "map")?;
    elems.remove(0); // tag
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "map" atom
    let body = elems.remove(0);
    match body {
        Term::Atom(ref a) if a.as_str() == "any" => {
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
            let entry_terms = expect_list_proper(other)?;
            let entries = entry_terms
                .into_iter()
                .map(parse_map_type_entry)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(TypeExpr::Map { entries, anno })
        }
    }
}

/// Parse a `{type, ANNO, map_field_assoc, [K, V]}` or
/// `{type, ANNO, map_field_exact, [K, V]}` association type.
fn parse_map_type_entry(term: Term) -> Result<MapTypeEntry, ParseError> {
    let kind = match tuple_tag(&term) {
        Some(t) => match t.as_str() {
            "type" => {
                // Peek at the 3rd element for "map_field_assoc" / "map_field_exact"
                match &term {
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
                got: describe(&term),
            });
        }
    };

    // {type, ANNO, map_field_assoc|exact, [K, V]}
    let mut elems = expect_tuple_arity(term, 4, "map_field_entry")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "map_field_assoc" or "map_field_exact"
    let kv_terms = expect_list_proper(elems.remove(0))?;
    if kv_terms.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: kv_terms.len(),
            form: "map_field_entry_args",
        });
    }
    let mut it = kv_terms.into_iter();
    let key = parse_type_expr(it.next().unwrap())?;
    let value = parse_type_expr(it.next().unwrap())?;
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

fn parse_type_record(term: Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, record, [Rep(Name), Rep(F_1), ..., Rep(F_k)]}
    let mut elems = expect_tuple_arity(term, 4, "record")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "record"
    let parts = expect_list_proper(elems.remove(0))?;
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
    let mut it = parts.into_iter();
    let name_term = it.next().unwrap();
    let name = parse_type_record_name(name_term)?;
    let field_override_terms: Vec<Term> = it.collect();
    let field_overrides = field_override_terms
        .into_iter()
        .map(parse_record_field_type)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TypeExpr::Record {
        name,
        field_overrides,
        anno,
    })
}

fn parse_type_record_name(term: Term) -> Result<TypeRecordName, ParseError> {
    match tuple_tag(&term).map(|tag| tag.as_str()) {
        Some("atom") => Ok(TypeRecordName::Local {
            name: parse_atom_name_term(term)?,
        }),
        Some("tuple") => {
            let mut elems = expect_tuple_arity(term, 3, "tuple")?;
            elems.remove(0); // "tuple"
            elems.remove(0); // ANNO
            let parts = expect_list_proper(elems.remove(0))?;
            if parts.len() != 2 {
                return Err(ParseError::WrongArity {
                    expected: 2,
                    got: parts.len(),
                    form: "record_name",
                });
            }
            let mut parts = parts;
            let module = parse_atom_name_term(parts.remove(0))?;
            let name = parse_atom_name_term(parts.remove(0))?;
            Ok(TypeRecordName::Remote { module, name })
        }
        _ => Err(ParseError::ExpectedAtom {
            got: describe(&term),
        }),
    }
}

/// Parse a `{type, ANNO, field_type, [Rep(Name), Rep(Type)]}` record
/// field override.  Surfaces as a `MapTypeEntry` with `kind: Assoc`.
fn parse_record_field_type(term: Term) -> Result<MapTypeEntry, ParseError> {
    // {type, ANNO, field_type, [{atom, _, FieldName}, FieldType]}
    let mut elems = expect_tuple_arity(term, 4, "field_type")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    let type_name = expect_atom(elems.remove(0))?;
    if type_name.as_str() != "field_type" {
        return Err(ParseError::UnknownTypeTag { tag: type_name });
    }
    let kv_terms = expect_list_proper(elems.remove(0))?;
    if kv_terms.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: kv_terms.len(),
            form: "field_type_args",
        });
    }
    let mut it = kv_terms.into_iter();
    let field_name_term = it.next().unwrap();
    // The field name is wrapped in an {atom, ANNO, Name} expression node.
    let field_name = parse_atom_name_term(field_name_term)?;
    let key = TypeExpr::Atom {
        value: field_name,
        anno: anno.clone(),
    };
    let value = parse_type_expr(it.next().unwrap())?;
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

fn parse_type_list_proper(term: Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, list, [Element]}  or  {type, ANNO, list, []}
    let mut elems = expect_tuple_arity(term, 4, "list")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "list"
    let args = expect_list_proper(elems.remove(0))?;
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
        let mut it = args.into_iter();
        Box::new(parse_type_expr(it.next().unwrap())?)
    } else {
        return Err(ParseError::WrongArity {
            expected: 1,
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

fn parse_type_nil(term: Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, nil, []} -- the empty list type `[]`
    let mut elems = expect_tuple_arity(term, 4, "nil")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "nil"
    let args = expect_list_proper(elems.remove(0))?;
    if !args.is_empty() {
        return Err(ParseError::WrongArity {
            expected: 0,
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

fn parse_type_nonempty_list(term: Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, nonempty_list, [Element]}
    let mut elems = expect_tuple_arity(term, 4, "nonempty_list")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "nonempty_list"
    let args = expect_list_proper(elems.remove(0))?;
    if args.len() != 1 {
        return Err(ParseError::WrongArity {
            expected: 1,
            got: args.len(),
            form: "nonempty_list",
        });
    }
    let element = Box::new(parse_type_expr(args.into_iter().next().unwrap())?);
    Ok(TypeExpr::List {
        element,
        list_kind: ListKind::Nonempty,
        anno,
    })
}

// ---------------------------------------------------------------------------
// {type, ANNO, 'fun', [...]} -- fun type at the TypeExpr level
// ---------------------------------------------------------------------------

fn parse_type_fun(term: Term) -> Result<TypeExpr, ParseError> {
    // {type, ANNO, 'fun', []}
    //   -> FunctionTypeShape::Any
    // {type, ANNO, 'fun', [{type, _, any}, Result]}
    //   -> FunctionTypeShape::AnyArity { result }
    // {type, ANNO, 'fun', [{type, _, product, [Args]}, Result]}
    //   -> FunctionTypeShape::Fixed { args, result }
    let mut elems = expect_tuple_arity(term, 4, "fun")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "fun"
    let body = expect_list_proper(elems.remove(0))?;

    let spec = match body.len() {
        0 => FunctionTypeShape::Any,
        2 => {
            let mut it = body.into_iter();
            let head = it.next().unwrap();
            let result_term = it.next().unwrap();
            let result = Box::new(parse_type_expr(result_term)?);
            // head is either {type, _, any} or {type, _, product, [Args]}
            match head_is_any(&head) {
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
fn parse_product_args(term: Term) -> Result<Vec<TypeExpr>, ParseError> {
    let mut elems = expect_tuple_arity(term, 4, "product")?;
    elems.remove(0); // "type"
    elems.remove(0); // ANNO
    let prod_name = expect_atom(elems.remove(0))?;
    if prod_name.as_str() != "product" {
        return Err(ParseError::UnknownTypeTag { tag: prod_name });
    }
    let arg_terms = expect_list_proper(elems.remove(0))?;
    parse_type_expr_list(arg_terms)
}

// ---------------------------------------------------------------------------
// Generic built-in type call: {type, ANNO, Name, [Args]}
// ---------------------------------------------------------------------------

fn parse_type_call_builtin(term: Term) -> Result<TypeExpr, ParseError> {
    let mut elems = expect_tuple_arity(term, 4, "type_call")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    let name = expect_atom(elems.remove(0))?;
    let arg_terms = expect_list_proper(elems.remove(0))?;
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
fn parse_bounded_fun(term: Term) -> Result<FunctionType, ParseError> {
    let mut elems = expect_tuple_arity(term, 4, "bounded_fun")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    elems.remove(0); // "bounded_fun"
    let body = expect_list_proper(elems.remove(0))?;
    if body.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: body.len(),
            form: "bounded_fun",
        });
    }
    let mut it = body.into_iter();
    let fun_term = it.next().unwrap();
    let constraints_term = it.next().unwrap();

    // fun_term must be {type, _, 'fun', [{type, _, product, [Args]}, Result]}
    let (args, result, fun_anno) = parse_fixed_fun_term(fun_term)?;
    let constraint_terms = expect_list_proper(constraints_term)?;
    let constraints = constraint_terms
        .into_iter()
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
fn parse_unbounded_fun_type(term: Term) -> Result<FunctionType, ParseError> {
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
/// Returns (args, result, Some(anno)).
fn parse_fixed_fun_term(term: Term) -> Result<(Vec<TypeExpr>, TypeExpr, Option<Anno>), ParseError> {
    let mut elems = expect_tuple_arity(term, 4, "fun")?;
    elems.remove(0); // "type"
    let anno = decode_anno(elems.remove(0))?;
    let fun_name = expect_atom(elems.remove(0))?;
    if fun_name.as_str() != "fun" {
        return Err(ParseError::UnknownTypeTag { tag: fun_name });
    }
    let body = expect_list_proper(elems.remove(0))?;
    if body.len() != 2 {
        return Err(ParseError::WrongArity {
            expected: 2,
            got: body.len(),
            form: "fun_fixed",
        });
    }
    let mut it = body.into_iter();
    let product_term = it.next().unwrap();
    let result_term = it.next().unwrap();
    let args = parse_product_args(product_term)?;
    let result = parse_type_expr(result_term)?;
    Ok((args, result, Some(anno)))
}

/// Parse the constraint name atom from `{atom, _, is_subtype}`.
fn parse_constraint_name(term: Term) -> Result<Atom, ParseError> {
    let mut elems = untagged(term, 3, "atom")?;
    elems.remove(0); // ANNO
    let name = expect_atom(elems.remove(0))?;
    Ok(name)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Parse a list of type-expression terms.
fn parse_type_expr_list(terms: Vec<Term>) -> Result<Vec<TypeExpr>, ParseError> {
    terms.into_iter().map(parse_type_expr).collect()
}

/// Strip the tag atom from a tagged tuple and return the remaining elements.
/// `total_arity` includes the tag.
fn untagged(
    mut term: Term,
    total_arity: usize,
    form: &'static str,
) -> Result<Vec<Term>, ParseError> {
    match &mut term {
        Term::Tuple(elems) => {
            if elems.len() != total_arity {
                return Err(ParseError::WrongArity {
                    expected: total_arity,
                    got: elems.len(),
                    form,
                });
            }
            elems.remove(0); // consume the tag
            Ok(std::mem::take(elems))
        }
        other => Err(ParseError::ExpectedTuple {
            got: describe(other),
        }),
    }
}
