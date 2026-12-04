//! `from_term`: decode a `erly_etf::Term` into a typed [`Module`].
//!
//! Each cerl record encodes as a tuple whose first element is the record tag
//! atom and whose remaining elements are the record fields in definition order
//! (per the ETF encoding of Erlang records -- `{Tag, Field1, Field2, ...}`).
//! This matches `core_parse.hrl` field order exactly.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::core_erlang::error::CoreErlangError;
use crate::core_erlang::types::{
    Anno, CAlias, CApply, CBinary, CBitstr, CCall, CCase, CCatch, CClause, CCons, CFun, CLet,
    CLetrec, CLiteral, CMap, CMapPair, COpaque, CPrimop, CReceive, CRecord, CRecordPair, CSeq,
    CTry, CTuple, CValues, CVar, Cerl, FunctionName, Module, VarName,
};
use crate::erl_ast::expect_integer_i64;
use crate::nesting::{MAX_NESTING_DEPTH, Nesting};

type Result<T> = std::result::Result<T, CoreErlangError>;

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Decode a [`erly_etf::Term`] into a typed [`Module`].
///
/// The input must be a tuple `{c_module, Anno, Name, Exports, Attrs, Defs}`
/// as produced by `compile:forms(Forms, [to_core, binary])` and then
/// encoded via `term_to_binary/1`.
pub(crate) fn from_term(term: &Term) -> Result<Module> {
    let tuple = as_tuple(term).ok_or(CoreErlangError::NotCoreModule)?;

    // c_module encodes as a 6-tuple: {c_module, Anno, Name, Exports, Attrs, Defs}
    if tuple.len() != 6 {
        return Err(CoreErlangError::NotCoreModule);
    }

    match &tuple[0] {
        Term::Atom(a) if a.as_str() == "c_module" => {}
        _ => return Err(CoreErlangError::NotCoreModule),
    }

    let anno = decode_anno(&tuple[1], "c_module")?;

    // Name is a c_literal wrapping an atom.
    let name = decode_module_name(&tuple[2])?;

    let exports = decode_exports(&tuple[3])?;
    let attrs = decode_attrs(&tuple[4])?;
    let defs = decode_defs(&tuple[5])?;

    Ok(Module {
        anno,
        name,
        exports,
        attrs,
        defs,
    })
}

// ---------------------------------------------------------------------------
// Module-level decoders
// ---------------------------------------------------------------------------

/// The module name is encoded as a `c_literal` whose `val` is an atom.
fn decode_module_name(term: &Term) -> Result<Atom> {
    let tuple = as_tuple(term).ok_or_else(|| not_literal_atom(term))?;
    if tuple.len() != 3 {
        return Err(not_literal_atom(term));
    }
    match &tuple[0] {
        Term::Atom(a) if a.as_str() == "c_literal" => {}
        _ => return Err(not_literal_atom(term)),
    }
    // c_literal: {c_literal, Anno, Val}. The annotation is checked and
    // dropped: the typed tree keeps only the name atom.
    decode_anno(&tuple[1], "c_literal")?;
    match &tuple[2] {
        Term::Atom(a) => Ok(a.clone()),
        // Describe the rejected value slot, not the wrapper tuple: the
        // interesting term is the name position's content.
        _ => Err(not_literal_atom(&tuple[2])),
    }
}

/// A `NotLiteralAtom` carrying the rejected term's top-level shape.
fn not_literal_atom(term: &Term) -> CoreErlangError {
    CoreErlangError::NotLiteralAtom {
        got: erly_etf::describe_term(term),
    }
}

/// Exports: a list of c_var nodes each carrying a {Name, Arity} fname.
fn decode_exports(term: &Term) -> Result<Vec<FunctionName>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_module.exports",
        detail: "expected a proper list".to_string(),
    })?;

    items.into_iter().map(decode_fname_var).collect()
}

/// A c_var whose name is a `{Atom, Integer}` fname tuple.
fn decode_fname_var(term: &Term) -> Result<FunctionName> {
    let tuple = as_tuple(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_var(fname)",
        detail: "expected a tuple".to_string(),
    })?;

    // c_var: {c_var, Anno, Name}
    if tuple.len() != 3 {
        return Err(CoreErlangError::BadShape {
            node: "c_var(fname)",
            detail: format!("expected 3-tuple, got {}-tuple", tuple.len()),
        });
    }
    match &tuple[0] {
        Term::Atom(a) if a.as_str() == "c_var" => {}
        _ => {
            return Err(CoreErlangError::BadShape {
                node: "c_var(fname)",
                detail: "tag is not c_var".to_string(),
            });
        }
    }
    // The annotation is checked and dropped: `FunctionName` keeps only
    // the name and arity.
    decode_anno(&tuple[1], "c_var(fname)")?;

    decode_fname_from_var_name(&tuple[2])
}

