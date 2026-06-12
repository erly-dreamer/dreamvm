//! `persistent_term:*` BIF bodies (Chain S Phase 1 -- per-VM table).

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::helpers::{atom_term, badarg};
use crate::store::{PersistentTermTable, PutNewOutcome};

/// The interned `ok` atom term, shared by `put/2` and `put_new/2`.
fn ok_atom() -> Term {
    static OK: OnceLock<erly_symbols::Atom> = OnceLock::new();
    Term::atom(
        OK.get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("atom"))
            .clone(),
    )
}

pub fn persistent_term_put_inner(
    key: Term,
    value: Term,
    table: &PersistentTermTable,
) -> Result<Term, Exception> {
    table.put(key, value);
    Ok(ok_atom())
}

pub fn persistent_term_get_1_inner(
    key: Term,
    table: &PersistentTermTable,
) -> Result<Term, Exception> {
    match table.get(&key) {
        Some(v) => Ok(v),
        None => Err(badarg()),
    }
}

pub fn persistent_term_get_2_inner(
    key: Term,
    default: Term,
    table: &PersistentTermTable,
) -> Result<Term, Exception> {
    Ok(table.get(&key).unwrap_or(default))
}

pub fn persistent_term_erase_1_inner(
    key: Term,
    table: &PersistentTermTable,
) -> Result<Term, Exception> {
    let removed = table.erase(&key);
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = if removed {
        TRUE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("atom"))
            .clone()
    } else {
        FALSE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("atom"))
            .clone()
    };
    Ok(Term::atom(atom))
}

pub fn persistent_term_erase_0_inner(table: &PersistentTermTable) -> Result<Term, Exception> {
    table.erase_all();
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    Ok(Term::atom(
        TRUE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("atom"))
            .clone(),
    ))
}

pub fn persistent_term_get_0_inner(table: &PersistentTermTable) -> Result<Term, Exception> {
    let mut result = Term(Repr::Nil);
    for (k, v) in table.all_pairs() {
        let pair = Term(Repr::Tuple(Box::new(vec![k, v])));
        result = Term(Repr::Cons(Box::new((pair, result))));
    }
    Ok(result)
}

/// `persistent_term:put_new/2` (OTP 28.4+) -- atomic insert-if-absent.
///
/// Matches OTP's `put_common(..., am_true)`
/// (`erl_bif_persistent.c:319-322,726-734`):
/// - Key absent: store and return `ok`.
/// - Key present with the same value (`=:=`): no-op, return `ok`.
/// - Key present with a different value: raise `badarg`.
///
/// Race-free vs concurrent `put/2`/`erase/1`: the read + compare + write
/// happen under one write lock inside `PersistentTermTable::put_new`.
pub fn persistent_term_put_new_2_inner(
    key: Term,
    value: Term,
    table: &PersistentTermTable,
) -> Result<Term, Exception> {
    match table.put_new(key, value) {
        PutNewOutcome::Inserted | PutNewOutcome::AlreadyPresentSame => Ok(ok_atom()),
        PutNewOutcome::AlreadyPresentDifferent => Err(badarg()),
    }
}

pub fn persistent_term_info_0_inner(table: &PersistentTermTable) -> Result<Term, Exception> {
    let (count, memory) = table.info();
    static COUNT_KEY: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static MEMORY_KEY: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let count_key = atom_term("count", &COUNT_KEY);
    let memory_key = atom_term("memory", &MEMORY_KEY);
    // SAFETY: "count" < "memory" in lexicographic atom order; pairs are in
    // strictly ascending BEAM term order by construction.
    Ok(Term::map_from_sorted_unchecked(vec![
        (count_key, Term::from(count as i64)),
        (memory_key, Term::from(memory as i64)),
    ]))
}
