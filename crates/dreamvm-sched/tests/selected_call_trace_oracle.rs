//! Selected call-trace producer-to-consumer differential.
//!
//! The committed OTP 29.0.5 fixtures compile nonempty local match programs,
//! enable arity-only call tracing, and send a marker as each patterned body's
//! first observable action. Local, tail, fun, higher-order, apply, external
//! BEAM, static BIF, and process-intercept entries must all publish their call
//! event before the body under the exact activated execution owner.

use core::convert::Infallible;
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallBackend,
    NativeCallBackendRejection, NativeCallBrand, RegionTermRefPairVisitor, RegionTermRefVisitor,
    TermScope, TermScopeBackend,
};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::{ProcessBifContext, ProcessTable, ResidentOps, SpawnOpts};
#[cfg(feature = "test-observability")]
use dreamvm_sched::SchedulerSet;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::BifResolver;
use erly_symbols::Atom;

const FIXTURE: &str = "selected_call_trace";
const PEER_FIXTURE: &str = "selected_call_trace_peer";
const EXPECTED: &str = "all_call_entries_before_body";

fn selected_target_bif_table() -> BifTable {
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    for (module, function, arity) in [
        ("erlang", "self", 0),
        ("erlang", "is_process_alive", 1),
        ("erlang", "process_info", 1),
        ("erlang", "trace_delivered", 1),
    ] {
        let module_atom =
            Atom::from_utf8(module.as_bytes()).expect("selected process BIF module atom");
        let function_atom =
            Atom::from_utf8(function.as_bytes()).expect("selected process BIF function atom");
        assert!(
            table
                .resolve_process_bif_index(&module_atom, &function_atom, arity)
                .is_some(),
            "{module}:{function}/{arity} must use its real selected process BIF row",
        );
    }
    let put = table
        .lookup("erlang", "put", 2)
        .expect("erlang:put/2 must use its real selected stateless row");
    assert!(
        table.is_pdict_bif(put),
        "erlang:put/2 must retain selected process-dictionary classification",
    );
    table
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is a valid atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn configured_source_detach_dream() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let table = selected_target_bif_table();
    let self_gc_index = table
        .resolve_process_bif_index(
            &Atom::known("erts_internal"),
            &Atom::known("garbage_collect"),
            1,
        )
        .expect("selected resolver links erts_internal:garbage_collect/1");
    let peer_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(PEER_FIXTURE))
        .expect("parse selected call-trace peer fixture");
    let peer: DreamModule = lower(&peer_repr, &table).expect("lower peer fixture");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected call-trace fixture");
    let module: DreamModule = lower(&repr, &table).expect("lower fixture");
    let body = function_body(&module, "install_one", 0);
    let self_gc = body
        .iter()
        .position(|instruction| {
            let dest = match instruction {
                Instruction::CallExt { arity: 1, dest }
                | Instruction::CallExtOnly { arity: 1, dest } => dest,
                _ => return false,
            };
            module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erts_internal")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "garbage_collect")
                && dest.bif_ref().is_none()
                && dest.process_bif_index() == Some(self_gc_index)
        })
        .expect("install_one/0 retains its exact selected self-GC marker");
    let trace_pattern = body
        .iter()
        .position(|instruction| {
            let dest = match instruction {
                Instruction::CallExt { arity: 3, dest }
                | Instruction::CallExtOnly { arity: 3, dest } => dest,
                _ => return false,
            };
            module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "trace_pattern")
                && dest.bif_ref().is_none()
                && dest.process_bif_index().is_none()
        })
        .expect("install_one/0 retains its exact trace-pattern runtime intercept");
    assert!(self_gc < trace_pattern);
    assert!(
        body[self_gc + 1..trace_pattern]
            .iter()
            .all(|instruction| matches!(
                instruction,
                Instruction::Move { .. }
                    | Instruction::Line { .. }
                    | Instruction::Deallocate { n: 0 }
            )),
        "only register moves, line metadata, and zero-word tail teardown may separate the marker from trace_pattern/3: {:?}",
        &body[self_gc + 1..trace_pattern],
    );
    assert_eq!(
        body.iter()
            .filter(|instruction| matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            ))
            .count(),
        2,
        "the selected source oracle has only its self-GC marker and trace_pattern/3",
    );
    let dependencies = ["otp/lists", "otp/erlang"].map(|fixture| {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .expect("parse pinned OTP trace dependency");
        lower(&repr, &table).expect("lower pinned OTP trace dependency")
    });
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    for dependency in dependencies {
        scheduler
            .activate_portable_module(Arc::new(dependency))
            .expect("activate pinned OTP trace dependency");
    }
    scheduler
        .activate_portable_module(Arc::new(peer))
        .expect("activate exact selected call-trace peer owner");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected call-trace owner");
    (scheduler, owner)
}