/// Extract a FunctionName from a `{Atom, Integer}` term (the c_fname shape).
fn decode_fname_from_var_name(term: &Term) -> Result<FunctionName> {
    let tuple = as_tuple(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_fname",
        detail: "var name is not a {Name, Arity} tuple".to_string(),
    })?;

    if tuple.len() != 2 {
        return Err(CoreErlangError::BadShape {
            node: "c_fname",
            detail: format!("expected 2-tuple, got {}-tuple", tuple.len()),
        });
    }

    let name = match &tuple[0] {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(CoreErlangError::BadShape {
                node: "c_fname",
                detail: "first element must be an atom".to_string(),
            });
        }
    };

    let arity = term_to_u32(&tuple[1]).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_fname",
        detail: format!("arity must be an integer in 0..={}", u32::MAX),
    })?;

    Ok(FunctionName { name, arity })
}

/// Attrs: a list of `{c_literal(atom), c_literal(any)}` pairs.
fn decode_attrs(term: &Term) -> Result<Vec<(Atom, Cerl)>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_module.attrs",
        detail: "expected a proper list".to_string(),
    })?;

    items
        .into_iter()
        .map(|item| {
            let pair = as_tuple(item).ok_or_else(|| CoreErlangError::BadShape {
                node: "c_module.attrs entry",
                detail: "expected a 2-tuple".to_string(),
            })?;
            if pair.len() != 2 {
                return Err(CoreErlangError::BadShape {
                    node: "c_module.attrs entry",
                    detail: format!("expected 2-tuple, got {}-tuple", pair.len()),
                });
            }
            let key = decode_module_name(&pair[0])?;
            let val = decode_role(&pair[1], "c_module.attrs value", "c_literal", is_literal)?;
            Ok((key, val))
        })
        .collect()
}

