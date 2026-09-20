//! Native implementations of the Erlang `lists` module's list-processing BIFs.
//!
//! This crate provides the subset of `lists:*` that DREAM implements natively:
//! pure construction and traversal, search and lookup, key-tuple operations,
//! sequence generation, sorting and merging, and the higher-order operations
//! that invoke a caller-supplied fun. The remaining `lists` functions (such as
//! `map/2`, `foldl/3`, and `partition/2`) stay as ordinary Erlang code in
//! `lists.beam` and run through the interpreter's bytecode path.
//!
//! ## Quick start
//!
//! The default dispatch tables are pure data structures built from static
//! registries:
//!
//! ```
//! # #[cfg(not(feature = "term-heap-kernel-migration"))]
//! # {
//! use dreamvm_bif_lists::BifTable;
//!
//! let table = BifTable::new();
//! // `lists:reverse/2` is a native BIF; `lists:map/2` lives in `lists.beam`.
//! assert!(table.lookup("lists", "reverse", 2).is_some());
//! assert!(table.lookup("lists", "map", 2).is_none());
//! # }
//! ```
//!
//! ## Background: the `lists` module
//!
//! OTP's stdlib `lists` module is the workhorse for list manipulation. Some of
//! its functions are implemented as native BIFs (in C, inside the emulator) for
//! speed and so they can yield to the scheduler over long inputs; the rest are
//! plain Erlang. DREAM mirrors that split: this crate holds the native BIF
//! bodies and their dispatch tables. Equality relations, stable ordering,
//! improper-list handling, and exception reasons match the pinned OTP version.
//!
//! ## Main entry points
//!
//! - `BifTable` / `BIF_REGISTRY`: the default pure-list registry. The selected
//!   stateless composition resolves those MFAs through canonical macro
//!   inventory instead.
//! - [`HoBifTable`] / [`HO_BIF_REGISTRY`]: the higher-order BIFs (`sort/2`,
//!   `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`, `zipwith/3`,
//!   `zipwith3/4`) that call a BEAM closure and return a resumable
//!   continuation.
//! - `resume_lists_*`: the continuation hooks the interpreter calls after each
//!   closure returns, so a callback can yield or park on a `receive` without
//!   forcing the list operation to run synchronously.
//!
//! ## Related crates
//!
//! - `dreamvm-term`: `Term` and the BEAM ordering and equality relations.
//! - `dreamvm-error`: BIF outcomes, resumable continuations, and exceptions.
//! - `dreamvm-bif-traits`: the `BifProcess` trait the higher-order BIFs use to
//!   invoke a closure.
//! - `dreamvm-bif-macro`: the `#[bif]` macro that generates each BIF's argument
//!   shim and reduction-cost metadata.
//! - `erly-symbols`: canonical atom identity.
//! - `dreamvm-interp` (consumer): performs the scheduler-side continuation
//!   dispatch for the higher-order and yielding BIFs.
//!
//! ## Runtime stance
//!
//! Sans-I/O. The crate transforms `Term` values and describes resumable
//! callback work; it owns no scheduler, runtime, loader, or code server, and
//! adds no I/O or async dependency. Long-running BIFs (`reverse/1,2`,
//! `subtract/2`, `member/2`, the key-search family) carry their progress in
//! process-owned continuations so they can yield between scheduler turns; the
//! interpreter drives those continuations.
//!
//! These Rust exports are runtime integration seams, not an application SDK.
//! Application code reaches `lists` through BEAM source.

mod construction;
mod dispatch;
mod higher_order;
mod ho_drivers;
mod key;
mod search;
mod sequence;
mod sort;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use dispatch::{HO_BIF_REGISTRY, HoBifEntry, HoBifTable};
pub use higher_order::{
    resume_lists_filtermap, resume_lists_merge, resume_lists_sort, resume_lists_zipwith,
    resume_lists_zipwith3, start_resumable_sort,
};

/// Retain the selected lexical list-provider modules for inventory discovery.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        construction::bif_reverse_1_selected_shim as *const (),
        search::bif_member_2_selected_shim as *const (),
        sequence::bif_seq_2_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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
            _pins: &[usize],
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
            ("lists", "reverse", 1),
            ("lists", "reverse", 2),
            ("lists", "seq", 2),
            ("lists", "seq", 3),
            ("lists", "subtract", 2),
            ("lists", "suffix", 2),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        assert_eq!(registered, expected);
    }

    #[test]
    fn selected_root_only_entries_start_without_term_projection() {
        for (function, arity) in [
            ("member", 2),
            ("reverse", 2),
            ("subtract", 2),
            ("suffix", 2),
        ] {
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
