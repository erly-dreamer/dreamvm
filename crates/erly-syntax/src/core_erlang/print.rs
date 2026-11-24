//! Pretty-printer for Core Erlang.
//!
//! The layout matches OTP's `core_pp.erl` `format/1` in clean mode (which
//! strips most line-number annotations from the output) best-effort, for
//! human inspection; textual byte-for-byte identity with `core_pp` output
//! is not guaranteed across OTP versions.
//!
//! The tokens are held to OTP acceptance: a rendered module scans,
//! parses and compiles through `core_scan` / `core_parse` /
//! `compile:forms(_, [from_core, binary])`, which is what
//! `tests/round_trip_realotp.rs` asserts over the oracle corpus. Atom
//! quoting (`core_atom/1`) and float literals (`float_to_list/1`) are
//! byte-exact for that reason.

use std::fmt::Write as _;

use erly_etf::Term;

use crate::core_erlang::types::{
    Anno, CAlias, CApply, CBinary, CBitstr, CCall, CCase, CCatch, CClause, CCons, CFun, CLet,
    CLetrec, CLiteral, CMap, CMapPair, COpaque, CPrimop, CReceive, CRecord, CRecordPair, CSeq,
    CTry, CTuple, CValues, CVar, Cerl, FunctionName, Module, VarName,
};

// ---------------------------------------------------------------------------
// Context (indentation)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Ctxt {
    indent: usize,
    body_indent: usize, // = 4
    item_indent: usize, // = 2
}

impl Ctxt {
    fn new() -> Self {
        Ctxt {
            indent: 0,
            body_indent: 4,
            item_indent: 2,
        }
    }

    fn add(self, n: usize) -> Self {
        Ctxt {
            indent: self.indent + n,
            ..self
        }
    }
}

const INDENT_CHUNK: &str = "                                                                ";

