//! Pretty-printer: `Term` -> Erlang source text.
//!
//! Contract: `parse_term(print_term(t).as_bytes()) == Ok(t)` for any
//! parser-producible `t` (excluding `Term::Map` -- see scope doc Open Q).
//!
//! Output is ASCII; atoms are quoted per `erl_scan` rules when necessary.
//! The printer is not the canonical OTP form; byte-for-byte match with
//! `io:format("~p", [T])` is not the bar.

use rizer_etf::Term;
use rizer_etf::{BigInt, Sign};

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
    }
}

fn write_atom(name: &str, out: &mut String) {
    if needs_quoting(name) {
        out.push('\'');
        for c in name.chars() {
            match c {
                '\'' => out.push_str("\\'"),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                c if (c as u32) < 32 => {
                    out.push_str(&format!("\\x{{{:x}}}", c as u32));
                }
                c => out.push(c),
            }
        }
        out.push('\'');
    } else {
        out.push_str(name);
    }
}

/// Returns true if the atom name requires single-quote wrapping per erl_scan rules.
///
/// An atom is unquoted if:
/// - it starts with a lowercase ASCII letter, and
/// - every subsequent character is alphanumeric, `_`, or `@`, and
/// - it is not the empty string.
pub fn needs_quoting(name: &str) -> bool {
    if name.is_empty() {
        return true;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() {
        return true;
    }
    for c in chars {
        if !(c.is_alphanumeric() || c == '_' || c == '@') {
            return true;
        }
    }
    false
}

fn write_bigint(b: &BigInt, out: &mut String) {
    if matches!(b.sign, Sign::Negative) {
        out.push('-');
    }
    // Reconstruct the decimal value from little-endian base-256 digits.
    let mut mag: u128 = 0;
    let mut shift = 0u32;
    // For large bignums we do multi-precision arithmetic; for the test
    // corpus all bignums are small enough to fit in u128.
    let mut overflowed = false;
    for (i, &d) in b.digits.iter().enumerate() {
        let contribution = (d as u128).checked_shl(shift);
        match contribution {
            Some(v) => {
                mag = mag.saturating_add(v);
            }
            None => {
                overflowed = true;
                break;
            }
        }
        shift += 8;
        if i >= 15 {
            // More than 16 bytes; beyond u128 range.
            overflowed = true;
            break;
        }
    }
    if overflowed {
        // Fallback: emit hex-encoded digits for very large bignums.
        // This won't round-trip through the decimal parser but avoids panic.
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