/// Defs: a list of `{c_var(fname), c_fun}` pairs.
fn decode_defs(term: &Term) -> Result<Vec<(FunctionName, Cerl)>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_module.defs",
        detail: "expected a proper list".to_string(),
    })?;

    items
        .into_iter()
        .map(|item| {
            let pair = as_tuple(item).ok_or_else(|| CoreErlangError::BadShape {
                node: "c_module.defs entry",
                detail: "expected a 2-tuple".to_string(),
            })?;
            if pair.len() != 2 {
                return Err(CoreErlangError::BadShape {
                    node: "c_module.defs entry",
                    detail: format!("expected 2-tuple, got {}-tuple", pair.len()),
                });
            }
            let fname = decode_fname_var(&pair[0])?;
            let fun = decode_role(&pair[1], "c_module.defs value", "c_fun", is_fun)?;
            Ok((fname, fun))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Central cerl node decoder
// ---------------------------------------------------------------------------

/// Decode a cerl node from its ETF tuple encoding.
///
/// Every cerl record encodes as `{Tag, Anno, Field1, ...}` where `Tag` is
/// the record-name atom and fields appear in the HRL definition order.
///
/// Each call is one level of [`MAX_NESTING_DEPTH`]; a deeper input returns
/// [`CoreErlangError::NestingTooDeep`].
pub(crate) fn decode_cerl(term: &Term) -> Result<Cerl> {
    let _level = Nesting::enter().ok_or(CoreErlangError::NestingTooDeep {
        limit: MAX_NESTING_DEPTH,
    })?;
    let tuple = as_tuple(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "cerl",
        detail: "expected a tuple".to_string(),
    })?;

    if tuple.is_empty() {
        return Err(CoreErlangError::BadShape {
            node: "cerl",
            detail: "empty tuple is not a cerl node".to_string(),
        });
    }

    let tag = match &tuple[0] {
        Term::Atom(a) => a.as_str(),
        _ => {
            return Err(CoreErlangError::BadShape {
                node: "cerl",
                detail: "first element is not an atom tag".to_string(),
            });
        }
    };

    match tag {
        "c_alias" => decode_c_alias(tuple),
        "c_apply" => decode_c_apply(tuple),
        "c_binary" => decode_c_binary(tuple),
        "c_bitstr" => decode_c_bitstr(tuple).map(Cerl::Bitstr),
        "c_call" => decode_c_call(tuple),
        "c_case" => decode_c_case(tuple),
        "c_catch" => decode_c_catch(tuple),
        "c_clause" => decode_c_clause(tuple),
        "c_cons" => decode_c_cons(tuple),
        "c_fun" => decode_c_fun(tuple),
        "c_let" => decode_c_let(tuple),
        "c_letrec" => decode_c_letrec(tuple),
        "c_literal" => decode_c_literal(tuple),
        "c_map" => decode_c_map(tuple),
        "c_map_pair" => decode_c_map_pair(tuple),
        "c_opaque" => decode_c_opaque(tuple),
        "c_primop" => decode_c_primop(tuple),
        "c_receive" => decode_c_receive(tuple),
        "c_record" => decode_c_record(tuple),
        "c_record_pair" => decode_c_record_pair(tuple),
        "c_seq" => decode_c_seq(tuple),
        "c_try" => decode_c_try(tuple),
        "c_tuple" => decode_c_tuple(tuple),
        "c_values" => decode_c_values(tuple),
        "c_var" => decode_c_var(tuple),
        other => Err(CoreErlangError::BadShape {
            node: "cerl",
            detail: format!("unknown cerl tag: {other}"),
        }),
    }
}

// ---------------------------------------------------------------------------
// Per-record decoders
// ---------------------------------------------------------------------------

/// Check that a `tag` record tuple has `expected_len` elements and decode
/// its annotation (element 1). Callers read the remaining fields from
/// `tuple` directly.
fn check_and_anno(tuple: &[Term], tag: &'static str, expected_len: usize) -> Result<Anno> {
    if tuple.len() != expected_len {
        return Err(CoreErlangError::BadShape {
            node: tag,
            detail: format!("expected {expected_len}-tuple, got {}-tuple", tuple.len()),
        });
    }
    decode_anno(&tuple[1], tag)
}

/// Decode a child whose field `core_parse.hrl` types as one record kind
/// (`expected`), rejecting a well-formed node of any other kind.
fn decode_role(
    term: &Term,
    field: &'static str,
    expected: &str,
    is_role: fn(&Cerl) -> bool,
) -> Result<Cerl> {
    let node = decode_cerl(term)?;
    if is_role(&node) {
        Ok(node)
    } else {
        Err(CoreErlangError::BadShape {
            node: field,
            detail: format!("expected a {expected} node"),
        })
    }
}

fn is_fun(node: &Cerl) -> bool {
    matches!(node, Cerl::Fun(_))
}

fn is_literal(node: &Cerl) -> bool {
    matches!(node, Cerl::Literal(_))
}

fn is_var(node: &Cerl) -> bool {
    matches!(node, Cerl::Var(_))
}

/// A map base. `core_parse.hrl` declares a variable or literal, but the
/// compiler also emits a nested map as the base of a chained update.
fn is_map_base(node: &Cerl) -> bool {
    is_var(node) || is_literal(node) || matches!(node, Cerl::Map(_))
}

/// A record base: a variable or literal, or a nested record expression.
fn is_record_base(node: &Cerl) -> bool {
    is_var(node) || is_literal(node) || matches!(node, Cerl::Record(_))
}

fn is_map_pair(node: &Cerl) -> bool {
    matches!(node, Cerl::MapPair(_))
}

fn is_record_pair(node: &Cerl) -> bool {
    matches!(node, Cerl::RecordPair(_))
}

/// `assoc` or `exact`, the two operators `core_parse.hrl` allows on a map pair.
fn is_map_pair_op(node: &Cerl) -> bool {
    matches!(
        node,
        Cerl::Literal(CLiteral { val: Term::Atom(a), .. })
            if matches!(a.as_str(), "assoc" | "exact")
    )
}

/// Decode a proper list of `c_clause` nodes (the clauses of a `case` or
/// `receive`).
fn decode_clause_list(term: &Term, field: &'static str) -> Result<Vec<Cerl>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: field,
        detail: "expected a proper list".to_string(),
    })?;
    items
        .into_iter()
        .map(|item| {
            decode_role(item, field, "c_clause", |node| {
                matches!(node, Cerl::Clause(_))
            })
        })
        .collect()
}