fn nl_indent(out: &mut String, ctxt: Ctxt) {
    out.reserve(1 + ctxt.indent);
    out.push('\n');
    let mut remaining = ctxt.indent;
    while remaining >= INDENT_CHUNK.len() {
        out.push_str(INDENT_CHUNK);
        remaining -= INDENT_CHUNK.len();
    }
    out.push_str(&INDENT_CHUNK[..remaining]);
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Render a [`Module`] as Core Erlang source text.
///
/// The layout matches OTP's `core_pp.erl` clean-mode formatting
/// best-effort: indentation, `%% Line N` comments and string-literal
/// rendering diverge, and byte-for-byte identity with `core_pp` output
/// is not guaranteed across OTP versions.
///
/// The tokens are held to a stricter bar, because they decide whether
/// the output is Core Erlang at all: every module in the crate's oracle
/// corpus, rendered and pushed through `core_scan:string/1`,
/// `core_parse:parse/1` and `compile:forms(_, [from_core, binary])`,
/// compiles. Atom quoting and float literals are byte-exact against
/// `core_atom/1` and `float_to_list/1`. See
/// `tests/round_trip_realotp.rs`.
pub fn render(module: &Module) -> String {
    let mut out = String::new();
    let ctxt = Ctxt::new();
    format_module(module, &mut out, ctxt);
    out
}

// ---------------------------------------------------------------------------
// Module formatter
// ---------------------------------------------------------------------------

fn format_module(module: &Module, out: &mut String, ctxt: Ctxt) {
    // Maybe wrap in annotation.
    if !module.anno.is_empty() {
        let anno = module.anno.clone();
        out.push_str("( ");
        format_module_inner(module, out, ctxt.add(2));
        nl_indent(out, ctxt.add(2));
        out.push_str("-| ");
        format_anno_list(&anno, out, ctxt.add(5));
        out.push_str(" )");
    } else {
        format_module_inner(module, out, ctxt);
    }
}

fn format_module_inner(module: &Module, out: &mut String, ctxt: Ctxt) {
    // module Name
    out.push_str("module ");
    push_atom_name(out, module.name.as_str());

    // Compute width of "module Name" for aligning exports.
    let mod_prefix_width = "module ".len() + atom_display_len(module.name.as_str());

    // [Exports]
    out.push_str(" [");
    let export_ctxt = ctxt.add(mod_prefix_width + 2);
    format_vseq_fnames(&module.exports, out, export_ctxt);
    out.push(']');

    nl_indent(out, ctxt);
    out.push_str("    attributes [");
    let attr_ctxt = ctxt.add(16);
    format_vseq_attrs(&module.attrs, out, attr_ctxt);
    out.push(']');

    nl_indent(out, ctxt);
    format_defs(&module.defs, out, ctxt);

    nl_indent(out, ctxt);
    out.push_str("end");
}

fn format_vseq_fnames(fnames: &[FunctionName], out: &mut String, ctxt: Ctxt) {
    let mut first = true;
    for fname in fnames {
        if !first {
            out.push(',');
            nl_indent(out, ctxt);
        }
        first = false;
        format_fname(fname, out);
    }
}

fn format_fname(fname: &FunctionName, out: &mut String) {
    push_atom_name(out, fname.name.as_str());
    out.push('/');
    out.push_str(&fname.arity.to_string());
}

fn format_vseq_attrs(attrs: &[(erly_symbols::Atom, Cerl)], out: &mut String, ctxt: Ctxt) {
    let mut first = true;
    for (key, val) in attrs {
        if !first {
            out.push(',');
            nl_indent(out, ctxt);
        }
        first = false;
        push_atom_name(out, key.as_str());
        out.push_str(" = ");
        format_cerl(val, out, ctxt);
    }
}

fn format_defs(defs: &[(FunctionName, Cerl)], out: &mut String, ctxt: Ctxt) {
    let mut first = true;
    for (fname, fun) in defs {
        if !first {
            nl_indent(out, ctxt);
        }
        first = false;
        format_fname(fname, out);
        out.push_str(" =");
        let body_ctxt = ctxt.add(ctxt.body_indent);
        nl_indent(out, body_ctxt);
        format_cerl(fun, out, body_ctxt);
    }
}

// ---------------------------------------------------------------------------
// Node formatter (dispatches on Cerl variant)
// ---------------------------------------------------------------------------

/// Strip line-only entries from an annotation list, matching OTP's
/// `core_pp:strip_line/1` (used in clean mode before deciding whether to
/// wrap a node in the `(node -| Anno)` form).
///
/// The entries stripped are:
/// - Integer scalars (line numbers): `Term::SmallInteger` / `Term::Integer`.
/// - `{Line, Col}` two-element tuples where both elements are integers.
/// - `{file, _}` two-element tuples whose first element is the atom `file`.
///
/// Everything else is kept and causes a wrap.
fn strip_line_annos(anno: &[Term]) -> impl Iterator<Item = &Term> {
    anno.iter().filter(|t| !is_line_anno_entry(t))
}

fn is_line_anno_entry(t: &Term) -> bool {
    match t {
        // Integer line number.
        Term::SmallInteger(_) | Term::Integer(_) => true,
        Term::Tuple(elems) if elems.len() == 2 => {
            let a = &elems[0];
            let b = &elems[1];
            // {Line, Col} -- both integers.
            let is_int = |x: &Term| matches!(x, Term::SmallInteger(_) | Term::Integer(_));
            if is_int(a) && is_int(b) {
                return true;
            }
            // {file, _}.
            if matches!(a, Term::Atom(atom) if atom.as_str() == "file") {
                return true;
            }
            false
        }
        _ => false,
    }
}

/// Format a cerl node, wrapping in annotation if any non-line anno remains
/// after `strip_line/1` filtering. Matches `core_pp.erl`'s `maybe_anno/3`
/// in clean mode.
fn format_cerl(node: &Cerl, out: &mut String, ctxt: Ctxt) {
    let anno = node.anno();
    let mut stripped = strip_line_annos(anno).peekable();
    if stripped.peek().is_none() {
        format_cerl_1(node, out, ctxt);
    } else {
        let inner_ctxt = ctxt.add(2);
        out.push_str("( ");
        format_cerl_1(node, out, inner_ctxt);
        nl_indent(out, inner_ctxt);
        out.push_str("-| ");
        format_anno_list_refs(stripped, out, inner_ctxt.add(3));
        out.push_str(" )");
    }
}

fn format_cerl_1(node: &Cerl, out: &mut String, ctxt: Ctxt) {
    match node {
        Cerl::Alias(n) => format_alias(n, out, ctxt),
        Cerl::Apply(n) => format_apply(n, out, ctxt),
        Cerl::Binary(n) => format_binary(n, out, ctxt),
        Cerl::Bitstr(n) => format_bitstr(n, out, ctxt),
        Cerl::Call(n) => format_call(n, out, ctxt),
        Cerl::Case(n) => format_case(n, out, ctxt),
        Cerl::Catch(n) => format_catch(n, out, ctxt),
        Cerl::Clause(n) => format_clause(n, out, ctxt),
        Cerl::Cons(n) => format_cons(n, out, ctxt),
        Cerl::Fun(n) => format_fun(n, out, ctxt),
        Cerl::Let(n) => format_let(n, out, ctxt),
        Cerl::Letrec(n) => format_letrec(n, out, ctxt),
        Cerl::Literal(n) => format_literal(n, out, ctxt),
        Cerl::Map(n) => format_map(n, out, ctxt),
        Cerl::MapPair(n) => format_map_pair(n, out, ctxt),
        Cerl::Opaque(n) => format_opaque(n, out, ctxt),
        Cerl::Primop(n) => format_primop(n, out, ctxt),
        Cerl::Receive(n) => format_receive(n, out, ctxt),
        Cerl::Record(n) => format_record(n, out, ctxt),
        Cerl::RecordPair(n) => format_record_pair(n, out, ctxt),
        Cerl::Seq(n) => format_seq(n, out, ctxt),
        Cerl::Try(n) => format_try(n, out, ctxt),
        Cerl::Tuple(n) => format_tuple(n, out, ctxt),
        Cerl::Values(n) => format_values(n, out, ctxt),
        Cerl::Var(n) => format_var(n, out),
    }
}

// ---------------------------------------------------------------------------
// Per-node formatters
// ---------------------------------------------------------------------------

fn format_alias(n: &CAlias, out: &mut String, ctxt: Ctxt) {
    // Var = Pat
    format_cerl(&n.var, out, ctxt);
    out.push_str(" = ");
    format_cerl(&n.pat, out, ctxt);
}

fn format_apply(n: &CApply, out: &mut String, ctxt: Ctxt) {
    // apply Op\n    (Args)
    // core_pp.erl: "apply ", Op, nl_indent(Ctxt2), "(", format_hseq(As), ")"
    // "apply " is 6 chars, so op is at ctxt+6, args at ctxt+4.
    let op_ctxt = ctxt.add(6);
    out.push_str("apply ");
    format_cerl(&n.op, out, op_ctxt);
    let arg_ctxt = ctxt.add(4);
    nl_indent(out, arg_ctxt);
    out.push('(');
    format_hseq(&n.args, ", ", arg_ctxt.add(1), out);
    out.push(')');
}

fn format_binary(n: &CBinary, out: &mut String, ctxt: Ctxt) {
    // #{Segs}#
    out.push_str("#{");
    let inner = ctxt.add(2);
    format_vseq_bitstrs(&n.segments, out, inner);
    out.push_str("}#");
}

fn format_bitstr(n: &CBitstr, out: &mut String, ctxt: Ctxt) {
    // #<Val>(Size,Unit,Type,Flags)
    // core_pp format_bitstr uses maybe_anno then do_format_bitstr
    let anno = &n.anno;
    let mut stripped = strip_line_annos(anno).peekable();
    if stripped.peek().is_none() {
        do_format_bitstr(n, out, ctxt);
    } else {
        let inner = ctxt.add(2);
        out.push_str("( ");
        do_format_bitstr(n, out, inner);
        nl_indent(out, inner);
        out.push_str("-| ");
        format_anno_list_refs(stripped, out, inner.add(3));
        out.push_str(" )");
    }
}

fn do_format_bitstr(n: &CBitstr, out: &mut String, ctxt: Ctxt) {
    let inner = ctxt.add(2);
    out.push_str("#<");
    format_cerl(&n.val, out, inner);
    out.push_str(">(");
    // format_hseq([S, U, T, Fs], ",", ...)
    format_cerl(&n.size, out, inner);
    out.push(',');
    format_cerl(&n.unit, out, inner);
    out.push(',');
    format_cerl(&n.type_, out, inner);
    out.push(',');
    format_cerl(&n.flags, out, inner);
    out.push(')');
}

fn format_call(n: &CCall, out: &mut String, ctxt: Ctxt) {
    // call Mod:Name\n    (Args)
    let mod_ctxt = ctxt.add(5);
    out.push_str("call ");
    format_cerl(&n.module, out, mod_ctxt);
    out.push(':');
    format_cerl(&n.name, out, mod_ctxt);
    let arg_ctxt = ctxt.add(4);
    nl_indent(out, arg_ctxt);
    out.push('(');
    format_hseq(&n.args, ", ", arg_ctxt.add(1), out);
    out.push(')');
}

fn format_case(n: &CCase, out: &mut String, ctxt: Ctxt) {
    // case Arg of\n  Clauses\nend
    let item_ctxt = ctxt.add(ctxt.item_indent);
    out.push_str("case ");
    format_cerl(&n.arg, out, ctxt.add(5));
    out.push_str(" of");
    nl_indent(out, item_ctxt);
    format_clauses(&n.clauses, out, item_ctxt);
    nl_indent(out, ctxt);
    out.push_str("end");
}

fn format_catch(n: &CCatch, out: &mut String, ctxt: Ctxt) {
    let body_ctxt = ctxt.add(ctxt.body_indent);
    out.push_str("catch");
    nl_indent(out, body_ctxt);
    format_cerl(&n.body, out, body_ctxt);
}

fn format_clause(n: &CClause, out: &mut String, ctxt: Ctxt) {
    // Pats when Guard -> Body
    // This is invoked from format_clauses which handles annotation wrapping.
    format_clause_inner(n, out, ctxt);
}

fn format_clause_inner(n: &CClause, out: &mut String, ctxt: Ctxt) {
    // <Pats> when Guard ->\n    Body
    let body_ctxt = ctxt.add(ctxt.body_indent);
    format_values_seq(&n.pats, out, ctxt);
    // Check if guard is trivial (a literal atom).
    if is_trivial_guard(&n.guard) {
        out.push_str(" when ");
        format_cerl(&n.guard, out, ctxt.add(format_values_width(&n.pats) + 6));
    } else {
        nl_indent(out, body_ctxt);
        out.push_str("when ");
        format_cerl(&n.guard, out, body_ctxt.add(2));
    }
    out.push_str(" ->");
    nl_indent(out, body_ctxt);
    format_cerl(&n.body, out, body_ctxt);
}

fn format_cons(n: &CCons, out: &mut String, ctxt: Ctxt) {
    // [Hd | Tl]  (or [Hd, ..., Tln] for literals)
    out.push('[');
    format_cerl(&n.hd, out, ctxt.add(1));
    format_list_tail(&n.tl, out, ctxt.add(1));
}

fn format_list_tail(node: &Cerl, out: &mut String, ctxt: Ctxt) {
    // If tail is c_literal{val=[]} with empty anno: just "]"
    // If tail is c_cons with empty anno: ",Hd" then recurse on tl
    // Otherwise: "|Tail]"
    match node {
        Cerl::Literal(lit) if lit.anno.is_empty() => {
            if matches!(lit.val, Term::Nil) {
                out.push(']');
                return;
            }
        }
        Cerl::Cons(cons) if cons.anno.is_empty() => {
            out.push(',');
            format_cerl(&cons.hd, out, ctxt);
            format_list_tail(&cons.tl, out, ctxt);
            return;
        }
        _ => {}
    }
    out.push('|');
    format_cerl(node, out, ctxt);
    out.push(']');
}

fn format_fun(n: &CFun, out: &mut String, ctxt: Ctxt) {
    // fun (Vars) ->\n    Body
    let body_ctxt = ctxt.add(ctxt.body_indent);
    out.push_str("fun (");
    format_hseq(&n.vars, ",", ctxt.add(5), out);
    out.push_str(") ->");
    nl_indent(out, body_ctxt);
    format_cerl(&n.body, out, body_ctxt);
}

fn format_let(n: &CLet, out: &mut String, ctxt: Ctxt) {
    // let <Vars> = Arg\nin  Body  (simple)  OR
    // let <Vars> =\n    Arg\nin  Body  (complex)
    let body_ctxt = ctxt.add(ctxt.body_indent);
    out.push_str("let ");
    format_values_seq(&n.vars, out, ctxt.add(4));
    // Check if arg is simple and anno is empty.
    if is_simple_term(&n.arg) {
        out.push_str(" = ");
        format_cerl(&n.arg, out, body_ctxt);
    } else {
        out.push_str(" =");
        nl_indent(out, body_ctxt);
        format_cerl(&n.arg, out, body_ctxt);
    }
    nl_indent(out, ctxt);
    out.push_str("in  ");
    format_cerl(&n.body, out, ctxt.add(4));
}

fn format_letrec(n: &CLetrec, out: &mut String, ctxt: Ctxt) {
    // letrec\n    Defs\nin  Body
    let body_ctxt = ctxt.add(ctxt.body_indent);
    out.push_str("letrec");
    nl_indent(out, body_ctxt);
    format_letrec_defs(&n.defs, out, body_ctxt);
    nl_indent(out, ctxt);
    out.push_str("in  ");
    format_cerl(&n.body, out, ctxt.add(4));
}

fn format_letrec_defs(defs: &[(Cerl, Cerl)], out: &mut String, ctxt: Ctxt) {
    let mut first = true;
    for (key, val) in defs {
        if !first {
            nl_indent(out, ctxt);
        }
        first = false;
        format_cerl(key, out, ctxt);
        out.push_str(" =");
        let body_ctxt = ctxt.add(ctxt.body_indent);
        nl_indent(out, body_ctxt);
        format_cerl(val, out, body_ctxt);
    }
}

fn format_literal(n: &CLiteral, out: &mut String, ctxt: Ctxt) {
    format_term_as_literal(&n.val, out, ctxt);
}

fn format_term_as_literal(val: &Term, out: &mut String, ctxt: Ctxt) {
    match val {
        Term::Nil => out.push_str("[]"),
        Term::SmallInteger(i) => out.push_str(&i.to_string()),
        Term::Integer(i) => out.push_str(&i.to_string()),
        Term::BigInt(big) => push_bigint_decimal(out, big),
        Term::Float(f) => push_core_float(out, f.value()),
        Term::Atom(a) => push_atom_name(out, a.as_str()),
        Term::List { elements, tail } => {
            // Render as c_cons chain (core_pp expands literal lists this way).
            if elements.is_empty() {
                // This shouldn't happen (would be Nil), but handle defensively.
                out.push_str("[]");
                return;
            }
            out.push('[');
            // elements[0] is hd; recurse for tail.
            format_term_as_literal(&elements[0], out, ctxt.add(1));
            // Build the tail from remaining elements + original tail.
            let tail_elems = &elements[1..];
            format_literal_list_tail(tail_elems, tail, out, ctxt.add(1));
        }
        Term::Tuple(elems) => {
            out.push('{');
            let mut first = true;
            for e in elems {
                if !first {
                    out.push(',');
                }
                first = false;
                format_term_as_literal(e, out, ctxt.add(1));
            }
            out.push('}');
        }
        Term::Binary(bytes) => {
            // Per OTP `core_pp:segs_from_bitstring/1`
            // (`lib/compiler/src/core_pp.erl` lines 580-595): each byte
            // emits as a segment with size=8, unit=1, type=integer,
            // flags=[unsigned,big]. The size element is the
            // bits-per-segment count; size=1 would interpret each
            // byte as a single bit and discard the seven high bits.
            out.push_str("#{");
            let mut first = true;
            for byte in bytes {
                if !first {
                    out.push(',');
                }
                first = false;
                write!(out, "#<{byte}>(8,1,'integer',['unsigned'|['big']])")
                    .expect("String writes are infallible");
            }
            out.push_str("}#");
        }
        Term::BitBinary(bb) => {
            // Bitstring literal: render every complete byte as an 8-bit
            // segment, then the trailing partial byte as a segment whose
            // size equals `bits_in_last_byte`. Mirrors OTP's
            // `core_pp:segs_from_bitstring/1`
            // (`lib/compiler/src/core_pp.erl` lines 580-595): each leading
            // byte is `#<H>(8,1,'integer',['unsigned'|['big']])`; the
            // tail byte is `#<I>(N,1,'integer',['unsigned'|['big']])`
            // with `I = byte >> (8 - N)`.
            let bytes = bb.bytes();
            let bits = bb.bits_in_last_byte();
            out.push_str("#{");
            let mut first = true;
            // Determine split point: when `bits == 0`, `bytes` is empty
            // (enforced by `BitBinary::new`) so there is no leading or
            // trailing byte. When `bits == 8`, every byte is complete and
            // there is no partial trailing byte. Otherwise the last byte
            // carries `bits` significant high bits.
            let (full, partial) = if bytes.is_empty() || bits == 8 {
                (bytes, None)
            } else {
                let split = bytes.len() - 1;
                (&bytes[..split], Some((bytes[split], bits)))
            };
            for byte in full {
                if !first {
                    out.push(',');
                }
                first = false;
                write!(out, "#<{byte}>(8,1,'integer',['unsigned'|['big']])")
                    .expect("String writes are infallible");
            }
            if let Some((byte, n)) = partial {
                if !first {
                    out.push(',');
                }
                let value = byte >> (8 - n);
                write!(out, "#<{value}>({n},1,'integer',['unsigned'|['big']])")
                    .expect("String writes are infallible");
            }
            out.push_str("}#");
        }
        Term::Map(pairs) => {
            // Map literals: ~{K => V, ...}~ (empty map: ~{}~)
            out.push_str("~{");
            let mut first = true;
            for (k, v) in pairs {
                if !first {
                    out.push(',');
                }
                first = false;
                format_term_as_literal(k, out, ctxt);
                out.push_str("=>");
                format_term_as_literal(v, out, ctxt);
            }
            out.push_str("}~");
        }
        // Non-printable in literal position: emit opaque comment.
        other => {
            let _ = other;
            out.push_str("'$non_literal'");
        }
    }
}

fn format_literal_list_tail(elems: &[Term], tail: &Term, out: &mut String, ctxt: Ctxt) {
    if elems.is_empty() {
        match tail {
            Term::Nil => {
                out.push(']');
            }
            other => {
                out.push('|');
                format_term_as_literal(other, out, ctxt);
                out.push(']');
            }
        }
        return;
    }
    out.push(',');
    format_term_as_literal(&elems[0], out, ctxt);
    format_literal_list_tail(&elems[1..], tail, out, ctxt);
}

fn format_map(n: &CMap, out: &mut String, ctxt: Ctxt) {
    // ~{Pairs}~  (construction, arg is empty literal map)
    // ~{Pairs|Var}~  (update, arg is a variable)
    out.push_str("~{");
    let inner = ctxt.add(1);
    format_hseq(&n.es, ",", inner, out);
    // Check if arg is c_literal{val=#{}}
    let is_empty_map = matches!(
        n.arg.as_ref(),
        Cerl::Literal(CLiteral { val: Term::Map(pairs), .. }) if pairs.is_empty()
    );
    if !is_empty_map {
        out.push('|');
        format_cerl(&n.arg, out, inner);
    }
    out.push_str("}~");
}

fn format_map_pair(n: &CMapPair, out: &mut String, ctxt: Ctxt) {
    // Key => Val  or  Key := Val
    let op_str = match n.op.as_ref() {
        Cerl::Literal(CLiteral {
            val: Term::Atom(a), ..
        }) if a.as_str() == "assoc" => "=>",
        Cerl::Literal(CLiteral {
            val: Term::Atom(a), ..
        }) if a.as_str() == "exact" => ":=",
        _ => "=>",
    };
    format_cerl(&n.key, out, ctxt);
    out.push_str(op_str);
    format_cerl(&n.val, out, ctxt);
}

fn format_opaque(n: &COpaque, out: &mut String, ctxt: Ctxt) {
    // core_pp: ["%% Opaque: ", format_1(#c_literal{val=V}, Ctxt)]
    out.push_str("%% Opaque: ");
    format_term_as_literal(&n.val, out, ctxt);
}

fn format_primop(n: &CPrimop, out: &mut String, ctxt: Ctxt) {
    // primop Name\n    (Args)
    let name_ctxt = ctxt.add(7);
    out.push_str("primop ");
    format_cerl(&n.name, out, name_ctxt);
    let arg_ctxt = ctxt.add(4);
    nl_indent(out, arg_ctxt);
    out.push('(');
    format_hseq(&n.args, ", ", arg_ctxt.add(1), out);
    out.push(')');
}

fn format_receive(n: &CReceive, out: &mut String, ctxt: Ctxt) {
    // receive\n  Clauses\nafter Timeout ->\n  Action
    let item_ctxt = ctxt.add(ctxt.item_indent);
    out.push_str("receive");
    if !n.clauses.is_empty() {
        nl_indent(out, item_ctxt);
        format_clauses(&n.clauses, out, item_ctxt);
    }
    nl_indent(out, ctxt);
    out.push_str("after ");
    format_cerl(&n.timeout, out, ctxt.add(6));
    out.push_str(" ->");
    nl_indent(out, item_ctxt);
    format_cerl(&n.action, out, item_ctxt);
}

fn format_record(n: &CRecord, out: &mut String, ctxt: Ctxt) {
    // Pattern: ~#Id{Pairs}  or  ~#Mod:Name{Pairs}
    // Expression: ~#Id{Pairs}  (arg=empty)
    // Update: ~Arg#Id{Pairs}
    let is_pat_or_new = matches!(
        n.arg.as_ref(),
        Cerl::Literal(CLiteral { val: Term::Atom(a), .. })
            if a.as_str() == "ok" || a.as_str() == "empty"
    );

    if is_pat_or_new {
        out.push_str("~#");
        format_record_id(&n.id, out);
        out.push('{');
        format_hseq(&n.es, ",", ctxt.add(1), out);
        out.push('}');
    } else {
        out.push('~');
        format_cerl(&n.arg, out, ctxt.add(1));
        out.push('#');
        format_record_id(&n.id, out);
        out.push('{');
        format_hseq(&n.es, ",", ctxt.add(1), out);
        out.push('}');
    }
}

fn format_record_id(id: &Cerl, out: &mut String) {
    // core_pp format_record_id:
    //   {M, N} -> atom(M) ++ ":" ++ atom(N)
    //   []     -> "/"
    //   Atom   -> atom(Atom)
    match id {
        Cerl::Literal(CLiteral {
            val: Term::Tuple(elems),
            ..
        }) if elems.len() == 2 => {
            if let (Term::Atom(m), Term::Atom(n)) = (&elems[0], &elems[1]) {
                push_atom_name(out, m.as_str());
                out.push(':');
                push_atom_name(out, n.as_str());
                return;
            }
        }
        Cerl::Literal(CLiteral { val: Term::Nil, .. }) => {
            out.push('/');
            return;
        }
        Cerl::Literal(CLiteral {
            val: Term::Atom(a), ..
        }) => {
            push_atom_name(out, a.as_str());
            return;
        }
        _ => {}
    }
    // Fallback: render as cerl.
    format_cerl(id, out, Ctxt::new());
}

fn format_record_pair(n: &CRecordPair, out: &mut String, ctxt: Ctxt) {
    // Key = Val
    format_cerl(&n.key, out, ctxt);
    out.push('=');
    format_cerl(&n.val, out, ctxt);
}

fn format_seq(n: &CSeq, out: &mut String, ctxt: Ctxt) {
    // do  Arg\n    Body
    let inner = ctxt.add(4);
    out.push_str("do  ");
    format_cerl(&n.arg, out, inner);
    nl_indent(out, inner);
    format_cerl(&n.body, out, inner);
}

fn format_try(n: &CTry, out: &mut String, ctxt: Ctxt) {
    // try\n    Arg\nof <Vars> ->\n    Body\ncatch <Evars> ->\n    Handler
    let body_ctxt = ctxt.add(ctxt.body_indent);
    out.push_str("try");
    nl_indent(out, body_ctxt);
    format_cerl(&n.arg, out, body_ctxt);
    nl_indent(out, ctxt);
    out.push_str("of ");
    format_values_seq(&n.vars, out, ctxt.add(3));
    out.push_str(" ->");
    nl_indent(out, body_ctxt);
    format_cerl(&n.body, out, body_ctxt);
    nl_indent(out, ctxt);
    out.push_str("catch ");
    format_values_seq(&n.evars, out, ctxt.add(6));
    out.push_str(" ->");
    nl_indent(out, body_ctxt);
    format_cerl(&n.handler, out, body_ctxt);
}

fn format_tuple(n: &CTuple, out: &mut String, ctxt: Ctxt) {
    out.push('{');
    format_hseq(&n.es, ",", ctxt.add(1), out);
    out.push('}');
}

fn format_values(n: &CValues, out: &mut String, ctxt: Ctxt) {
    format_values_seq(&n.es, out, ctxt);
}

fn format_var(n: &CVar, out: &mut String) {
    match &n.name {
        VarName::FunctionName(fname) => {
            // core_pp: "core_atom(I) ++ "/" ++ integer_to_list(A)"
            push_atom_name(out, fname.name.as_str());
            out.push('/');
            out.push_str(&fname.arity.to_string());
        }
        VarName::Atom(a) => {
            let s = a.as_str();
            // core_pp logic:
            // - starts with A-Z: print as-is
            // - starts with '_': prefix with "_X"
            // - else: prefix with "_"
            let first_char = s.chars().next();
            match first_char {
                Some(c) if c.is_ascii_uppercase() => out.push_str(s),
                Some('_') => {
                    out.push_str("_X");
                    out.push_str(s);
                }
                _ => {
                    out.push('_');
                    out.push_str(s);
                }
            }
        }
        VarName::Integer(i) => {
            // core_pp: "_" ++ integer_to_list(V)
            out.push('_');
            out.push_str(&i.to_string());
        }
        VarName::BigInt(b) => {
            // core_pp: "_" ++ integer_to_list(V). Render the BigInt as a
            // signed decimal string. Compiler-generated ids that overflow
            // i64 are rare in practice but `var_name()` permits them.
            out.push('_');
            push_bigint_decimal(out, b);
        }
    }
}

/// Render a float as a Core Erlang literal, byte-for-byte as OTP's
/// `float_to_list/1` renders it.
///
/// `core_pp.erl` prints a float literal with `float_to_list/1`
/// (`format_1/2`, the `is_float(F)` clause). That BIF is
/// `sys_double_to_chars_ext` with `SYS_DEFAULT_FLOAT_DECIMALS`
/// (`erts/emulator/beam/sys.h`), which is C
/// `snprintf(buf, n, "%.20e", f)` plus a decimal-comma fix-up for
/// comma-radix locales (`erts/emulator/sys/unix/sys_float.c`). So the
/// target shape is one leading digit, twenty fractional digits, and a
/// signed exponent zero-padded to at least two digits:
/// `1.23450000000000002842e+02`.
///
/// Rust's `{:.20e}` produces the same correctly-rounded mantissa but
/// writes the exponent bare and unpadded (`e2`, `e-324`), so the
/// exponent is the only part that needs patching.
///
/// Both shapes re-scan: `core_scan.erl`'s `scan_exponent/5` treats the
/// exponent sign as optional and imposes no digit count, so the older
/// `{:.17e}` rendering parsed too. Matching `float_to_list/1` exactly is
/// a parity choice, not a correctness fix -- it makes `render` output
/// diffable against `erlc +to_core` output. The round trip through
/// OTP's own scanner, parser, and `from_core` compiler is pinned by
/// `tests/round_trip_realotp.rs`, which also asserts the text equals
/// `float_to_list/1` for every value in its curated set.
///
/// `erly_etf::push_float_literal` is deliberately not reused here: it
/// renders *Erlang* source, where the parity target is `erl_pp`'s
/// shortest round-tripping decimal (`1.0`, `10000000000000000.0`).
/// Core Erlang's parity target is a different string for the same
/// value, so sharing a helper would mean a mode flag whose two arms
/// have no code in common.
fn push_core_float(out: &mut String, value: f64) {
    let rendered = format!("{value:.20e}");
    let (mantissa, exponent) = rendered
        .split_once('e')
        .expect("`{:.20e}` always emits an exponent");
    let (sign, digits) = match exponent.strip_prefix(['+', '-']) {
        Some(digits) if exponent.starts_with('-') => ('-', digits),
        Some(digits) => ('+', digits),
        None => ('+', exponent),
    };

    out.push_str(mantissa);
    out.push('e');
    out.push(sign);
    if digits.len() < 2 {
        out.push('0');
    }
    out.push_str(digits);
}

/// Render a `erly_etf::BigInt` as a signed decimal string.
fn push_bigint_decimal(out: &mut String, b: &erly_etf::BigInt) {
    use erly_etf::Sign;

    let Some(mut active_len) = b
        .digits
        .iter()
        .rposition(|&digit| digit != 0)
        .map(|i| i + 1)
    else {
        out.push('0');
        return;
    };
    if b.sign == Sign::Negative {
        out.push('-');
    }

    // Convert little-endian base-256 digits to a decimal string by
    // repeatedly dividing by 10. Each pass can shorten the active
    // most-significant prefix, so later passes skip bytes that are zero.
    let mut digits = b.digits[..active_len].to_vec();
    let mut decimal: Vec<u8> = Vec::with_capacity(active_len * 3);
    while active_len != 0 {
        let mut rem: u32 = 0;
        for d in digits[..active_len].iter_mut().rev() {
            let cur = rem * 256 + u32::from(*d);
            *d = (cur / 10) as u8;
            rem = cur % 10;
        }
        decimal.push(b'0' + rem as u8);
        while active_len != 0 && digits[active_len - 1] == 0 {
            active_len -= 1;
        }
    }
    decimal.reverse();
    out.push_str(std::str::from_utf8(&decimal).expect("decimal digits are valid UTF-8"));
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Format a sequence of nodes separated by `sep`, all on the same line.
fn format_hseq(nodes: &[Cerl], sep: &str, ctxt: Ctxt, out: &mut String) {
    let mut first = true;
    for node in nodes {
        if !first {
            out.push_str(sep);
        }
        first = false;
        format_cerl(node, out, ctxt);
    }
}

/// Format a list of bitstr nodes separated by commas.
fn format_vseq_bitstrs(segs: &[CBitstr], out: &mut String, ctxt: Ctxt) {
    let mut first = true;
    for seg in segs {
        if !first {
            out.push(',');
            nl_indent(out, ctxt);
        }
        first = false;
        format_bitstr(seg, out, ctxt);
    }
}

/// Format a sequence of values: `<E1,E2>` or `X` (singleton without brackets).
fn format_values_seq(nodes: &[Cerl], out: &mut String, ctxt: Ctxt) {
    out.push('<');
    format_hseq(nodes, ",", ctxt.add(1), out);
    out.push('>');
}

/// Approximate width of <Nodes> for indentation purposes.
fn format_values_width(nodes: &[Cerl]) -> usize {
    // Just return a fixed estimate; core_pp width is character-count of rendered text.
    // For round-trip, the exact indentation doesn't matter -- we just need valid syntax.
    2 + nodes.len().saturating_sub(1) // "<" + elements + ">"
}

/// Format a sequence of clauses (case or receive).
fn format_clauses(clauses: &[Cerl], out: &mut String, ctxt: Ctxt) {
    let mut first = true;
    for clause in clauses {
        if !first {
            nl_indent(out, ctxt);
        }
        first = false;
        format_clause_node(clause, out, ctxt);
    }
}

/// Format a clause node, handling annotation wrapping.
fn format_clause_node(node: &Cerl, out: &mut String, ctxt: Ctxt) {
    let anno = node.anno();
    let mut stripped = strip_line_annos(anno).peekable();
    if stripped.peek().is_none() {
        if let Cerl::Clause(n) = node {
            format_clause_inner(n, out, ctxt);
        } else {
            format_cerl_1(node, out, ctxt);
        }
    } else {
        let inner = ctxt.add(2);
        out.push_str("( ");
        if let Cerl::Clause(n) = node {
            format_clause_inner(n, out, inner);
        } else {
            format_cerl_1(node, out, inner);
        }
        nl_indent(out, inner);
        out.push_str("-| ");
        format_anno_list_refs(stripped, out, inner.add(3));
        out.push_str(" )");
    }
}

/// True for literals that are trivial guards (an atom literal -- core_pp calls is_trivial_guard).
fn is_trivial_guard(node: &Cerl) -> bool {
    matches!(
        node,
        Cerl::Literal(CLiteral {
            val: Term::Atom(_),
            ..
        })
    )
}

/// True for nodes that are simple terms (do not need block-level formatting in let).
/// core_pp: is_simple_term checks if the term is a literal, var, or other leaf.
fn is_simple_term(node: &Cerl) -> bool {
    matches!(
        node,
        Cerl::Literal(_) | Cerl::Var(_) | Cerl::Tuple(_) | Cerl::Cons(_) | Cerl::Values(_)
    )
}

// ---------------------------------------------------------------------------
// Annotation formatter
// ---------------------------------------------------------------------------

/// Format an annotation list (owned/borrowed slice).
fn format_anno_list(anno: &Anno, out: &mut String, ctxt: Ctxt) {
    out.push('[');
    let mut first = true;
    for item in anno {
        if !first {
            out.push(',');
        }
        first = false;
        format_anno_item(item, out, ctxt);
    }
    out.push(']');
}

/// Format annotation references streamed from `strip_line_annos`.
fn format_anno_list_refs<'a>(anno: impl Iterator<Item = &'a Term>, out: &mut String, ctxt: Ctxt) {
    out.push('[');
    let mut first = true;
    for item in anno {
        if !first {
            out.push(',');
        }
        first = false;
        format_anno_item(item, out, ctxt);
    }
    out.push(']');
}

fn format_anno_item(term: &Term, out: &mut String, ctxt: Ctxt) {
    match term {
        Term::List { .. } | Term::Nil => {
            // Lists render as annotation lists.
            format_anno_list_term(term, out, ctxt);
        }
        Term::Tuple(elems) => {
            // Special case: {file, Name} -> "{'file',~p}"
            if elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "file") {
                out.push_str("{'file',");
                format_anno_item(&elems[1], out, ctxt);
                out.push('}');
                return;
            }
            out.push('{');
            let mut first = true;
            for e in elems {
                if !first {
                    out.push(',');
                }
                first = false;
                format_anno_item(e, out, ctxt);
            }
            out.push('}');
        }
        Term::Atom(a) => push_atom_name(out, a.as_str()),
        Term::SmallInteger(i) => out.push_str(&i.to_string()),
        Term::Integer(i) => out.push_str(&i.to_string()),
        other => {
            // Fallback: render as a literal.
            format_term_as_literal(other, out, ctxt);
        }
    }
}

