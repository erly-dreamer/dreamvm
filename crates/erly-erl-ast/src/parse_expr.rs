//! Expression and clause parser.
//!
//! `parse_expr` converts a single `Term` from the absform wire
//! representation into an [`Expr`]. `parse_clause` handles the
//! `{clause, ANNO, Patterns, Guards, Body}` shape used by functions,
//! lambdas, case / if / receive / try / maybe blocks.
//!
//! Both are wired into the form parser (`parse.rs`) so the public
//! `parse_forms` / `parse_form` entry points handle every form that
//! contains expressions or clauses. The `pub` + `#[doc(hidden)]`
//! re-export from `lib.rs` exists so the integration test files
//! `tests/parse_expr_unit.rs` and `tests/parse_type_unit.rs` can
//! reach these directly without wrapping every test case in a
//! `{function, ...}` enclosing form. See the open-questions list
//! in `docs/crates/erly-erl-ast.md` for the downgrade trigger.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::anno::Anno;
use crate::decode_helpers::{
    decode_anno, describe, expect_atom, expect_integer_i64, expect_list_proper, expect_tuple_arity,
    expect_u32_arity, parse_atom_name_term, parse_record_name_term, tuple_tag,
};
use crate::error::ParseError;
use crate::expr::{
    BinElement, BinOpKind, BinTypeSpec, Clause, Expr, MapEntry, MapEntryKind, Qualifier,
    ReceiveAfter, RecordFieldInit, UnaryOpKind,
};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse a single absform expression / pattern term into an [`Expr`].
///
/// `pub` to support integration tests; not part of the stable API.
#[doc(hidden)]
pub fn parse_expr(term: Term) -> Result<Expr, ParseError> {
    // Dispatch on the tuple tag atom.  Every expression form is a tagged
    // tuple; anything else is a shape error.  Borrow the tag as &str to
    // avoid allocating a String on every expression dispatch.
    let tag = match tuple_tag(&term) {
        Some(t) => t.as_str(),
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(&term),
            });
        }
    };

    match tag {
        // -- Literals --------------------------------------------------------
        "atom" => parse_atom_expr(term),
        "integer" => parse_integer_expr(term),
        "float" => parse_float_expr(term),
        "char" => parse_char_expr(term),
        "string" => parse_string_expr(term),
        // -- Variables / structural ------------------------------------------
        "var" => parse_var_expr(term),
        "match" => parse_match_expr(term),
        "maybe_match" => parse_maybe_match_expr(term),
        "nil" => parse_nil_expr(term),
        // -- Construction ----------------------------------------------------
        "tuple" => parse_tuple_expr(term),
        "cons" => parse_cons_expr(term),
        "map" => parse_map_expr(term),
        "bin" => parse_bin_expr(term),
        // -- Records ---------------------------------------------------------
        "record" => parse_record_expr(term),
        "record_field" => parse_record_field_access(term),
        "record_index" => parse_record_index(term),
        // -- Operators -------------------------------------------------------
        "op" => parse_op_expr(term),
        // -- Calls -----------------------------------------------------------
        "call" => parse_call_expr(term),
        "remote" => parse_remote_expr(term),
        // -- Funs ------------------------------------------------------------
        "fun" => parse_fun_expr(term),
        "named_fun" => parse_named_fun_expr(term),
        // -- Control flow ----------------------------------------------------
        "case" => parse_case_expr(term),
        "if" => parse_if_expr(term),
        "receive" => parse_receive_expr(term),
        "try" => parse_try_expr(term),
        "catch" => parse_catch_expr(term),
        "block" => parse_block_expr(term),
        "maybe" => parse_maybe_expr(term),
        // -- Comprehensions --------------------------------------------------
        "lc" => parse_lc_expr(term),
        "bc" => parse_bc_expr(term),
        "mc" => parse_mc_expr(term),
        other => {
            let tag_atom: Atom = other
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Err(ParseError::UnknownExpressionTag { tag: tag_atom })
        }
    }
}