fn configured_runtime_module() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let target_table = selected_target_bif_table();
    let peer_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(PEER_FIXTURE))
        .expect("parse selected call-trace peer fixture");
    let peer: DreamModule = lower(&peer_repr, &target_table).expect("lower peer fixture");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected call-trace fixture");
    let module: DreamModule = lower(&repr, &target_table).expect("lower fixture");
    let dependencies = ["otp/lists", "otp/erlang"].map(|fixture| {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .expect("parse pinned OTP trace dependency");
        lower(&repr, &target_table).expect("lower pinned OTP trace dependency")
    });
    let mut scheduler =
        Scheduler::new(AtomTable::default(), target_table).expect("qualified test VM clock");
    for dependency in dependencies {
        scheduler
            .activate_portable_module(Arc::new(dependency))
            .expect("activate pinned OTP trace dependency");
    }
    scheduler
        .activate_portable_module(Arc::new(peer))
        .expect("activate exact selected call-trace peer owner");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected call-trace owner");
    (scheduler, owner)
}

fn spawn_fixture_entry(
    scheduler: &mut Scheduler,
    owner: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
) -> dreamvm_term::Pid {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern selected call-trace entry");
    let entry = scheduler.spawn_activated_module(
        Arc::clone(owner),
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert_eq!(
        scheduler.test_resolve_resident_route(&entry),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled),
        "the real worker/tracer graph starts without a shared arrival route",
    );

    entry
}

fn register_fixture_name(scheduler: &mut Scheduler, name: &str, pid: &dreamvm_term::Pid) {
    let name = scheduler
        .atom_table()
        .intern(name)
        .expect("intern selected call-trace fixture name");
    scheduler
        .register_name(name, pid.clone())
        .expect("register selected call-trace fixture process");
}

fn run_dream() -> String {
    let (mut scheduler, owner) = configured_runtime_module();
    let entry = spawn_fixture_entry(&mut scheduler, &owner, "run");
    drive_dream_function(&mut scheduler, &entry, "run")
}

fn run_dream_function(function: &str) -> String {
    let (mut scheduler, owner) = configured_runtime_module();
    let entry = spawn_fixture_entry(&mut scheduler, &owner, function);
    drive_dream_function(&mut scheduler, &entry, function)
}

fn diagnostic_owned_shape(value: &dreamvm_term::OwnedTerm) -> String {
    struct Shape(Vec<String>);
    impl dreamvm_term::OwnedTermVisitor for Shape {
        type Error = Infallible;
        fn visit(&mut self, event: dreamvm_term::OwnedTermVisitEvent) -> Result<(), Self::Error> {
            use dreamvm_term::OwnedTermVisitEvent as Event;
            self.0.push(match event {
                Event::Atom(atom) => atom.as_str().to_owned(),
                Event::Small(value) => value.to_string(),
                Event::Nil => "[]".to_owned(),
                Event::BeginTuple { arity } => format!("tuple({arity})"),
                Event::BeginCons => "cons".to_owned(),
                Event::End => "end".to_owned(),
                _ => "value".to_owned(),
            });
            Ok(())
        }
    }
    let mut shape = Shape(Vec::new());
    match value.clone().visit_consuming(&mut shape) {
        Ok(()) => format!("{:?}", shape.0),
        Err(_) => "unavailable".to_owned(),
    }
}

fn exception_diagnostic(error: &dreamvm_sched::SchedulerRunError) -> String {
    let (reason, top_frame) = match error {
        dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => {
            let head = dreamvm_term::OwnedTermRolePath::root()
                .cons_head()
                .expect("stacktrace head path");
            let roles = exception
                .stacktrace()
                .clone()
                .select_same_backing_roles(
                    vec![
                        head.tuple_field(0).expect("stacktrace module path"),
                        head.tuple_field(1).expect("stacktrace function path"),
                    ]
                    .into_boxed_slice(),
                )
                .ok()
                .map(dreamvm_term::OwnedTermRoleSelection::into_roles);
            let top_frame = roles.as_ref().and_then(|roles| {
                Some((
                    roles.first()?.as_portable_atom()?.as_str().to_owned(),
                    roles.get(1)?.as_portable_atom()?.as_str().to_owned(),
                ))
            });
            (
                exception
                    .reason()
                    .as_portable_atom()
                    .map(|atom| atom.as_str()),
                top_frame,
            )
        }
        _ => (None, None),
    };
    let shapes = match error {
        dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => format!(
            "reason={},stack={}",
            diagnostic_owned_shape(exception.reason()),
            diagnostic_owned_shape(exception.stacktrace()),
        ),
        _ => String::new(),
    };
    format!("{reason:?}:{top_frame:?}:{shapes}:{error:?}")
}

