use super::*;

use dreamvm_bif_traits::{
    BifArgAccessRejection, NativeCallBackend, NativeCallBackendRejection, NativeCallBrand,
    NativeOutcome, RegionTermRefPairVisitor, RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use dreamvm_process::{ProcessTable, ResidentOps};
use std::cell::Cell;
use std::sync::Arc;

thread_local! {
    static BODY_RUNS: Cell<u32> = const { Cell::new(0) };
    static FUTURE_DROPS: Cell<u32> = const { Cell::new(0) };
}

struct NoArguments;
impl TermScopeBackend for NoArguments {
    fn argument_count(&self) -> usize {
        0
    }
    fn with_argument(
        &self,
        index: usize,
        _: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
    }
    fn with_argument_pair(
        &self,
        left: usize,
        _: usize,
        _: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange {
            index: left,
            len: 0,
        })
    }
    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
    }
}

#[derive(Default)]
struct Terminal {
    exception: Option<ExceptionSpec>,
}
impl NativeCallBackend for Terminal {
    fn retain_pin(
        &mut self,
        _: dreamvm_term::RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection> {
        Err(NativeCallBackendRejection::Invariant)
    }
    fn install_return_argument(&mut self, _: usize) -> bool {
        false
    }
    fn install_return_term(&mut self, _: dreamvm_term::RegionSetPinnedTerm) -> bool {
        false
    }
    fn install_return_build(
        &mut self,
        _: &[usize],
        _: Vec<usize>,
        _: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), NativeCallBackendRejection> {
        Err(NativeCallBackendRejection::Invariant)
    }
    fn install_return_nil(&mut self) -> bool {
        true
    }
    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        _: Option<dreamvm_term::RegionSetPinnedTerm>,
    ) -> bool {
        self.exception = Some(exception);
        true
    }
}

fn cost_panics(_: BifArgs<'_>) -> u32 {
    std::panic::panic_any("cost payload")
}
fn body_panics<'call>(
    _: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    _: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    BODY_RUNS.with(|runs| runs.set(runs.get() + 1));
    call.charge_extra_reductions(7);
    panic!("body panic")
}
fn body_panics_after_terminal<'call>(
    _: &Pid,
    call: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    _: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    call.charge_extra_reductions(9);
    let _ = call.raise(ExceptionSpec::Badarg).unwrap();
    panic!("after terminal")
}
struct FutureOwner;
impl Drop for FutureOwner {
    fn drop(&mut self) {
        FUTURE_DROPS.with(|drops| drops.set(drops.get() + 1));
    }
}
fn mismatched_future<'call>(
    _: &Pid,
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    process.select_yield().unwrap();
    let owner = FutureOwner;
    NativeOutcome::TrapFuture(Box::pin(async move {
        let _owner = owner;
        std::future::pending::<dreamvm_error::TrapCompletion>().await
    }))
}
fn mismatched_apply_future<'call>(
    _: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let _ = process
        .apply(
            call,
            args,
            erly_symbols::Atom::known("erlang"),
            erly_symbols::Atom::known("self"),
            Vec::new(),
            |_| panic!("the rejected child must not resume"),
        )
        .unwrap();
    let owner = FutureOwner;
    NativeOutcome::TrapFuture(Box::pin(async move {
        let _owner = owner;
        std::future::pending::<dreamvm_error::TrapCompletion>().await
    }))
}
fn test_table(body: SelectedProcessBifFn, cost_model: SelectedBifCostModel) -> ProcessBifTable {
    let template = PROCESS_BIF_REGISTRY
        .iter()
        .find(|row| row.module == "erlang" && row.function == "process_info" && row.arity == 1)
        .copied()
        .unwrap();
    ProcessBifTable::build(
        [ProcessBifRegistration {
            module: "process_receipt_test",
            function: "run",
            arity: 0,
            func: body,
            cost_model,
            ..template
        }],
        EmbeddedBifCostOverlay::EMPTY,
    )
}

#[test]
fn process_dispatch_contains_cost_panic_and_body_failure_debits() {
    BODY_RUNS.with(|runs| runs.set(0));
    let table = test_table(
        body_panics,
        SelectedBifCostModel::NativeCallback {
            callback: cost_panics,
            expression: "panic",
        },
    );
    let index = ProcessBifIndex::from_validated_slot(0);
    let brand = NativeCallBrand::new();
    let args_backend = NoArguments;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
    assert!(matches!(
        table.selected_cost(index, args),
        Err(crate::dispatch::StatelessDispatchFault::CostCallbackPanicked { .. })
    ));
    assert_eq!(BODY_RUNS.with(Cell::get), 0);

    let mut local = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
    let caller = local.identity_domain().mint_pid(1, 0).unwrap();
    let mut ops = ResidentOps::bind(&mut local, None);
    let mut process = ProcessBifContext::from_resident_ops(&mut ops);
    let mut terminal = Terminal::default();
    let mut call = NativeCall::from_backend(&brand, &mut terminal);
    let outcome = table.dispatch_selected(index, &caller, &mut call, args, &mut process);
    assert!(matches!(outcome, Ok(NativeOutcome::Except(_))));
    assert_eq!(call.take_extra_reductions(), 7);
    assert_eq!(terminal.exception, Some(ExceptionSpec::RustPanic));
    assert_eq!(BODY_RUNS.with(Cell::get), 1);
}