/// Parse a `{clause, ANNO, [Pattern,...], [GuardSeq,...], [BodyExpr,...]}` term.
///
/// `pub` to support integration tests; not part of the stable API.
#[doc(hidden)]
pub fn parse_clause(term: Term) -> Result<Clause, ParseError> {
    // {clause, ANNO, Patterns, Guards, Body} -- 5 elements
    let mut elems = expect_tuple_arity(term, 5, "clause")?;
    // elems[0] is the tag; but expect_tuple_arity keeps it for untagged
    // tuples.  Here we verify the tag ourselves then strip it.
    let tag = expect_atom(elems.remove(0))?;
    if tag.as_str() != "clause" {
        // Report the actual tag we got, not the literal "clause" string --
        // diagnostics should name what's wrong, not what we expected.
        return Err(ParseError::UnknownExpressionTag { tag });
    }
    let anno = decode_anno(elems.remove(0))?;
    let pat_terms = expect_list_proper(elems.remove(0))?;
    let guard_terms = expect_list_proper(elems.remove(0))?;
    let body_terms = expect_list_proper(elems.remove(0))?;

    let patterns = parse_expr_list(pat_terms)?;
    let guards = parse_guard_sequences(guard_terms)?;
    let body = parse_expr_list(body_terms)?;

    Ok(Clause {
        patterns,
        guards,
        body,
        anno,
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Parse a list of expression terms into a `Vec<Expr>`.
fn parse_expr_list(terms: Vec<Term>) -> Result<Vec<Expr>, ParseError> {
    terms.into_iter().map(parse_expr).collect()
}

/// Parse the guard sequences list `[[GuardTest, ...], ...]`.
/// The outer list is `;`-separated alternatives; the inner is `,`-separated tests.
fn parse_guard_sequences(terms: Vec<Term>) -> Result<Vec<Vec<Expr>>, ParseError> {
    let mut result = Vec::with_capacity(terms.len());
    for seq_term in terms {
        let seq_list = expect_list_proper(seq_term)?;
        let seq = parse_expr_list(seq_list)?;
        result.push(seq);
    }
    Ok(result)
}

/// Parse a list of clause terms.
fn parse_clause_list(terms: Vec<Term>) -> Result<Vec<Clause>, ParseError> {
    terms.into_iter().map(parse_clause).collect()
}

// ---------------------------------------------------------------------------
// Literal parsers
// ---------------------------------------------------------------------------

fn parse_atom_expr(term: Term) -> Result<Expr, ParseError> {
    // {atom, ANNO, AtomValue}
    let mut elems = untagged(term, 3, "atom")?;
    let anno = decode_anno(elems.remove(0))?;
    let value = expect_atom(elems.remove(0))?;
    Ok(Expr::Atom { value, anno })
}

fn parse_integer_expr(term: Term) -> Result<Expr, ParseError> {
    // {integer, ANNO, N}
    let mut elems = untagged(term, 3, "integer")?;
    let anno = decode_anno(elems.remove(0))?;
    let n_term = elems.remove(0);
    // Check for BigInt before trying i64.
    match n_term {
        Term::BigInt(big) => Ok(Expr::BigInteger { value: big, anno }),
        other => {
            let value = expect_integer_i64(other, "integer_literal")?;
            Ok(Expr::Integer { value, anno })
        }
    }
}

fn parse_float_expr(term: Term) -> Result<Expr, ParseError> {
    // {float, ANNO, F}
    let mut elems = untagged(term, 3, "float")?;
    let anno = decode_anno(elems.remove(0))?;
    let f_term = elems.remove(0);
    match f_term {
        Term::Float(f) => Ok(Expr::Float { value: f, anno }),
        other => Err(ParseError::ExpectedFloat {
            got: describe(&other),
        }),
    }
}

fn parse_char_expr(term: Term) -> Result<Expr, ParseError> {
    // {char, ANNO, C}  -- C is a non-negative integer
    let mut elems = untagged(term, 3, "char")?;
    let anno = decode_anno(elems.remove(0))?;
    let value = expect_u32_arity(elems.remove(0), "char_codepoint")?;
    Ok(Expr::Char { value, anno })
}

fn parse_string_expr(term: Term) -> Result<Expr, ParseError> {
    // {string, ANNO, [C_1, ..., C_k]}  -- codepoints as integers
    let mut elems = untagged(term, 3, "string")?;
    let anno = decode_anno(elems.remove(0))?;
    let chars_term = elems.remove(0);
    let codepoints = parse_codepoint_list(chars_term)?;
    Ok(Expr::String {
        value: codepoints,
        anno,
    })
}

/// Decode a proper integer list or Nil as a `Vec<u32>` of codepoints.
fn parse_codepoint_list(term: Term) -> Result<Vec<u32>, ParseError> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(*tail, Term::Nil) {
                return Err(ParseError::ExpectedList {
                    got: describe(&Term::List {
                        elements: elements.clone(),
                        tail,
                    }),
                });
            }
            let mut codepoints = Vec::with_capacity(elements.len());
            for elem in elements {
                let cp = expect_u32_arity(elem, "string_codepoint")?;
                codepoints.push(cp);
            }
            Ok(codepoints)
        }
        other => Err(ParseError::ExpectedList {
            got: describe(&other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Variable / structural
// ---------------------------------------------------------------------------

fn parse_var_expr(term: Term) -> Result<Expr, ParseError> {
    // {var, ANNO, VarName}
    let mut elems = untagged(term, 3, "var")?;
    let anno = decode_anno(elems.remove(0))?;
    let name = expect_atom(elems.remove(0))?;
    Ok(Expr::Var { name, anno })
}

fn parse_match_expr(term: Term) -> Result<Expr, ParseError> {
    // {match, ANNO, Pattern, Expr}
    let mut elems = untagged(term, 4, "match")?;
    let anno = decode_anno(elems.remove(0))?;
    let pattern = Box::new(parse_expr(elems.remove(0))?);
    let expr = Box::new(parse_expr(elems.remove(0))?);
    Ok(Expr::Match {
        pattern,
        expr,
        anno,
    })
}

fn parse_maybe_match_expr(term: Term) -> Result<Expr, ParseError> {
    // {maybe_match, ANNO, Pattern, Expr}
    let mut elems = untagged(term, 4, "maybe_match")?;
    let anno = decode_anno(elems.remove(0))?;
    let pattern = Box::new(parse_expr(elems.remove(0))?);
    let expr = Box::new(parse_expr(elems.remove(0))?);
    Ok(Expr::MaybeMatch {
        pattern,
        expr,
        anno,
    })
}

fn parse_nil_expr(term: Term) -> Result<Expr, ParseError> {
    // {nil, ANNO}
    let mut elems = untagged(term, 2, "nil")?;
    let anno = decode_anno(elems.remove(0))?;
    Ok(Expr::Nil { anno })
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

fn parse_tuple_expr(term: Term) -> Result<Expr, ParseError> {
    // {tuple, ANNO, [E_1, ..., E_k]}
    let mut elems = untagged(term, 3, "tuple")?;
    let anno = decode_anno(elems.remove(0))?;
    let elem_terms = expect_list_proper(elems.remove(0))?;
    let elements = parse_expr_list(elem_terms)?;
    Ok(Expr::Tuple { elements, anno })
}

fn parse_cons_expr(term: Term) -> Result<Expr, ParseError> {
    // {cons, ANNO, Head, Tail}
    let mut elems = untagged(term, 4, "cons")?;
    let anno = decode_anno(elems.remove(0))?;
    let head = Box::new(parse_expr(elems.remove(0))?);
    let tail = Box::new(parse_expr(elems.remove(0))?);
    Ok(Expr::Cons { head, tail, anno })
}

fn parse_map_expr(term: Term) -> Result<Expr, ParseError> {
    // Two shapes:
    //   {map, ANNO, [Assoc, ...]}          -- construction (3 elements)
    //   {map, ANNO, BaseExpr, [Assoc, ...]} -- update (4 elements)
    match term {
        Term::Tuple(ref elems) if elems.len() == 3 => {
            // Construction
            let mut elems = untagged(term, 3, "map")?;
            let anno = decode_anno(elems.remove(0))?;
            let entry_terms = expect_list_proper(elems.remove(0))?;
            let entries = parse_map_entry_list(entry_terms)?;
            Ok(Expr::Map { entries, anno })
        }
        Term::Tuple(ref elems) if elems.len() == 4 => {
            // Update
            let mut elems = untagged(term, 4, "map")?;
            let anno = decode_anno(elems.remove(0))?;
            let base = Box::new(parse_expr(elems.remove(0))?);
            let entry_terms = expect_list_proper(elems.remove(0))?;
            let entries = parse_map_entry_list(entry_terms)?;
            Ok(Expr::MapUpdate {
                base,
                entries,
                anno,
            })
        }
        other => Err(ParseError::WrongArity {
            expected: 3,
            got: if let Term::Tuple(e) = &other {
                e.len()
            } else {
                0
            },
            form: "map",
        }),
    }
}

fn parse_map_entry_list(terms: Vec<Term>) -> Result<Vec<MapEntry>, ParseError> {
    terms.into_iter().map(parse_map_entry).collect()
}

fn parse_map_entry(term: Term) -> Result<MapEntry, ParseError> {
    // {map_field_assoc, ANNO, K, V}  or  {map_field_exact, ANNO, K, V}
    let kind = match tuple_tag(&term) {
        Some(t) => match t.as_str() {
            "map_field_assoc" => MapEntryKind::Assoc,
            "map_field_exact" => MapEntryKind::Exact,
            other => {
                let tag_atom: Atom = other
                    .parse()
                    .map_err(|source| ParseError::BadAtomInForm { source })?;
                return Err(ParseError::UnknownExpressionTag { tag: tag_atom });
            }
        },
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(&term),
            });
        }
    };
    // Pick the static form name for error messages based on kind.
    let form = match kind {
        MapEntryKind::Assoc => "map_field_assoc",
        MapEntryKind::Exact => "map_field_exact",
    };
    let mut elems = untagged(term, 4, form)?;
    let anno = decode_anno(elems.remove(0))?;
    let key = parse_expr(elems.remove(0))?;
    let value = parse_expr(elems.remove(0))?;
    Ok(MapEntry {
        kind,
        key,
        value,
        anno,
    })
}

fn parse_bin_expr(term: Term) -> Result<Expr, ParseError> {
    // {bin, ANNO, [BinElement, ...]}
    let mut elems = untagged(term, 3, "bin")?;
    let anno = decode_anno(elems.remove(0))?;
    let elem_terms = expect_list_proper(elems.remove(0))?;
    let elements = elem_terms
        .into_iter()
        .map(parse_bin_element)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Expr::Bin { elements, anno })
}

fn parse_bin_element(term: Term) -> Result<BinElement, ParseError> {
    // {bin_element, ANNO, Value, Size, TypeSpecs}
    let mut elems = untagged(term, 5, "bin_element")?;
    let anno = decode_anno(elems.remove(0))?;
    let value = Box::new(parse_expr(elems.remove(0))?);
    let size_term = elems.remove(0);
    let type_specs_term = elems.remove(0);

    let size = match size_term {
        Term::Atom(ref a) if a.as_str() == "default" => None,
        other => Some(Box::new(parse_expr(other)?)),
    };

    let type_specs = match type_specs_term {
        Term::Atom(ref a) if a.as_str() == "default" => Vec::new(),
        other => {
            let spec_list = expect_list_proper(other)?;
            spec_list
                .into_iter()
                .map(parse_bin_type_spec)
                .collect::<Result<Vec<_>, _>>()?
        }
    };

    Ok(BinElement {
        value,
        size,
        type_specs,
        anno,
    })
}

fn parse_bin_type_spec(term: Term) -> Result<BinTypeSpec, ParseError> {
    match term {
        Term::Atom(a) => {
            let name_str = a.as_str();
            match name_str {
                "big" | "little" | "native" => Ok(BinTypeSpec::Endianness { name: a }),
                "signed" | "unsigned" => Ok(BinTypeSpec::Sign { name: a }),
                _ => Ok(BinTypeSpec::Type { name: a }),
            }
        }
        Term::Tuple(ref elems) if elems.len() == 2 => {
            // {unit, N}
            let mut e = if let Term::Tuple(e) = term {
                e
            } else {
                unreachable!()
            };
            let tag_atom = expect_atom(e.remove(0))?;
            if tag_atom.as_str() != "unit" {
                return Err(ParseError::UnknownExpressionTag { tag: tag_atom });
            }
            let size = expect_u32_arity(e.remove(0), "bin_unit")?;
            Ok(BinTypeSpec::Unit { size })
        }
        other => Err(ParseError::ExpectedAtom {
            got: describe(&other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

fn parse_record_expr(term: Term) -> Result<Expr, ParseError> {
    // Two shapes:
    //   {record, ANNO, Name, [Fields]}           -- no base (3 after tag strip)
    //   {record, ANNO, BaseExpr, Name, [Fields]} -- with base (4 after tag strip)
    match term {
        Term::Tuple(ref elems) if elems.len() == 4 => {
            // {record, ANNO, Name, [Fields]}
            let mut elems = untagged(term, 4, "record")?;
            let anno = decode_anno(elems.remove(0))?;
            let name = parse_record_name_term(elems.remove(0))?;
            let field_terms = expect_list_proper(elems.remove(0))?;
            let fields = field_terms
                .into_iter()
                .map(parse_record_field_init)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::Record {
                base: None,
                name,
                fields,
                anno,
            })
        }
        Term::Tuple(ref elems) if elems.len() == 5 => {
            // {record, ANNO, BaseExpr, Name, [Fields]}
            let mut elems = untagged(term, 5, "record")?;
            let anno = decode_anno(elems.remove(0))?;
            let base = Box::new(parse_expr(elems.remove(0))?);
            let name = parse_record_name_term(elems.remove(0))?;
            let field_terms = expect_list_proper(elems.remove(0))?;
            let fields = field_terms
                .into_iter()
                .map(parse_record_field_init)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::Record {
                base: Some(base),
                name,
                fields,
                anno,
            })
        }
        other => Err(ParseError::WrongArity {
            expected: 4,
            got: if let Term::Tuple(e) = &other {
                e.len()
            } else {
                0
            },
            form: "record",
        }),
    }
}

fn parse_record_field_init(term: Term) -> Result<RecordFieldInit, ParseError> {
    // {record_field, ANNO, {atom, ANNO, FieldName}, Value}
    // The field name is wrapped in an atom expression node by OTP's compiler.
    let mut elems = untagged(term, 4, "record_field")?;
    let anno = decode_anno(elems.remove(0))?;
    let name = parse_atom_name_term(elems.remove(0))?;
    let value = parse_expr(elems.remove(0))?;
    Ok(RecordFieldInit { name, value, anno })
}

fn parse_record_field_access(term: Term) -> Result<Expr, ParseError> {
    // {record_field, ANNO, BaseExpr, RecordName, {atom, ANNO, FieldName}}
    let mut elems = untagged(term, 5, "record_field")?;
    let anno = decode_anno(elems.remove(0))?;
    let base = Box::new(parse_expr(elems.remove(0))?);
    let name = parse_record_name_term(elems.remove(0))?;
    let field = parse_atom_name_term(elems.remove(0))?;
    Ok(Expr::RecordFieldAccess {
        base,
        name,
        field,
        anno,
    })
}

fn parse_record_index(term: Term) -> Result<Expr, ParseError> {
    // {record_index, ANNO, RecordName, {atom, ANNO, FieldName}}
    // RecordName is a bare atom; FieldName is wrapped in an atom node.
    let mut elems = untagged(term, 4, "record_index")?;
    let anno = decode_anno(elems.remove(0))?;
    let name = expect_atom(elems.remove(0))?;
    let field = parse_atom_name_term(elems.remove(0))?;
    Ok(Expr::RecordIndex { name, field, anno })
}

// ---------------------------------------------------------------------------
// Operators
// ---------------------------------------------------------------------------

fn parse_op_expr(term: Term) -> Result<Expr, ParseError> {
    // Two shapes:
    //   {op, ANNO, Op, Left, Right}  -- binary (5 elements)
    //   {op, ANNO, Op, Operand}      -- unary  (4 elements)
    match term {
        Term::Tuple(ref elems) if elems.len() == 5 => {
            let mut elems = untagged(term, 5, "op")?;
            let anno = decode_anno(elems.remove(0))?;
            let op_atom = expect_atom(elems.remove(0))?;
            let op = parse_bin_op(op_atom)?;
            let left = Box::new(parse_expr(elems.remove(0))?);
            let right = Box::new(parse_expr(elems.remove(0))?);
            Ok(Expr::BinOp {
                op,
                left,
                right,
                anno,
            })
        }
        Term::Tuple(ref elems) if elems.len() == 4 => {
            let mut elems = untagged(term, 4, "op")?;
            let anno = decode_anno(elems.remove(0))?;
            let op_atom = expect_atom(elems.remove(0))?;
            let op = parse_unary_op(op_atom)?;
            let operand = Box::new(parse_expr(elems.remove(0))?);
            Ok(Expr::UnaryOp { op, operand, anno })
        }
        other => Err(ParseError::WrongArity {
            expected: 4,
            got: if let Term::Tuple(e) = &other {
                e.len()
            } else {
                0
            },
            form: "op",
        }),
    }
}

fn parse_bin_op(atom: Atom) -> Result<BinOpKind, ParseError> {
    match atom.as_str() {
        "+" => Ok(BinOpKind::Add),
        "-" => Ok(BinOpKind::Sub),
        "*" => Ok(BinOpKind::Mul),
        "/" => Ok(BinOpKind::Div),
        "div" => Ok(BinOpKind::IntDiv),
        "rem" => Ok(BinOpKind::Rem),
        "band" => Ok(BinOpKind::Band),
        "bor" => Ok(BinOpKind::Bor),
        "bxor" => Ok(BinOpKind::Bxor),
        "bsl" => Ok(BinOpKind::Bsl),
        "bsr" => Ok(BinOpKind::Bsr),
        "and" => Ok(BinOpKind::And),
        "or" => Ok(BinOpKind::Or),
        "xor" => Ok(BinOpKind::Xor),
        "andalso" => Ok(BinOpKind::AndAlso),
        "orelse" => Ok(BinOpKind::OrElse),
        "++" => Ok(BinOpKind::ListAppend),
        "--" => Ok(BinOpKind::ListSubtract),
        "==" => Ok(BinOpKind::Eq),
        "/=" => Ok(BinOpKind::Ne),
        "=<" => Ok(BinOpKind::Le),
        "<" => Ok(BinOpKind::Lt),
        ">=" => Ok(BinOpKind::Ge),
        ">" => Ok(BinOpKind::Gt),
        "=:=" => Ok(BinOpKind::ExactEq),
        "=/=" => Ok(BinOpKind::ExactNe),
        "!" => Ok(BinOpKind::Send),
        _ => Err(ParseError::UnknownExpressionTag { tag: atom }),
    }
}

fn parse_unary_op(atom: Atom) -> Result<UnaryOpKind, ParseError> {
    match atom.as_str() {
        "+" => Ok(UnaryOpKind::Plus),
        "-" => Ok(UnaryOpKind::Minus),
        "not" => Ok(UnaryOpKind::Not),
        "bnot" => Ok(UnaryOpKind::Bnot),
        _ => Err(ParseError::UnknownExpressionTag { tag: atom }),
    }
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

fn parse_call_expr(term: Term) -> Result<Expr, ParseError> {
    // {call, ANNO, Callee, [Args]}
    let mut elems = untagged(term, 4, "call")?;
    let anno = decode_anno(elems.remove(0))?;
    let callee = Box::new(parse_expr(elems.remove(0))?);
    let arg_terms = expect_list_proper(elems.remove(0))?;
    let args = parse_expr_list(arg_terms)?;
    Ok(Expr::Call { callee, args, anno })
}

fn parse_remote_expr(term: Term) -> Result<Expr, ParseError> {
    // {remote, ANNO, Module, Function}
    let mut elems = untagged(term, 4, "remote")?;
    let anno = decode_anno(elems.remove(0))?;
    let module = Box::new(parse_expr(elems.remove(0))?);
    let function = Box::new(parse_expr(elems.remove(0))?);
    Ok(Expr::Remote {
        module,
        function,
        anno,
    })
}

// ---------------------------------------------------------------------------
// Funs
// ---------------------------------------------------------------------------

fn parse_fun_expr(term: Term) -> Result<Expr, ParseError> {
    // {'fun', ANNO, Body}  where Body is one of:
    //   {function, Name, Arity}             -- fun F/A
    //   {function, Module, Name, Arity}     -- fun M:F/A
    //   {clauses, [Clause, ...]}            -- fun(...) -> ... end

    let mut elems = untagged(term, 3, "fun")?;
    let anno = decode_anno(elems.remove(0))?;
    let body = elems.remove(0);

    match body {
        Term::Tuple(ref inner) => match inner.len() {
            3 => {
                // {'fun', ANNO, {function, Name, Arity}} -- local fun ref.
                // OTP emits bare atoms/integers for Name and Arity in this
                // two-position form, so we wrap them as Expr::Atom /
                // Expr::Integer to match the widened LocalFun shape.
                let mut inner_elems = if let Term::Tuple(e) = body {
                    e
                } else {
                    unreachable!()
                };
                let inner_tag = expect_atom(inner_elems.remove(0))?;
                if inner_tag.as_str() != "function" {
                    return Err(ParseError::UnknownExpressionTag { tag: inner_tag });
                }
                let name_atom = expect_atom(inner_elems.remove(0))?;
                let arity_u32 = expect_u32_arity(inner_elems.remove(0), "fun_arity")?;
                Ok(Expr::LocalFun {
                    module: None,
                    name: Box::new(Expr::Atom {
                        value: name_atom,
                        anno: anno.clone(),
                    }),
                    arity: Box::new(Expr::Integer {
                        value: arity_u32 as i64,
                        anno: anno.clone(),
                    }),
                    anno,
                })
            }
            4 => {
                // {'fun', ANNO, {function, Rep(M), Rep(F), Rep(A)}} -- remote
                // fun ref (`fun M:F/A`). Each of M, F, A is a full expression
                // node, so any position may be a variable (`fun Mod:f/3` is
                // valid Erlang when `Mod` is in scope).
                let mut inner_elems = if let Term::Tuple(e) = body {
                    e
                } else {
                    unreachable!()
                };
                let inner_tag = expect_atom(inner_elems.remove(0))?;
                if inner_tag.as_str() != "function" {
                    return Err(ParseError::UnknownExpressionTag { tag: inner_tag });
                }
                let module_expr = parse_expr(inner_elems.remove(0))?;
                let name_expr = parse_expr(inner_elems.remove(0))?;
                let arity_expr = parse_expr(inner_elems.remove(0))?;
                Ok(Expr::LocalFun {
                    module: Some(Box::new(module_expr)),
                    name: Box::new(name_expr),
                    arity: Box::new(arity_expr),
                    anno,
                })
            }
            2 => {
                // {clauses, [Clause, ...]}
                let mut inner_elems = if let Term::Tuple(e) = body {
                    e
                } else {
                    unreachable!()
                };
                let inner_tag = expect_atom(inner_elems.remove(0))?;
                if inner_tag.as_str() != "clauses" {
                    return Err(ParseError::UnknownExpressionTag { tag: inner_tag });
                }
                let clause_terms = expect_list_proper(inner_elems.remove(0))?;
                let clauses = parse_clause_list(clause_terms)?;
                Ok(Expr::LambdaFun { clauses, anno })
            }
            other_len => Err(ParseError::WrongArity {
                expected: 3,
                got: other_len,
                form: "fun_body",
            }),
        },
        other => Err(ParseError::ExpectedTuple {
            got: describe(&other),
        }),
    }
}

fn parse_named_fun_expr(term: Term) -> Result<Expr, ParseError> {
    // {named_fun, ANNO, Name, [Clause, ...]}
    let mut elems = untagged(term, 4, "named_fun")?;
    let anno = decode_anno(elems.remove(0))?;
    let name = expect_atom(elems.remove(0))?;
    let clause_terms = expect_list_proper(elems.remove(0))?;
    let clauses = parse_clause_list(clause_terms)?;
    Ok(Expr::NamedFun {
        name,
        clauses,
        anno,
    })
}

// ---------------------------------------------------------------------------
// Control flow
// ---------------------------------------------------------------------------

fn parse_case_expr(term: Term) -> Result<Expr, ParseError> {
    // {'case', ANNO, Subject, [Clause, ...]}
    let mut elems = untagged(term, 4, "case")?;
    let anno = decode_anno(elems.remove(0))?;
    let subject = Box::new(parse_expr(elems.remove(0))?);
    let clause_terms = expect_list_proper(elems.remove(0))?;
    let clauses = parse_clause_list(clause_terms)?;
    Ok(Expr::Case {
        subject,
        clauses,
        anno,
    })
}

fn parse_if_expr(term: Term) -> Result<Expr, ParseError> {
    // {'if', ANNO, [Clause, ...]}
    let mut elems = untagged(term, 3, "if")?;
    let anno = decode_anno(elems.remove(0))?;
    let clause_terms = expect_list_proper(elems.remove(0))?;
    let clauses = parse_clause_list(clause_terms)?;
    Ok(Expr::If { clauses, anno })
}

fn parse_receive_expr(term: Term) -> Result<Expr, ParseError> {
    // Two shapes:
    //   {'receive', ANNO, [Clause, ...]}                           -- no after
    //   {'receive', ANNO, [Clause, ...], TimeoutExpr, [BodyExpr]} -- with after
    match term {
        Term::Tuple(ref elems) if elems.len() == 3 => {
            let mut elems = untagged(term, 3, "receive")?;
            let anno = decode_anno(elems.remove(0))?;
            let clause_terms = expect_list_proper(elems.remove(0))?;
            let clauses = parse_clause_list(clause_terms)?;
            Ok(Expr::Receive {
                clauses,
                after_clause: None,
                anno,
            })
        }
        Term::Tuple(ref elems) if elems.len() == 5 => {
            let mut elems = untagged(term, 5, "receive")?;
            let anno = decode_anno(elems.remove(0))?;
            let clause_terms = expect_list_proper(elems.remove(0))?;
            let clauses = parse_clause_list(clause_terms)?;
            let timeout = Box::new(parse_expr(elems.remove(0))?);
            let body_terms = expect_list_proper(elems.remove(0))?;
            let body = parse_expr_list(body_terms)?;
            let after_anno = anno.clone();
            Ok(Expr::Receive {
                clauses,
                after_clause: Some(ReceiveAfter {
                    timeout,
                    body,
                    anno: after_anno,
                }),
                anno,
            })
        }
        other => Err(ParseError::WrongArity {
            expected: 3,
            got: if let Term::Tuple(e) = &other {
                e.len()
            } else {
                0
            },
            form: "receive",
        }),
    }
}

fn parse_try_expr(term: Term) -> Result<Expr, ParseError> {
    // {'try', ANNO, Body, OfClauses, CatchClauses, AfterBody}
    let mut elems = untagged(term, 6, "try")?;
    let anno = decode_anno(elems.remove(0))?;
    let body_terms = expect_list_proper(elems.remove(0))?;
    let body = parse_expr_list(body_terms)?;
    let of_terms = expect_list_proper(elems.remove(0))?;
    let of_clauses = parse_clause_list(of_terms)?;
    let catch_terms = expect_list_proper(elems.remove(0))?;
    let catch_clauses = parse_clause_list(catch_terms)?;
    let after_term = elems.remove(0);
    // after_body is either [] (Nil) or a list of expressions
    let after_body = match after_term {
        Term::Nil => Vec::new(),
        other => {
            let body_terms = expect_list_proper(other)?;
            parse_expr_list(body_terms)?
        }
    };
    Ok(Expr::Try {
        body,
        of_clauses,
        catch_clauses,
        after_body,
        anno,
    })
}

fn parse_catch_expr(term: Term) -> Result<Expr, ParseError> {
    // {'catch', ANNO, Expr}
    let mut elems = untagged(term, 3, "catch")?;
    let anno = decode_anno(elems.remove(0))?;
    let expr = Box::new(parse_expr(elems.remove(0))?);
    Ok(Expr::Catch { expr, anno })
}

fn parse_block_expr(term: Term) -> Result<Expr, ParseError> {
    // {'block', ANNO, [BodyExpr, ...]}
    let mut elems = untagged(term, 3, "block")?;
    let anno = decode_anno(elems.remove(0))?;
    let body_terms = expect_list_proper(elems.remove(0))?;
    let body = parse_expr_list(body_terms)?;
    Ok(Expr::Block { body, anno })
}

fn parse_maybe_expr(term: Term) -> Result<Expr, ParseError> {
    // Two shapes:
    //   {'maybe', ANNO, [BodyExpr]}                           -- no else
    //   {'maybe', ANNO, [BodyExpr], {'else', ANNO2, [Cl,...]}} -- with else
    match term {
        Term::Tuple(ref elems) if elems.len() == 3 => {
            let mut elems = untagged(term, 3, "maybe")?;
            let anno = decode_anno(elems.remove(0))?;
            let body_terms = expect_list_proper(elems.remove(0))?;
            let body = parse_expr_list(body_terms)?;
            Ok(Expr::Maybe {
                body,
                else_clauses: vec![],
                anno,
            })
        }
        Term::Tuple(ref elems) if elems.len() == 4 => {
            let mut elems = untagged(term, 4, "maybe")?;
            let anno = decode_anno(elems.remove(0))?;
            let body_terms = expect_list_proper(elems.remove(0))?;
            let body = parse_expr_list(body_terms)?;
            let else_term = elems.remove(0);
            // {'else', ANNO2, [Clause, ...]}
            let mut else_elems = expect_tuple_arity(else_term, 3, "else")?;
            // else_elems[0] is the tag atom -- consume and discard it
            let else_tag = expect_atom(else_elems.remove(0))?;
            if else_tag.as_str() != "else" {
                return Err(ParseError::UnknownExpressionTag { tag: else_tag });
            }
            let _else_anno = decode_anno(else_elems.remove(0))?;
            let else_clause_terms = expect_list_proper(else_elems.remove(0))?;
            let else_clauses = parse_clause_list(else_clause_terms)?;
            Ok(Expr::Maybe {
                body,
                else_clauses,
                anno,
            })
        }
        other => Err(ParseError::WrongArity {
            expected: 3,
            got: if let Term::Tuple(e) = &other {
                e.len()
            } else {
                0
            },
            form: "maybe",
        }),
    }
}

// ---------------------------------------------------------------------------
// Comprehensions
// ---------------------------------------------------------------------------

fn parse_lc_expr(term: Term) -> Result<Expr, ParseError> {
    // Two shapes:
    //   {lc, ANNO, E, [Q, ...]}          -- single element (OTP < 29)
    //   {lc, ANNO, [E, ...], [Q, ...]}   -- multi-valued (OTP 29+)
    let mut elems = untagged(term, 4, "lc")?;
    let anno = decode_anno(elems.remove(0))?;
    let elem_or_list = elems.remove(0);
    let qual_terms = expect_list_proper(elems.remove(0))?;
    let qualifiers = qual_terms
        .into_iter()
        .map(parse_qualifier)
        .collect::<Result<Vec<_>, _>>()?;

    let elements = match elem_or_list {
        Term::List { .. } | Term::Nil => {
            // multi-valued form
            let terms = expect_list_proper(elem_or_list)?;
            if terms.is_empty() {
                return Err(ParseError::ExpectedNonEmptyList { form: "lc" });
            }
            parse_expr_list(terms)?
        }
        other => {
            // single element -- wrap in vec
            vec![parse_expr(other)?]
        }
    };

    Ok(Expr::Lc {
        elements,
        qualifiers,
        anno,
    })
}

fn parse_bc_expr(term: Term) -> Result<Expr, ParseError> {
    // {bc, ANNO, E, [Q, ...]}
    let mut elems = untagged(term, 4, "bc")?;
    let anno = decode_anno(elems.remove(0))?;
    let element = Box::new(parse_expr(elems.remove(0))?);
    let qual_terms = expect_list_proper(elems.remove(0))?;
    let qualifiers = qual_terms
        .into_iter()
        .map(parse_qualifier)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Expr::Bc {
        element,
        qualifiers,
        anno,
    })
}

fn parse_mc_expr(term: Term) -> Result<Expr, ParseError> {
    // Two shapes:
    //   {mc, ANNO, MapEntry, [Q, ...]}          -- single (OTP < 29)
    //   {mc, ANNO, [MapEntry, ...], [Q, ...]}   -- multi-valued (OTP 29+)
    let mut elems = untagged(term, 4, "mc")?;
    let anno = decode_anno(elems.remove(0))?;
    let entry_or_list = elems.remove(0);
    let qual_terms = expect_list_proper(elems.remove(0))?;
    let qualifiers = qual_terms
        .into_iter()
        .map(parse_qualifier)
        .collect::<Result<Vec<_>, _>>()?;

    let entries = match entry_or_list {
        Term::List { .. } | Term::Nil => {
            let terms = expect_list_proper(entry_or_list)?;
            if terms.is_empty() {
                return Err(ParseError::ExpectedNonEmptyList { form: "mc" });
            }
            parse_map_entry_list(terms)?
        }
        other => {
            vec![parse_map_entry(other)?]
        }
    };

    Ok(Expr::Mc {
        entries,
        qualifiers,
        anno,
    })
}

fn parse_qualifier(term: Term) -> Result<Qualifier, ParseError> {
    let tag = match tuple_tag(&term) {
        Some(t) => t.as_str(),
        None => {
            // Not a tagged tuple -> treat as filter expression. The
            // `Filter` wrapper has no anno of its own in absform; we
            // borrow the inner expression's anno so the Qualifier
            // carries a real source position.
            let expr = parse_expr(term)?;
            let anno = expr.anno().clone();
            return Ok(Qualifier::Filter {
                expr: Box::new(expr),
                anno,
            });
        }
    };

    match tag {
        "generate" => {
            let mut elems = untagged(term, 4, "generate")?;
            let anno = decode_anno(elems.remove(0))?;
            let pattern = Box::new(parse_expr(elems.remove(0))?);
            let expr = Box::new(parse_expr(elems.remove(0))?);
            Ok(Qualifier::Generate {
                strict: false,
                pattern,
                expr,
                anno,
            })
        }
        "generate_strict" => {
            let mut elems = untagged(term, 4, "generate_strict")?;
            let anno = decode_anno(elems.remove(0))?;
            let pattern = Box::new(parse_expr(elems.remove(0))?);
            let expr = Box::new(parse_expr(elems.remove(0))?);
            Ok(Qualifier::Generate {
                strict: true,
                pattern,
                expr,
                anno,
            })
        }
        "b_generate" => {
            let mut elems = untagged(term, 4, "b_generate")?;
            let anno = decode_anno(elems.remove(0))?;
            let pattern = Box::new(parse_expr(elems.remove(0))?);
            let expr = Box::new(parse_expr(elems.remove(0))?);
            Ok(Qualifier::BinGenerate {
                strict: false,
                pattern,
                expr,
                anno,
            })
        }
        "b_generate_strict" => {
            let mut elems = untagged(term, 4, "b_generate_strict")?;
            let anno = decode_anno(elems.remove(0))?;
            let pattern = Box::new(parse_expr(elems.remove(0))?);
            let expr = Box::new(parse_expr(elems.remove(0))?);
            Ok(Qualifier::BinGenerate {
                strict: true,
                pattern,
                expr,
                anno,
            })
        }
        "m_generate" => {
            let mut elems = untagged(term, 4, "m_generate")?;
            let anno = decode_anno(elems.remove(0))?;
            let map_field = elems.remove(0);
            let expr = Box::new(parse_expr(elems.remove(0))?);
            let (key_pattern, value_pattern, _field_anno) = parse_map_field_pattern(map_field)?;
            Ok(Qualifier::MapGenerate {
                strict: false,
                key_pattern,
                value_pattern,
                expr,
                anno,
            })
        }
        "m_generate_strict" => {
            let mut elems = untagged(term, 4, "m_generate_strict")?;
            let anno = decode_anno(elems.remove(0))?;
            let map_field = elems.remove(0);
            let expr = Box::new(parse_expr(elems.remove(0))?);
            let (key_pattern, value_pattern, _field_anno) = parse_map_field_pattern(map_field)?;
            Ok(Qualifier::MapGenerate {
                strict: true,
                key_pattern,
                value_pattern,
                expr,
                anno,
            })
        }
        "zip" => {
            let mut elems = untagged(term, 3, "zip")?;
            let anno = decode_anno(elems.remove(0))?;
            let sub_terms = expect_list_proper(elems.remove(0))?;
            let qualifiers = sub_terms
                .into_iter()
                .map(parse_qualifier)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Qualifier::Zip { qualifiers, anno })
        }
        _ => {
            // Any other tagged tuple is a filter expression. Borrow
            // the inner expression's anno (the `Filter` wrapper has
            // none of its own in absform).
            let expr = parse_expr(term)?;
            let anno = expr.anno().clone();
            Ok(Qualifier::Filter {
                expr: Box::new(expr),
                anno,
            })
        }
    }
}

/// Parse a `{map_field_exact, ANNO, KeyPattern, ValuePattern}` into
/// `(Box<Expr>, Box<Expr>, Anno)`.
fn parse_map_field_pattern(term: Term) -> Result<(Box<Expr>, Box<Expr>, Anno), ParseError> {
    let mut elems = untagged(term, 4, "map_field_exact")?;
    let anno = decode_anno(elems.remove(0))?;
    let key = Box::new(parse_expr(elems.remove(0))?);
    let value = Box::new(parse_expr(elems.remove(0))?);
    Ok((key, value, anno))
}

// ---------------------------------------------------------------------------
// Utility: strip the tag from a tagged tuple and return remaining elements.
//
// `expect_tuple_arity` checks exact arity but does NOT strip the tag.
// We call it for the shape check, then manually remove element 0 (the tag)
// only after the check passes.
// ---------------------------------------------------------------------------

/// Strip the tag atom from a tagged tuple and return the remaining elements.
/// `total_arity` includes the tag.
fn untagged(term: Term, total_arity: usize, form: &'static str) -> Result<Vec<Term>, ParseError> {
    match term {
        Term::Tuple(mut elems) => {
            if elems.len() != total_arity {
                return Err(ParseError::WrongArity {
                    expected: total_arity,
                    got: elems.len(),
                    form,
                });
            }
            elems.remove(0); // consume the tag
            Ok(elems)
        }
        other => Err(ParseError::ExpectedTuple {
            got: describe(&other),
        }),
    }
}