/// `#c_alias{anno, var, pat}` -> 4-tuple {c_alias, Anno, Var, Pat}
fn decode_c_alias(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_alias", 4)?;
    let var = decode_role(&tuple[2], "c_alias.var", "c_var", is_var).map(Box::new)?;
    let pat = decode_cerl(&tuple[3]).map(Box::new)?;
    Ok(Cerl::Alias(CAlias { anno, var, pat }))
}

/// `#c_apply{anno, op, args}` -> 4-tuple {c_apply, Anno, Op, Args}
fn decode_c_apply(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_apply", 4)?;
    let op = decode_cerl(&tuple[2]).map(Box::new)?;
    let args = decode_cerl_list(&tuple[3], "c_apply.args")?;
    Ok(Cerl::Apply(CApply { anno, op, args }))
}

/// `#c_binary{anno, segments}` -> 3-tuple {c_binary, Anno, Segments}
fn decode_c_binary(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_binary", 3)?;
    let segs = decode_bitstr_list(&tuple[2])?;
    Ok(Cerl::Binary(CBinary {
        anno,
        segments: segs,
    }))
}

/// `#c_bitstr{anno, val, size, unit, type, flags}` -> 7-tuple
fn decode_c_bitstr(tuple: &[Term]) -> Result<CBitstr> {
    if tuple.len() != 7 {
        return Err(CoreErlangError::BadShape {
            node: "c_bitstr",
            detail: format!("expected 7-tuple, got {}-tuple", tuple.len()),
        });
    }
    let anno = decode_anno(&tuple[1], "c_bitstr")?;
    let val = decode_cerl(&tuple[2]).map(Box::new)?;
    let size = decode_cerl(&tuple[3]).map(Box::new)?;
    let unit = decode_cerl(&tuple[4]).map(Box::new)?;
    let type_ = decode_cerl(&tuple[5]).map(Box::new)?;
    let flags = decode_cerl(&tuple[6]).map(Box::new)?;
    Ok(CBitstr {
        anno,
        val,
        size,
        unit,
        type_,
        flags,
    })
}

/// `#c_call{anno, module, name, args}` -> 5-tuple {c_call, Anno, Mod, Name, Args}
fn decode_c_call(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_call", 5)?;
    let module = decode_cerl(&tuple[2]).map(Box::new)?;
    let name = decode_cerl(&tuple[3]).map(Box::new)?;
    let args = decode_cerl_list(&tuple[4], "c_call.args")?;
    Ok(Cerl::Call(CCall {
        anno,
        module,
        name,
        args,
    }))
}

/// `#c_case{anno, arg, clauses}` -> 4-tuple {c_case, Anno, Arg, Clauses}
fn decode_c_case(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_case", 4)?;
    let arg = decode_cerl(&tuple[2]).map(Box::new)?;
    let clauses = decode_clause_list(&tuple[3], "c_case.clauses")?;
    Ok(Cerl::Case(CCase { anno, arg, clauses }))
}

/// `#c_catch{anno, body}` -> 3-tuple {c_catch, Anno, Body}
fn decode_c_catch(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_catch", 3)?;
    let body = decode_cerl(&tuple[2]).map(Box::new)?;
    Ok(Cerl::Catch(CCatch { anno, body }))
}

/// `#c_clause{anno, pats, guard, body}` -> 5-tuple {c_clause, Anno, Pats, Guard, Body}
fn decode_c_clause(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_clause", 5)?;
    let pats = decode_cerl_list(&tuple[2], "c_clause.pats")?;
    let guard = decode_cerl(&tuple[3]).map(Box::new)?;
    let body = decode_cerl(&tuple[4]).map(Box::new)?;
    Ok(Cerl::Clause(CClause {
        anno,
        pats,
        guard,
        body,
    }))
}

/// `#c_cons{anno, hd, tl}` -> 4-tuple {c_cons, Anno, Hd, Tl}
fn decode_c_cons(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_cons", 4)?;
    let hd = decode_cerl(&tuple[2]).map(Box::new)?;
    let tl = decode_cerl(&tuple[3]).map(Box::new)?;
    Ok(Cerl::Cons(CCons { anno, hd, tl }))
}

