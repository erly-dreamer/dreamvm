//! Decoding of Erlang strings received over distribution.

use erly_etf::Term;

/// Decode a proper list of code points into a `String`, including code points
/// above 255.
pub fn charlist_to_string(term: &Term) -> String {
    let Term::List { elements, tail } = term else {
        panic!("expected a charlist, got {term:?}");
    };
    assert!(
        matches!(**tail, Term::Nil),
        "charlist must be a proper list; got tail {tail:?}"
    );
    elements
        .iter()
        .map(|el| match el {
            Term::SmallInteger(b) => char::from(*b),
            Term::Integer(c) => u32::try_from(*c)
                .ok()
                .and_then(char::from_u32)
                .unwrap_or_else(|| panic!("invalid code point {c}")),
            other => panic!("charlist element must be an integer; got {other:?}"),
        })
        .collect()
}
