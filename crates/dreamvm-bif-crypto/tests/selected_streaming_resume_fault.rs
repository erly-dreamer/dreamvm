//! Retry the selected XOF exception terminal after a root failure.

#![cfg(feature = "term-heap-kernel-migration")]

use dreamvm_error::{
    CryptoHashNifErrorKind, YieldingBuildTarget, YieldingEquality, YieldingListCell,
    YieldingMapSnapshotId, YieldingMapSnapshotStep, YieldingResumeContext,
    YieldingResumeDestination, YieldingResumeFailure, YieldingResumeTerminal, YieldingRootId,
};

#[derive(Default)]
struct RefusingCryptoErrorDestination {
    attempts: usize,
    kinds: Vec<CryptoHashNifErrorKind>,
}

impl YieldingResumeDestination for RefusingCryptoErrorDestination {
    fn pop_list_root(
        &mut self,
        _source: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn tuple_arity(
        &mut self,
        _tuple: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn retain_tuple_element(
        &mut self,
        _tuple: YieldingRootId,
        _index: usize,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn retain_root(
        &mut self,
        _source: YieldingRootId,
    ) -> Result<YieldingRootId, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn roots_equal(
        &mut self,
        _left: YieldingRootId,
        _right: YieldingRootId,
        _relation: YieldingEquality,
    ) -> Result<bool, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn binary_len(
        &mut self,
        _root: YieldingRootId,
    ) -> Result<Option<usize>, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn copy_binary_window(
        &mut self,
        _root: YieldingRootId,
        _start: usize,
        _destination: &mut [u8],
    ) -> Result<bool, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn small_integer(
        &mut self,
        _root: YieldingRootId,
    ) -> Result<Option<i64>, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn install_map_snapshot_step(
        &mut self,
        _snapshot: YieldingMapSnapshotId,
        _accumulator: YieldingRootId,
    ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn install_term_plan(
        &mut self,
        _plan: dreamvm_term::PreparedTermBuildPlan,
        _local_roots: &[YieldingRootId],
        _target: YieldingBuildTarget,
    ) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn install_return_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }

    fn install_crypto_hash_nif_error(
        &mut self,
        kind: CryptoHashNifErrorKind,
    ) -> Result<(), YieldingResumeFailure> {
        self.attempts += 1;
        self.kinds.push(kind);
        if self.attempts == 1 {
            Err(YieldingResumeFailure::RootInventory)
        } else {
            Ok(())
        }
    }

    fn install_length_badarg(
        &mut self,
        _original: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        Err(YieldingResumeFailure::BackendInvariant)
    }
}

#[test]
fn fixed_overlength_uses_the_exact_retryable_private_nif_error_terminal() {
    let kind = CryptoHashNifErrorKind::XofLowLevel;
    assert_eq!(kind.function(), "hash_final_xof_nif");
    assert_eq!(kind.arity(), 2);
    assert_eq!(kind.reason_id(), "error");
    assert_eq!(kind.c_argument(), -1);
    assert_eq!(kind.c_line(), 583);
    assert_eq!(kind.message(), "Low-level call EVP_DigestFinalXOF failed");

    let mut destination = RefusingCryptoErrorDestination::default();
    let mut first = YieldingResumeContext::new(&mut destination);
    assert_eq!(
        first.raise_crypto_hash_nif_error(kind),
        Err(YieldingResumeFailure::RootInventory),
    );
    assert_eq!(first.into_terminal(), YieldingResumeTerminal::Active);

    let mut second = YieldingResumeContext::new(&mut destination);
    assert_eq!(second.raise_crypto_hash_nif_error(kind), Ok(()));
    assert_eq!(second.into_terminal(), YieldingResumeTerminal::Raised);
    assert_eq!(destination.kinds, vec![kind, kind]);
}