/// `#c_fun{anno, vars, body}` -> 4-tuple {c_fun, Anno, Vars, Body}
fn decode_c_fun(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_fun", 4)?;
    let vars = decode_role_list(&tuple[2], "c_fun.vars", "c_var", is_var)?;
    let body = decode_cerl(&tuple[3]).map(Box::new)?;
    Ok(Cerl::Fun(CFun { anno, vars, body }))
}

/// `#c_let{anno, vars, arg, body}` -> 5-tuple {c_let, Anno, Vars, Arg, Body}
fn decode_c_let(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_let", 5)?;
    let vars = decode_role_list(&tuple[2], "c_let.vars", "c_var", is_var)?;
    let arg = decode_cerl(&tuple[3]).map(Box::new)?;
    let body = decode_cerl(&tuple[4]).map(Box::new)?;
    Ok(Cerl::Let(CLet {
        anno,
        vars,
        arg,
        body,
    }))
}

/// `#c_letrec{anno, defs, body}` -> 4-tuple {c_letrec, Anno, Defs, Body}
fn decode_c_letrec(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_letrec", 4)?;
    let defs = decode_letrec_defs(&tuple[2])?;
    let body = decode_cerl(&tuple[3]).map(Box::new)?;
    Ok(Cerl::Letrec(CLetrec { anno, defs, body }))
}

/// `#c_literal{anno, val}` -> 3-tuple {c_literal, Anno, Val}
fn decode_c_literal(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_literal", 3)?;
    let val = tuple[2].clone();
    Ok(Cerl::Literal(CLiteral { anno, val }))
}

/// `#c_map{anno, arg, es, is_pat}` -> 5-tuple {c_map, Anno, Arg, Es, IsPat}
fn decode_c_map(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_map", 5)?;
    let arg = decode_role(
        &tuple[2],
        "c_map.arg",
        "c_var, c_literal or c_map",
        is_map_base,
    )
    .map(Box::new)?;
    let es = decode_role_list(&tuple[3], "c_map.es", "c_map_pair", is_map_pair)?;
    let is_pat = decode_bool(&tuple[4], "is_pat")?;
    Ok(Cerl::Map(CMap {
        anno,
        arg,
        es,
        is_pat,
    }))
}

/// `#c_map_pair{anno, op, key, val}` -> 5-tuple {c_map_pair, Anno, Op, Key, Val}
fn decode_c_map_pair(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_map_pair", 5)?;
    let op = decode_role(
        &tuple[2],
        "c_map_pair.op",
        "c_literal 'assoc' or 'exact'",
        is_map_pair_op,
    )
    .map(Box::new)?;
    let key = decode_cerl(&tuple[3]).map(Box::new)?;
    let val = decode_cerl(&tuple[4]).map(Box::new)?;
    Ok(Cerl::MapPair(CMapPair { anno, op, key, val }))
}

/// `#c_opaque{anno, val}` -> 3-tuple {c_opaque, Anno, Val}
fn decode_c_opaque(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_opaque", 3)?;
    let val = tuple[2].clone();
    Ok(Cerl::Opaque(COpaque { anno, val }))
}

/// `#c_primop{anno, name, args}` -> 4-tuple {c_primop, Anno, Name, Args}
fn decode_c_primop(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_primop", 4)?;
    // `core_parse.hrl` and core_lint pin the name to an atom literal.
    let name = decode_role(&tuple[2], "c_primop.name", "c_literal atom", |node| {
        matches!(
            node,
            Cerl::Literal(CLiteral {
                val: Term::Atom(_),
                ..
            })
        )
    })
    .map(Box::new)?;
    let args = decode_cerl_list(&tuple[3], "c_primop.args")?;
    Ok(Cerl::Primop(CPrimop { anno, name, args }))
}

/// `#c_receive{anno, clauses, timeout, action}` -> 5-tuple
fn decode_c_receive(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_receive", 5)?;
    let clauses = decode_clause_list(&tuple[2], "c_receive.clauses")?;
    let timeout = decode_cerl(&tuple[3]).map(Box::new)?;
    let action = decode_cerl(&tuple[4]).map(Box::new)?;
    Ok(Cerl::Receive(CReceive {
        anno,
        clauses,
        timeout,
        action,
    }))
}

