//! `persistent_term:*` BIF bodies.
//!
//! Each function implements one BIF from OTP's `persistent_term` module.
//! All bodies are pure over `Term`; I/O and scheduling coordination are absent
//! at this layer (see the heap-scan-on-write deferral note in `store.rs`).
//!
//! ## OTP citations
//!
//! Primary source: `erts/emulator/beam/erl_bif_persistent.c`
//! Secondary source: `erts/preloaded/src/persistent_term.erl`

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::helpers::{atom_term, badarg};
use crate::store::{erase_all, store_info, store_read, store_write};

// ---------------------------------------------------------------------------
// persistent_term:put/2
// ---------------------------------------------------------------------------

/// Store `Value` under `Key` in the global persistent-term table.
///
/// If a previous value existed for `Key`, it is dropped. In OTP, dropping a
/// previous value triggers a heap-scan across all processes; at v0.3 this is
/// deferred because DREAM's `Term::clone()` is a deep copy (see `store.rs`).
///
/// Returns `ok`.
///
/// OTP source: `erl_bif_persistent.c` `persistent_term_put_2`.
/// OTP spec: `erts/preloaded/src/persistent_term.erl` line 251.
pub fn persistent_term_put_inner(key: Term, value: Term) -> Result<Term, Exception> {
    let mut guard = store_write();
    guard.insert(key, value);
    // Return atom `ok`. OnceLock ensures the atom is interned only once.
    static OK: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ASCII atom is valid"))
        .clone();
    Ok(Term::atom(atom))
}

// ---------------------------------------------------------------------------
// persistent_term:get/1
// ---------------------------------------------------------------------------

/// Retrieve the value stored under `Key`.
///
/// Returns a deep copy of the stored value (see `store.rs` for the deep-copy
/// rationale). Raises `error:badarg` if `Key` is not present.
///
/// OTP source: `erl_bif_persistent.c` `persistent_term_get_2` (the 1-arg
/// user-visible BIF). OTP raises `BADARG` when the key is absent.
/// OTP spec: `erts/preloaded/src/persistent_term.erl` line 195.
pub fn persistent_term_get_1_inner(key: Term) -> Result<Term, Exception> {
    let guard = store_read();
    match guard.get(&key) {
        // Term::clone() is a deep copy; the returned value is independent of
        // the store's allocation.
        Some(value) => Ok(value.clone()),
        None => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// persistent_term:get/2
// ---------------------------------------------------------------------------

/// Retrieve the value stored under `Key`, returning `Default` if absent.
///
/// Never raises. Returns a deep copy of the stored value when present, or
/// a deep copy of `Default` when absent.
///
/// OTP source: `erl_bif_persistent.c` (3-arg BIF covering this shape).
/// OTP spec: `erts/preloaded/src/persistent_term.erl` line 215.
pub fn persistent_term_get_2_inner(key: Term, default: Term) -> Result<Term, Exception> {
    let guard = store_read();
    match guard.get(&key) {
        Some(value) => Ok(value.clone()),
        None => Ok(default),
    }
}

// ---------------------------------------------------------------------------
// persistent_term:erase/1
// ---------------------------------------------------------------------------

/// Remove the entry for `Key`.
///
/// Returns `true` if the key was present, `false` otherwise.
///
/// OTP source: `erl_bif_persistent.c` `persistent_term_erase_1`.
/// OTP spec: `erts/preloaded/src/persistent_term.erl` line 163.
pub fn persistent_term_erase_1_inner(key: Term) -> Result<Term, Exception> {
    let mut guard = store_write();
    let removed = guard.remove(&key).is_some();
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = if removed {
        TRUE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("ASCII atom is valid"))
            .clone()
    } else {
        FALSE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("ASCII atom is valid"))
            .clone()
    };
    Ok(Term::atom(atom))
}

// ---------------------------------------------------------------------------
// persistent_term:erase/0
// ---------------------------------------------------------------------------

/// Remove all persistent terms.
///
/// Not in OTP's public API; provided for DREAM's test-teardown and
/// administrative convenience. Returns `true`.
///
/// This is an extension BIF. Pure-BEAM code does not call `erase/0`
/// (the module only exports `erase/1`). DREAM registers it as an additive
/// extension (DREAM-extensions are additive per the stewardship doc).
pub fn persistent_term_erase_0_inner() -> Result<Term, Exception> {
    erase_all();
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = TRUE_ATOM
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("ASCII atom is valid"))
        .clone();
    Ok(Term::atom(atom))
}

// ---------------------------------------------------------------------------
// persistent_term:get/0
// ---------------------------------------------------------------------------

/// Return all `[{Key, Value}]` pairs as a proper Erlang list.
///
/// The list is in unspecified key order (HashMap iteration order). Each key
/// and value is a deep copy.
///
/// OTP source: `erl_bif_persistent.c` `persistent_term_get_1` (the 0-arg
/// user BIF that returns all entries as a list).
/// OTP spec: `erts/preloaded/src/persistent_term.erl` line 174.
pub fn persistent_term_get_0_inner() -> Result<Term, Exception> {
    let guard = store_read();
    // Build a proper list [H | T] from the HashMap entries.
    // We iterate in HashMap order (unspecified) to match OTP, which also
    // returns entries in implementation-defined order.
    let mut result = Term(Repr::Nil);
    for (k, v) in guard.iter() {
        let pair = Term(Repr::Tuple(vec![k.clone(), v.clone()]));
        result = Term(Repr::Cons(Box::new((pair, result))));
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// persistent_term:info/0
// ---------------------------------------------------------------------------

/// Return a map with at least `count` and `memory` keys.
///
/// OTP spec: `erts/preloaded/src/persistent_term.erl` line 229.
///
/// v0.3 returns `memory` as an approximation: `count * size_of::<Term>() * 2`.
/// OTP's `memory` reflects the literal-allocator footprint; that allocation
/// model does not exist at v0.3. The approximation is documented and is
/// correct in direction (0 entries = 0 memory; more entries = more memory).
pub fn persistent_term_info_0_inner() -> Result<Term, Exception> {
    let (count, memory) = store_info();

    static COUNT_KEY: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static MEMORY_KEY: OnceLock<erly_symbols::Atom> = OnceLock::new();

    let count_key = atom_term("count", &COUNT_KEY);
    let memory_key = atom_term("memory", &MEMORY_KEY);

    let count_val = Term::from(count as i64);
    let memory_val = Term::from(memory as i64);

    // Build a sorted-Vec map matching dreamvm-term's Repr::Map invariant.
    // `atom("count")` vs `atom("memory")`: sorted BEAM term order for atoms
    // is lexicographic. "count" < "memory" lexicographically.
    let pairs = vec![(count_key, count_val), (memory_key, memory_val)];
    Ok(Term::map_from_sorted(pairs))
}
