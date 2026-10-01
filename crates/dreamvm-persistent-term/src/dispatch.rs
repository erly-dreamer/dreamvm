//! Lexical `persistent_term` BIF registrations.
//!
//! The live interpreter owns per-VM table dispatch. These stateless entries
//! make each MFA discoverable and fail closed with `badarg` if a call bypasses
//! that per-VM intercept.

use std::sync::LazyLock;

use dreamvm_bif_traits::{
    BifArgs, BifCostMetadata, BifCostModel, BifRegistration, BifSchedule, BifVisibility,
    NativeCall, NativeOutcome, ReductionChargeOwner,
};

pub use dreamvm_bif_traits::BifFn;

const RUNTIME_INTERCEPT_COST_METADATA: BifCostMetadata =
    BifCostMetadata::explicit(ReductionChargeOwner::RuntimeIntercept, BifSchedule::Normal);

/// Lexical registration entry.
pub type BifEntry = BifRegistration;

/// Defensive body for calls that bypass the per-VM intercept.
///
/// The stateless callback has no process-owned value adapter and
/// therefore cannot reach the per-VM table. A bypass raises `badarg`
/// instead of fabricating a process-independent store.
fn selected_runtime_intercept_required<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.raise(dreamvm_bif_traits::ExceptionSpec::Badarg)
        .expect("persistent_term intercept sentinel installs badarg")
}

macro_rules! submit_selected_registration {
    ($function:literal, $arity:literal, $cost:literal) => {
        inventory::submit! {
            BifRegistration {
                module: "persistent_term",
                function: $function,
                arity: $arity,
                cost_model: BifCostModel::Constant($cost),
                func: selected_runtime_intercept_required,
                cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
                capability: None,
                visibility: BifVisibility::Public,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::selected_runtime_intercept_required"),
            }
        }
    };
}

submit_selected_registration!("erase", 1, 2);
submit_selected_registration!("get", 0, 2);
submit_selected_registration!("get", 1, 1);
submit_selected_registration!("get", 2, 1);
submit_selected_registration!("info", 0, 1);
submit_selected_registration!("put", 2, 2);
submit_selected_registration!("put_new", 2, 2);

/// This crate's lexical registrations.
pub static BIF_REGISTRY: LazyLock<Vec<BifEntry>> = LazyLock::new(|| {
    let mut entries: Vec<_> = inventory::iter::<BifRegistration>()
        .filter(|entry| {
            entry.native_impl == env!("CARGO_PKG_NAME") && entry.module == "persistent_term"
        })
        .copied()
        .collect();
    entries.sort_by_key(|entry| (entry.function, entry.arity));
    entries
});

#[cfg(test)]
mod selected_tests {
    use super::*;

    #[test]
    fn every_registration_uses_the_lexical_intercept_sentinel() {
        assert_eq!(BIF_REGISTRY.len(), 7);
        assert!(BIF_REGISTRY.iter().all(|entry| {
            entry.func as usize == selected_runtime_intercept_required as *const () as usize
                && entry.cost_metadata == RUNTIME_INTERCEPT_COST_METADATA
        }));
    }
}