fn drive_dream_function(
    scheduler: &mut Scheduler,
    entry: &dreamvm_term::Pid,
    function: &str,
) -> String {
    for _ in 0..100_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                return value
                    .as_portable_atom()
                    .map(|atom| atom.as_str().to_owned())
                    .expect("selected trace-delivered fixture returns an atom");
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return format!("entry_exit:{reason:?}");
            }
            RunResult::Exception(pid, error) if &pid == entry => {
                return format!("entry_exception:{}", exception_diagnostic(&error));
            }
            // This fixture validates the original monitored worker's exact
            // uncaught reason through DOWN before inspecting its trace stream.
            RunResult::Exception(
                _,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) if function == "running_termination"
                && exception.class() == dreamvm_error::Class::Error
                && exception
                    .reason()
                    .as_portable_atom()
                    .is_some_and(|reason| reason.as_str() == "running_terminal_failure") => {}
            RunResult::Exception(pid, error) => {
                return format!("child_exception:{pid:?}:{}", exception_diagnostic(&error));
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                return "node_terminal".to_owned();
            }
            _ => {}
        }
    }
    let resident = scheduler.test_with_resident(entry, |process| {
        (process.status.clone(), process.inbox.message_len())
    });
    format!("timeout:{function}:{resident:?}")
}

fn run_dream_trace_delivered_order() -> String {
    let (mut scheduler, owner) = configured_runtime_module();
    let tracer = spawn_fixture_entry(&mut scheduler, &owner, "barrier_mailbox");
    register_fixture_name(&mut scheduler, "selected_trace_delivered_mailbox", &tracer);
    let worker = spawn_fixture_entry(&mut scheduler, &owner, "barrier_worker_start");
    register_fixture_name(&mut scheduler, "selected_trace_delivered_worker", &worker);
    let entry = spawn_fixture_entry(&mut scheduler, &owner, "trace_delivered_order_host");
    register_fixture_name(&mut scheduler, "selected_trace_delivered_parent", &entry);
    let result = drive_dream_function(&mut scheduler, &entry, "trace_delivered_order_host");
    if result != "trace_delivered_orders_current_call_send" {
        std::mem::forget(scheduler);
        panic!("selected trace-delivered fixture failed: {result}");
    }
    result
}

fn run_dream_trace_delivered_former() -> String {
    let (mut scheduler, owner) = configured_runtime_module();
    let former = spawn_fixture_entry(&mut scheduler, &owner, "barrier_mailbox");
    register_fixture_name(&mut scheduler, "selected_trace_delivered_former", &former);
    let entry = spawn_fixture_entry(&mut scheduler, &owner, "trace_delivered_former_host");
    drive_dream_function(&mut scheduler, &entry, "trace_delivered_former_host")
}

fn assert_dream_trace_delivered_badarg(function: &str) {
    let (mut scheduler, owner) = configured_runtime_module();
    let entry = spawn_fixture_entry(&mut scheduler, &owner, function);
    assert_dream_entry_badarg(&mut scheduler, &entry, function);
}

fn assert_dream_entry_badarg(
    scheduler: &mut Scheduler,
    entry: &dreamvm_term::Pid,
    description: &str,
) {
    for _ in 0..100_000 {
        match scheduler.run_one() {
            RunResult::Exception(
                pid,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(error),
            ) if &pid == entry => {
                assert_eq!(
                    error.reason().as_portable_atom().map(Atom::as_str),
                    Some("badarg"),
                    "{description} must raise badarg",
                );
                return;
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                panic!("{description} exited instead of raising badarg: {reason:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving {description}")
            }
            _ => {}
        }
    }
    panic!("{description} did not raise badarg")
}

struct ForeignPidArgument {
    owner: dreamvm_term::RegionSetOwner,
    lease: dreamvm_term::SchedulerTermLease,
    word: dreamvm_term::ExecutionWord,
}