#[test]
fn process_row_preserves_terminal_and_retires_mismatched_future_after_invocation() {
    let mut local = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
    let caller = local.identity_domain().mint_pid(1, 0).unwrap();
    let mut ops = ResidentOps::bind(&mut local, None);
    let mut process = ProcessBifContext::from_resident_ops(&mut ops);
    let brand = NativeCallBrand::new();
    let args_backend = NoArguments;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
    let mut terminal = Terminal::default();
    let mut call = NativeCall::from_backend(&brand, &mut terminal);
    let table = test_table(
        body_panics_after_terminal,
        SelectedBifCostModel::Constant(1),
    );
    let index = ProcessBifIndex::from_validated_slot(0);
    let outcome = table.dispatch_selected(index, &caller, &mut call, args, &mut process);
    assert!(matches!(
        outcome,
        Err(crate::dispatch::StatelessDispatchFault::PanicAfterTerminal { .. })
    ));
    assert_eq!(call.take_extra_reductions(), 9);
    assert_eq!(terminal.exception, Some(ExceptionSpec::Badarg));

    let brand = NativeCallBrand::new();
    let args_backend = NoArguments;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
    FUTURE_DROPS.with(|drops| drops.set(0));
    let table = test_table(mismatched_future, SelectedBifCostModel::Constant(1));
    let index = ProcessBifIndex::from_validated_slot(0);
    let mut terminal = Terminal::default();
    let mut call = NativeCall::from_backend(&brand, &mut terminal);
    let outcome = table.dispatch_selected(index, &caller, &mut call, args, &mut process);
    assert!(matches!(
        outcome,
        Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
            outcome: "process_effect",
            ..
        })
    ));
    assert_eq!(call.take_extra_reductions(), 0);
    assert_eq!(FUTURE_DROPS.with(Cell::get), 1);
    assert!(process.take_effect().is_none());
}

#[test]
fn mismatched_apply_keeps_future_until_effect_retirement() {
    FUTURE_DROPS.with(|drops| drops.set(0));
    let mut local = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
    let caller = local.identity_domain().mint_pid(1, 0).unwrap();
    let mut ops = ResidentOps::bind(&mut local, None);
    let mut process = ProcessBifContext::from_resident_ops(&mut ops);
    let brand = NativeCallBrand::new();
    let args_backend = NoArguments;
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &args_backend));
    let mut terminal = Terminal::default();
    let mut call = NativeCall::from_backend(&brand, &mut terminal);
    let table = test_table(mismatched_apply_future, SelectedBifCostModel::Constant(1));
    let index = ProcessBifIndex::from_validated_slot(0);
    let outcome = table.dispatch_selected(index, &caller, &mut call, args, &mut process);
    assert!(matches!(
        outcome,
        Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
            outcome: "TrapFuture",
            ..
        })
    ));
    assert_eq!(FUTURE_DROPS.with(Cell::get), 0);
    let effect = process
        .take_effect()
        .expect("the original Apply owns the rejected future");
    drop(effect);
    assert_eq!(FUTURE_DROPS.with(Cell::get), 1);
}

#[test]
fn process_info_self_target_requires_local_pid_provenance() {
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let current = identity_domain.mint_pid(17, 2).unwrap();
    let external_same_wire = Pid::external(current.to_erly());
    assert_eq!(external_same_wire, current, "PID equality is wire based");
    assert!(selected_process_info_target_is_current(
        &current,
        Some(&current),
        &identity_domain
    ));
    assert!(!selected_process_info_target_is_current(
        &external_same_wire,
        Some(&current),
        &identity_domain
    ));

    let stale_local = identity_domain.mint_pid(18, 2).unwrap();
    assert!(!selected_process_info_target_is_current(
        &stale_local,
        Some(&current),
        &identity_domain
    ));
}

#[test]
fn custom_provider_cannot_inherit_heavy_wrapper_policy_from_its_mfa() {
    let registration = PROCESS_BIF_REGISTRY
        .iter()
        .find(|row| row.module == "erlang" && row.function == "process_info" && row.arity == 1)
        .copied()
        .unwrap();
    let original = ProcessBifTable::build([registration], EmbeddedBifCostOverlay::EMPTY);
    let index = original
        .selected_index(original.lookup("erlang", "process_info", 1).unwrap())
        .unwrap();
    assert_eq!(
        original.saved_call_dispatch(index),
        Some(crate::SavedCallDispatch::Heavy)
    );
    let custom = ProcessBifTable::build(
        [ProcessBifRegistration {
            native_impl: "custom-provider",
            ..registration
        }],
        EmbeddedBifCostOverlay::EMPTY,
    );
    let index = custom
        .selected_index(custom.lookup("erlang", "process_info", 1).unwrap())
        .unwrap();
    assert_eq!(
        custom.saved_call_dispatch(index),
        Some(crate::SavedCallDispatch::Unclassified)
    );
}