/// `#c_record{anno, arg, id, es}` -> 5-tuple {c_record, Anno, Arg, Id, Es}
fn decode_c_record(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_record", 5)?;
    let arg = decode_role(
        &tuple[2],
        "c_record.arg",
        "c_var, c_literal or c_record",
        is_record_base,
    )
    .map(Box::new)?;
    let id = decode_role(&tuple[3], "c_record.id", "c_literal", is_literal).map(Box::new)?;
    let es = decode_role_list(&tuple[4], "c_record.es", "c_record_pair", is_record_pair)?;
    Ok(Cerl::Record(CRecord { anno, arg, id, es }))
}

/// `#c_record_pair{anno, key, val}` -> 4-tuple {c_record_pair, Anno, Key, Val}
fn decode_c_record_pair(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_record_pair", 4)?;
    let key = decode_role(&tuple[2], "c_record_pair.key", "c_literal", is_literal).map(Box::new)?;
    let val = decode_cerl(&tuple[3]).map(Box::new)?;
    Ok(Cerl::RecordPair(CRecordPair { anno, key, val }))
}

/// `#c_seq{anno, arg, body}` -> 4-tuple {c_seq, Anno, Arg, Body}
fn decode_c_seq(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_seq", 4)?;
    let arg = decode_cerl(&tuple[2]).map(Box::new)?;
    let body = decode_cerl(&tuple[3]).map(Box::new)?;
    Ok(Cerl::Seq(CSeq { anno, arg, body }))
}

/// `#c_try{anno, arg, vars, body, evars, handler}` -> 7-tuple
fn decode_c_try(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_try", 7)?;
    let arg = decode_cerl(&tuple[2]).map(Box::new)?;
    let vars = decode_role_list(&tuple[3], "c_try.vars", "c_var", is_var)?;
    let body = decode_cerl(&tuple[4]).map(Box::new)?;
    let evars = decode_role_list(&tuple[5], "c_try.evars", "c_var", is_var)?;
    // core_lint accepts three binders (class, reason, stacktrace); the
    // compiler also emits two for a guard wrapped in try/catch.
    if !matches!(evars.len(), 2 | 3) {
        return Err(CoreErlangError::BadShape {
            node: "c_try.evars",
            detail: format!("expected 2 or 3 exception variables, got {}", evars.len()),
        });
    }
    let handler = decode_cerl(&tuple[6]).map(Box::new)?;
    Ok(Cerl::Try(CTry {
        anno,
        arg,
        vars,
        body,
        evars,
        handler,
    }))
}

/// `#c_tuple{anno, es}` -> 3-tuple {c_tuple, Anno, Es}
fn decode_c_tuple(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_tuple", 3)?;
    let es = decode_cerl_list(&tuple[2], "c_tuple.es")?;
    Ok(Cerl::Tuple(CTuple { anno, es }))
}

/// `#c_values{anno, es}` -> 3-tuple {c_values, Anno, Es}
fn decode_c_values(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_values", 3)?;
    let es = decode_cerl_list(&tuple[2], "c_values.es")?;
    Ok(Cerl::Values(CValues { anno, es }))
}

/// `#c_var{anno, name}` -> 3-tuple {c_var, Anno, Name}
fn decode_c_var(tuple: &[Term]) -> Result<Cerl> {
    let anno = check_and_anno(tuple, "c_var", 3)?;
    let name = decode_var_name(&tuple[2])?;
    Ok(Cerl::Var(CVar { anno, name }))
}

// ---------------------------------------------------------------------------
// VarName decoder
// ---------------------------------------------------------------------------

fn decode_var_name(term: &Term) -> Result<VarName> {
    match term {
        Term::Atom(a) => Ok(VarName::Atom(a.clone())),
        Term::SmallInteger(n) => Ok(VarName::Integer(i64::from(*n))),
        Term::Integer(n) => Ok(VarName::Integer(i64::from(*n))),
        // `VarName::Integer` is the one spelling of every id that fits i64.
        Term::BigInt(b) => Ok(match expect_integer_i64(term, "c_var.name") {
            Ok(n) => VarName::Integer(n),
            Err(_) => VarName::BigInt(b.clone()),
        }),
        Term::Tuple(elems) if elems.len() == 2 => {
            // {Atom, Integer} -- c_fname shape.
            let fname = decode_fname_from_var_name(term)?;
            Ok(VarName::FunctionName(fname))
        }
        _ => Err(CoreErlangError::BadShape {
            node: "c_var.name",
            detail: "expected atom, integer, bigint, or {atom, integer} tuple".to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// Annotation decoder
// ---------------------------------------------------------------------------

/// Decode the annotation list of a `node` record. cerl annotations are
/// always proper lists.
fn decode_anno(term: &Term, node: &'static str) -> Result<Anno> {
    match term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(CoreErlangError::BadShape {
                    node,
                    detail: "annotation list is improper".to_string(),
                });
            }
            Ok(elements.clone())
        }
        _ => Err(CoreErlangError::BadShape {
            node,
            detail: "annotation is not a list".to_string(),
        }),
    }
}

// ---------------------------------------------------------------------------
// List decoders
// ---------------------------------------------------------------------------

/// Decode a proper list of cerl nodes.
fn decode_cerl_list(term: &Term, field: &'static str) -> Result<Vec<Cerl>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: field,
        detail: "expected a proper list".to_string(),
    })?;
    items.into_iter().map(decode_cerl).collect()
}