impl TermScopeBackend for ForeignPidArgument {
    fn argument_count(&self) -> usize {
        1
    }

    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        if index != 0 {
            return Err(BifArgAccessRejection::OutOfRange { index, len: 1 });
        }
        self.owner
            .with_term_ref(&self.lease, self.word, |value| visitor.visit(value))
            .map_err(BifArgAccessRejection::Resident)
    }

    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        if left != 0 || right != 0 {
            return Err(BifArgAccessRejection::OutOfRange {
                index: left.max(right),
                len: 1,
            });
        }
        self.owner
            .with_term_ref(&self.lease, self.word, |left| {
                self.owner
                    .with_term_ref(&self.lease, self.word, |right| visitor.visit(left, right))
                    .expect("the same foreign-pid argument remains resident")
            })
            .map_err(BifArgAccessRejection::Resident)
    }

    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        if index == 0 {
            Ok(1)
        } else {
            Err(BifArgAccessRejection::OutOfRange { index, len: 1 })
        }
    }
}

fn foreign_pid_argument(
    domain: dreamvm_term::VmIdentityDomain,
    pid: dreamvm_term::Pid,
) -> ForeignPidArgument {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
    let (_domain, lease) = runtime
        .claim_term_domain_owner()
        .expect("test owns one term domain");
    let mut owner = dreamvm_term::RegionSetOwner::new_empty(&lease)
        .expect("test owns one empty resident region");
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.pid(pid.clone())?;
        builder.select_result(value)
    })
    .expect("foreign-pid argument build plan")
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .expect("empty root map"),
    )
    .expect("foreign-pid argument preparation");
    let word = owner
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            dreamvm_term::RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .expect("foreign-pid argument installation")
        .exported_root;
    ForeignPidArgument { owner, lease, word }
}

#[derive(Default)]
struct TraceDeliveredRecordingCall {
    return_builds: usize,
    exception: Option<ExceptionSpec>,
}

impl NativeCallBackend for TraceDeliveredRecordingCall {
    fn retain_pin(
        &mut self,
        _value: dreamvm_term::RegionSetPinnedTerm,
    ) -> Result<usize, NativeCallBackendRejection> {
        Err(NativeCallBackendRejection::Invariant)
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
    ) -> Result<(), NativeCallBackendRejection> {
        self.return_builds += 1;
        Ok(())
    }

    fn install_exception(
        &mut self,
        exception: ExceptionSpec,
        _value: Option<dreamvm_term::RegionSetPinnedTerm>,
    ) -> bool {
        self.exception = Some(exception);
        true
    }
}

fn assert_foreign_pid_is_rejected_before_reference_or_effect() {
    let table = ProcessBifTable::new();
    let index = table
        .lookup("erlang", "trace_delivered", 1)
        .and_then(|index| table.selected_index(index))
        .expect("selected process table links erlang:trace_delivered/1");
    let mut local = ProcessTable::new(Arc::new(AtomTable::default()));
    let caller = local
        .identity_domain()
        .mint_pid(1, 0)
        .expect("canonical local caller PID");
    let foreign_domain = dreamvm_term::VmIdentityDomain::new();
    let foreign_pid = foreign_domain
        .mint_pid(1, 0)
        .expect("canonical foreign PID");
    let argument = foreign_pid_argument(foreign_domain, foreign_pid);
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &argument));
    let mut terminal = TraceDeliveredRecordingCall::default();
    let before = dreamvm_term::next_ref_counter();
    let (outcome, effect) = {
        let mut ops = ResidentOps::bind(&mut local, None);
        let mut process = ProcessBifContext::from_resident_ops(&mut ops);
        let outcome = {
            let mut call = NativeCall::from_backend(&brand, &mut terminal);
            let row = table.selected_row(index).expect("selected row exists");
            let outcome = row.invoke(&caller, &mut call, args, &mut process);
            let terminal_installed = call.terminal_installed();
            row.finish(outcome, terminal_installed, &mut call, &mut process)
                .expect("foreign PID reaches the selected trace_delivered body")
        };
        (outcome, process.take_effect())
    };
    let after = dreamvm_term::next_ref_counter();
    assert!(matches!(
        outcome,
        dreamvm_bif_traits::SelectedOwnedOutcome::Except
    ));
    assert_eq!(terminal.exception, Some(ExceptionSpec::Badarg));
    assert_eq!(terminal.return_builds, 0, "badarg precedes return building");
    assert!(
        effect.is_none(),
        "badarg precedes effect and fan-out staging"
    );
    assert_eq!(
        after,
        before
            .checked_add(1)
            .expect("test reference counter advances"),
        "the rejected foreign PID must not mint a trace-delivery reference",
    );
}

