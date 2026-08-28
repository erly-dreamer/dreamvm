//! BIF registry and dispatch table for `dreamvm-bif-asn1`.
//!
//! [`BIF_REGISTRY`] is the static slice of the three `asn1rt_nif:*` BIFs.
//! [`BifTable`] is built at VM startup from the registry.
//!
//! BIF surface:
//! - `asn1rt_nif:encode_per_complete/1`
//! - `asn1rt_nif:decode_ber_tlv/1`
//! - `asn1rt_nif:encode_ber_tlv/1`
//!
//! These are the three functions OTP's `asn1rt_nif` NIF normally provides.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::collections::HashMap;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{BifRef, BifResolver, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::ber::{decode_ber_tlv_shim, encode_ber_tlv_shim};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::per::encode_per_complete_shim;

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// BIF function pointer type (matches the shape used in `dreamvm-bif-erlang`
/// and `dreamvm-bif-lists`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct BifEntry {
    /// Erlang module (always `"asn1rt_nif"`).
    pub module: &'static str,
    /// Erlang function name.
    pub function: &'static str,
    /// Erlang arity.
    pub arity: u32,
    /// Reduction cost assigned to the BIF. All three BIFs are
    /// data-proportional; this is a fixed placeholder that can be
    /// recalibrated against a measured certificate-sized workload.
    pub cost: u32,
    /// The BIF function pointer.
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Static BIF registry for `asn1rt_nif:*`.
///
/// Index into this slice is stable within a VM instance (the `BifRef` index).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "asn1rt_nif",
        function: "encode_per_complete",
        arity: 1,
        cost: 10,
        func: encode_per_complete_shim,
    },
    BifEntry {
        module: "asn1rt_nif",
        function: "decode_ber_tlv",
        arity: 1,
        cost: 10,
        func: decode_ber_tlv_shim,
    },
    BifEntry {
        module: "asn1rt_nif",
        function: "encode_ber_tlv",
        arity: 1,
        cost: 10,
        func: encode_ber_tlv_shim,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// Runtime dispatch table for `asn1rt_nif:*`.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps `(module, function,
/// arity)` MFA triples to [`BifRef`] handles.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the registry registers the same
    /// module/function/arity triple more than once.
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
                "duplicate asn1 BIF registration for {}:{}/{} at index {idx}",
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
    /// # Panics
    ///
    /// Panics if `bif` does not index an entry in [`BIF_REGISTRY`] (for
    /// example, a handle that came from a different crate's registry).
    ///
    /// # Errors
    ///
    /// Returns [`Err`](Result::Err) carrying the `Exception` the BIF raised
    /// when a BIF body exits instead of returning a value (for example,
    /// `decode_ber_tlv/1` on a malformed TLV).
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (asn1 registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        match (entry.func)(args) {
            dreamvm_error::NativeOutcome::Except(e) => Err(e),
            other => Ok(other),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    #[test]
    fn registry_has_three_bifs() {
        assert_eq!(BIF_REGISTRY.len(), 3, "must have exactly 3 asn1rt_nif BIFs");
    }

    #[test]
    fn bif_table_lookup_all_three() {
        let table = BifTable::new();
        assert!(
            table
                .lookup("asn1rt_nif", "encode_per_complete", 1)
                .is_some()
        );
        assert!(table.lookup("asn1rt_nif", "decode_ber_tlv", 1).is_some());
        assert!(table.lookup("asn1rt_nif", "encode_ber_tlv", 1).is_some());
        // Non-existent BIF.
        assert!(table.lookup("asn1rt_nif", "no_such_bif", 1).is_none());
    }

    #[test]
    fn dispatch_decode_ber_tlv_via_table() {
        let table = BifTable::new();
        let bif_ref = table
            .lookup("asn1rt_nif", "decode_ber_tlv", 1)
            .expect("decode_ber_tlv must be registered");
        // Decode INTEGER zero: <<2, 1, 0>>.
        let args = vec![Term::binary(vec![0x02, 0x01, 0x00])];
        let bif_return = table
            .dispatch(bif_ref, &args)
            .expect("dispatch must succeed");
        let result = match bif_return {
            dreamvm_error::NativeOutcome::Return(t) => t,
            _ => panic!("expected NativeOutcome::Return, got Trap"),
        };
        // Result: {{2, <<0>>}, <<>>}
        match result.view() {
            ReprView::Tuple(e) if e.len() == 2 => match e[0].view() {
                ReprView::Tuple(inner) if inner.len() == 2 => {
                    assert_eq!(inner[0], Term::int(2));
                }
                _ => panic!("TLV must be {{Tag, Value}} tuple"),
            },
            _ => panic!("result must be {{TLV, Rest}} tuple"),
        }
    }
}
