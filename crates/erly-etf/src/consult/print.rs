//! Pretty-printer: `Term` -> Erlang source text.
//!
//! [`print_term`] emits a single term without a trailing period;
//! [`print_terms`] emits each term in a slice followed by `.\n`. The
//! round-trip contract is `parse_terms(print_terms(&[t]).as_bytes())
//! == Ok(vec![t])` for any parser-producible `t`. Map pairs print and
//! re-parse in stored source order, so the contract holds for maps the
//! parser produces (which have unique exact keys); the round-trip
//! property test still excludes `Term::Map`, and per-shape unit tests
//! cover map round-trips instead. Separately, the parser normalizes
//! duplicate exact keys by keeping the last value, so only a map with
//! unique exact keys round-trips to itself, and `Term::Map` equality
//! is order-sensitive on those pairs, unlike OTP's order-insensitive
//! maps.
//!
//! Output is UTF-8 Erlang source text; atoms are quoted per `erl_scan`
//! rules when necessary, and non-ASCII atom names that may stay bare are
//! emitted as-is. The printer does not aim for byte-for-byte equality
//! with `io:format("~p", [T])` or `erl_pp`; it aims for round-trip
//! correctness through this crate's parser.

use std::fmt::Write as _;

use crate::Term;
use crate::{BigInt, Sign};

/// Print a single term as Erlang source text.
///
/// The output is a valid Erlang term expression without a trailing period.
///
/// A [`Term`] the consult parser cannot re-parse prints either as the
/// quoted atom `'<unsupported>'` (a `Pid`, `Port`, `Reference`, or
/// `NewFun`) or as display-only syntax a term file cannot carry (a
/// `NativeRecord` prints as a `records:create/4` call expression, which
/// the parser rejects as expression syntax). The round-trip contract
/// covers parser-producible values only.
pub fn print_term(term: &Term) -> String {
    let mut out = String::new();
    write_term(term, &mut out);
    out
}

/// Print zero or more terms, each followed by `.\n`.
///
/// Like [`print_term`], a term the consult parser cannot re-parse prints
/// as `'<unsupported>'` or as display-only `records:create/4` syntax.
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

