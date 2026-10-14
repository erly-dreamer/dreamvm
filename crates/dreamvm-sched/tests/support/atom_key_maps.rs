//! Compare atom-key ETF map fields without imposing a pair wire order.

use erly_etf::Term;

pub fn order_atom_key_pairs(pairs: &mut [(Term, Term)]) {
    assert!(
        pairs.iter().all(|(key, _)| matches!(key, Term::Atom(_))),
        "this oracle map must have atom keys",
    );
    pairs.sort_unstable_by(|(left, _), (right, _)| {
        let (Term::Atom(left), Term::Atom(right)) = (left, right) else {
            unreachable!("validated atom keys");
        };
        left.cmp(right)
    });
    assert!(
        pairs.windows(2).all(|rows| rows[0].0 != rows[1].0),
        "ETF maps cannot contain duplicate keys",
    );
}
