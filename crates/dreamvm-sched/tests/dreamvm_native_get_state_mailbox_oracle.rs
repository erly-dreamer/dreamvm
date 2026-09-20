//! Real-BEAM oracle for `dreamvm_native:get_state/1,2` mailbox settlement.
//!
//! `dreamvm_native:get_state` is a DREAM extension, so the compatibility
//! oracle is the same committed BEAM fixture over the default and selected
//! runtime profiles. A pinned-OTP companion separately proves the inherited
//! `sys:get_state` request and reply protocol without treating OTP as an
//! oracle for DREAM's softened timeout and target-exit results.

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall, NifCallTermDocument,
};
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::Class as ExceptionClass;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{BifCostMetadata, BifVisibility};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::EntryPoint;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, RunResult, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{ProcessKernel, SchedulerExitReason};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BifResolver, Pid as DreamPid, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const FIXTURE: &str = "dreamvm_native_get_state_mailbox";
const DRIVE_BUDGET: usize = 100_000;

fn on_beam_scheduler_stack(body: impl FnOnce() + Send) {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("get-state-mailbox-order-oracle".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(scope, body)
            .expect("spawn get_state scheduler thread")
            .join()
            .expect("get_state scheduler thread panicked")
    });
}

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("fixture atom is UTF-8"))
}

fn tuple(fields: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    EtfTerm::Tuple(fields.into_iter().collect())
}

fn list(elements: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    EtfTerm::List {
        elements: elements.into_iter().collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_control_document(
    term: &EtfTerm,
    identity_domain: &VmIdentityDomain,
) -> Arc<NifCallTermDocument> {
    let document = match term {
        EtfTerm::SmallInteger(value) => NifCallTermDocument::Integer((*value).into()),
        EtfTerm::Integer(value) => NifCallTermDocument::Integer((*value).into()),
        EtfTerm::Atom(atom) => NifCallTermDocument::Atom(atom.clone()),
        EtfTerm::Tuple(fields) => NifCallTermDocument::Tuple(
            fields
                .iter()
                .map(|field| selected_control_document(field, identity_domain))
                .collect(),
        ),
        EtfTerm::Nil => NifCallTermDocument::Nil,
        EtfTerm::Binary(bytes) => NifCallTermDocument::Binary(Arc::from(bytes.as_slice())),
        EtfTerm::Pid(pid) => NifCallTermDocument::Pid(
            identity_domain
                .classify_pid(pid.clone(), None)
                .expect("classify selected control-message pid"),
        ),
        EtfTerm::Reference(reference) => NifCallTermDocument::Reference(
            identity_domain
                .classify_ref(reference.clone(), None)
                .expect("classify selected control-message reference"),
        ),
        unsupported => panic!("unsupported selected control-message term: {unsupported:?}"),
    };
    Arc::new(document)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn unexpected_fixture_bif<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("fixture-only selected terminal installs")
}

fn fixture_bif_table() -> BifTable {
    // The concrete process table keeps the selected distributed registration
    // linked into this integration-test binary.
    let _process_table_anchor = dreamvm_bif_erlang::process::ProcessBifTable::new();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();

    // Scheduler construction lowers embedded support modules too. Canonical
    // stateless rows which are irrelevant to this fixture get closed stubs;
    // both get_state arities must continue to resolve through the real process
    // BIF inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let missing = dreamvm_bif_erlang::CANONICAL_BIFS
            .iter()
            .copied()
            .filter(|&(module, function, arity)| {
                let module = Atom::from_utf8(module.as_bytes()).unwrap();
                let function = Atom::from_utf8(function.as_bytes()).unwrap();
                table.resolve_bif(&module, &function, arity).is_none()
                    && table
                        .resolve_process_bif_index(&module, &function, arity)
                        .is_none()
            })
            .map(|(module, function, arity)| BifRegistration {
                module,
                function,
                arity,
                cost_model: BifCostModel::Constant(1),
                func: unexpected_fixture_bif,
                cost_metadata: BifCostMetadata::legacy(),
                capability: None,
                visibility: BifVisibility::Public,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: module_path!(),
            })
            .collect::<Vec<_>>();
        table.extend_entries(missing);
    }
    table
}

fn lower_fixture(bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse dreamvm_native get_state mailbox fixture");
    lower(&repr, bifs).expect("lower dreamvm_native get_state mailbox fixture")
}

fn function_instructions<'a>(module: &'a DreamModule, name: &str, arity: u32) -> &'a [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture defines {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn assert_get_state_call_shape(
    module: &DreamModule,
    wrapper: &str,
    wrapper_arity: u32,
    get_state_arity: u32,
    tail: bool,
) {
    let count = function_instructions(module, wrapper, wrapper_arity)
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::CallExt { dest, .. } if !tail => Some(dest),
            Instruction::CallExtOnly { dest, .. } if tail => Some(dest),
            _ => None,
        })
        .filter(|dest| {
            module
                .atom(dest.module)
                .is_some_and(|value| value.as_str() == "dreamvm_native")
                && module
                    .atom(dest.function)
                    .is_some_and(|value| value.as_str() == "get_state")
                && dest.arity == get_state_arity
                && {
                    #[cfg(feature = "term-heap-kernel-migration")]
                    {
                        dest.bif_ref().is_none() && dest.process_bif_index().is_some()
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    {
                        dest.bif_ref().is_some() || dest.process_bif_index().is_some()
                    }
                }
        })
        .count();
    assert_eq!(
        count,
        1,
        "{wrapper}/{wrapper_arity} has one production dreamvm_native:get_state/{get_state_arity} {} site: {:?}",
        if tail { "CallExtOnly" } else { "CallExt" },
        function_instructions(module, wrapper, wrapper_arity),
    );
}

