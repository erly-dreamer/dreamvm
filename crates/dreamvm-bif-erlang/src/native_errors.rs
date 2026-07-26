//! EEP-54 formatting for DREAM-native typed-boundary failures.
//!
//! Native shims put their already-rendered conversion explanation in the
//! top-frame `error_info.cause` map. `erl_error` calls this module's
//! `format_error/2` callback and expects the argument-position map back.

use dreamvm_term::{ReprView, Term};

/// `dreamvm_native_errors:format_error/2`.
///
/// This callback is named only by generated EEP-54 metadata. Malformed direct
/// calls return an empty description map. OTP's
/// `erl_error:get_extended_error/2` catches a failing formatter and substitutes
/// `#{}`; returning the same valid callback result keeps a direct malformed
/// invocation non-raising while producing no diagnostic text.
///
/// stability: internal
#[dreamvm_bif_macro::bif(
    module = "dreamvm_native_errors",
    name = "format_error",
    arity = 2,
    cost = 1
)]
fn format_error(_reason: Term, stacktrace: Term) -> Term {
    conversion_cause(&stacktrace).unwrap_or_else(|| Term::map_from_pairs(Vec::new()))
}

fn conversion_cause(stacktrace: &Term) -> Option<Term> {
    let (frame, _) = stacktrace.as_cons()?;
    let frame = frame.as_tuple()?;
    let extra = frame.get(3)?;

    let mut cursor = extra;
    while let Some((entry, tail)) = cursor.as_cons() {
        let pair = entry.as_tuple()?;
        if pair.len() == 2
            && atom_is(&pair[0], "error_info")
            && pair[1].is_map()
            && let Some(cause) = map_value(&pair[1], "cause")
            && cause.is_map()
        {
            return Some(cause.clone());
        }
        cursor = tail;
    }
    None
}

fn map_value<'a>(map: &'a Term, key: &str) -> Option<&'a Term> {
    match map.view() {
        ReprView::Map(map) => map
            .as_slice()
            .iter()
            .find_map(|(candidate, value)| atom_is(candidate, key).then_some(value)),
        ReprView::HamtMap(map) => map
            .iter()
            .find_map(|(candidate, value)| atom_is(candidate, key).then_some(value)),
        _ => None,
    }
}

fn atom_is(term: &Term, expected: &str) -> bool {
    term.as_atom()
        .is_some_and(|atom| atom.atom().as_str() == expected)
}

#[cfg(test)]
mod tests {
    use super::{conversion_cause, format_error_inner};
    use dreamvm_term::Term;
    use erly_symbols::Atom;

    fn atom(name: &str) -> Term {
        Term::atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
    }

    #[test]
    fn formatter_returns_the_native_conversion_cause_map() {
        let cause = Term::map_from_pairs(vec![(
            Term::int(2),
            Term::binary(b"expected integer, got atom nil".to_vec()),
        )]);
        let error_info = Term::map_from_pairs(vec![
            (atom("cause"), cause.clone()),
            (atom("module"), atom("dreamvm_native_errors")),
        ]);
        let extra = Term::cons(
            Term::tuple(vec![atom("error_info"), error_info]),
            Term::nil(),
        );
        let frame = Term::tuple(vec![
            atom("demo"),
            atom("add"),
            Term::cons(Term::int(1), Term::cons(atom("nil"), Term::nil())),
            extra,
        ]);
        let stacktrace = Term::cons(frame, Term::nil());

        assert_eq!(conversion_cause(&stacktrace), Some(cause.clone()));
        assert_eq!(
            format_error_inner(atom("badarg"), stacktrace),
            cause,
            "the registered callback must return the EEP-54 argument map"
        );
    }

    #[test]
    fn malformed_stacktrace_degrades_to_an_empty_map() {
        assert_eq!(
            format_error_inner(atom("badarg"), Term::nil()),
            Term::map_from_pairs(Vec::new())
        );
    }
}
