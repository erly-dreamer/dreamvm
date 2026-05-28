//! Pretty-printer: `Term` -> Erlang source text.
//!
//! Contract: `parse_term(print_term(t).as_bytes()) == Ok(t)` for any
//! parser-producible `t` (excluding `Term::Map` -- see scope doc Open Q).
//!
//! Output is ASCII; atoms are quoted per `erl_scan` rules when necessary.
//! The printer is not the canonical OTP form; byte-for-byte match with
//! `io:format("~p", [T])` is not the bar.

use erly_etf::Term;
use erly_etf::{BigInt, Sign};

/// Print a single term as Erlang source text.
///
/// The output is a valid Erlang term expression without a trailing period.
pub fn print_term(term: &Term) -> String {
    let mut out = String::new();
    write_term(term, &mut out);
    out
}

/// Print zero or more terms, each followed by `.\n`.
pub fn print_terms(terms: &[Term]) -> String {
    let mut out = String::new();
    for t in terms {
        write_term(t, &mut out);
        out.push_str(".\n");
    }
    out
}

// ---------------------------------------------------------------------------
// Internal writer
// ---------------------------------------------------------------------------

fn write_term(term: &Term, out: &mut String) {
    match term {
        Term::Atom(a) => write_atom(a.as_str(), out),
        Term::SmallInteger(v) => out.push_str(&v.to_string()),
        Term::Integer(v) => out.push_str(&v.to_string()),
        Term::BigInt(b) => write_bigint(b, out),
        Term::Float(f) => write_float(f.value(), out),
        Term::Nil => out.push_str("[]"),
        Term::List { elements, tail } => write_list(elements, tail.as_ref(), out),
        Term::Tuple(elems) => write_tuple(elems, out),
        Term::Binary(bytes) => write_binary(bytes, out),
        Term::Map(pairs) => write_map(pairs, out),
        Term::NativeRecord(record) => write_native_record(record, out),
        // Runtime-only variants should not be produced by this crate's parser,
        // but the pretty-printer is also used for round-trip property tests
        // which may construct terms with these variants. Use a placeholder.
        Term::Export(e) => {
            out.push_str("fun ");
            write_atom(e.module.as_str(), out);
            out.push(':');
            write_atom(e.function.as_str(), out);
            out.push('/');
            out.push_str(&e.arity.to_string());
        }
        // The following variants are not produced by the parser; emit a
        // best-effort representation so the printer doesn't panic.
        Term::Pid(_)
        | Term::Port(_)
        | Term::Reference(_)
        | Term::NewFun(_)
        | Term::BitBinary(_) => {
            out.push_str("'<unsupported>'");
        }
        // Distribution-layer artifact; the marker preserves the per-message
        // tix so a stray ref is identifiable, and the `<<...>>` shape is
        // unambiguous (real atoms can't contain unquoted angle brackets).
        Term::AtomCacheRef(tix) => {
            out.push_str(&format!("<<atom_cache_ref:{tix}>>"));
        }
    }
}

fn write_native_record(record: &erly_etf::NativeRecord, out: &mut String) {
    out.push_str("records:create(");
    write_atom(record.module.as_str(), out);
    out.push_str(", ");
    write_atom(record.name.as_str(), out);
    out.push_str(", [");
    for (i, (field_name, value)) in record.fields.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('{');
        write_atom(field_name.as_str(), out);
        out.push_str(", ");
        write_term(value, out);
        out.push('}');
    }
    out.push_str("], #{is_exported => ");
    out.push_str(if record.is_exported { "true" } else { "false" });
    out.push_str("})");
}

/// Append an atom name to `out` in source-level Erlang form.
///
/// Delegates to the canonical `erly_symbols::push_atom_name` helper
/// (ADR 0004). Handles bare-atom predicate, reserved-keyword check, and
/// the standard escape sequences.
fn write_atom(name: &str, out: &mut String) {
    erly_symbols::push_atom_name(out, name);
}

fn write_bigint(b: &BigInt, out: &mut String) {
    if matches!(b.sign, Sign::Negative) {
        out.push('-');
    }
    // Reconstruct the decimal value from little-endian base-256 digits.
    // u128 holds up to 2^128 - 1; the parser's i128 range covers magnitudes
    // up to 2^127 (i128::MIN), so 17+ bytes is the true overflow threshold.
    let mut mag: u128 = 0;
    let mut shift = 0u32;
    let mut overflowed = false;
    for (i, &d) in b.digits.iter().enumerate() {
        if i >= 16 {
            // 17th byte -> beyond u128 range.
            overflowed = true;
            break;
        }
        match (d as u128).checked_shl(shift) {
            Some(contribution) => match mag.checked_add(contribution) {
                Some(v) => mag = v,
                None => {
                    overflowed = true;
                    break;
                }
            },
            None => {
                overflowed = true;
                break;
            }
        }
        shift += 8;
    }
    if overflowed {
        // Fallback: emit hex-encoded digits for bignums beyond u128 range.
        // These cannot round-trip through the decimal parser, but they are
        // outside the i128 value space this crate models, so the fallback
        // is acceptable (the BigInt was constructed externally).
        out.push_str("16#");
        for d in b.digits.iter().rev() {
            out.push_str(&format!("{d:02X}"));
        }
    } else {
        out.push_str(&mag.to_string());
    }
}

fn write_float(f: f64, out: &mut String) {
    // Use Ryu-style shortest-representation formatting via Rust's default
    // Display. The {:e} format produces scientific notation which our lexer
    // accepts. We need enough digits to round-trip the f64 exactly.
    // Rust's `{:.17e}` is the standard "full precision" form for f64.
    let s = format!("{f:.17e}");
    out.push_str(&s);
}

fn write_list(elements: &[Term], tail: &Term, out: &mut String) {
    // Charlist heuristic: proper list where every element is a SmallInteger
    // in the printable ASCII range (32..=126, plus \t and \n, excluding " and \)
    // -> emit as a double-quoted string for readability and round-trip.
    // Values 127..=255 are NOT included because printing them as raw chars
    // would break round-trip (they need octal escapes to parse back correctly).
    if matches!(tail, Term::Nil) && !elements.is_empty() {
        let all_printable = elements.iter().all(|e| {
            if let Term::SmallInteger(b) = e {
                let b = *b;
                ((32..=126).contains(&b) && b != b'"' && b != b'\\') || b == b'\t' || b == b'\n'
            } else {
                false
            }
        });
        if all_printable {
            out.push('"');
            for e in elements {
                if let Term::SmallInteger(b) = e {
                    match b {
                        b'\n' => out.push_str("\\n"),
                        b'\t' => out.push_str("\\t"),
                        b'\r' => out.push_str("\\r"),
                        _ => out.push(*b as char),
                    }
                }
            }
            out.push('"');
            return;
        }
    }

    out.push('[');
    for (i, e) in elements.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_term(e, out);
    }
    if !matches!(tail, Term::Nil) {
        out.push('|');
        write_term(tail, out);
    }
    out.push(']');
}

fn write_tuple(elems: &[Term], out: &mut String) {
    out.push('{');
    for (i, e) in elems.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_term(e, out);
    }
    out.push('}');
}

fn write_binary(bytes: &[u8], out: &mut String) {
    out.push_str("<<");
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&b.to_string());
    }
    out.push_str(">>");
}

fn write_map(pairs: &[(Term, Term)], out: &mut String) {
    out.push_str("#{");
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_term(k, out);
        out.push_str("=>");
        write_term(v, out);
    }
    out.push('}');
}