#[cfg(feature = "test-observability")]
fn configured_trace_delivered_topology(
    function: &str,
    total: usize,
    online: usize,
) -> (Vec<Scheduler>, dreamvm_term::Pid) {
    let (mut primary, owner) = configured_runtime_module();
    let entry = spawn_fixture_entry(&mut primary, &owner, function);
    let schedulers = SchedulerSet::build_with_online(primary, total, online).into_schedulers();
    (schedulers, entry)
}

#[cfg(feature = "test-observability")]
fn drive_until<F>(scheduler: &mut Scheduler, mut reached: F)
where
    F: FnMut(&Scheduler) -> bool,
{
    for _ in 0..100_000 {
        if reached(scheduler) {
            return;
        }
        let _ = scheduler.run_one();
    }
    panic!("selected trace-delivered scheduler condition did not become true");
}

#[cfg(feature = "test-observability")]
fn drive_entry_to_atom(scheduler: &mut Scheduler, entry: &dreamvm_term::Pid, expected: &str) {
    for _ in 0..100_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if &pid == entry => {
                assert_eq!(value.as_portable_atom().map(Atom::as_str), Some(expected),);
                return;
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                panic!("selected trace-delivered entry exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if &pid == entry => {
                panic!("selected trace-delivered entry raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected trace-delivered entry")
            }
            _ => {}
        }
    }
    panic!("selected trace-delivered entry did not finish");
}

#[test]
fn trace_delivered_orders_current_call_and_send_producers_before_marker() {
    let dream = run_dream_trace_delivered_order();
    assert_eq!(dream, "trace_delivered_orders_current_call_send");

    let Some(otp) = run_pinned_otp("trace_delivered_order") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), "trace_delivered_orders_current_call_send");
    assert_eq!(dream, otp.trim());
}

#[test]
fn trace_delivered_accepts_all_live_and_invalid_targets() {
    for (function, expected) in [
        ("trace_delivered_live", "live"),
        ("trace_delivered_all", "all"),
    ] {
        assert_eq!(run_dream_function(function), expected, "{function}");
    }
    assert_dream_trace_delivered_badarg("trace_delivered_invalid_atom");
    assert_dream_trace_delivered_badarg("trace_delivered_invalid_integer");
    assert_foreign_pid_is_rejected_before_reference_or_effect();
}

#[test]
#[cfg(feature = "test-observability")]
fn trace_delivered_fans_out_to_total_schedulers_and_retries_without_reminting() {
    let (mut schedulers, entry) = configured_trace_delivered_topology("trace_delivered_live", 3, 1);
    schedulers[0].test_refuse_trace_delivered_allocation_once();
    schedulers[2].test_delay_trace_delivered_participant_once();

    drive_until(&mut schedulers[0], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .participants_admitted
            == 3
    });
    drive_until(&mut schedulers[1], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .participants_acknowledged
            == 1
    });
    let _ = schedulers[2].run_one();
    assert_eq!(
        schedulers[2]
            .test_trace_delivered_observation()
            .participants_acknowledged,
        0,
        "the delayed physical participant must retain its acknowledgement",
    );
    for _ in 0..16 {
        let result = schedulers[0].run_one();
        assert!(
            !matches!(result, RunResult::Exited(ref pid, _, _) if pid == &entry),
            "the marker cannot complete before the delayed physical worker acknowledges",
        );
    }
    assert_eq!(
        schedulers[0]
            .test_trace_delivered_observation()
            .markers_committed,
        0,
    );

    drive_until(&mut schedulers[2], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .participants_acknowledged
            == 1
    });
    drive_entry_to_atom(&mut schedulers[0], &entry, "live");

    let origin = schedulers[0].test_trace_delivered_observation();
    assert_eq!(origin.barriers_armed, 1);
    assert_eq!(origin.participants_admitted, 3);
    assert_eq!(origin.participants_acknowledged, 1);
    assert_eq!(origin.allocation_retries, 1);
    assert_eq!(origin.markers_committed, 1);
    assert_eq!(
        schedulers[1]
            .test_trace_delivered_observation()
            .participants_acknowledged,
        1,
    );
    assert_eq!(
        schedulers[2]
            .test_trace_delivered_observation()
            .participants_acknowledged,
        1,
    );
}