enum PrintFrame<'a> {
    Term(&'a Term),
    Atom(&'a str),
    Text(&'static str),
}

fn write_term(term: &Term, out: &mut String) {
    let mut frames = vec![PrintFrame::Term(term)];
    while let Some(frame) = frames.pop() {
        match frame {
            PrintFrame::Atom(name) => write_atom(name, out),
            PrintFrame::Text(text) => out.push_str(text),
            PrintFrame::Term(Term::Atom(atom)) => write_atom(atom.as_str(), out),
            PrintFrame::Term(Term::SmallInteger(value)) => {
                let _ = write!(out, "{value}");
            }
            PrintFrame::Term(Term::Integer(value)) => {
                let _ = write!(out, "{value}");
            }
            PrintFrame::Term(Term::BigInt(bigint)) => write_bigint(bigint, out),
            PrintFrame::Term(Term::Float(float)) => write_float(float.value(), out),
            PrintFrame::Term(Term::Nil) => out.push_str("[]"),
            PrintFrame::Term(Term::List { elements, tail }) => {
                if write_printable_charlist(elements, tail, out) {
                    continue;
                }
                out.push('[');
                frames.push(PrintFrame::Text("]"));
                if !matches!(tail.as_ref(), Term::Nil) {
                    frames.push(PrintFrame::Term(tail));
                    frames.push(PrintFrame::Text("|"));
                }
                for (index, element) in elements.iter().enumerate().rev() {
                    frames.push(PrintFrame::Term(element));
                    if index > 0 {
                        frames.push(PrintFrame::Text(","));
                    }
                }
            }
            PrintFrame::Term(Term::Tuple(elements)) => {
                out.push('{');
                frames.push(PrintFrame::Text("}"));
                for (index, element) in elements.iter().enumerate().rev() {
                    frames.push(PrintFrame::Term(element));
                    if index > 0 {
                        frames.push(PrintFrame::Text(","));
                    }
                }
            }
            PrintFrame::Term(Term::Binary(bytes)) => write_binary(bytes, out),
            PrintFrame::Term(Term::BitBinary(bitbinary)) => {
                write_bitbinary(bitbinary, out);
            }
            PrintFrame::Term(Term::Map(pairs)) => {
                out.push_str("#{");
                frames.push(PrintFrame::Text("}"));
                for (index, (key, value)) in pairs.iter().enumerate().rev() {
                    frames.push(PrintFrame::Term(value));
                    frames.push(PrintFrame::Text("=>"));
                    frames.push(PrintFrame::Term(key));
                    if index > 0 {
                        frames.push(PrintFrame::Text(","));
                    }
                }
            }
            PrintFrame::Term(Term::NativeRecord(record)) => {
                out.push_str("records:create(");
                write_atom(record.module.as_str(), out);
                out.push_str(", ");
                write_atom(record.name.as_str(), out);
                out.push_str(", [");
                frames.push(PrintFrame::Text(if record.is_exported {
                    "], #{is_exported => true})"
                } else {
                    "], #{is_exported => false})"
                }));
                for (index, (name, value)) in record.fields.iter().enumerate().rev() {
                    frames.push(PrintFrame::Text("}"));
                    frames.push(PrintFrame::Term(value));
                    frames.push(PrintFrame::Text(", "));
                    frames.push(PrintFrame::Atom(name.as_str()));
                    frames.push(PrintFrame::Text("{"));
                    if index > 0 {
                        frames.push(PrintFrame::Text(", "));
                    }
                }
            }
            PrintFrame::Term(Term::Export(export)) => {
                out.push_str("fun ");
                write_atom(export.module.as_str(), out);
                out.push(':');
                write_atom(export.function.as_str(), out);
                out.push('/');
                let _ = write!(out, "{}", export.arity);
            }
            // Runtime-only variants should not be produced by this parser.
            PrintFrame::Term(
                Term::Pid(_) | Term::Port(_) | Term::Reference(_) | Term::NewFun(_),
            ) => {
                out.push_str("'<unsupported>'");
            }
        }
    }
}

/// Append an atom name to `out` in source-level Erlang form.
///
/// Delegates to the canonical `erly_symbols::push_atom_name` helper,
/// which handles the bare-atom predicate, the reserved-keyword check,
/// and the standard escape sequences.
fn write_atom(name: &str, out: &mut String) {
    erly_symbols::push_atom_name(out, name);
}

fn write_bigint(b: &BigInt, out: &mut String) {
    // Trim insignificant high zero digits before choosing the route: the
    // decimal route then covers every value within u128 regardless of
    // padded digit storage, and the hex fallback only sees genuinely
    // wide magnitudes. Zero magnitudes carry no sign, whatever their
    // digit storage looks like: `-0` would parse back as an untyped
    // zero with a misleading leading minus.
    let end = b
        .digits
        .iter()
        .rposition(|&d| d != 0)
        .map_or(0, |last| last + 1);
    let digits = &b.digits[..end];
    if digits.is_empty() {
        out.push('0');
        return;
    }
    if matches!(b.sign, Sign::Negative) {
        out.push('-');
    }
    if digits.len() > 16 {
        // Beyond u128: emit hex-encoded digits in based notation. The
        // parser reads `16#...` back as an arbitrary-precision integer, so
        // wide magnitudes round-trip too; the decimal route above stays the
        // default because it is the form readers expect. The high zero trim
        // above keeps the leading hex byte significant.
        out.push_str("16#");
        for d in digits.iter().rev() {
            let _ = write!(out, "{d:02X}");
        }
    } else {
        // Sixteen bytes exactly fill a u128; the shift below cannot
        // overflow for a trimmed magnitude of this width.
        let mut mag: u128 = 0;
        let mut shift = 0u32;
        for &d in digits {
            mag |= (d as u128) << shift;
            shift += 8;
        }
        let _ = write!(out, "{mag}");
    }
}

fn write_float(f: f64, out: &mut String) {
    // Fixed-precision scientific notation: `{:.17e}` emits 17 digits after
    // the point, so a nonzero mantissa carries 18 significant digits with
    // its leading digit (e.g. `3.14000000000000012e0`). 17 significant
    // decimal digits is already enough to identify any IEEE 754 double, so
    // the extra digit keeps the round-trip exact with margin. The `e` form
    // is accepted by our lexer's float path. This is not a
    // shortest-representation (Ryu-style) form; it is deliberately
    // full-precision so every f64 survives the print -> parse cycle.
    let _ = write!(out, "{f:.17e}");
}

fn write_printable_charlist(elements: &[Term], tail: &Term, out: &mut String) -> bool {
    // Charlist heuristic: proper list where every element is a SmallInteger
    // in the printable ASCII range (32..=126, plus \t and \n, excluding " and \)
    // -> emit as a double-quoted string for readability. The ASCII-only
    // selection is a formatting policy, not a round-trip requirement:
    // codepoints 127..=255 would also round-trip as raw characters, but
    // they print through the bracketed list form instead so string output
    // stays printable ASCII.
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
                    // `\r` (13) cannot reach here: the `all_printable` guard
                    // above admits only 32..=126, `\t`, and `\n`.
                    match b {
                        b'\n' => out.push_str("\\n"),
                        b'\t' => out.push_str("\\t"),
                        _ => out.push(*b as char),
                    }
                }
            }
            out.push('"');
            return true;
        }
    }
    false
}

fn write_binary(bytes: &[u8], out: &mut String) {
    out.push_str("<<");
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{b}");
    }
    out.push_str(">>");
}

/// Print a bit-shaped binary as `<<B0,B1,...,LastBits:N>>`.
///
/// The leading full bytes print as decimal byte segments; the final byte's
/// `bits_in_last_byte` significant bits (its most-significant positions)
/// print as `Value:N`, mirroring how OTP's shell renders a bitstring. The
/// output is an expression without a terminator, so it re-parses through
/// [`super::parse_term`] only with a period appended; a `bits_in_last_byte`
/// of 8 means the buffer is byte-aligned and every byte is a full segment,
/// and that shape parses back as a plain [`Term::Binary`].
fn write_bitbinary(bb: &crate::BitBinary, out: &mut String) {
    let bytes = bb.bytes();
    let bits = bb.bits_in_last_byte();
    out.push_str("<<");
    let last = bytes.len().saturating_sub(1);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if i == last && bits != 8 {
            // Final partial byte: emit only its significant high bits.
            let value = b >> (8 - bits);
            let _ = write!(out, "{value}:{bits}");
        } else {
            let _ = write!(out, "{b}");
        }
    }
    out.push_str(">>");
}
