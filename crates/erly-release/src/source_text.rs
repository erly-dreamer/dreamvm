use std::fmt::Write as _;

use erly_etf::{BigInt, Sign, Term};

enum Part<'a> {
    Term(&'a Term),
    Text(&'static str),
}

/// Append a consult term with the release printers' formatting and rejection
/// of ETF-only values. Pending children stay on the heap.
pub(crate) fn push_term(out: &mut String, term: &Term) {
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
            Term::BigInt(big) if !canonical_bigint(big) => {
                out.push_str("@@bignum_narrow@@");
            }
            Term::Float(value) => erly_etf::push_float_literal(out, *value),
            Term::Pid(_)
            | Term::Port(_)
            | Term::Reference(_)
            | Term::NewFun(_)
            | Term::NativeRecord(_) => out.push_str("@@non_printable@@"),
            Term::BigInt(_) | Term::Binary(_) | Term::BitBinary(_) | Term::Export(_) => {
                out.push_str(&erly_etf::consult::print_term(term));
            }
        }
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