#[test]
#[cfg(feature = "test-observability")]
fn trace_delivered_single_scheduler_uses_the_same_physical_barrier() {
    let (mut schedulers, entry) = configured_trace_delivered_topology("trace_delivered_live", 1, 1);
    drive_entry_to_atom(&mut schedulers[0], &entry, "live");
    let observation = schedulers[0].test_trace_delivered_observation();
    assert_eq!(observation.barriers_armed, 1);
    assert_eq!(observation.participants_admitted, 1);
    assert_eq!(observation.participants_acknowledged, 1);
    assert_eq!(observation.markers_committed, 1);
}

#[test]
#[cfg(feature = "test-observability")]
fn trace_delivered_concurrent_requests_preserve_target_reference_association() {
    let (mut schedulers, entry) = configured_trace_delivered_topology("trace_delivered_pair", 1, 1);
    drive_entry_to_atom(
        &mut schedulers[0],
        &entry,
        "trace_delivered_pair_association",
    );
    let observation = schedulers[0].test_trace_delivered_observation();
    assert_eq!(observation.barriers_armed, 2);
    assert_eq!(observation.participants_admitted, 2);
    assert_eq!(observation.participants_acknowledged, 2);
    assert_eq!(observation.markers_committed, 2);

    let Some(otp) = run_pinned_otp("trace_delivered_pair") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), "trace_delivered_pair_association");
}

#[test]
#[cfg(feature = "test-observability")]
fn trace_delivered_retires_after_caller_exit() {
    let (mut schedulers, entry) =
        configured_trace_delivered_topology("trace_delivered_then_exit", 3, 1);
    drive_entry_to_atom(&mut schedulers[0], &entry, "caller_exited");
    drive_until(&mut schedulers[0], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .participants_admitted
            == 3
    });
    for scheduler in &mut schedulers {
        drive_until(scheduler, |scheduler| {
            scheduler
                .test_trace_delivered_observation()
                .participants_acknowledged
                == 1
        });
    }
    drive_until(&mut schedulers[0], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .missing_caller_retirements
            == 1
    });
    assert_eq!(
        schedulers[0]
            .test_trace_delivered_observation()
            .markers_committed,
        0,
    );
}

#[test]
#[cfg(feature = "test-observability")]
fn trace_delivered_retires_when_a_physical_participant_is_lost() {
    let (mut schedulers, entry) = configured_trace_delivered_topology("trace_delivered_live", 3, 1);
    drive_until(&mut schedulers[0], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .participants_admitted
            == 3
    });
    drive_until(&mut schedulers[0], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .participants_acknowledged
            == 1
    });
    drive_until(&mut schedulers[1], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .participants_acknowledged
            == 1
    });
    drop(schedulers.pop().expect("third physical scheduler"));
    drive_until(&mut schedulers[0], |scheduler| {
        scheduler
            .test_trace_delivered_observation()
            .failed_retirements
            == 1
    });
    assert_eq!(
        schedulers[0]
            .test_trace_delivered_observation()
            .markers_committed,
        0,
    );
    assert!(
        schedulers[0].test_contains_resident(&entry),
        "a failed barrier retires without publishing a partial marker",
    );
}

#[test]
fn trace_delivered_accepts_a_former_local_target() {
    assert_eq!(run_dream_trace_delivered_former(), "former");

    let Some(otp) = run_pinned_otp("trace_delivered_semantics") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), "trace_delivered_target_semantics");
}

#[test]
fn owner_local_self_send_round_trips_without_installing_ingress() {
    let (mut scheduler, owner) = configured_runtime_module();
    let entry = spawn_fixture_entry(&mut scheduler, &owner, "owner_local_self");
    assert!(
        !scheduler
            .test_with_resident(&entry, dreamvm_process::Process::has_staged_arrival)
            .expect("owner-local self sender starts resident"),
        "the routes-disabled resident starts without staged arrival authority",
    );
    assert!(
        matches!(scheduler.run_one(), RunResult::Yielded(pid) if pid == entry),
        "the first send drive retains exactly one BeamPreparing normalization stage",
    );
    assert_eq!(
        scheduler.test_resolve_resident_route(&entry),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled),
        "owner-local self-send must not install a shared route or ingress",
    );

    let mut result = None;
    for _ in 0..100_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = value
                    .as_portable_atom()
                    .map(|atom| atom.as_str().to_owned());
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("owner-local self sender exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("owner-local self sender raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving owner-local self-send")
            }
            _ => {}
        }
    }
    assert_eq!(result.as_deref(), Some("owner_local_self_round_trip"));

    let Some(otp) = run_pinned_otp("owner_local_self") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), "owner_local_self_round_trip");
    assert_eq!(result.as_deref(), Some(otp.trim()));
}