/// Decode a proper list whose every element must satisfy `is_role`.
fn decode_role_list(
    term: &Term,
    field: &'static str,
    expected: &str,
    is_role: fn(&Cerl) -> bool,
) -> Result<Vec<Cerl>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: field,
        detail: "expected a proper list".to_string(),
    })?;
    items
        .into_iter()
        .map(|item| decode_role(item, field, expected, is_role))
        .collect()
}

/// Decode a proper list of c_bitstr records.
fn decode_bitstr_list(term: &Term) -> Result<Vec<CBitstr>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_binary.segments",
        detail: "expected a proper list".to_string(),
    })?;
    items
        .into_iter()
        .map(|t| {
            let tuple = as_tuple(t).ok_or_else(|| CoreErlangError::BadShape {
                node: "c_bitstr",
                detail: "expected a tuple".to_string(),
            })?;
            // The record tag identifies the segment kind; an arity-7
            // tuple of another kind is not a binary segment.
            match tuple.first() {
                Some(Term::Atom(a)) if a.as_str() == "c_bitstr" => {}
                _ => {
                    return Err(CoreErlangError::BadShape {
                        node: "c_binary.segments",
                        detail: "expected a c_bitstr record".to_string(),
                    });
                }
            }
            decode_c_bitstr(tuple)
        })
        .collect()
}

/// Decode letrec defs: a list of `{c_var(fname), c_fun}` pairs.
fn decode_letrec_defs(term: &Term) -> Result<Vec<(Cerl, Cerl)>> {
    let items = as_proper_list(term).ok_or_else(|| CoreErlangError::BadShape {
        node: "c_letrec.defs",
        detail: "expected a proper list".to_string(),
    })?;
    items
        .into_iter()
        .map(|item| {
            let pair = as_tuple(item).ok_or_else(|| CoreErlangError::BadShape {
                node: "c_letrec.defs entry",
                detail: "expected a 2-tuple".to_string(),
            })?;
            if pair.len() != 2 {
                return Err(CoreErlangError::BadShape {
                    node: "c_letrec.defs entry",
                    detail: format!("expected 2-tuple, got {}-tuple", pair.len()),
                });
            }
            let key = decode_role(&pair[0], "c_letrec.defs name", "c_var(fname)", |node| {
                matches!(
                    node,
                    Cerl::Var(CVar {
                        name: VarName::FunctionName(_),
                        ..
                    })
                )
            })?;
            let val = decode_role(&pair[1], "c_letrec.defs value", "c_fun", is_fun)?;
            Ok((key, val))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

/// Decode a boolean from an atom term.
///
/// Returns `Err(NotBoolean)` for any non-atom or non-boolean atom.
fn decode_bool(term: &Term, field: &'static str) -> Result<bool> {
    match term {
        Term::Atom(a) if a.as_str() == "true" => Ok(true),
        Term::Atom(a) if a.as_str() == "false" => Ok(false),
        _ => Err(CoreErlangError::NotBoolean { field }),
    }
}

/// Convert a term to u32 (for arities).
fn term_to_u32(term: &Term) -> Option<u32> {
    expect_integer_i64(term, "arity")
        .ok()
        .and_then(|n| u32::try_from(n).ok())
}

/// Return the elements of a proper list, or None for improper/non-list.
fn as_proper_list(term: &Term) -> Option<Vec<&Term>> {
    match term {
        Term::Nil => Some(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            Some(elements.iter().collect())
        }
        _ => None,
    }
}

/// Return the elements of a tuple, or None for non-tuples.
fn as_tuple(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Tuple(elems) => Some(elems.as_slice()),
        _ => None,
    }
}
