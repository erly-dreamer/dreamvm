//! Shared `MockInterner` test helper.
//!
//! Re-used by all BIF test modules. The same pattern as in `dreamvm-error`'s
//! exception_constructors test.

pub use dreamvm_error::AtomInterner;
use dreamvm_term::AtomIndex;
use erly_symbols::Atom;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

/// Deterministic atom interner for tests.
///
/// Assigns sequential indices starting at 1; zero is reserved.
/// Two calls with the same name return equal `AtomIndex` values.
///
/// Uses `RefCell<HashMap>` + `AtomicU32` for interior mutability so that it
/// implements `AtomInterner` with `&self` (matching `AtomTable`'s contract).
pub struct MockInterner {
    table: RefCell<HashMap<String, u32>>,
    next: AtomicU32,
}

impl MockInterner {
    pub fn new() -> Self {
        Self {
            table: RefCell::new(HashMap::new()),
            next: AtomicU32::new(1),
        }
    }
}

impl Default for MockInterner {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomInterner for MockInterner {
    fn intern(&self, name: &str) -> AtomIndex {
        let mut table = self.table.borrow_mut();
        let index = *table
            .entry(name.to_string())
            .or_insert_with(|| self.next.fetch_add(1, Ordering::Relaxed));
        let atom: Atom = name.parse().expect("valid atom");
        AtomIndex::pack(atom, index, 0)
    }
}

/// Returns the atom `true` as a `Term`, via `MockInterner`.
#[allow(dead_code)]
pub fn true_term(i: &MockInterner) -> dreamvm_term::Term {
    dreamvm_term::Term(dreamvm_term::Repr::Atom(i.intern("true")))
}

/// Returns the atom `false` as a `Term`, via `MockInterner`.
#[allow(dead_code)]
pub fn false_term(i: &MockInterner) -> dreamvm_term::Term {
    dreamvm_term::Term(dreamvm_term::Repr::Atom(i.intern("false")))
}