fn run_pinned_otp(function: &str) -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let peer_fixture = dreamvm_test_fixtures::fixture_path(PEER_FIXTURE);
    let peer_stem = peer_fixture.with_extension("");
    let eval = format!(
        "{{module,selected_call_trace_peer}} = code:load_abs(\"{}\"), \
         {{module,selected_call_trace}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [selected_call_trace:{function}()]), halt().",
        peer_stem.display(),
        fixture_stem.display()
    );
    let output = Command::new("timeout")
        .arg("10s")
        .arg(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP selected call-trace oracle");
    assert!(
        output.status.success(),
        "OTP selected call-trace oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn compiled_call_patterns_publish_before_every_accepted_callee_body() {
    let dream = run_dream();
    assert_eq!(dream, EXPECTED);

    let Some(otp) = run_pinned_otp("run") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), EXPECTED);
    assert_eq!(dream, otp.trim());
}

#[test]
fn qualified_literal_and_repeated_nested_sources_publish_before_body() {
    let expected = "selected_call_source_matches_before_body";
    let dream = run_dream_function("source_match");
    assert_eq!(dream, expected);
    let Some(otp) = run_pinned_otp("source_match") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), expected);
    assert_eq!(dream, otp.trim());
}

#[test]
fn call_metadata_retains_compiled_depth_and_caller_order() {
    let expected = "selected_call_metadata";
    let dream = run_dream_function("metadata");
    assert_eq!(dream, expected);
    let Some(otp) = run_pinned_otp("metadata") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), expected);
    assert_eq!(dream, otp.trim());
}

#[test]
fn trace_pattern_source_survives_major_gc_before_publication() {
    let (mut scheduler, owner) = configured_source_detach_dream();
    let generation_before =
        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&scheduler.vm_registries());
    let function = scheduler
        .atom_table()
        .intern("install_one")
        .expect("intern install_one/0");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts {
            min_heap_size: Some(100_000),
            ..SpawnOpts::default()
        },
    );

    let mut marker_seen = false;
    for _ in 0..100_000 {
        let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
        let result = scheduler.run_one();
        let collections_after = scheduler.vm_registries().gc_accounting.totals().0;
        match result {
            RunResult::Yielded(pid)
                if pid == entry && collections_after == collections_before + 1 =>
            {
                marker_seen = true;
                break;
            }
            RunResult::Yielded(pid) | RunResult::Waiting(pid) if pid == entry => {
                assert_eq!(
                    collections_after, collections_before,
                    "no incidental collection may precede the explicit self-GC marker",
                );
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace-pattern source caller exited before its marker: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("trace-pattern source caller raised before its marker: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated before the trace-pattern source marker")
            }
            _ => {}
        }
    }
    assert!(
        marker_seen,
        "trace-pattern source marker exceeded its scheduler budget"
    );
    assert_eq!(
        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&scheduler.vm_registries()),
        generation_before,
        "the marker precedes trace-pattern publication",
    );
    let collections_before_detach = scheduler.vm_registries().gc_accounting.totals().0;
    let mut detach_installed = false;
    for _ in 0..100_000 {
        let result = scheduler.run_one();
        assert_eq!(
            scheduler.vm_registries().gc_accounting.totals().0,
            collections_before_detach,
            "source-session installation does not collect",
        );
        assert_eq!(
            dreamvm_bif_erlang::trace::selected_trace_pattern_generation(
                &scheduler.vm_registries()
            ),
            generation_before,
            "source-session installation cannot publish the trace pattern",
        );
        if scheduler.test_trace_pattern_detach_installed(&entry) {
            detach_installed = true;
            break;
        }
        match result {
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace-pattern caller exited before source detachment: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("trace-pattern caller raised before source detachment: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated before trace-pattern source detachment")
            }
            _ => {}
        }
    }
    assert!(
        detach_installed,
        "source detach exceeded its scheduler budget"
    );
    // Post the original system-GC request to the retained owner's Service
    // prefix. A raw process flag alone does not wake its parked detach turn.
    assert!(scheduler.test_request_major_gc(&entry, &entry, 97_001));
    let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
    let mut collected = false;
    for _ in 0..100_000 {
        let turn = scheduler.run_one();
        assert_eq!(
            dreamvm_bif_erlang::trace::selected_trace_pattern_generation(
                &scheduler.vm_registries()
            ),
            generation_before,
            "the requested major collection precedes trace-pattern publication",
        );
        assert!(
            scheduler.test_trace_pattern_detach_installed(&entry),
            "the original detach source remains installed through the requested major GC",
        );
        let collections_after = scheduler.vm_registries().gc_accounting.totals().0;
        if collections_after != collections_before {
            assert_eq!(
                collections_after,
                collections_before + 1,
                "one requested major collection completes before detach resumes",
            );
            collected = true;
            break;
        }
        match turn {
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace-pattern source caller exited before requested GC: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("trace-pattern source caller raised before requested GC: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated before trace-pattern source GC")
            }
            _ => {}
        }
    }
    assert!(
        collected,
        "requested major collection exceeded its scheduler budget",
    );
    let mut result = None;

    for _ in 0..100_000 {
        if result.is_some() {
            break;
        }
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = Some(value);
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace-pattern source caller exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("trace-pattern source caller raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving trace-pattern source detach")
            }
            _ => {}
        }
    }
    let result = result.expect("trace-pattern source caller exceeded its scheduler budget");
    assert_eq!(result.as_portable_small(), Some(1));
    assert_eq!(
        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&scheduler.vm_registries()),
        generation_before + 1,
        "successful compilation publishes exactly one trace-pattern generation",
    );
    let Some(otp) = run_pinned_otp("install_one") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), "1");
}

