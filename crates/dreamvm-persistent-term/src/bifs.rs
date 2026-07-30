//! `persistent_term` BIF bodies backed by a per-VM table.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::Term;

use crate::helpers::{atom_term, badarg};
use crate::store::{PersistentTermTable, PutNewOutcome};

pub fn persistent_term_put_inner(
    key: Term,
    value: Term,
    table: &PersistentTermTable,
) -> Result<(Term, u32), Exception> {
    table.put(key, value);
    Ok((Term::cached_ok(), 0))
}

pub fn persistent_term_get_1_inner(
    key: Term,
    table: &PersistentTermTable,
) -> Result<(Term, u32), Exception> {
    match table.get(&key) {
        Some(v) => Ok((v, 0)),
        None => Err(badarg()),
    }
}

pub fn persistent_term_get_2_inner(
    key: Term,
    default: Term,
    table: &PersistentTermTable,
) -> Result<(Term, u32), Exception> {
    Ok((table.get(&key).unwrap_or(default), 0))
}

pub fn persistent_term_erase_1_inner(
    key: Term,
    table: &PersistentTermTable,
) -> Result<(Term, u32), Exception> {
    let removed = table.erase(&key);
    let result = if removed {
        Term::cached_true()
    } else {
        Term::cached_false()
    };
    Ok((result, 0))
}

pub fn persistent_term_get_0_inner(table: &PersistentTermTable) -> Result<(Term, u32), Exception> {
    let mut result = Term::nil();
    let pairs = table.all_pairs();
    let reductions = pairs.len().min(u32::MAX as usize) as u32;
    for (k, v) in pairs {
        let pair = Term::tuple(vec![k, v]);
        result = Term::cons(pair, result);
    }
    Ok((result, reductions))
}

/// `persistent_term:put_new/2`: atomic insert-if-absent.
///
/// Mirrors OTP's `put_common` with the `am_true` flag:
/// - Key absent: store and return `ok`.
/// - Key present with the same value (`=:=`): no-op, return `ok`.
/// - Key present with a different value: raise `badarg`.
///
/// The read, compare, and write run under one write lock inside
/// [`PersistentTermTable::put_new`], so the decision is race-free against a
/// concurrent `put/2` or `erase/1`.
pub fn persistent_term_put_new_2_inner(
    key: Term,
    value: Term,
    table: &PersistentTermTable,
) -> Result<(Term, u32), Exception> {
    match table.put_new(key, value) {
        PutNewOutcome::Inserted | PutNewOutcome::AlreadyPresentSame => Ok((Term::cached_ok(), 0)),
        PutNewOutcome::AlreadyPresentDifferent => Err(badarg()),
    }
}

pub fn persistent_term_info_0_inner(table: &PersistentTermTable) -> Result<(Term, u32), Exception> {
    let (count, memory) = table.info();
    static COUNT_KEY: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static MEMORY_KEY: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let count_key = atom_term("count", &COUNT_KEY);
    let memory_key = atom_term("memory", &MEMORY_KEY);
    // SAFETY: "count" < "memory" in lexicographic atom order; pairs are in
    // strictly ascending BEAM term order by construction.
    Ok((
        Term::map_from_sorted_unchecked(vec![
            (count_key, Term::from(count as i64)),
            (memory_key, Term::from(memory as i64)),
        ]),
        count.min(u32::MAX as usize) as u32,
    ))
}