fn format_anno_list_term(term: &Term, out: &mut String, ctxt: Ctxt) {
    match term {
        Term::Nil => out.push_str("[]"),
        Term::List { elements, tail } => {
            out.push('[');
            let mut first = true;
            for e in elements {
                if !first {
                    out.push(',');
                }
                first = false;
                format_anno_item(e, out, ctxt);
            }
            if !matches!(tail.as_ref(), Term::Nil) {
                out.push('|');
                format_anno_item(tail, out, ctxt);
            }
            out.push(']');
        }
        other => format_anno_item(other, out, ctxt),
    }
}

// ---------------------------------------------------------------------------
// Atom quoting (core_pp: core_atom)
// ---------------------------------------------------------------------------

/// Push a Core Erlang atom: always single-quoted, with the escaping
/// `io_lib:write_string/2` applies.
///
/// Core Erlang atoms are *always* quoted, unlike Erlang's. `core_pp`'s
/// `core_atom/1` is `io_lib:write_string(atom_to_list(A), $')` with no
/// unquoted case, and `core_scan.erl` only enters `scan_string/3` for an
/// atom on a leading `'` (the `scan1([$'|Cs0], ...)` clause, commented
/// "Atom (always quoted)"). A bare `foo` scans as a keyword token, so an
/// unquoted rendering does not re-parse -- `core_parse` rejects the
/// module at its first function name.
///
/// The escaping below is `io_lib.erl`'s `string_char/4` with `Q = $'`:
/// the quote and backslash are escaped, the named control escapes are
/// used where they exist, anything else below `0xA0` is octal-escaped,
/// and the rest passes through raw.
pub(crate) fn push_atom_name(out: &mut String, name: &str) {
    out.push('\'');
    for c in name.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0B' => out.push_str("\\v"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            '\x1B' => out.push_str("\\e"),
            '\x7F' => out.push_str("\\d"),
            // Octal escape for chars below 0xA0 that are not printable
            // ASCII (0x20-0x7E) and not covered by a named escape above.
            // Matches io_lib.erl string_char/4 `when C < $\240` fallthrough.
            // Covers: 0x00-0x07, 0x0E-0x1A, 0x1C-0x1F (unnamed controls)
            // and 0x80-0x9F (high-latin1 controls). Printable 0x20-0x7E
            // and chars >= 0xA0 pass through raw.
            other if (other as u32) < 0x20 || ((other as u32) > 0x7E && (other as u32) < 0xA0) => {
                let n = other as u32;
                write!(out, "\\{n:03o}").expect("String writes are infallible");
            }
            other => out.push(other),
        }
    }
    out.push('\'');
}

