use rustler::{Atom, Term};

fn reverse_comparison(term: Term<'_>, atom: Atom) -> bool {
    term == atom
}

fn main() {}
