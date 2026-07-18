//! Port BIF inventory.
//!
//! The port BIFs (`open_port/2`, `port_command/2`, `port_close/1`,
//! `port_connect/2`, and `port_info/1-2`) mutate a VM-owned
//! [`PortTable`](crate::PortTable) and
//! may need the current Tokio runtime. The interpreter therefore routes them
//! through its scheduler-aware port intercept rather than the context-free
//! [`BifFn`] signature.
//!
//! This module keeps those MFAs discoverable to inventory, documentation, and
//! resolver tooling. The function pointers are defensive stubs; live scheduled
//! calls reach the implementations in [`crate::ops`].

use std::collections::HashMap;

use dreamvm_error::{BifCostMetadata, BifSchedule, Exception, ReductionChargeOwner};
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The BIF function pointer type.
///
/// Port BIFs cannot use this signature because it carries neither a mutable
/// [`PortTable`](crate::PortTable) nor a Tokio handle. The alias keeps the
/// inventory compatible with the workspace's aggregate BIF resolver.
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
    /// Legacy inventory cost. Live port dispatch accounts reductions at the
    /// interpreter intercept and does not consult this field.
    pub cost: u32,
    /// Cold metadata recording that the live runtime intercept owns charging.
    pub cost_metadata: BifCostMetadata,
    /// BIF body stub.
    ///
    /// Defensive stub. Scheduled calls use the interpreter's port intercept.
    pub func: BifFn,
}

const RUNTIME_INTERCEPT_COST_METADATA: BifCostMetadata =
    BifCostMetadata::explicit(ReductionChargeOwner::RuntimeIntercept, BifSchedule::Normal);

// ---------------------------------------------------------------------------
// Defensive stub bodies; real dispatch carries scheduler context.
// ---------------------------------------------------------------------------

fn stub_badarg(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    dreamvm_error::NativeOutcome::Except(Exception::badarg_no_interner())
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The `erlang` port BIF inventory.
///
/// These six entries make the surface visible to the aggregate resolver. Their
/// function pointers are stubs; the interpreter intercept owns live dispatch.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "erlang",
        function: "open_port",
        arity: 2,
        cost: 5,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_close",
        arity: 1,
        cost: 2,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_command",
        arity: 2,
        cost: 2,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_connect",
        arity: 2,
        cost: 1,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_info",
        arity: 1,
        cost: 1,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: stub_badarg,
    },
    BifEntry {
        module: "erlang",
        function: "port_info",
        arity: 2,
        cost: 1,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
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
    /// Port BIFs cannot be dispatched through this context-free path; the
    /// stubs return `error:badarg`. Live calls use the interpreter's
    /// scheduler-aware port intercept.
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
        assert!(BIF_REGISTRY.iter().all(|entry| {
            entry.cost_metadata
                == BifCostMetadata::explicit(
                    ReductionChargeOwner::RuntimeIntercept,
                    BifSchedule::Normal,
                )
        }));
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