#[derive(Debug)]
enum Completion {
    Returned(EtfTerm),
    Raised {
        class: ExceptionClass,
        reason: EtfTerm,
    },
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Scenario {
    fn new() -> Self {
        let table = fixture_bif_table();
        let module = lower_fixture(&table);
        let mut scheduler = Scheduler::new(AtomTable::default(), table);
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate get_state fixture");
        Self { scheduler, module }
    }

    fn spawn(&mut self, function: &str, args: &[EtfTerm]) -> dreamvm_term::Pid {
        let function = self.scheduler.atom_table().intern(function).unwrap();
        let args = args
            .iter()
            .map(|arg| {
                if let EtfTerm::Pid(pid) = arg
                    && let Some(local) = self
                        .scheduler
                        .test_resident_pids()
                        .into_iter()
                        .find(|resident| resident.to_erly() == *pid)
                {
                    return dreamvm_term::Term::pid(local);
                }
                dreamvm_etf::etf_to_dream(arg, self.scheduler.atom_table())
                    .expect("convert default fixture argument")
            })
            .collect();
        self.scheduler.spawn_activated_module(
            Arc::clone(&self.module),
            EntryPoint { function, args },
            SpawnOpts::default(),
        )
    }

    fn drive_until_completion(&mut self, target: &dreamvm_term::Pid) -> Completion {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, reason, value) if &pid == target => {
                    assert_eq!(reason, ExitReason::Normal);
                    return Completion::Returned(
                        dreamvm_etf::dream_to_etf(&value).expect("default result projects to ETF"),
                    );
                }
                RunResult::Exception(pid, dreamvm_interp::InterpError::Exception(error))
                    if &pid == target =>
                {
                    return Completion::Raised {
                        class: error.class,
                        reason: dreamvm_etf::dream_to_etf(&error.value)
                            .expect("default exception reason projects to ETF"),
                    };
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("default get_state fixture raised framework error: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving default get_state fixture")
                }
                RunResult::Drained => std::thread::yield_now(),
                _ => {}
            }
        }
        let state = self.scheduler.test_with_resident(target, |process| {
            (process.status.clone(), process.inbox.message_len())
        });
        panic!("default get_state fixture exceeded its scheduler budget: {state:?}")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct Scenario {
    scheduler: Scheduler,
    module: Arc<ActivatedExecutionModule>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Scenario {
    fn new() -> Self {
        let table = fixture_bif_table();
        let module = lower_fixture(&table);
        let mut scheduler = Scheduler::new(AtomTable::default(), table);
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate selected get_state fixture");
        Self { scheduler, module }
    }

    fn spawn(&mut self, function: &str, args: &[EtfTerm]) -> DreamPid {
        let function = self.scheduler.atom_table().intern(function).unwrap();
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, args)
            .expect("prepare selected get_state fixture arguments");
        self.scheduler
            .spawn_activated_module(Arc::clone(&self.module), entry, SpawnOpts::default())
    }

    fn drive_until_completion(&mut self, target: &DreamPid) -> Completion {
        for _ in 0..DRIVE_BUDGET {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == target => {
                    return Completion::Returned(
                        dreamvm_etf::owned_to_etf(value).expect("selected result projects to ETF"),
                    );
                }
                RunResult::Exception(
                    pid,
                    dreamvm_interp::InterpError::OwnedUncaughtException(error),
                ) if &pid == target => {
                    let (class, _, reason, _) = error.into_parts();
                    return Completion::Raised {
                        class,
                        reason: dreamvm_etf::owned_to_etf(reason)
                            .expect("selected exception reason projects to ETF"),
                    };
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("selected get_state fixture raised framework error: {error:?}")
                }
                RunResult::Exited(pid, reason, _) if &pid == target => {
                    panic!("selected get_state fixture exited abnormally: {reason:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while driving selected get_state fixture")
                }
                RunResult::Drained => {
                    let _ = self.scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        let state = self.scheduler.test_with_resident(target, |process| {
            (process.status.clone(), process.inbox.message_len())
        });
        panic!("selected get_state fixture exceeded its scheduler budget: {state:?}")
    }
}

impl Scenario {
    fn resident(&mut self) -> dreamvm_term::Pid {
        self.scheduler.test_admit_resident(SpawnOpts::default())
    }

    fn send(&mut self, target: &dreamvm_term::Pid, message: &EtfTerm) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let message = dreamvm_etf::etf_to_dream(message, self.scheduler.atom_table())
                .expect("convert test control message");
            assert!(
                self.scheduler
                    .test_with_resident_ops(|residents| residents.deliver_routed(target, message)),
                "control message reaches live fixture target"
            );
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let message = selected_control_document(message, self.scheduler.vm_identity_domain());
            assert!(
                ProcessKernel::test_selected_nif_callback_send(
                    &mut self.scheduler,
                    target,
                    message,
                ),
                "control message reaches live fixture target"
            );
        }
    }

    fn drive_until_status(&mut self, target: &dreamvm_term::Pid, wanted: ProcessStatus) {
        for _ in 0..DRIVE_BUDGET {
            if self
                .scheduler
                .test_with_resident(target, |process| process.status.clone())
                .is_some_and(|status| status == wanted)
            {
                return;
            }
            match self.scheduler.run_one() {
                RunResult::Exited(pid, reason, _) if &pid == target => {
                    panic!("fixture process exited before {wanted:?}: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == target => {
                    panic!("fixture process raised before {wanted:?}: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while waiting for {wanted:?}")
                }
                RunResult::Drained => {
                    let _ = self.scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        panic!("fixture process did not reach {wanted:?}")
    }

    fn drive_until_status_observing_completion(
        &mut self,
        target: &dreamvm_term::Pid,
        wanted: ProcessStatus,
        observed: &dreamvm_term::Pid,
    ) -> Option<Completion> {
        let mut drove = false;
        for _ in 0..DRIVE_BUDGET {
            if drove
                && self
                    .scheduler
                    .test_with_resident(target, |process| process.status.clone())
                    .is_some_and(|status| status == wanted)
            {
                return None;
            }
            let result = self.scheduler.run_one();
            drove = true;
            match result {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                RunResult::Exited(pid, reason, value) if &pid == observed => {
                    assert_eq!(reason, ExitReason::Normal);
                    return Some(Completion::Returned(
                        dreamvm_etf::dream_to_etf(&value)
                            .expect("observed default result projects to ETF"),
                    ));
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == observed => {
                    return Some(Completion::Returned(
                        dreamvm_etf::owned_to_etf(value)
                            .expect("observed selected result projects to ETF"),
                    ));
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                RunResult::Exception(pid, dreamvm_interp::InterpError::Exception(error))
                    if &pid == observed =>
                {
                    return Some(Completion::Raised {
                        class: error.class,
                        reason: dreamvm_etf::dream_to_etf(&error.value)
                            .expect("observed default exception projects to ETF"),
                    });
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::Exception(
                    pid,
                    dreamvm_interp::InterpError::OwnedUncaughtException(error),
                ) if &pid == observed => {
                    let (class, _, reason, _) = error.into_parts();
                    return Some(Completion::Raised {
                        class,
                        reason: dreamvm_etf::owned_to_etf(reason)
                            .expect("observed selected exception projects to ETF"),
                    });
                }
                RunResult::Exited(pid, reason, _) if &pid == target => {
                    panic!("fixture process exited before {wanted:?}: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == target || &pid == observed => {
                    panic!("fixture process raised before {wanted:?}: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while waiting for {wanted:?}")
                }
                RunResult::Drained => {
                    let _ = self.scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        panic!("fixture process did not reach {wanted:?}")
    }

    fn live_target(&mut self) -> (dreamvm_term::Pid, dreamvm_term::Pid) {
        let observer = self.spawn("collect2", &[]);
        let target = self.spawn("target", &[EtfTerm::Pid(observer.to_erly())]);
        self.drive_until_status(&target, ProcessStatus::Waiting);
        (target, observer)
    }

    fn start_awaiting(
        &mut self,
        wrapper: &str,
        args: &[EtfTerm],
        target: &dreamvm_term::Pid,
        observer: &dreamvm_term::Pid,
    ) -> dreamvm_term::Pid {
        let caller = self.spawn(wrapper, args);
        self.drive_until_status(&caller, ProcessStatus::TrapWaiting);
        // The target is runnable once the system request arrives. Its return
        // to Waiting proves that the real BEAM receive consumed exactly that
        // request and is now parked in `target_wait/3` for the control reply.
        self.drive_until_status(target, ProcessStatus::Waiting);
        let observations = returned(self.drive_until_completion(observer));
        assert_eq!(
            redact_runtime_ids(&observations),
            tuple([
                tuple([atom("target_ready"), atom("$pid")]),
                tuple([atom("request_seen"), atom("$pid"), EtfTerm::SmallInteger(1),]),
            ]),
            "the real target consumes exactly one system request before reply control"
        );
        assert_eq!(
            self.scheduler
                .test_with_resident(&caller, |process| process.status.clone()),
            Some(ProcessStatus::TrapWaiting),
            "caller remains parked after target observed exactly one request"
        );
        assert!(self.scheduler.test_contains_resident(target));
        caller
    }
}

fn run_reply_case(wrapper: &str, timeout: Option<EtfTerm>, response: EtfTerm) -> Completion {
    let mut scenario = Scenario::new();
    let (target, observer) = scenario.live_target();
    let mut args = vec![EtfTerm::Pid(target.to_erly())];
    if let Some(timeout) = timeout {
        args.push(timeout);
    }
    if wrapper == "nontail" {
        args.push(EtfTerm::Pid(observer.to_erly()));
    }
    let caller = scenario.start_awaiting(wrapper, &args, &target, &observer);
    scenario.send(&target, &tuple([atom("reply"), response]));
    let early =
        scenario.drive_until_status_observing_completion(&target, ProcessStatus::Waiting, &caller);
    if early.is_some() {
        scenario.drive_until_status(&target, ProcessStatus::Waiting);
    }
    early.unwrap_or_else(|| scenario.drive_until_completion(&caller))
}

fn returned(completion: Completion) -> EtfTerm {
    match completion {
        Completion::Returned(value) => value,
        Completion::Raised { class, reason } => {
            panic!("expected normal return, got {class:?}:{reason:?}")
        }
    }
}

fn redact_runtime_ids(value: &EtfTerm) -> EtfTerm {
    match value {
        EtfTerm::Pid(_) => atom("$pid"),
        EtfTerm::Reference(_) => atom("$ref"),
        EtfTerm::Tuple(fields) => tuple(fields.iter().map(redact_runtime_ids)),
        EtfTerm::List { elements, tail } => EtfTerm::List {
            elements: elements.iter().map(redact_runtime_ids).collect(),
            tail: Box::new(redact_runtime_ids(tail)),
        },
        EtfTerm::Map(entries) => EtfTerm::Map(
            entries
                .iter()
                .map(|(key, value)| (redact_runtime_ids(key), redact_runtime_ids(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[test]
fn real_beam_call_shapes_use_both_production_process_bifs() {
    let module = lower_fixture(&fixture_bif_table());
    assert_get_state_call_shape(&module, "tail1", 1, 1, true);
    assert_get_state_call_shape(&module, "tail2", 2, 2, true);
    assert_get_state_call_shape(&module, "waiting_caller1", 2, 1, false);
    assert_get_state_call_shape(&module, "nontail", 3, 2, false);
}

#[test]
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_control_ingress_reaches_a_plain_real_beam_receiver() {
    let mut scenario = Scenario::new();
    let receiver = scenario.spawn("collect1", &[]);
    scenario.drive_until_status(&receiver, ProcessStatus::Waiting);
    scenario.send(&receiver, &atom("control_ingress_ok"));
    assert_eq!(
        returned(scenario.drive_until_completion(&receiver)),
        atom("control_ingress_ok")
    );
}

#[test]
fn live_reply_values_and_reply_before_down_match_across_profiles() {
    let compound = tuple([
        atom("compound"),
        tuple([
            EtfTerm::SmallInteger(1),
            tuple([atom("nested"), atom("value")]),
        ]),
    ]);
    assert_eq!(
        returned(run_reply_case(
            "tail1",
            None,
            tuple([atom("ok"), compound.clone()]),
        )),
        compound,
        "get_state/1 returns the successful state directly"
    );
    assert_eq!(
        returned(run_reply_case(
            "tail2",
            Some(atom("infinity")),
            tuple([atom("error"), atom("not_ready")]),
        )),
        tuple([atom("error"), atom("not_ready")]),
        "an explicit target error remains a value"
    );

    let mut scenario = Scenario::new();
    let (target, observer) = scenario.live_target();
    let args = [EtfTerm::Pid(target.to_erly()), atom("infinity")];
    let caller = scenario.start_awaiting("tail2", &args, &target, &observer);
    scenario.send(
        &target,
        &tuple([
            atom("reply_exit"),
            tuple([atom("ok"), atom("reply_wins")]),
            atom("target_stopped"),
        ]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        atom("reply_wins"),
        "an earlier reply wins over the following monitor DOWN"
    );
}

#[test]
fn malformed_reply_and_nontail_continuation_match_across_profiles() {
    let malformed = returned(run_reply_case(
        "tail2",
        Some(atom("infinity")),
        atom("malformed"),
    ));
    assert_eq!(
        redact_runtime_ids(&malformed),
        tuple([
            atom("error"),
            tuple([
                atom("invalid_reply"),
                tuple([
                    EtfTerm::List {
                        elements: vec![atom("alias")],
                        tail: Box::new(atom("$ref")),
                    },
                    atom("malformed"),
                ]),
            ]),
        ]),
        "the invalid-reply value retains the exact watched message"
    );

    let completion = run_reply_case(
        "nontail",
        Some(atom("infinity")),
        tuple([atom("ok"), atom("continued_state")]),
    );
    assert_eq!(
        returned(completion),
        tuple([atom("done"), atom("continued_state")]),
        "CallExt resumes the caller exactly once after mailbox settlement"
    );
}

#[test]
fn target_exit_and_stale_pid_soften_to_undefined() {
    let mut scenario = Scenario::new();
    let (target, observer) = scenario.live_target();
    let args = [EtfTerm::Pid(target.to_erly()), atom("infinity")];
    let caller = scenario.start_awaiting("tail2", &args, &target, &observer);
    scenario.send(&target, &tuple([atom("exit"), atom("gone")]));
    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        atom("undefined")
    );

    let mut scenario = Scenario::new();
    let stale = scenario.resident();
    scenario
        .scheduler
        .terminate_process(&stale, ExitReason::Normal);
    let caller = scenario.spawn("tail2", &[EtfTerm::Pid(stale.to_erly()), atom("infinity")]);
    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        atom("undefined"),
        "a stale local generation is a soft dead-target result"
    );
}

#[test]
fn disconnected_remote_target_is_accepted_and_softens_to_undefined() {
    let mut scenario = Scenario::new();
    let remote_node = Atom::from_utf8(b"peer@127.0.0.1").expect("remote node atom");
    let remote = erly_symbols::Pid::new(remote_node, 17, 0, 1);
    let caller = scenario.spawn("tail2", &[EtfTerm::Pid(remote), EtfTerm::SmallInteger(10)]);
    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        atom("undefined"),
        "an unroutable remote PID is a valid PID target, not badarg"
    );
}

#[test]
fn unrelated_messages_keep_mailbox_order_around_the_await() {
    on_beam_scheduler_stack(|| {
        let mut scenario = Scenario::new();
        let (target, observer) = scenario.live_target();
        let args = [
            EtfTerm::Pid(target.to_erly()),
            atom("infinity"),
            EtfTerm::Pid(observer.to_erly()),
        ];
        let caller = scenario.start_awaiting("ordered", &args, &target, &observer);
        scenario.send(
            &target,
            &tuple([atom("reply"), tuple([atom("ok"), atom("ordered_state")])]),
        );
        assert_eq!(
            returned(scenario.drive_until_completion(&caller)),
            tuple([
                atom("done"),
                atom("ordered_state"),
                tuple([atom("unrelated"), atom("before")]),
                tuple([atom("unrelated"), atom("after")]),
            ])
        );
    });
}

#[test]
fn timeout_syntax_and_zero_timeout_match_across_profiles() {
    for (wrapper, args) in [
        ("tail1", vec![atom("not_a_pid")]),
        ("tail2", vec![atom("not_a_pid"), EtfTerm::SmallInteger(10)]),
    ] {
        let mut scenario = Scenario::new();
        let caller = scenario.spawn(wrapper, &args);
        let Completion::Raised { class, reason } = scenario.drive_until_completion(&caller) else {
            panic!("{wrapper} must reject a non-PID target")
        };
        assert_eq!(class, ExceptionClass::Error);
        assert_eq!(reason, atom("badarg"));
    }

    for invalid in [
        EtfTerm::Integer(-1),
        atom("soon"),
        tuple([atom("not"), atom("a_timeout")]),
    ] {
        let mut scenario = Scenario::new();
        let target = scenario.resident();
        let caller = scenario.spawn("tail2", &[EtfTerm::Pid(target.to_erly()), invalid.clone()]);
        let Completion::Raised { class, reason } = scenario.drive_until_completion(&caller) else {
            panic!("invalid timeout {invalid:?} must raise")
        };
        assert_eq!(class, ExceptionClass::Error);
        assert_eq!(reason, atom("badarg"));
        assert_eq!(
            scenario
                .scheduler
                .test_with_resident(&target, |process| process.inbox.message_len()),
            Some(0),
            "timeout validation precedes system-message publication"
        );
    }

    let mut scenario = Scenario::new();
    let silent = scenario.resident();
    let caller = scenario.spawn(
        "tail2",
        &[EtfTerm::Pid(silent.to_erly()), EtfTerm::SmallInteger(0)],
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        atom("$busy"),
        "zero milliseconds is a valid immediate timeout"
    );
}

#[test]
fn implicit_timeout_late_reply_and_stale_timer_leave_no_mailbox_residue() {
    for (wrapper, timeout, advance) in [
        ("waiting_caller", Some(EtfTerm::SmallInteger(7)), 7),
        ("waiting_caller1", None, 5_000),
    ] {
        let mut scenario = Scenario::new();
        let clock = scenario.scheduler.enable_virtual_clock();
        clock.freeze();
        let (target, target_observer) = scenario.live_target();
        let result_observer = scenario.resident();
        let mut args = vec![EtfTerm::Pid(target.to_erly())];
        if let Some(timeout) = timeout {
            args.push(timeout);
        }
        args.push(EtfTerm::Pid(result_observer.to_erly()));
        let caller = scenario.start_awaiting(wrapper, &args, &target, &target_observer);

        clock.advance(Duration::from_millis(advance));
        scenario.drive_until_status(&caller, ProcessStatus::Waiting);
        scenario.send(
            &target,
            &tuple([atom("reply"), tuple([atom("ok"), atom("too_late")])]),
        );
        scenario.send(&caller, &tuple([atom("check"), atom("after_timeout")]));
        assert_eq!(
            returned(scenario.drive_until_completion(&caller)),
            tuple([atom("done"), atom("$busy"), atom("empty")]),
            "{wrapper} drops a reply sent through its expired alias"
        );
    }

    let mut scenario = Scenario::new();
    let clock = scenario.scheduler.enable_virtual_clock();
    clock.freeze();
    let (target, target_observer) = scenario.live_target();
    let result_observer = scenario.resident();
    let caller = scenario.start_awaiting(
        "waiting_caller",
        &[
            EtfTerm::Pid(target.to_erly()),
            EtfTerm::SmallInteger(20),
            EtfTerm::Pid(result_observer.to_erly()),
        ],
        &target,
        &target_observer,
    );
    scenario.send(
        &target,
        &tuple([atom("reply"), tuple([atom("ok"), atom("before_deadline")])]),
    );
    scenario.drive_until_status(&caller, ProcessStatus::Waiting);
    clock.advance(Duration::from_millis(25));
    for _ in 0..8 {
        let _ = scenario.scheduler.run_one();
    }
    scenario.send(&caller, &tuple([atom("check"), atom("after_stale_timer")]));
    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        tuple([atom("done"), atom("before_deadline"), atom("empty")]),
        "a canceled await timer cannot become a later mailbox message"
    );
}

#[test]
#[cfg(feature = "term-heap-kernel-migration")]
fn retained_compound_state_survives_real_major_gc() {
    let mut scenario = Scenario::new();
    let (target, observer) = scenario.live_target();
    let caller = scenario.start_awaiting(
        "tail2",
        &[EtfTerm::Pid(target.to_erly()), atom("infinity")],
        &target,
        &observer,
    );
    let collector = scenario.spawn("gc_requester", &[EtfTerm::Pid(caller.to_erly())]);
    assert_eq!(
        returned(scenario.drive_until_completion(&collector)),
        atom("ok"),
        "the real BEAM major-GC request completes while the caller is parked"
    );
    let compound = tuple([
        atom("after_gc"),
        tuple([
            EtfTerm::SmallInteger(1),
            EtfTerm::SmallInteger(2),
            tuple([atom("deep"), tuple([atom("root")])]),
        ]),
    ]);
    scenario.send(
        &target,
        &tuple([atom("reply"), tuple([atom("ok"), compound.clone()])]),
    );
    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        compound,
        "the watched reply and continuation roots survive moving collection"
    );
}

#[test]
#[cfg(feature = "term-heap-kernel-migration")]
fn prepublication_refusal_retries_without_resending_the_system_request() {
    let mut scenario = Scenario::new();
    let (target, observer) = scenario.live_target();
    let caller = scenario.start_awaiting(
        "tail2",
        &[EtfTerm::Pid(target.to_erly()), atom("infinity")],
        &target,
        &observer,
    );

    assert_eq!(
        scenario
            .scheduler
            .test_take_selected_mailbox_await_terminal_observation(),
        (0, 0),
        "the causal seam starts with no inherited observation"
    );
    scenario
        .scheduler
        .test_force_next_selected_mailbox_await_prepublication_refusal();
    scenario.send(
        &target,
        &tuple([atom("reply"), tuple([atom("ok"), atom("settled_once")])]),
    );

    let mut refused = (0usize, 0usize);
    for _ in 0..DRIVE_BUDGET {
        match scenario.scheduler.run_one() {
            RunResult::Exception(pid, error) if pid == caller || pid == target => {
                panic!("mailbox-await refusal raised a framework error: {pid:?}: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("mailbox-await refusal terminated the node")
            }
            _ => {}
        }
        let observation = scenario
            .scheduler
            .test_take_selected_mailbox_await_terminal_observation();
        refused.0 += observation.0;
        refused.1 += observation.1;
        if refused != (0, 0) {
            break;
        }
    }
    assert_eq!(
        refused,
        (1, 0),
        "the fully prepared destination refuses before any return publication"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_with_resident(&caller, |process| process.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "the exact caller remains parked at the retry boundary"
    );

    assert_eq!(
        returned(scenario.drive_until_completion(&caller)),
        atom("settled_once"),
        "retry publishes the retained return exactly once"
    );
    assert_eq!(
        scenario
            .scheduler
            .test_take_selected_mailbox_await_terminal_observation(),
        (1, 1),
        "one retry produces one terminal commit"
    );

    let collector = scenario.spawn("collect1", &[]);
    scenario.send(
        &target,
        &tuple([
            atom("get_count"),
            EtfTerm::Pid(collector.to_erly()),
            atom("after_retry"),
        ]),
    );
    assert_eq!(
        redact_runtime_ids(&returned(scenario.drive_until_completion(&collector))),
        tuple([
            atom("request_count"),
            atom("$pid"),
            atom("after_retry"),
            EtfTerm::SmallInteger(1),
        ]),
        "destination retry never resends the system request"
    );
}

#[test]
fn caller_cancellation_retires_the_await_and_drops_a_late_reply() {
    let mut scenario = Scenario::new();
    let (target, observer) = scenario.live_target();
    let caller = scenario.start_awaiting(
        "tail2",
        &[EtfTerm::Pid(target.to_erly()), atom("infinity")],
        &target,
        &observer,
    );
    scenario
        .scheduler
        .terminate_process(&caller, ExitReason::Kill);
    for _ in 0..DRIVE_BUDGET {
        if !scenario.scheduler.test_contains_resident(&caller) {
            break;
        }
        match scenario.scheduler.run_one() {
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while retiring canceled mailbox await")
            }
            _ => {}
        }
    }
    assert!(
        !scenario.scheduler.test_contains_resident(&caller),
        "cancellation retires the exact parked caller generation"
    );
    scenario.send(
        &target,
        &tuple([atom("reply"), tuple([atom("ok"), atom("after_cancel")])]),
    );
    for _ in 0..16 {
        match scenario.scheduler.run_one() {
            RunResult::Exception(pid, error) if pid == target => {
                panic!("late alias reply must not injure its sender: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("late alias reply must not terminate the node")
            }
            _ => {}
        }
    }
    assert!(
        scenario.scheduler.test_contains_resident(&target),
        "the target continues after sending to the retired alias"
    );
}

#[test]
fn self_calls_exit_with_the_original_mfa_arguments() {
    for (function, timeout) in [("self1", None), ("self2", Some(EtfTerm::SmallInteger(17)))] {
        let mut scenario = Scenario::new();
        let args = timeout.clone().into_iter().collect::<Vec<_>>();
        let caller = scenario.spawn(function, &args);
        let Completion::Raised { class, reason } = scenario.drive_until_completion(&caller) else {
            panic!("{function} must exit before installing an await")
        };
        assert_eq!(class, ExceptionClass::Exit);
        let mut original = vec![EtfTerm::Pid(caller.to_erly())];
        original.extend(timeout);
        assert_eq!(
            reason,
            tuple([
                atom("calling_self"),
                tuple([atom("dreamvm_native"), atom("get_state"), list(original),]),
            ]),
            "self rejection reports the exact invoked MFA arguments"
        );
        assert!(
            !scenario.scheduler.test_contains_resident(&caller),
            "self rejection retires without a parked mailbox await"
        );
    }
}

#[test]
fn pinned_otp_companion_confirms_the_sys_get_state_protocol() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the mise-pinned OTP installation is required");
    let erl = otp.executable("erl").expect("resolve pinned erl");
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,{FIXTURE}}}=code:load_abs(\"{}\"), Parent=self(), Target=spawn(fun()->{FIXTURE}:target(Parent) end), receive {{target_ready,Target}}->ok after 5000->exit(target_ready_timeout) end, Caller=spawn(fun()->Parent!{{otp_result,catch {FIXTURE}:otp_sys(Target,1000)}} end), receive {{request_seen,Target,1}}->Target!{{reply,{{ok,{{otp_state,[1,2,3]}}}}}} after 5000->exit(request_timeout) end, receive {{otp_result,Result}}->ok=file:write_file(\"/dev/stdout\",term_to_binary({{is_pid(Caller),Result}})) after 5000->exit(result_timeout) end, halt().",
        fixture.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP sys:get_state companion");
    assert!(
        output.status.success(),
        "pinned OTP companion failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let transcript =
        erly_etf::decode_with_prefix(&output.stdout).expect("pinned OTP emits one ETF term");
    assert_eq!(
        transcript,
        tuple([
            atom("true"),
            tuple([
                atom("otp_state"),
                list([
                    EtfTerm::SmallInteger(1),
                    EtfTerm::SmallInteger(2),
                    EtfTerm::SmallInteger(3),
                ]),
            ]),
        ]),
        "OTP accepts the same system envelope and returns the state payload"
    );
}
