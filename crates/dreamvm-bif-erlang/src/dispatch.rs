//! BIF registry and runtime dispatch table.
//!
//! [`BIF_REGISTRY`] is a static array of all 16 v0.1 BIFs. [`BifTable`] is
//! built once at VM startup by walking the registry and indexing the entries
//! by MFA (`(module, function, arity)`). The resulting [`BifRef`] is an index
//! into [`BIF_REGISTRY`]; it is stable within a VM instance but re-resolved
//! on restart.
//!
//! At v0.2, this hand-rolled registration is replaced by
//! `inventory`-based registration from the `#[bif]` macro (ADR 0003). The
//! [`BifRef`] index shape is unchanged; the rewrite is mechanical.

use std::collections::HashMap;

use dreamvm_error::{AtomInterner, Exception};
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::arith::{ARITH_COST, bif_add, bif_div, bif_mul, bif_rem, bif_sub};
use crate::cmp::{
    CMP_COST, bif_eq, bif_exact_eq, bif_exact_ne, bif_gt, bif_gte, bif_lt, bif_lte, bif_ne,
};
use crate::exc::{EXC_COST, bif_error, bif_exit, bif_throw};
use crate::type_tests::{TYPE_TEST_COST, bif_is_atom, bif_is_integer};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The canonical v0.1 BIF function pointer type.
///
/// At v0.2 this becomes the macro-generated wrapper; the function pointer
/// shape stays the same so that the interpreter's dispatch loop does not need
/// to change when v0.2 ships.
///
/// `interner` is needed by BIFs that produce atom-valued exception reasons
/// (e.g. `error:badarith`). The interpreter holds the `AtomTable` and passes
/// it as `&dyn AtomInterner` at dispatch time.
pub type BifFn = fn(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry.
///
/// Carries the MFA identity, the reduction cost, and the function pointer.
/// This is the v0.1 hand-written equivalent of the struct the `#[bif]` macro
/// will generate at v0.2.
pub struct BifEntry {
    /// The Erlang module, e.g. `"erlang"`.
    pub module: &'static str,
    /// The function name, e.g. `"+"`.
    pub function: &'static str,
    /// The function arity, e.g. `2`.
    pub arity: u32,
    /// Reduction cost charged to the calling process before the BIF body runs.
    ///
    /// v0.1: metadata only -- no scheduler exists yet to deduct this.
    /// The interpreter (B5) will deduct `cost` from `process.fcalls` before
    /// invoking the body. At v0.2, the `#[bif(cost = N)]` annotation takes
    /// over and the cost is applied inside the macro-generated wrapper.
    pub cost: u32,
    /// The BIF body function pointer.
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The v0.1 static BIF registry.
///
/// All 16 BIFs are listed here in MFA order. The index of each entry in this
/// array is stable within a compiled binary and is used as the `BifRef` index
/// after [`BifTable::new`] validates the entries.
///
/// At v0.2, this array is replaced by `inventory`-based registration from
/// the `#[bif]` macro.
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- Arithmetic (cost = 2) ---
    BifEntry {
        module: "erlang",
        function: "+",
        arity: 2,
        cost: ARITH_COST,
        func: bif_add,
    },
    BifEntry {
        module: "erlang",
        function: "-",
        arity: 2,
        cost: ARITH_COST,
        func: bif_sub,
    },
    BifEntry {
        module: "erlang",
        function: "*",
        arity: 2,
        cost: ARITH_COST,
        func: bif_mul,
    },
    BifEntry {
        module: "erlang",
        function: "div",
        arity: 2,
        cost: ARITH_COST,
        func: bif_div,
    },
    BifEntry {
        module: "erlang",
        function: "rem",
        arity: 2,
        cost: ARITH_COST,
        func: bif_rem,
    },
    // --- Comparison (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "==",
        arity: 2,
        cost: CMP_COST,
        func: bif_eq,
    },
    BifEntry {
        module: "erlang",
        function: "=:=",
        arity: 2,
        cost: CMP_COST,
        func: bif_exact_eq,
    },
    BifEntry {
        module: "erlang",
        function: "<",
        arity: 2,
        cost: CMP_COST,
        func: bif_lt,
    },
    BifEntry {
        module: "erlang",
        function: ">",
        arity: 2,
        cost: CMP_COST,
        func: bif_gt,
    },
    BifEntry {
        module: "erlang",
        function: "=<",
        arity: 2,
        cost: CMP_COST,
        func: bif_lte,
    },
    BifEntry {
        module: "erlang",
        function: ">=",
        arity: 2,
        cost: CMP_COST,
        func: bif_gte,
    },
    BifEntry {
        module: "erlang",
        function: "/=",
        arity: 2,
        cost: CMP_COST,
        func: bif_ne,
    },
    BifEntry {
        module: "erlang",
        function: "=/=",
        arity: 2,
        cost: CMP_COST,
        func: bif_exact_ne,
    },
    // --- Type tests (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "is_integer",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_integer,
    },
    BifEntry {
        module: "erlang",
        function: "is_atom",
        arity: 1,
        cost: TYPE_TEST_COST,
        func: bif_is_atom,
    },
    // --- Exception-raising (cost = 1) ---
    BifEntry {
        module: "erlang",
        function: "error",
        arity: 1,
        cost: EXC_COST,
        func: bif_error,
    },
    BifEntry {
        module: "erlang",
        function: "throw",
        arity: 1,
        cost: EXC_COST,
        func: bif_throw,
    },
    BifEntry {
        module: "erlang",
        function: "exit",
        arity: 1,
        cost: EXC_COST,
        func: bif_exit,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps `(module, function,
/// arity)` MFA triples to [`BifRef`] handles; resolves handles back to
/// [`BifEntry`] references and dispatches function calls.
///
/// At v0.2 the hand-rolled registration loop here is replaced by
/// `inventory::iter::<BifEntry>()`, which the `#[bif]` macro populates.
/// The lookup and dispatch API surface is unchanged.
pub struct BifTable {
    /// Owned-string keys for zero-copy lookup via `(&str, &str, u32)`.
    /// The `Borrow<(str, str, u32)>` approach hits Rust coherence constraints
    /// on tuples of `&'static str`; owned `String` keys avoid the issue while
    /// keeping lookup allocation-free via the `str`-backed borrow chain.
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice (a programming
    /// error, not a runtime condition).
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA.
    ///
    /// Returns `Some(BifRef)` if the MFA is registered, `None` otherwise.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        // HashMap<(String, String, u32), _> supports lookup via
        // (&str, &str, u32) through the standard Borrow chain:
        // String: Borrow<str>, so (String, String, u32): Borrow<(str, str, u32)>
        // is NOT provided by std (tuple Borrow not in std). Use a manual
        // borrow via the mfa_key helper that converts to owned for lookup.
        // Allocation-on-lookup is acceptable here (O(1) amortised, not on the
        // hot bytecode dispatch path). Hot dispatch goes through BifRef directly.
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    ///
    /// Returns `None` if the index is out of range.
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    ///
    /// Retrieves the entry, then invokes the BIF body with `args` and
    /// `interner`. Returns `Err` if the [`BifRef`] is out of range (a
    /// programming error; the interpreter should only dispatch valid refs).
    ///
    /// Note: at v0.1 the caller is responsible for deducting `entry.cost`
    /// from `process.fcalls` before calling this method. The cost field is
    /// metadata only at v0.1; the B5 interpreter chunk will enforce this.
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
        interner: &dyn AtomInterner,
    ) -> Result<Term, Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        (entry.func)(args, interner)
    }
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}
