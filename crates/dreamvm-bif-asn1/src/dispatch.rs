//! BIF registry and dispatch table for `dreamvm-bif-asn1`.
//!
//! [`BIF_REGISTRY`] is the static slice of all three `asn1rt_nif:*` BIFs.
//! [`BifTable`] is built at VM startup from the registry.
//!
//! BIF surface (3 BIFs):
//! - `asn1rt_nif:encode_per_complete/1`
//! - `asn1rt_nif:decode_ber_tlv/1`
//! - `asn1rt_nif:encode_ber_tlv/1`
//!
//! These are the three functions that OTP's `asn1rt_nif.so` NIF normally
//! provides (see `lib/asn1/src/asn1rt_nif.erl` and
//! `lib/asn1/c_src/asn1_erl_nif.c`).

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::ber::{decode_ber_tlv, encode_ber_tlv};
use crate::per::encode_per_complete;

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// BIF function pointer type (matches the shape used in `dreamvm-bif-erlang`
/// and `dreamvm-bif-lists`).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Shims (extract args, call inner)
// ---------------------------------------------------------------------------

fn shim_encode_per_complete(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    encode_per_complete(args[0].clone())
}

fn shim_decode_ber_tlv(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    decode_ber_tlv(args[0].clone())
}

fn shim_encode_ber_tlv(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    encode_ber_tlv(args[0].clone())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry.
pub struct BifEntry {
    /// Erlang module (always `"asn1rt_nif"`).
    pub module: &'static str,
    /// Erlang function name.
    pub function: &'static str,
    /// Erlang arity.
    pub arity: u32,
    /// Reduction cost. All three BIFs are data-proportional; a fixed cost
    /// of 10 reductions per call is a conservative placeholder. Calibrate
    /// with `criterion` benchmarks when the scheduler is active (v0.4+).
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
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "asn1rt_nif",
        function: "encode_per_complete",
        arity: 1,
        cost: 10,
        func: shim_encode_per_complete,
    },
    BifEntry {
        module: "asn1rt_nif",
        function: "decode_ber_tlv",
        arity: 1,
        cost: 10,
        func: shim_decode_ber_tlv,
    },
    BifEntry {
        module: "asn1rt_nif",
        function: "encode_ber_tlv",
        arity: 1,
        cost: 10,
        func: shim_encode_ber_tlv,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// Runtime dispatch table for `asn1rt_nif:*`.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps `(module, function,
/// arity)` MFA triples to [`BifRef`] handles.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice in the registry.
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
    pub fn dispatch(&self, bif: BifRef, args: &[Term]) -> Result<Term, Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (asn1 registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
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

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;

    #[test]
    fn registry_has_three_biifs() {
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
        let args = vec![Term(Repr::Binary(vec![0x02, 0x01, 0x00]))];
        let result = table
            .dispatch(bif_ref, &args)
            .expect("dispatch must succeed");
        // Result: {{2, <<0>>}, <<>>}
        match result.0 {
            Repr::Tuple(ref e) if e.len() == 2 => match e[0].0 {
                Repr::Tuple(ref inner) if inner.len() == 2 => {
                    assert_eq!(inner[0], Term(Repr::Int(2)));
                }
                _ => panic!("TLV must be {{Tag, Value}} tuple"),
            },
            _ => panic!("result must be {{TLV, Rest}} tuple"),
        }
    }
}
