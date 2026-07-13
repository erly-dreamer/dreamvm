//! BIF registry and runtime dispatch table for `dreamvm-port`.
//!
//! The port BIFs (`open_port/2`, `port_command/2`, `port_close/1`,
//! `port_info/1-2`) are stateful: they mutate the [`PortTable`] and require
//! a `tokio::runtime::Handle`.  These are not available through the standard
//! `BifFn = fn(&[Term]) -> Result<Term, Exception>` signature used by the
//! `#[bif]` macro and the other BIF crates.
//!
//! At v0.3 the port BIFs are therefore NOT registered in the MFA-keyed BIF
//! dispatch table used by `dreamvm-interp`'s `ApplyBif` instruction.  Instead,
//! the scheduler calls them directly via helper methods on the context that
//! owns both the `PortTable` and the tokio handle.
//!
//! This module exports the [`BIF_REGISTRY`] static and [`BifTable`] struct
//! for registry introspection (e.g. documentation, tooling, and the Z1
//! oracle coverage pass).  The actual dispatch path at v0.3 is out-of-band.
//!
//! ## Deferral note
//!
//! Wiring port BIFs through `#[bif]` requires extending the macro to accept
//! context-carrying wrappers (similar to `#[bif(wants_process = true)]` from
//! E1).  This extension defers to v0.4 when the port workload surfaces a
//! concrete integration consumer.  The scope doc open question records this.
//!
//! ## BIF registry shape
//!
//! Mirrors `dreamvm-persistent-term::dispatch` exactly: same [`BifEntry`]
//! struct, same [`BifFn`] type alias, same [`BifTable`] API.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The BIF function pointer type.
///
/// Port BIFs are not dispatchable through this signature at v0.3 (they require
/// mutable `PortTable` + tokio handle).  The type alias is retained for
/// registry consistency with other BIF crates.
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry.
pub struct BifEntry {
    /// The Erlang module (`"erlang"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// BIF body stub.
    ///
    /// Port BIFs cannot be invoked through this pointer at v0.3; calling it
    /// always returns `error:badarg`.  The real dispatch is out-of-band via
    /// `PortTable` method calls from the scheduler.
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// Stub bodies (v0.3 placeholder; real dispatch is out-of-band)
// ---------------------------------------------------------------------------

fn stub_badarg(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    dreamvm_error::NativeOutcome::Except(Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The v0.6-IN `erlang:` port BIF registry.
///
/// 6 BIFs: `open_port/2`, `port_command/2`, `port_close/1`, `port_connect/2`,
/// `port_info/1`, `port_info/2`.  At v0.3 the `func` pointers are stubs; real
/// dispatch is out-of-band (see module doc).
///
/// Cost rationale:
/// - `open_port/2`: `cost = 5` -- OS fork/exec.
/// - `port_command/2`: `cost = 2` -- async stdin write (trap-resume).
/// - `port_close/1`: `cost = 2` -- descriptor close + async child cleanup.
/// - `port_connect/2`: `cost = 1` -- owner-field update.
/// - `port_info/1-2`: `cost = 1` -- O(1) table lookup.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "erlang",
        function: "open_port",
        arity: 2,
        cost: 5,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_close",
        arity: 1,
        cost: 2,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_command",
        arity: 2,
        cost: 2,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_connect",
        arity: 2,
        cost: 1,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_info",
        arity: 1,
        cost: 1,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_info",
        arity: 2,
        cost: 1,
        func: stub_badarg,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime `erlang:` port BIF dispatch table.
///
/// Built once at VM startup from [`BIF_REGISTRY`].  API mirrors
/// `dreamvm-persistent-term::BifTable` exactly.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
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
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    ///
    /// **v0.3 note**: port BIFs cannot be dispatched through this path; the
    /// stubs always return `error:badarg`.  Real dispatch is out-of-band via
    /// `PortTable` methods.
    pub fn dispatch(&self, bif: BifRef, args: &[Term]) -> dreamvm_error::NativeOutcome {
        // Out-of-range BifRef is a caller bug at a protocol boundary; return
        // badarg rather than panic (stewardship resilience principle:
        // errors-as-values at boundaries).
        let Some(entry) = BIF_REGISTRY.get(bif.index() as usize) else {
            return dreamvm_error::NativeOutcome::Except(Exception::badarg_no_interner());
        };
        (entry.func)(args)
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_six_entries() {
        assert_eq!(BIF_REGISTRY.len(), 6);
    }

    #[test]
    fn open_port_2_is_registered() {
        let table = BifTable::new();
        let r = table.lookup("erlang", "open_port", 2);
        assert!(r.is_some(), "open_port/2 must be in the table");
    }

    #[test]
    fn port_command_2_is_registered() {
        let table = BifTable::new();
        let r = table.lookup("erlang", "port_command", 2);
        assert!(r.is_some(), "port_command/2 must be in the table");
    }

    #[test]
    fn port_close_1_is_registered() {
        let table = BifTable::new();
        let r = table.lookup("erlang", "port_close", 1);
        assert!(r.is_some(), "port_close/1 must be in the table");
    }

    #[test]
    fn port_connect_2_is_registered() {
        let table = BifTable::new();
        let r = table.lookup("erlang", "port_connect", 2);
        assert!(r.is_some(), "port_connect/2 must be in the table");
    }

    #[test]
    fn port_info_1_and_2_are_registered() {
        let table = BifTable::new();
        assert!(table.lookup("erlang", "port_info", 1).is_some());
        assert!(table.lookup("erlang", "port_info", 2).is_some());
    }

    #[test]
    fn all_entries_have_nonzero_cost() {
        for entry in BIF_REGISTRY {
            assert!(
                entry.cost > 0,
                "BIF {}:{}/{} has zero cost",
                entry.module,
                entry.function,
                entry.arity
            );
        }
    }

    #[test]
    fn dispatch_out_of_range_bif_ref_returns_badarg() {
        // Out-of-range BifRef must return Err (badarg), not panic.
        // Stewardship: errors-as-values at protocol boundaries.
        let table = BifTable::new();
        let out_of_range = BifRef::new(9999);
        let result = table.dispatch(out_of_range, &[]);
        assert!(
            result.into_sync_result().is_err(),
            "dispatch with out-of-range BifRef must return Err, not panic"
        );
    }
}
