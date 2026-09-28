//! Guard the selected streaming-hash private-NIF authority boundary.

#![cfg(feature = "term-heap-kernel-migration")]

const SELECTED: &str = include_str!("../src/streaming_selected.rs");
const ERROR_PROTOCOL: &str = include_str!("../../dreamvm-error/src/lib.rs");
const ERROR_EXCEPTION: &str = include_str!("../../dreamvm-error/src/exception.rs");
const SCHEDULER: &str = include_str!("../../dreamvm-sched/src/process_kernel.rs");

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
fn four_streaming_leaves_are_private_nif_providers() {
    for (name, arity) in [
        ("hash_init_nif", 1),
        ("hash_update_nif", 2),
        ("hash_final_nif", 1),
        ("hash_final_xof_nif", 2),
    ] {
        let marker = format!("name = \"{name}\",\n    arity = {arity},");
        assert_eq!(
            SELECTED.matches(&marker).count(),
            1,
            "crypto:{name}/{arity} must have one selected provider",
        );
    }
    assert_eq!(SELECTED.matches("visibility = \"private_nif\"").count(), 4);
}

#[test]
fn xof_continuation_releases_arguments_before_retaining_host_state() {
    let seed = SELECTED
        .split_once("struct XofSeed;")
        .expect("XOF seed")
        .1
        .split_once("enum XofPhase")
        .expect("XOF phase follows seed")
        .0;
    assert!(seed.contains("fn root_seed_count(&self) -> usize {\n        2\n    }"));
    assert!(seed.contains("YieldingRootSeed::Argument(index)"));

    let phase = SELECTED
        .split_once("enum XofPhase")
        .expect("XOF phase")
        .1
        .split_once("struct XofContinuation")
        .expect("continuation follows phase")
        .0;
    for retained in [
        "reader: XofReaderInner",
        "remaining: usize",
        "bytes: Vec<u8>",
    ] {
        assert!(
            phase.contains(retained),
            "missing typed host field {retained}"
        );
    }
    for forbidden in ["ExecutionWord", "ResourceRef", "TermRef", "OwnedTerm"] {
        assert!(
            !phase.contains(forbidden),
            "XOF continuation retained forbidden VM owner {forbidden}",
        );
    }

    let resume = SELECTED
        .split_once("impl YieldingBifContinuation for XofContinuation")
        .expect("XOF continuation implementation")
        .1
        .split_once("/// Selected private `crypto:hash_final_xof_nif/2` leaf.")
        .expect("XOF provider follows continuation")
        .0;
    assert!(resume.contains("context.release_root(state_root)?;"));
    assert!(resume.contains("context.release_root(length_root)?;"));
    assert!(resume.contains(".advance(XOF_BYTES_PER_SLICE)?;"));
    assert_eq!(
        resume
            .matches("dreamvm_term::PreparedTermBuildPlan::build(")
            .count(),
        1,
    );
    assert_eq!(
        resume
            .matches("context.return_prepared_term_plan(plan)")
            .count(),
        1,
    );
    assert_eq!(
        resume
            .matches("self.phase = XofPhase::Ready(bytes);")
            .count(),
        3
    );
    for retryable in [
        "YieldingResumeFailure::Allocation",
        "YieldingResumeFailure::Build",
        "YieldingResumeFailure::RootInventory",
    ] {
        assert!(resume.contains(retryable));
    }
}

#[test]
fn xof_terminal_is_one_shot_after_bounded_output() {
    let output = SELECTED
        .split_once("impl XofOutput")
        .expect("XOF output implementation")
        .1
        .split_once("struct XofContinuation")
        .expect("continuation follows XOF output")
        .0;
    assert!(output.contains("let chunk = self.remaining.min(budget);"));
    assert!(output.contains("self.remaining -= chunk;"));

    let resume = SELECTED
        .split_once("impl YieldingBifContinuation for XofContinuation")
        .expect("XOF continuation implementation")
        .1
        .split_once("/// Selected private `crypto:hash_final_xof_nif/2` leaf.")
        .expect("XOF provider follows continuation")
        .0;
    assert!(resume.contains("core::mem::replace(&mut self.phase, XofPhase::Done)"));
    assert!(resume.contains(
        "if digest.len() != out_len {\n                                XofPhase::Error(CryptoHashNifErrorKind::XofLowLevel)"
    ));
    assert!(resume.contains("XofPhase::Error(error) =>"));
    assert!(
        resume.contains("XofPhase::Done => return Err(YieldingResumeFailure::BackendInvariant)")
    );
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

    let context = ERROR_PROTOCOL
        .split_once("pub fn raise_crypto_hash_nif_error(")
        .expect("purpose-specific resume context terminal")
        .1
        .split_once("pub fn raise_length_badarg(")
        .expect("next resume context terminal")
        .0;
    assert!(context.contains("self.terminal = YieldingResumeTerminal::Active;"));

    let metadata = ERROR_EXCEPTION
        .split_once("pub fn crypto_private_nif_error(omit_raise_site_frame: bool)")
        .expect("purpose-specific resident exception metadata")
        .1
        .split_once("pub fn yielding_badarg()")
        .expect("next resident exception metadata")
        .0;
    assert!(metadata.contains("omit_raise_site_frame,"));
    assert!(
        metadata.contains("OwnedExceptionTermLayout::new(false, true, false, false, false, false)")
    );

    let destination = SCHEDULER
        .split_once("fn install_crypto_hash_nif_error(")
        .expect("scheduler purpose terminal")
        .1
        .split_once("fn install_length_badarg(")
        .expect("next scheduler terminal")
        .0;
    for exact in [
        "resident_yielding_bif_origin()",
        "entry.module != \"crypto\"",
        "entry.function != kind.function()",
        "entry.arity != kind.arity()",
        "entry.visibility != dreamvm_error::BifVisibility::PrivateNif",
        "selected_static_charlist(builder, \"hash.c\")",
        "kind.c_line()",
        "kind.reason_id()",
        "kind.message()",
        "builder.tuple(&[reason, module, function, args])",
        "ResidentExceptionInstallMetadata::crypto_private_nif_error(false)",
    ] {
        assert!(
            destination.contains(exact),
            "missing exact terminal step {exact}"
        );
    }
}
