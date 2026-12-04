use std::fmt::Write as _;

use erly_etf::{BigInt, Sign, Term};

enum Part<'a> {
    Term(&'a Term),
    Text(&'static str),
}

/// How the shared term writer reports values without a source-level
/// Erlang literal form.
pub(crate) enum TermReport {
    /// Emit the `@@...@@` invalid-syntax placeholders. The app and AppUp
    /// writers' contract is that runtime-only payloads must not re-parse,
    /// which the placeholders guarantee loudly.
    Sentinel,
    /// Return the unsupported value's name (`"bigint_narrow"` for a
    /// narrowing big integer, else the `Term` variant's name) so the relup
    /// writer can surface its typed `PrintError`.
    TypedError,
}

/// Append a consult term with the release printers' formatting. Pending
/// children stay on the heap, so nesting depth is memory-bound. Returns
/// `Err` only in `TypedError` mode.
pub(crate) fn push_term_report(
    out: &mut String,
    term: &Term,
    report: TermReport,
) -> Result<(), &'static str> {
    let mut pending = vec![Part::Term(term)];
    while let Some(part) = pending.pop() {
        let term = match part {
            Part::Term(term) => term,
            Part::Text(text) => {
                out.push_str(text);
                continue;
            }
        };
        match term {
            Term::Atom(atom) => erly_symbols::push_atom_name(out, atom.as_str()),
            Term::Nil => out.push_str("[]"),
            Term::SmallInteger(n) => {
                let _ = write!(out, "{n}");
            }
            Term::Integer(n) => {
                let _ = write!(out, "{n}");
            }
            Term::Tuple(elements) => {
                out.push('{');
                pending.push(Part::Text("}"));
                push_elements(&mut pending, elements);
            }
            Term::List { elements, tail } => {
                if elements.is_empty() {
                    pending.push(Part::Term(tail));
                    continue;
                }
                out.push('[');
                pending.push(Part::Text("]"));
                if !matches!(tail.as_ref(), Term::Nil) {
                    pending.push(Part::Term(tail));
                    pending.push(Part::Text(" | "));
                }
                push_elements(&mut pending, elements);
            }
            Term::Map(pairs) => {
                out.push_str("#{");
                pending.push(Part::Text("}"));
                for (index, (key, value)) in pairs.iter().enumerate().rev() {
                    pending.push(Part::Term(value));
                    pending.push(Part::Text(" => "));
                    pending.push(Part::Term(key));
                    if index != 0 {
                        pending.push(Part::Text(", "));
                    }
                }
            }
            Term::BigInt(big) if !canonical_bigint(big) => match report {
                TermReport::Sentinel => out.push_str("@@bignum_narrow@@"),
                TermReport::TypedError => return Err("bigint_narrow"),
            },
            Term::Float(value) => erly_etf::push_float_literal(out, *value),
            Term::Pid(_)
            | Term::Port(_)
            | Term::Reference(_)
            | Term::NewFun(_)
            | Term::NativeRecord(_) => match report {
                TermReport::Sentinel => out.push_str("@@non_printable@@"),
                TermReport::TypedError => return Err(unsupported_type_name(term)),
            },
            // Big integers of any width, binaries, sub-byte bitstrings,
            // and external funs (`fun M:F/A`) have literal forms the
            // consult printer emits and its parser reads back.
            Term::BigInt(_) | Term::Binary(_) | Term::BitBinary(_) | Term::Export(_) => {
                out.push_str(&erly_etf::consult::print_term(term));
            }
        }
    }
    Ok(())
}

/// Append a consult term with the release printers' formatting and rejection
/// of ETF-only values. Pending children stay on the heap.
pub(crate) fn push_term(out: &mut String, term: &Term) {
    let _ = push_term_report(out, term, TermReport::Sentinel);
}

fn unsupported_type_name(term: &Term) -> &'static str {
    match term {
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::NewFun(_) => "new_fun",
        Term::NativeRecord(_) => "native_record",
        _ => "term",
    }
}

/// True when a `BigInt` prints as a decimal literal that re-parses to
/// the same variant with the same digit vector: a nonzero top digit and
/// (for the four-digit boundary width) a top bit that keeps the value
/// outside `Integer`'s range, except the signed minimum which re-parses
/// as `Integer`.
pub(crate) fn canonical_bigint(big: &BigInt) -> bool {
    let Some(&last) = big.digits.last() else {
        return false;
    };
    if last == 0 || big.digits.len() < 4 {
        return false;
    }
    let signed_min = big.sign == Sign::Negative && big.digits == [0, 0, 0, 128];
    big.digits.len() > 4 || (last >= 128 && !signed_min)
}

fn push_elements<'a>(pending: &mut Vec<Part<'a>>, elements: &'a [Term]) {
    for (index, element) in elements.iter().enumerate().rev() {
        pending.push(Part::Term(element));
        if index != 0 {
            pending.push(Part::Text(", "));
        }
    }
}