/// Approximate display length of an atom (for indentation tracking).
///
/// Approximate because escapes widen the rendering and this does not
/// count them; the value only feeds `nl_indent`, so a wrong column on a
/// module whose name needs escaping costs alignment, not validity.
fn atom_display_len(name: &str) -> usize {
    name.chars().count() + 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{BitBinary, EtfFloat, Term};

    fn render_literal(term: &Term) -> String {
        let mut out = String::new();
        format_term_as_literal(term, &mut out, Ctxt::new());
        out
    }

    #[test]
    fn newline_indentation_handles_multiple_chunks() {
        let mut out = String::from("prefix");
        nl_indent(
            &mut out,
            Ctxt {
                indent: INDENT_CHUNK.len() * 2 + 3,
                ..Ctxt::new()
            },
        );

        assert_eq!(out.len(), "prefix\n".len() + INDENT_CHUNK.len() * 2 + 3);
        assert!(out.starts_with("prefix\n"));
        assert!(out["prefix\n".len()..].bytes().all(|byte| byte == b' '));
    }

    /// Pins the exact text `float_to_list/1` produces for each value, so
    /// a change to the renderer has to be a deliberate one. The values
    /// on the right are `float_to_list/1` output from the mise-pinned
    /// OTP; `tests/round_trip_realotp.rs` re-derives them from a live
    /// node rather than trusting this table.
    #[test]
    fn float_literals_match_float_to_list() {
        let render = |v: f64| {
            let value = EtfFloat::try_from(v).expect("finite float");
            render_literal(&Term::Float(value))
        };

        assert_eq!(render(123.45), "1.23450000000000002842e+02");
        // Integer-valued and zero: the shapes that lost their float-ness
        // in the sibling crates' renderings.
        assert_eq!(render(1.0), "1.00000000000000000000e+00");
        assert_eq!(render(-2.0), "-2.00000000000000000000e+00");
        assert_eq!(render(0.0), "0.00000000000000000000e+00");
        assert_eq!(render(-0.0), "-0.00000000000000000000e+00");
        // Three-digit exponents take no padding; one-digit ones do.
        assert_eq!(render(1e16), "1.00000000000000000000e+16");
        assert_eq!(render(1e-10), "1.00000000000000003643e-10");
        assert_eq!(render(5e-324), "4.94065645841246544177e-324");
        assert_eq!(render(f64::MAX), "1.79769313486231570815e+308");
        assert_eq!(render(f64::MIN), "-1.79769313486231570815e+308");
    }

    /// Every rendering parses back to the identical bit pattern. OTP's
    /// scanner is the authority (`tests/round_trip_realotp.rs`); this is
    /// the cheap always-on half, and Rust's `f64::from_str` and erts'
    /// `sys_chars_to_double` are both correctly rounded, so they agree.
    #[test]
    fn float_literals_round_trip_bit_exactly() {
        for v in [
            1.0,
            -2.0,
            0.0,
            -0.0,
            123.45,
            1e16,
            1e-10,
            5e-324,
            f64::MAX,
            f64::MIN,
            f64::MIN_POSITIVE,
            std::f64::consts::PI,
        ] {
            let value = EtfFloat::try_from(v).expect("finite float");
            let rendered = render_literal(&Term::Float(value));
            let back: f64 = rendered.parse().expect("rendering parses as f64");
            assert_eq!(
                back.to_bits(),
                v.to_bits(),
                "round trip changed bits for {v:e} (rendered {rendered})"
            );
        }
    }

    #[test]
    fn bigint_literals_stream_canonical_decimal() {
        use erly_etf::{BigInt, Sign};

        let bigint = |sign, digits| Term::BigInt(BigInt { sign, digits });

        assert_eq!(
            render_literal(&bigint(Sign::Positive, vec![0, 0, 1, 0])),
            "65536"
        );
        assert_eq!(
            render_literal(&bigint(Sign::Negative, vec![0, 0, 1, 0])),
            "-65536"
        );
        assert_eq!(render_literal(&bigint(Sign::Negative, vec![0, 0, 0])), "0");
    }

    #[test]
    fn bitbinary_full_bytes_render_as_eight_bit_segments() {
        // `bits_in_last_byte == 8` means every byte is complete; treat
        // identically to a full byte sequence.
        let bb = BitBinary::new(vec![0xAB, 0xCD], 8).expect("valid bitbinary");
        let s = render_literal(&Term::BitBinary(bb));
        // Two complete 8-bit segments, no partial.
        assert_eq!(
            s,
            "#{#<171>(8,1,'integer',['unsigned'|['big']]),\
             #<205>(8,1,'integer',['unsigned'|['big']])}#"
        );
    }

    #[test]
    fn bitbinary_empty_renders_empty_braces() {
        let bb = BitBinary::new(vec![], 0).expect("empty bitbinary");
        let s = render_literal(&Term::BitBinary(bb));
        assert_eq!(s, "#{}#");
    }

    #[test]
    fn bitbinary_partial_tail_renders_with_significant_bits() {
        // 3-bit tail: top 3 bits of 0xE0 (0b11100000) are `0b111` == 7.
        // Per OTP `core_pp:segs_from_bitstring/1`, the integer value
        // emitted is the shifted-down significant-bit count.
        let bb = BitBinary::new(vec![0xAB, 0xE0], 3).expect("valid bitbinary");
        let s = render_literal(&Term::BitBinary(bb));
        // 1 leading 8-bit segment (171) + 1 trailing 3-bit segment (7).
        assert_eq!(
            s,
            "#{#<171>(8,1,'integer',['unsigned'|['big']]),\
             #<7>(3,1,'integer',['unsigned'|['big']])}#"
        );
    }

    #[test]
    fn bitbinary_single_partial_byte_renders_only_tail_segment() {
        // Single byte with 5 significant bits: 0xF8 = 0b11111000; top 5 bits = 31.
        let bb = BitBinary::new(vec![0xF8], 5).expect("valid bitbinary");
        let s = render_literal(&Term::BitBinary(bb));
        assert_eq!(s, "#{#<31>(5,1,'integer',['unsigned'|['big']])}#");
    }

    #[test]
    fn binary_full_bytes_render_as_eight_bit_segments() {
        // Per OTP `core_pp:segs_from_bitstring/1`
        // (`lib/compiler/src/core_pp.erl` lines 580-595): each byte
        // emits as a segment with size=8, unit=1, type=integer. The
        // size element is the bits-per-segment count, not a bit-flag
        // toggle. A 1-bit segment of value 65 would interpret as
        // `0b1`, losing the seven high bits.
        let s = render_literal(&Term::Binary(vec![0x41, 0x42]));
        assert_eq!(
            s,
            "#{#<65>(8,1,'integer',['unsigned'|['big']]),\
             #<66>(8,1,'integer',['unsigned'|['big']])}#"
        );
    }

    #[test]
    fn binary_empty_renders_empty_braces() {
        let s = render_literal(&Term::Binary(vec![]));
        assert_eq!(s, "#{}#");
    }

    // -----------------------------------------------------------------------
    // Smoke tests for format_cerl across all Cerl variants (F-0003).
    //
    // These tests confirm:
    //   - format_cerl does not panic on any variant.
    //   - The output is non-empty for non-trivial nodes.
    //   - Key structural delimiters appear in the output.
    //
    // They do NOT assert byte-for-byte identity with core_pp.erl output.
    // The scope doc (render is best-effort human-inspection at v0.1) makes
    // a golden comparison inappropriate here; add it when the text parser
    // lands and round-trip is contractual.
    // -----------------------------------------------------------------------

    fn atom_lit(name: &str) -> Cerl {
        let a = erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom in test");
        Cerl::Literal(CLiteral {
            anno: vec![],
            val: Term::Atom(a),
        })
    }

    fn int_lit(n: i32) -> Cerl {
        Cerl::Literal(CLiteral {
            anno: vec![],
            val: Term::Integer(n),
        })
    }

    fn var(name: &str) -> Cerl {
        let a = erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom in test");
        Cerl::Var(CVar {
            anno: vec![],
            name: VarName::Atom(a),
        })
    }

    fn fmt(node: &Cerl) -> String {
        let mut out = String::new();
        format_cerl(node, &mut out, Ctxt::new());
        out
    }

    #[test]
    fn smoke_var_renders_name() {
        let s = fmt(&var("X"));
        assert!(!s.is_empty(), "c_var must render non-empty");
        assert!(s.contains('X'), "c_var 'X' must appear in output: {s}");
    }

    #[test]
    fn smoke_literal_atom_renders_quoted() {
        // Core Erlang atoms are always quoted, including the ones Erlang
        // would leave bare. An unquoted `ok` scans as a keyword token and
        // the module stops parsing; `tests/round_trip_realotp.rs` is the
        // end-to-end proof.
        assert_eq!(fmt(&atom_lit("ok")), "'ok'");
    }

    #[test]
    fn atom_quoting_escapes_like_io_lib_write_string() {
        let render = |name: &str| {
            let mut out = String::new();
            push_atom_name(&mut out, name);
            out
        };

        assert_eq!(render(""), "''");
        assert_eq!(render("Hello"), "'Hello'");
        assert_eq!(render("a b"), "'a b'");
        assert_eq!(render("it's"), "'it\\'s'");
        assert_eq!(render("a\nb"), "'a\\nb'");
        assert_eq!(render("a\x7fb"), "'a\\db'");
        // 0x80-0x9F are octal-escaped; 0xA0 and above pass through raw.
        assert_eq!(render("a\u{80}b"), "'a\\200b'");
        assert_eq!(render("a\u{a0}b"), "'a\u{a0}b'");
        assert_eq!(render("héllo"), "'héllo'");
    }

    #[test]
    fn smoke_literal_integer_renders() {
        let s = fmt(&int_lit(42));
        assert!(!s.is_empty(), "c_literal integer must render non-empty");
        assert!(s.contains("42"), "c_literal 42 must appear in output: {s}");
    }

    #[test]
    fn smoke_tuple_renders_braces() {
        let node = Cerl::Tuple(CTuple {
            anno: vec![],
            es: vec![atom_lit("ok"), int_lit(1)],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_tuple must render non-empty");
        assert!(s.contains('{'), "c_tuple must contain '{{': {s}");
        assert!(s.contains('}'), "c_tuple must contain '}}': {s}");
    }

    #[test]
    fn smoke_cons_renders_list_brackets() {
        let node = Cerl::Cons(CCons {
            anno: vec![],
            hd: Box::new(int_lit(1)),
            tl: Box::new(Cerl::Literal(CLiteral {
                anno: vec![],
                val: Term::Nil,
            })),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_cons must render non-empty");
        assert!(s.contains('['), "c_cons must contain '[': {s}");
    }

    #[test]
    fn smoke_values_renders_angle_brackets() {
        let node = Cerl::Values(CValues {
            anno: vec![],
            es: vec![var("X"), var("Y")],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_values must render non-empty");
        assert!(s.contains('<'), "c_values must contain '<': {s}");
        assert!(s.contains('>'), "c_values must contain '>': {s}");
    }

    #[test]
    fn smoke_apply_renders_apply_keyword() {
        let fname = VarName::FunctionName(FunctionName {
            name: erly_symbols::Atom::from_utf8(b"foo").expect("valid atom"),
            arity: 1,
        });
        let node = Cerl::Apply(CApply {
            anno: vec![],
            op: Box::new(Cerl::Var(CVar {
                anno: vec![],
                name: fname,
            })),
            args: vec![var("X")],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_apply must render non-empty");
        assert!(s.contains("apply"), "c_apply must contain 'apply': {s}");
    }

    #[test]
    fn smoke_call_renders_call_keyword_and_colon() {
        let node = Cerl::Call(CCall {
            anno: vec![],
            module: Box::new(atom_lit("erlang")),
            name: Box::new(atom_lit("+")),
            args: vec![var("X"), var("Y")],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_call must render non-empty");
        assert!(s.contains("call"), "c_call must contain 'call': {s}");
        assert!(s.contains("erlang"), "c_call must contain module name: {s}");
    }

    #[test]
    fn smoke_case_renders_case_and_of() {
        let clause = Cerl::Clause(CClause {
            anno: vec![],
            pats: vec![var("X")],
            guard: Box::new(atom_lit("true")),
            body: Box::new(var("X")),
        });
        let node = Cerl::Case(CCase {
            anno: vec![],
            arg: Box::new(var("V")),
            clauses: vec![clause],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_case must render non-empty");
        assert!(s.contains("case"), "c_case must contain 'case': {s}");
        assert!(s.contains("of"), "c_case must contain 'of': {s}");
    }

    #[test]
    fn smoke_clause_renders_when_arrow() {
        let node = Cerl::Clause(CClause {
            anno: vec![],
            pats: vec![var("X")],
            guard: Box::new(atom_lit("true")),
            body: Box::new(var("X")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_clause must render non-empty");
        assert!(s.contains("when"), "c_clause must contain 'when': {s}");
        assert!(s.contains("->"), "c_clause must contain '->': {s}");
    }

    #[test]
    fn smoke_let_renders_let_in_keywords() {
        let node = Cerl::Let(CLet {
            anno: vec![],
            vars: vec![var("X")],
            arg: Box::new(int_lit(1)),
            body: Box::new(var("X")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_let must render non-empty");
        assert!(s.contains("let"), "c_let must contain 'let': {s}");
        assert!(s.contains("in"), "c_let must contain 'in': {s}");
    }

    #[test]
    fn smoke_letrec_renders_letrec_keyword() {
        let fname_var = Cerl::Var(CVar {
            anno: vec![],
            name: VarName::FunctionName(FunctionName {
                name: erly_symbols::Atom::from_utf8(b"loop").expect("valid atom"),
                arity: 0,
            }),
        });
        let body_fun = Cerl::Fun(CFun {
            anno: vec![],
            vars: vec![],
            body: Box::new(atom_lit("ok")),
        });
        let node = Cerl::Letrec(CLetrec {
            anno: vec![],
            defs: vec![(fname_var, body_fun)],
            body: Box::new(atom_lit("ok")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_letrec must render non-empty");
        assert!(s.contains("letrec"), "c_letrec must contain 'letrec': {s}");
    }

    #[test]
    fn smoke_fun_renders_fun_keyword() {
        let node = Cerl::Fun(CFun {
            anno: vec![],
            vars: vec![var("X")],
            body: Box::new(var("X")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_fun must render non-empty");
        assert!(s.contains("fun"), "c_fun must contain 'fun': {s}");
    }

    #[test]
    fn smoke_seq_renders_do_keyword() {
        let node = Cerl::Seq(CSeq {
            anno: vec![],
            arg: Box::new(atom_lit("ok")),
            body: Box::new(int_lit(1)),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_seq must render non-empty");
        assert!(s.contains("do"), "c_seq must contain 'do': {s}");
    }

    #[test]
    fn smoke_try_renders_try_and_catch_keywords() {
        let node = Cerl::Try(CTry {
            anno: vec![],
            arg: Box::new(atom_lit("ok")),
            vars: vec![var("X")],
            body: Box::new(var("X")),
            evars: vec![var("C"), var("R"), var("S")],
            handler: Box::new(atom_lit("error")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_try must render non-empty");
        assert!(s.contains("try"), "c_try must contain 'try': {s}");
        assert!(s.contains("catch"), "c_try must contain 'catch': {s}");
    }

    #[test]
    fn smoke_catch_renders_catch_keyword() {
        let node = Cerl::Catch(CCatch {
            anno: vec![],
            body: Box::new(atom_lit("ok")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_catch must render non-empty");
        assert!(s.contains("catch"), "c_catch must contain 'catch': {s}");
    }

    #[test]
    fn smoke_alias_renders_equals() {
        let node = Cerl::Alias(CAlias {
            anno: vec![],
            var: Box::new(var("X")),
            pat: Box::new(int_lit(1)),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_alias must render non-empty");
        assert!(s.contains('='), "c_alias must contain '=': {s}");
    }

    #[test]
    fn smoke_primop_renders_primop_keyword() {
        let node = Cerl::Primop(CPrimop {
            anno: vec![],
            name: Box::new(atom_lit("match_fail")),
            args: vec![atom_lit("function_clause")],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_primop must render non-empty");
        assert!(s.contains("primop"), "c_primop must contain 'primop': {s}");
        assert!(
            s.contains("match_fail"),
            "c_primop must contain primop name: {s}"
        );
    }

    #[test]
    fn smoke_map_renders_map_delimiters() {
        let pair = Cerl::MapPair(CMapPair {
            anno: vec![],
            op: Box::new(atom_lit("assoc")),
            key: Box::new(atom_lit("key")),
            val: Box::new(int_lit(1)),
        });
        let node = Cerl::Map(CMap {
            anno: vec![],
            arg: Box::new(Cerl::Literal(CLiteral {
                anno: vec![],
                val: Term::Map(vec![]),
            })),
            es: vec![pair],
            is_pat: false,
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_map must render non-empty");
        assert!(s.contains('~'), "c_map must contain '~' delimiters: {s}");
    }

    #[test]
    fn smoke_map_pair_renders_arrow() {
        let node = Cerl::MapPair(CMapPair {
            anno: vec![],
            op: Box::new(atom_lit("assoc")),
            key: Box::new(atom_lit("key")),
            val: Box::new(int_lit(42)),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_map_pair must render non-empty");
        assert!(s.contains("=>"), "c_map_pair assoc must contain '=>': {s}");
    }

    #[test]
    fn smoke_binary_renders_hash_delimiters() {
        let seg = CBitstr {
            anno: vec![],
            val: Box::new(int_lit(65)),
            size: Box::new(int_lit(8)),
            unit: Box::new(int_lit(1)),
            type_: Box::new(atom_lit("integer")),
            flags: Box::new(Cerl::Literal(CLiteral {
                anno: vec![],
                val: Term::Nil,
            })),
        };
        let node = Cerl::Binary(CBinary {
            anno: vec![],
            segments: vec![seg],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_binary must render non-empty");
        assert!(s.contains("#{"), "c_binary must contain '#{{': {s}");
        assert!(s.contains("}#"), "c_binary must contain '}}#': {s}");
    }

    #[test]
    fn smoke_bitstr_renders_angle_val() {
        let node = Cerl::Bitstr(CBitstr {
            anno: vec![],
            val: Box::new(int_lit(255)),
            size: Box::new(int_lit(8)),
            unit: Box::new(int_lit(1)),
            type_: Box::new(atom_lit("integer")),
            flags: Box::new(Cerl::Literal(CLiteral {
                anno: vec![],
                val: Term::Nil,
            })),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_bitstr must render non-empty");
        assert!(s.contains("#<"), "c_bitstr must contain '#<': {s}");
    }

    // Receive: smoke only -- no real-fixture path for c_receive in oracle
    // tests (OTP compiles receive blocks to letrec+primop with no_copt).
    // Constructing one inline exercises the formatter path.
    #[test]
    fn smoke_receive_renders_receive_and_after() {
        let clause = Cerl::Clause(CClause {
            anno: vec![],
            pats: vec![var("Msg")],
            guard: Box::new(atom_lit("true")),
            body: Box::new(var("Msg")),
        });
        let node = Cerl::Receive(CReceive {
            anno: vec![],
            clauses: vec![clause],
            timeout: Box::new(atom_lit("infinity")),
            action: Box::new(atom_lit("timeout")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_receive must render non-empty");
        assert!(
            s.contains("receive"),
            "c_receive must contain 'receive': {s}"
        );
        assert!(s.contains("after"), "c_receive must contain 'after': {s}");
    }

    // Opaque: the formatter delegates to format_term_as_literal for the val.
    #[test]
    fn smoke_opaque_renders_non_empty() {
        let node = Cerl::Opaque(COpaque {
            anno: vec![],
            val: Term::Atom(erly_symbols::Atom::from_utf8(b"opaque_val").expect("valid atom")),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_opaque must render non-empty");
    }

    // Record / RecordPair: compiler-internal nodes; exercise the formatter
    // path even though they don't appear in the oracle fixtures (no_copt
    // lowers records to tuples before Core Erlang).
    #[test]
    fn smoke_record_renders_record_delimiters() {
        let id_lit = atom_lit("my_rec");
        let pair = Cerl::RecordPair(CRecordPair {
            anno: vec![],
            key: Box::new(atom_lit("field")),
            val: Box::new(int_lit(0)),
        });
        let node = Cerl::Record(CRecord {
            anno: vec![],
            arg: Box::new(atom_lit("ok")),
            id: Box::new(id_lit),
            es: vec![pair],
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_record must render non-empty");
    }

    #[test]
    fn smoke_record_pair_renders_non_empty() {
        let node = Cerl::RecordPair(CRecordPair {
            anno: vec![],
            key: Box::new(atom_lit("field")),
            val: Box::new(int_lit(0)),
        });
        let s = fmt(&node);
        assert!(!s.is_empty(), "c_record_pair must render non-empty");
    }
}
