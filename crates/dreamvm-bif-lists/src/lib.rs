//! Resident `lists:*` BIF admissions and bounded list continuations.
//!
//! Selected lexical BIF rows admit `member/2`, the key-search family,
//! `reverse/2`, `seq/2,3`, and `subtract/2`. Their
//! continuations retain opaque root IDs and ask the interpreter to inspect,
//! compare, or build terms through `YieldingResumeContext`. Other `lists`
//! functions run from the loaded OTP module or other native owners.
//!
//! Application code calls Erlang's `lists` module. This crate is a runtime
//! integration seam with no scheduler, loader, or I/O.

mod construction;
#[doc(hidden)]
pub mod core_bifs;
mod search;
mod sequence;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;

use dreamvm_bif_traits::{ExceptionSpec, NativeCall, NativeOutcome};

/// Raises `exception` as the admission's only terminal outcome.
fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("selected list admission has not installed another terminal")
}

/// Retain lexical list providers in the final binary.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        construction::bif_reverse_2_selected_shim as *const (),
        search::bif_member_2_selected_shim as *const (),
        sequence::bif_seq_2_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}

#[cfg(test)]
mod selected_registration_tests {
    use std::collections::BTreeSet;

    use dreamvm_bif_traits::{
        BifArgAccessRejection, NativeCall, NativeCallBackend, NativeCallBrand,
        RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
    };

    struct RootOnlyArgs(usize);

    impl TermScopeBackend for RootOnlyArgs {
        fn argument_count(&self) -> usize {
            self.0
        }

        fn with_argument(
            &self,
            _index: usize,
            _visitor: &mut dyn RegionTermRefVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::BackendInvariant)
        }

        fn with_argument_pair(
            &self,
            _left: usize,
            _right: usize,
            _visitor: &mut dyn RegionTermRefPairVisitor,
        ) -> Result<(), BifArgAccessRejection> {
            Err(BifArgAccessRejection::BackendInvariant)
        }

        fn argument_structural_len(&self, _index: usize) -> Result<u32, BifArgAccessRejection> {
            Err(BifArgAccessRejection::BackendInvariant)
        }
    }

    struct NoTerminal;

    impl NativeCallBackend for NoTerminal {
        fn retain_pin(
            &mut self,
            _value: dreamvm_term::RegionSetPinnedTerm,
        ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
            Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
        }

        fn install_return_argument(&mut self, _index: usize) -> bool {
            false
        }

        fn install_return_term(&mut self, _value: dreamvm_term::RegionSetPinnedTerm) -> bool {
            false
        }

        fn install_return_build(
            &mut self,
            _arguments: &[usize],
            _pins: Vec<usize>,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
            Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
        }

        fn install_exception(
            &mut self,
            _exception: dreamvm_bif_traits::ExceptionSpec,
            _value: Option<dreamvm_term::RegionSetPinnedTerm>,
        ) -> bool {
            false
        }
    }

    #[test]
    fn selected_yielding_entries_are_registered() {
        let registered = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
            .filter(|entry| entry.native_impl == "dreamvm-bif-lists")
            .map(|entry| (entry.module, entry.function, entry.arity))
            .collect::<BTreeSet<_>>();
        let expected = [
            ("lists", "keyfind", 3),
            ("lists", "keymember", 3),
            ("lists", "keysearch", 3),
            ("lists", "member", 2),
            ("lists", "reverse", 2),
            ("lists", "seq", 2),
            ("lists", "seq", 3),
            ("lists", "subtract", 2),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        assert_eq!(registered, expected);
    }

    #[test]
    fn selected_root_only_entries_start_without_term_projection() {
        for (function, arity) in [("member", 2), ("reverse", 2), ("subtract", 2)] {
            let registration = inventory::iter::<dreamvm_bif_traits::BifRegistration>()
                .find(|entry| {
                    entry.native_impl == "dreamvm-bif-lists"
                        && entry.module == "lists"
                        && entry.function == function
                        && entry.arity == arity
                })
                .unwrap_or_else(|| panic!("missing lists:{function}/{arity}"));
            let brand = NativeCallBrand::new();
            let arguments = RootOnlyArgs(arity as usize);
            let args = dreamvm_bif_traits::BifArgs::from_scope(TermScope::from_backend(
                &brand, &arguments,
            ));
            let mut terminal = NoTerminal;
            let mut call = NativeCall::from_backend(&brand, &mut terminal);
            assert!(matches!(
                (registration.func)(&mut call, args),
                dreamvm_bif_traits::NativeOutcome::YieldingBifStart(_)
            ));
        }
    }
}