#[test]
fn local_callee_marks_native_and_beam_returns_to_the_original_caller() {
    let expected = "selected_native_return_to_order";
    let otp = run_pinned_otp("return_to")
        .expect("pinned OTP is required for the return-to event-order oracle");
    assert_eq!(otp.trim(), expected);
    assert_eq!(run_dream_function("return_to"), expected);
}

#[test]
fn remote_beam_entry_and_native_tail_share_one_return_to() {
    let expected = "selected_tail_return_to_once";
    let otp = run_pinned_otp("return_to_tail")
        .expect("pinned OTP is required for the tail return-to oracle");
    assert_eq!(otp.trim(), expected);
    assert_eq!(run_dream_function("return_to_tail"), expected);
}

#[test]
fn apply_instructions_trace_the_actual_callback_once_across_replay() {
    let expected = "selected_apply_target_once";
    let otp = run_pinned_otp("apply_trace")
        .expect("pinned OTP is required for the apply target-tracing oracle");
    assert_eq!(otp.trim(), expected);
    assert_eq!(run_dream_function("apply_trace"), expected);
}

#[test]
fn trace_timestamps_follow_actual_entry_return_and_running_event_order() {
    let expected = "selected_trace_timestamp_order";
    let otp = run_pinned_otp("chronology")
        .expect("pinned OTP is required for trace timestamp chronology");
    assert_eq!(otp.trim(), expected);
    assert_eq!(run_dream_function("chronology"), expected);
}

#[test]
fn long_reverse_preserves_the_otp_wrapper_nested_call_trace() {
    let expected = "selected_reverse_wrapper_trace";
    let otp = run_pinned_otp("reverse_wrapper")
        .expect("pinned OTP is required for the reverse wrapper trace oracle");
    assert_eq!(otp.trim(), expected);
    assert_eq!(run_dream_function("reverse_wrapper"), expected);
}

#[test]
fn suffix_preserves_the_otp_wrapper_nested_nthtail_trace() {
    let expected = "selected_suffix_wrapper_trace";
    let otp = run_pinned_otp("suffix_wrapper")
        .expect("pinned OTP is required for the suffix wrapper trace oracle");
    assert_eq!(otp.trim(), expected);
    assert_eq!(run_dream_function("suffix_wrapper"), expected);
}

#[test]
fn running_trace_ends_at_normal_and_uncaught_worker_termination() {
    let expected = "selected_running_termination_order";
    let otp = run_pinned_otp("running_termination")
        .expect("pinned OTP is required for running termination order");
    // The deliberately uncaught worker can also produce an emulator report.
    // The fixture itself compares the complete original trace event stream.
    assert!(otp.lines().any(|line| line == expected), "{otp}");
    assert_eq!(run_dream_function("running_termination"), expected);
}

#[test]
fn running_trace_names_the_suspended_bif_and_preserves_inline_callers() {
    let expected = "selected_running_bif_origins";
    let otp = run_pinned_otp("running_bif_origins")
        .expect("pinned OTP is required for yielding BIF running origins");
    assert_eq!(otp.trim(), expected);
    assert_eq!(run_dream_function("running_bif_origins"), expected);
}
