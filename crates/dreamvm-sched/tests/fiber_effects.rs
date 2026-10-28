//! Fiber effects against a real Store-backed scheduler.
//!
//! The tests exercise self lookup, local and distributed sends, typed calls,
//! monitor cleanup, scatter/gather, and pg subscriptions. A CPU-bound sibling
//! keeps the scheduler active while the coroutine parks and resumes.

use std::collections::HashMap;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::TrapCompletion;
use dreamvm_fiber::{
    CallError, DEFAULT_STACK_BYTES, EvalError as FiberEvalError, Fiber, FiberBuild, FiberFuture,
    Timeout,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_messaging::{Delivery, Dest, KernelMask, ProcessEffectError, Request, Sig, classify};
use dreamvm_nif::{Decode, Encode};
use dreamvm_process::{
    DistMonitorTarget, DistSendTarget, ExitReason, FiberPark, PendingDistMonitor,
    PendingOwnedDistSend, ProcessStatus, SpawnOpts,
};
use dreamvm_sched::fiber::spawn_fiber as spawn_dream_fiber;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};
use erly_symbols::Mfa;

// --- the protocol -----------------------------------------------------------

#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct Ping {
    seq: u32,
}

#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct Pong {
    seq: u32,
}

#[derive(Encode, Debug)]
#[term(tuple)]
struct WrongPong {
    seq: u32,
    extra: u32,
}

impl Request for Ping {
    type Reply = Pong;
}

#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct WidePing {
    seq: u32,
}

impl Request for WidePing {
    type Reply = Vec<u32>;
}

// --- harness (mirrors fiber_integration.rs) ---------------------------------

/// A scheduler with `fairness_balanced:spin/1` loaded as the co-runner. The
/// fiber tier is baked into every `Scheduler` at construction.
fn build_fiber_sched() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    build_fiber_sched_on(None)
}

fn build_fiber_sched_on(node: Option<&str>) -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let atom_table = AtomTable::default();
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let sibling: DreamModule = lower(&repr, &bif_table).expect("lower fairness_balanced");
    let eval_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("node_eval_probe"))
            .expect("parse node_eval_probe");
    let eval_probe: DreamModule = lower(&eval_repr, &bif_table).expect("lower node_eval_probe");
    let global_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("global"))
        .expect("parse global resolver fixture");
    let global_resolver: DreamModule =
        lower(&global_repr, &bif_table).expect("lower global resolver fixture");
    let via_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fiber_via_registry"))
            .expect("parse via resolver fixture");
    let via_resolver: DreamModule =
        lower(&via_repr, &bif_table).expect("lower via resolver fixture");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    if let Some(node) = node {
        let token = sched
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .expect("reserve distribution incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid node name"),
            0,
        )
        .expect("reserve wire identity");
        sched
            .vm_identity_domain()
            .activate_distribution(&token, &mut reservation)
            .expect("activate distribution");
    }
    let sibling = sched
        .activate_portable_module(Arc::new(sibling))
        .expect("activate exact sibling owner");
    sched
        .activate_portable_module(Arc::new(eval_probe))
        .expect("activate exact eval owner");
    sched
        .activate_portable_module(Arc::new(global_resolver))
        .expect("activate exact global resolver owner");
    sched
        .activate_portable_module(Arc::new(via_resolver))
        .expect("activate exact via resolver owner");
    (sched, sibling)
}

fn via_probe_dest(target: DreamPid) -> Dest {
    Dest::via(
        erly_symbols::Atom::known("fiber_via_registry"),
        (target, erly_symbols::Atom::known("resolver_probe")),
    )
    .unwrap_or_else(|_| panic!("the selected via name has a bounded encode recipe"))
}

fn global_probe_dest(target: DreamPid) -> Dest {
    Dest::global((target, erly_symbols::Atom::known("resolver_probe")))
        .unwrap_or_else(|_| panic!("the selected global name has a bounded encode recipe"))
}

fn unavailable_via_dest() -> Dest {
    Dest::via(
        erly_symbols::Atom::known("fiber_via_registry"),
        erly_symbols::Atom::known("unknown_resolver_name"),
    )
    .unwrap_or_else(|_| panic!("the selected missing name has a bounded encode recipe"))
}

fn blocking_via_dest() -> Dest {
    Dest::via(
        erly_symbols::Atom::known("fiber_via_registry"),
        erly_symbols::Atom::known("block_with_witness"),
    )
    .unwrap_or_else(|_| panic!("the selected blocking name has a bounded encode recipe"))
}

fn spawn_sibling(
    sched: &mut Scheduler,
    sibling: &Arc<ActivatedExecutionModule>,
    count: i64,
) -> DreamPid {
    let spin = sched.atom_table().intern("spin").expect("intern spin");
    let entry = sched
        .prepare_selected_direct_entry(spin, &[erly_etf::Term::Integer(count as i32)])
        .expect("admit exact sibling spin argument");
    sched.spawn_activated_module(Arc::clone(sibling), entry, SpawnOpts::default())
}

fn normal_completion() -> TrapCompletion {
    TrapCompletion::Resume(dreamvm_error::resume::return_owned(
        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
    ))
}

fn start_exit(sched: &mut Scheduler, target: &DreamPid, reason: &str) {
    let module_name = sched.atom_table().intern("signal_drain_sites").unwrap();
    let module = if let Some(module) = sched.acquire_current_dispatch_module(&module_name) {
        module
    } else {
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("signal_drain_sites"))
                .expect("parse exit producer");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower exit producer");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exit producer")
    };
    let function = sched.atom_table().intern("exit_port").unwrap();
    let entry = sched
        .prepare_selected_direct_entry(
            function,
            &[
                erly_etf::Term::Pid(target.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known(reason)),
            ],
        )
        .expect("admit exit producer arguments");
    sched.spawn_activated_module(module, entry, SpawnOpts::default());
}

type CallServerMessages = Arc<Mutex<Vec<dreamvm_term::OwnedTerm>>>;

struct CallServerMailbox(CallServerMessages);

impl dreamvm_rust_process::RustProcess for CallServerMailbox {
    fn handle_message_owned(&mut self, message: dreamvm_term::OwnedTerm) {
        self.0
            .lock()
            .expect("call server mailbox poisoned")
            .push(message);
    }
}

fn spawn_call_server(sched: &mut Scheduler) -> (DreamPid, CallServerMessages) {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let server = sched
        .admit_root_rust_host(
            CallServerMailbox(Arc::clone(&messages)),
            dreamvm_sched::RootRustHostConfig::new(SpawnOpts::default(), "fiber-call-server"),
        )
        .expect("admit the actual reply source owner");
    (server, messages)
}

fn take_call_server_message(messages: &CallServerMessages) -> Option<dreamvm_term::OwnedTerm> {
    let mut messages = messages.lock().expect("call server mailbox poisoned");
    if messages.is_empty() {
        None
    } else {
        Some(messages.remove(0))
    }
}

fn install_send_trace(sched: &mut Scheduler, tracee: &DreamPid, tracer: &DreamPid) {
    let flags = dreamvm_trace::flags::TRACE_SEND;
    let vm = sched.vm_registries();
    let mut sessions = vm
        .trace
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let reservation = sessions
        .reserve_selected_tracee(0, 1)
        .expect("reserve send tracee");
    sched
        .test_with_resident_mut_preserving_membership(tracee, |process| {
            process.flags.trace_flags |= flags;
            process.flags.tracer = Some(tracer.clone());
        })
        .expect("send tracee exists");
    let displaced = sessions
        .publish_selected_tracee(
            &reservation,
            tracee.clone(),
            dreamvm_trace::registry::SelectedTraceePublication::Set {
                flags,
                association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                    dreamvm_trace::registry::SelectedTraceDestination::Process(tracer.clone()),
                ),
            },
        )
        .expect("publish exact send trace session");
    drop(sessions);
    drop(displaced);
}

fn take_message(sched: &mut Scheduler, pid: &DreamPid) -> Option<dreamvm_term::OwnedTerm> {
    match sched.test_take_mailbox_message(pid) {
        Ok(message) => message,
        Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
            dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
        )) => None,
        Err(error) => panic!("selected mailbox take failed: {error:?}"),
    }
}

fn take_events(sched: &mut Scheduler, pid: &DreamPid) -> Vec<erly_etf::Term> {
    let mut events = Vec::new();
    for _ in 0..20_000 {
        match sched.test_take_mailbox_message(pid) {
            Ok(Some(message)) => events
                .push(dreamvm_etf::owned_to_etf(message).expect("project selected mailbox event")),
            Ok(None) => return events,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
            )) => {}
            Err(error) => panic!("selected mailbox event failed: {error:?}"),
        }
    }
    panic!("selected mailbox projection exceeded the existing call drive bound")
}

fn classify_owned<T: Decode>(source: dreamvm_term::OwnedTerm) -> Delivery<T> {
    use dreamvm_messaging::SelectedDeliveryProgress;
    let mut session = classify::<T>(source, KernelMask::EMPTY);
    for _ in 0..20_000 {
        match session.resume(256) {
            SelectedDeliveryProgress::Pending {
                session: pending, ..
            } => session = pending,
            SelectedDeliveryProgress::NeedCapacity {
                session: pending,
                required_cursor_work,
                ..
            } => {
                session = pending.reserve_cursor_capacity(required_cursor_work);
            }
            SelectedDeliveryProgress::Ready {
                delivery,
                retired_source,
                ..
            } => {
                drop(retired_source);
                return delivery;
            }
            SelectedDeliveryProgress::RoleSelectionFailed { .. } => {
                panic!("selected delivery role admission failed")
            }
            SelectedDeliveryProgress::Failed { .. } => panic!("selected delivery decode failed"),
        }
    }
    panic!("selected delivery exceeded the existing call drive bound")
}

/// Answer one local Fiber request through the exact alias reply capability.
fn reply_to_local_request<T: Encode + Send + 'static>(
    sched: &Scheduler,
    caller: &DreamPid,
    expected_server: &DreamPid,
    from: dreamvm_messaging::ReplyTo,
    reply: T,
) -> (
    dreamvm_messaging::runtime::ReplyTarget,
    dreamvm_messaging::SelectedNodeSource,
) {
    assert_eq!(
        from.caller(),
        caller,
        "the From capability retains its caller"
    );
    let (target, source) = from
        .into_unscoped_node_reply_source(reply)
        .unwrap_or_else(|_| panic!("the selected Fiber reply is unscoped"));
    let dreamvm_messaging::runtime::ReplyTarget::Alias(alias_ref) = &target else {
        panic!("a Fiber request replies through its monitor alias");
    };
    assert!(
        sched
            .test_with_resident(caller, |process| {
                process.rare_opt().is_some_and(|rare| {
                    let monitored_server = match rare.monitors_out.get(alias_ref) {
                        Some(dreamvm_process::OutgoingMonitorTarget::Pid(pid)) => {
                            pid == expected_server
                        }
                        Some(dreamvm_process::OutgoingMonitorTarget::Name {
                            resolved_local_pid: Some(pid),
                            ..
                        }) => pid == expected_server,
                        _ => false,
                    };
                    monitored_server
                        && rare.alias_monitors_out.get(alias_ref)
                            == Some(&dreamvm_process::AliasMonitorMode::Demonitor)
                })
            })
            .unwrap_or(false),
        "the caller owns the active demonitor-class alias for this server"
    );
    (target, source)
}

/// Read the reply alias from the request that the distribution queue produced.
fn remote_request_reply_alias(
    sched: &Scheduler,
    caller: &DreamPid,
    monitor_ref: &DreamRef,
    request_payload: dreamvm_process::ResidentOwnedSendPayload,
    expected_seq: u32,
) -> DreamRef {
    let (request, _) = request_payload.into_owned_parts();
    let from = match classify_owned::<Ping>(request) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: expected_seq });
            from
        }
        _ => panic!("the distribution send contains the admitted gen_call"),
    };
    assert_eq!(
        from.caller(),
        caller,
        "the wire From retains the caller pid"
    );
    let (from_pid, reply_ref, reply_tag, alias) = from
        .into_unscoped_wire_parts()
        .unwrap_or_else(|_| panic!("the selected distribution reply is unscoped"));
    assert_eq!(&from_pid, caller, "the request tag names the sending Fiber");
    assert!(alias, "the monitored request carries an alias reply tag");
    assert_eq!(
        &reply_ref, monitor_ref,
        "the tag shares the monitor reference"
    );
    assert!(
        sched
            .test_with_resident(caller, |process| {
                process.rare_opt().is_some_and(|rare| {
                    rare.monitors_out.contains_key(&reply_ref)
                        && rare.alias_monitors_out.get(&reply_ref)
                            == Some(&dreamvm_process::AliasMonitorMode::Demonitor)
                })
            })
            .unwrap_or(false),
        "the From ref is the caller's active demonitor-class alias"
    );
    assert_eq!(
        dreamvm_etf::owned_to_etf(reply_tag).expect("project the exact reply tag"),
        erly_etf::Term::List {
            elements: vec![erly_etf::Term::Atom(erly_symbols::Atom::known("alias"))],
            tail: Box::new(erly_etf::Term::Reference(monitor_ref.to_erly())),
        },
        "the wire From contains the OTP [alias | Ref] shape"
    );
    reply_ref
}

fn spawn_fiber(sched: &mut Scheduler, fiber: FiberFuture) -> DreamPid {
    spawn_dream_fiber(sched, fiber)
}

fn local_pid(_sched: &Scheduler, pid: &DreamPid) -> DreamPid {
    pid.clone()
}

fn local_ref(_sched: &Scheduler, reference: &DreamRef) -> DreamRef {
    reference.clone()
}

fn build(label: &str) -> FiberBuild {
    FiberBuild {
        label: label.to_owned(),
        stack_bytes: DEFAULT_STACK_BYTES,
        on_init_ack: None,
        on_pre_ack_fault: None,
    }
}

struct DistributedVmGuard {
    _connection: dreamvm_term::VmNodeConnectionLease,
    outbox_wake: std::sync::mpsc::Receiver<()>,
}

struct ManuallyDrivenDistOutboxPublisher {
    wake: std::sync::mpsc::SyncSender<()>,
}

impl dreamvm_sched::DistOutboxPublisher for ManuallyDrivenDistOutboxPublisher {
    fn publish_dist_outbox(&mut self, state: &mut dreamvm_process::ProcessState) -> bool {
        if !state.has_pending_dist_outbox() {
            return true;
        }
        let _ = self.wake.try_send(());
        // The fixture consumes the original outbox below. Until that consumer
        // claims the work, transfer/offline must retain the original owner.
        false
    }
}

impl DistributedVmGuard {
    fn install(sched: &mut Scheduler, peer: &str) -> Self {
        dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
        dreamvm_bif_erlang::lifecycle::seed_node_alive(&sched.vm_registries(), true);
        let connection = sched
            .vm_identity_domain()
            .prepare_node_entry(erly_symbols::Atom::known(peer))
            .expect("prepare the peer entry")
            .commit_pending()
            .publish_connection(1, dreamvm_term::VmNodeVisibility::Visible)
            .expect("publish the exact connected peer lease");
        let (wake, outbox_wake) = std::sync::mpsc::sync_channel(1);
        sched.install_dist_outbox_publisher(Box::new(ManuallyDrivenDistOutboxPublisher { wake }));
        Self {
            _connection: connection,
            outbox_wake,
        }
    }

    fn outbox<'scheduler>(
        &self,
        sched: &'scheduler mut Scheduler,
    ) -> dreamvm_sched::DistOutbox<'scheduler> {
        while self.outbox_wake.try_recv().is_ok() {}
        sched.dist_outbox()
    }
}

impl Drop for DistributedVmGuard {
    fn drop(&mut self) {
        dreamvm_bif_erlang::vm_registries::clear_current_vm();
    }
}

/// Run `sched` up to `slots` times, returning the exit `(reason, value)` when
/// `pid` exits (sleeping on a drained run queue so the parked fiber's trap keeps
/// getting polled).
fn drive_until_exit(
    sched: &mut Scheduler,
    pid: &DreamPid,
    slots: usize,
) -> Option<(SchedulerExitReason, dreamvm_term::OwnedTerm)> {
    for _ in 0..slots {
        match sched.run_one() {
            RunResult::Exited(p, reason, val) if p == *pid => {
                return Some((reason, val));
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }
    None
}

/// Deliver a remote gen:reply through the caller's actual process alias.
fn inject_remote_pong(sched: &mut Scheduler, alias_ref: &DreamRef, seq: u32) {
    let reply_alias = alias_ref.clone();
    let tag_ref = reply_alias.clone();
    let producer = spawn_fiber(
        sched,
        FiberFuture::from_body(build("remote-reply-input"), move |_| {
            TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
                let alias = builder.atom(erly_symbols::Atom::known("alias"))?;
                let reference = builder.reference(tag_ref)?;
                let tag = builder.cons(alias, reference)?;
                let pong_tag = builder.atom(erly_symbols::Atom::known("pong"))?;
                let seq = builder.small(i64::from(seq))?;
                let pong = builder.tuple(&[pong_tag, seq])?;
                let reply = builder.tuple(&[tag, pong])?;
                builder.select_result(reply)
            }))
        })
        .expect("allocate real reply producer"),
    );
    let (reason, payload) =
        drive_until_exit(sched, &producer, 20_000).expect("the selected reply producer completes");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    sched
        .dist_inbox_sender()
        .push(dreamvm_resources::DistEvent::AliasSend {
            alias: reply_alias,
            message: dreamvm_resources::OwnedMessageEnvelope::new(
                payload,
                dreamvm_resources::StagedToken::Reset,
                false,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                    "peer@host",
                )),
            ),
        });
}

fn claim_remote_calls(
    sched: &mut Scheduler,
    distributed: &DistributedVmGuard,
    caller: &DreamPid,
    expected: usize,
) -> (Vec<PendingDistMonitor>, Vec<PendingOwnedDistSend>) {
    let mut monitors = Vec::new();
    let mut sends = Vec::new();
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, reason, value) if pid == *caller => panic!(
                "remote caller exits before its monitor/send cohort: reason={reason:?}, value={:?}",
                dreamvm_etf::owned_to_etf(value)
            ),
            RunResult::Exception(
                pid,
                dreamvm_interp::InterpError::OwnedUncaughtException(error),
            ) if pid == *caller => {
                let (class, flags, reason, stacktrace) = error.into_parts();
                panic!(
                    "remote caller raises before its monitor/send cohort: class={class:?}, flags={flags:?}, reason={:?}, stacktrace={:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(pid, error) if pid == *caller => {
                panic!("remote caller fails before its monitor/send cohort: {error:?}");
            }
            _ => {}
        }
        let mut outbox = distributed.outbox(sched);
        monitors.extend(outbox.take_monitors());
        sends.extend(outbox.take_sends());
        if monitors.len() == expected && sends.len() == expected {
            return (monitors, sends);
        }
    }
    panic!(
        "remote call did not publish {expected} monitor/send pairs: monitors={}, sends={}",
        monitors.len(),
        sends.len()
    );
}

// --- the proofs -------------------------------------------------------------

#[test]
fn fiber_eval_runs_a_real_mfa_and_decodes_its_return() {
    let (mut sched, _sibling) = build_fiber_sched();
    let input_producer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-strings-input"), |_| {
            TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
                let red =
                    builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(b"red".to_vec()))?;
                let dwarf =
                    builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(b"dwarf".to_vec()))?;
                let nil = builder.nil()?;
                let tail = builder.cons(dwarf, nil)?;
                let list = builder.cons(red, tail)?;
                builder.select_result(list)
            }))
        })
        .expect("allocate actual eval input producer"),
    );
    let (reason, strings) = drive_until_exit(&mut sched, &input_producer, 20_000)
        .expect("the selected eval input is built");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    let body = move |fiber: &mut Fiber| -> TrapCompletion {
        let add: Mfa = "node_eval_probe:add/2".parse().expect("valid add MFA");
        let sum: i64 = fiber
            .eval_mfa(&add, &[19_i64, 23], Duration::from_secs(5))
            .expect("fiber eval add/2");
        assert_eq!(sum, 42);
        let pair_target: Mfa = "node_eval_probe:pair/2".parse().expect("valid pair MFA");
        let pair = fiber
            .eval_terms_mfa(
                &pair_target,
                vec![
                    dreamvm_term::OwnedTerm::portable_small(42).unwrap(),
                    strings,
                ],
                Duration::from_secs(5),
            )
            .expect("fiber eval pair/2");
        let pair = match classify_owned::<(i64, Vec<String>)>(pair) {
            Delivery::Info(pair) => pair,
            _ => panic!("the eval pair has its exact typed result shape"),
        };
        assert_eq!(pair, (42, vec!["red".to_owned(), "dwarf".to_owned()]));
        normal_completion()
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-return"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber completes");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_eval_preserves_a_raised_beam_exception() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> TrapCompletion {
        let outcome: Result<i64, FiberEvalError> = fiber.eval(
            "node_eval_probe",
            "boom",
            &[] as &[i64],
            Duration::from_secs(5),
        );
        match outcome {
            Err(FiberEvalError::Raised {
                class,
                reason,
                stacktrace,
            }) => {
                assert_eq!(class, dreamvm_nif::ExceptionClass::Error);
                assert_eq!(
                    dreamvm_etf::owned_to_etf(reason).expect("project raised reason"),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("byebye")),
                );
                let stack =
                    dreamvm_etf::owned_to_etf(stacktrace).expect("project raised stacktrace");
                assert!(matches!(&stack, erly_etf::Term::List { elements, tail }
                    if !elements.is_empty() && matches!(tail.as_ref(), erly_etf::Term::Nil)));
            }
            other => panic!("expected raised eval, got {other:?}"),
        }
        normal_completion()
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-raise"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber completes");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_apply_waits_for_unread_queue_mode_conversion() {
    let (mut sched, _sibling) = build_fiber_sched();
    let returns = Arc::new(AtomicUsize::new(0));
    let body_returns = Arc::clone(&returns);
    let body = move |fiber: &mut Fiber| -> TrapCompletion {
        let result = fiber
            .apply(
                erly_symbols::Atom::known("node_eval_probe"),
                erly_symbols::Atom::known("off_heap_after_unread_self_send"),
                vec![],
            )
            .expect("the original BEAM child returns after its conversion marker");
        body_returns.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            result.as_portable_atom().map(|atom| atom.as_str()),
            Some("on_heap")
        );

        let Delivery::Foreign(message) = fiber.recv::<u64>() else {
            panic!("the original unread self-message reaches the restored Fiber");
        };
        let message = dreamvm_etf::owned_to_etf(message).expect("project the converted message");
        let erly_etf::Term::Tuple(parts) = &message else {
            panic!("the converted message retains its tuple shape");
        };
        assert_eq!(parts.len(), 4);
        let erly_etf::Term::List { elements, tail } = &parts[0] else {
            panic!("the first list occurrence survives conversion");
        };
        assert_eq!(elements.len(), 2048);
        assert_eq!(elements.first(), Some(&erly_etf::Term::SmallInteger(1)));
        assert_eq!(elements.last(), Some(&erly_etf::Term::Integer(2048)));
        assert_eq!(tail.as_ref(), &erly_etf::Term::Nil);
        for occurrence in &parts[1..] {
            assert_eq!(occurrence, &parts[0]);
        }
        normal_completion()
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("apply-queue-conversion"), body).expect("stack alloc"),
    );

    let mut saw_settled_conversion = false;
    let mut completion = None;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, reason, value) if pid == fiber => {
                completion = Some((reason, value));
                break;
            }
            RunResult::Exception(pid, error) if pid == fiber => {
                if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = &error {
                    panic!(
                        "Fiber conversion raised {:?}, stack {:?}",
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("the original Fiber child raised during conversion: {error:?}");
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
        let pending_conversion = sched
            .test_with_resident(&fiber, |process| {
                process.status == ProcessStatus::Waiting
                    && process.message_queue_data_off_heap()
                    && process.has_pending_message_queue_data_conversion()
            })
            .unwrap_or(false);
        if pending_conversion && !saw_settled_conversion {
            assert_eq!(
                returns.load(Ordering::SeqCst),
                0,
                "the settled BEAM result stays with its original task until conversion completes"
            );
            let (messages, spans) = sched
                .test_with_resident(&fiber, |process| {
                    (
                        process.inbox.message_len(),
                        process.inbox.literal_area_fragment_span_counts(),
                    )
                })
                .expect("the original mailbox remains resident");
            assert_eq!(messages, 1);
            assert_eq!(spans, (0, 0), "the unread source is spanless OnHeap");
            let heap = sched
                .test_selected_process_heap_observation(&fiber)
                .expect("the settled child retains its heap");
            let young_live = heap.live_words - heap.gc_info.old_heap_size;
            let vacant_young = heap.heap_size - young_live;
            assert!(
                vacant_young < 4 * 2048 * 2 + 5,
                "the four copied lists must miss the original young tail: {vacant_young} words free"
            );
            saw_settled_conversion = true;
        }
    }
    let (reason, _) = completion.unwrap_or_else(|| {
        let state = sched.test_with_resident(&fiber, |process| (
            process.status.clone(), process.message_queue_data_off_heap(),
            process.has_pending_message_queue_data_conversion(), process.has_pending_signals(),
            process.has_staged_arrival(), process.inbox.message_len(), process.inbox.signal_len(),
        ));
        panic!("the original Fiber resumes and retires: {state:?}, saw conversion {saw_settled_conversion}, returns {}", returns.load(Ordering::SeqCst));
    });
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert!(
        saw_settled_conversion,
        "BEAM return left the original conversion marker pending"
    );
    assert_eq!(returns.load(Ordering::SeqCst), 1);
}

#[test]
fn fiber_eval_timeout_cancels_a_stuck_runner() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> TrapCompletion {
        let outcome: Result<i64, FiberEvalError> = fiber.eval(
            "node_eval_probe",
            "stuck",
            &[] as &[i64],
            Duration::from_millis(10),
        );
        assert!(matches!(outcome, Err(FiberEvalError::Timeout)));
        normal_completion()
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-timeout"), body).expect("stack alloc"),
    );

    let runner = loop {
        let _ = sched.run_one();
        if let Some(runner) = sched
            .test_with_resident(&fiber, |process| match process.fiber_park() {
                Some(dreamvm_process::FiberPark::EvalPending {
                    runner: Some(runner),
                    ..
                }) => Some(runner.clone()),
                _ => None,
            })
            .flatten()
        {
            break runner;
        }
    };

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber completes");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert!(
        !sched.test_contains_resident(&runner),
        "the timed-out eval runner must not remain alive"
    );
}

#[test]
fn exiting_a_fiber_cancels_its_in_flight_eval_runner() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> TrapCompletion {
        let _: Result<i64, FiberEvalError> = fiber.eval(
            "node_eval_probe",
            "stuck",
            &[] as &[i64],
            Duration::from_secs(30),
        );
        normal_completion()
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-owner-exit"), body).expect("stack alloc"),
    );
    let runner = loop {
        let _ = sched.run_one();
        if let Some(runner) = sched
            .test_with_resident(&fiber, |process| match process.fiber_park() {
                Some(dreamvm_process::FiberPark::EvalPending {
                    runner: Some(runner),
                    ..
                }) => Some(runner.clone()),
                _ => None,
            })
            .flatten()
        {
            break runner;
        }
    };

    sched.terminate_process(&fiber, ExitReason::Kill);
    // Owner and child cleanup commit through retained terminal services.
    for _ in 0..20_000 {
        if !sched.test_contains_resident(&fiber) && !sched.test_contains_resident(&runner) {
            break;
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    assert!(
        !sched.test_contains_resident(&fiber),
        "the exact owner physically retires"
    );

    assert!(
        !sched.test_contains_resident(&runner),
        "a runner must not outlive the fiber that owns it"
    );
}

#[test]
fn fiber_call_wires_out_gen_call_and_resumes_with_typed_reply() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    // The actual Rust host owns the selected reply source and observes requests.
    let (server, server_messages) = spawn_call_server(&mut sched);

    // The client fiber: `fib.call` the server, assert the typed reply.
    let server_for_client = local_pid(&sched, &server);
    let body = move |fib: &mut Fiber| -> TrapCompletion {
        match fib.call(server_for_client, Ping { seq: 7 }, Timeout::infinity()) {
            Ok(pong) => {
                assert_eq!(pong, Pong { seq: 7 }, "the typed reply decodes to Pong");
                normal_completion()
            }
            Err(e) => panic!("fib.call failed: {e:?}"),
        }
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("caller"), body).expect("stack alloc"),
    );

    // Drive until the poller's wire-out lands the `$gen_call` envelope in the
    // server mailbox (the fiber ran, recorded the GenCall desire, the poller
    // monitored + sent + parked).
    let mut envelope = None;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        envelope = server_messages
            .lock()
            .expect("call server mailbox poisoned")
            .pop();
        if envelope.is_some() {
            break;
        }
    }
    let envelope = envelope.expect("the fiber's call never reached the server mailbox");

    // The server unwraps the request with the REAL classify and answers through
    // the exact monitor-alias capability carried by its From tag.
    let from = match classify_owned::<Ping>(envelope) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 }, "classify decodes the typed request");
            from
        }
        _ => panic!("the $gen_call must classify as Delivery::Call"),
    };
    let (target, source) = reply_to_local_request(&sched, &client, &server, from, Pong { seq: 7 });
    sched
        .host_op_sender()
        .send_selected_reply_source(server.clone(), target, source)
        .unwrap_or_else(|_| panic!("the exact server generation admits its reply"));

    let (reason, _val) =
        drive_until_exit(&mut sched, &client, 200_000).expect("the fiber must resume on its reply");
    assert!(
        matches!(reason, SchedulerExitReason::Normal),
        "the fiber decoded Pong and returned normally"
    );

    // The post-reply demonitor ran: no monitor lingers on the server.
    assert!(
        sched.test_contains_resident(&server),
        "the server outlives the call"
    );
}

#[test]
fn beam_send_prices_native_fiber_alias_and_resumes_original_call() {
    let (mut sched, _) = build_fiber_sched();
    let (server, server_messages) = spawn_call_server(&mut sched);
    let server_for_client = local_pid(&sched, &server);
    let resumed = Arc::new(AtomicBool::new(false));
    let resumed_by_fiber = Arc::clone(&resumed);
    let body = move |fib: &mut Fiber| -> TrapCompletion {
        let reply = fib
            .call(server_for_client, WidePing { seq: 7 }, Timeout::infinity())
            .expect("the real monitored call receives its reply");
        assert_eq!(reply, vec![42; 64]);
        resumed_by_fiber.store(true, Ordering::SeqCst);
        normal_completion()
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("wide-alias-caller"), body).expect("stack alloc"),
    );
    let envelope = (0..20_000)
        .find_map(|_| {
            let _ = sched.run_one();
            server_messages
                .lock()
                .expect("server mailbox poisoned")
                .pop()
        })
        .expect("the original Fiber request reaches the server");
    let from = match classify_owned::<WidePing>(envelope) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, WidePing { seq: 7 });
            from
        }
        _ => panic!("the native call retains its real From alias"),
    };
    let (target, source) = reply_to_local_request(&sched, &client, &server, from, vec![42u32; 64]);
    drop(source);
    let dreamvm_messaging::runtime::ReplyTarget::Alias(alias) = target else {
        panic!("the native request creates a process alias");
    };
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "send_identity_message_sizes",
    ))
    .expect("parse the real BEAM sender");
    let mut sender_bifs = BifTable::new();
    sender_bifs.extend_process_bif_resolver();
    for dependency in ["erlang", "lists"] {
        let bytes =
            dreamvm_test_fixtures::otp_fixture_bytes(dependency).expect("pinned sender dependency");
        let dependency = dreamvm_loader::parse_beam(bytes).expect("parse sender dependency");
        sched
            .activate_portable_module(Arc::new(
                lower(&dependency, &sender_bifs).expect("lower sender dependency"),
            ))
            .expect("activate sender dependency");
    }
    let module = lower(&repr, &sender_bifs).expect("lower the real sender");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate sender");
    let function = sched.atom_table().intern("fiber_alias_copy").unwrap();
    let entry = sched
        .prepare_selected_direct_entry(function, &[erly_etf::Term::Reference(alias.to_erly())])
        .expect("admit the actual native alias as the BEAM argument");
    let sender = sched.spawn_activated_module(module, entry, SpawnOpts::default());
    let mut sender_result = None;
    let mut client_exit = None;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exception(pid, error) if pid == sender || pid == client => {
                if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = &error {
                    panic!(
                        "selected sender or Fiber {pid:?} raised: reason={:?}, stack={:?}",
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("selected sender or Fiber {pid:?} raised: {error:?}");
            }
            RunResult::Exited(pid, reason, value) if pid == sender => {
                sender_result = Some((reason, value))
            }
            RunResult::Exited(pid, reason, _) if pid == client => client_exit = Some(reason),
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
        if sender_result.is_some() && client_exit.is_some() {
            break;
        }
    }
    assert!(
        sender_result.is_some() && client_exit.is_some(),
        "sender exited={}, Fiber exited={}, resumed={}, sender live={}, Fiber live={}",
        sender_result.is_some(),
        client_exit.is_some(),
        resumed.load(Ordering::SeqCst),
        sched.test_contains_resident(&sender),
        sched.test_contains_resident(&client)
    );
    let (reason, value) = sender_result.expect("the BEAM sender completes");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert_eq!(
        value.as_portable_small(),
        Some(1),
        "the selected alias copy matches pinned OTP"
    );
    assert!(matches!(client_exit, Some(SchedulerExitReason::Normal)));
    assert!(
        resumed.load(Ordering::SeqCst),
        "the original Fiber resumes with the exact reply"
    );
    assert!(
        sched.test_contains_resident(&server),
        "the monitored server remains live"
    );
}

#[test]
fn fiber_call_routes_to_a_registered_server_on_a_sibling_scheduler() {
    const CALLER_SCHED: usize = 0;
    const SERVER_SCHED: usize = 1;
    type LocalPidKey = (u32, u32);

    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let (primary, _sibling_mod) = build_fiber_sched();
    let domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid: &DreamPid| {
            let key = pid
                .local_parts(&domain)
                .expect("the test only places local pids");
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&key)
                .unwrap_or(&CALLER_SCHED)
        }),
    );
    let mut scheds = set.into_schedulers();

    let (server, server_messages) = spawn_call_server(&mut scheds[SERVER_SCHED]);
    placement.lock().expect("placement poisoned").insert(
        server
            .local_parts(scheds[SERVER_SCHED].vm_identity_domain())
            .expect("server pid is local"),
        SERVER_SCHED,
    );
    let server_name = erly_symbols::Atom::known("fiber_call_server");
    let server_name_index = scheds[SERVER_SCHED]
        .atom_table()
        .intern(server_name.as_str())
        .expect("intern server name");
    scheds[SERVER_SCHED]
        .test_with_resident_ops(|residents| {
            residents.register_name(server_name_index, server.clone())
        })
        .expect("register sibling-owned server");

    let call_completed = Arc::new(AtomicBool::new(false));
    let completed_from_body = Arc::clone(&call_completed);
    let fiber = spawn_fiber(
        &mut scheds[CALLER_SCHED],
        FiberFuture::from_body(build("cross-scheduler-caller"), move |fib| {
            let pong = fib
                .call(server_name, Ping { seq: 11 }, Duration::from_secs(5))
                .expect("registered sibling call succeeds");
            assert_eq!(pong, Pong { seq: 11 });
            completed_from_body.store(true, Ordering::Release);
            normal_completion()
        })
        .expect("stack alloc"),
    );
    placement.lock().expect("placement poisoned").insert(
        fiber
            .local_parts(scheds[CALLER_SCHED].vm_identity_domain())
            .expect("fiber pid is local"),
        CALLER_SCHED,
    );

    let envelope = (0..20_000)
        .find_map(|_| {
            let _ = scheds[CALLER_SCHED].run_one();
            let _ = scheds[SERVER_SCHED].run_one();
            server_messages
                .lock()
                .expect("call server mailbox poisoned")
                .pop()
        })
        .expect("the fiber's call reaches the sibling server");

    let from = match classify_owned::<Ping>(envelope) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 11 });
            from
        }
        _ => panic!("the sibling server receives a $gen_call"),
    };
    let (target, source) = reply_to_local_request(
        &scheds[CALLER_SCHED],
        &fiber,
        &server,
        from,
        Pong { seq: 11 },
    );
    scheds[SERVER_SCHED]
        .host_op_sender()
        .send_selected_reply_source(server.clone(), target, source)
        .unwrap_or_else(|_| panic!("the exact server generation admits its reply"));

    for _ in 0..20_000 {
        let _ = scheds[CALLER_SCHED].run_one();
        let _ = scheds[SERVER_SCHED].run_one();
        if call_completed.load(Ordering::Acquire) {
            break;
        }
    }
    assert!(
        call_completed.load(Ordering::Acquire),
        "the fiber resumes with the typed sibling reply"
    );

    for _ in 0..16 {
        let _ = scheds[CALLER_SCHED].run_one();
        let _ = scheds[SERVER_SCHED].run_one();
    }
    scheds[SERVER_SCHED]
        .test_with_resident(&server, |server_process| {
            assert!(
                server_process
                    .rare_opt()
                    .is_none_or(|rare| rare.monitors_in.is_empty()),
                "the completed call leaves no monitor on the sibling server"
            );
        })
        .expect("server remains alive");
}

#[test]
fn fiber_send_and_self_pid_effect_verbs() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    let collector = sched.test_admit_resident(SpawnOpts::default());
    let tracer = sched.test_admit_resident(SpawnOpts::default());

    let collector_for_fiber = local_pid(&sched, &collector);
    let tracer_pid = local_pid(&sched, &tracer);
    let body = move |fib: &mut Fiber| -> TrapCompletion {
        let p1 = fib.self_pid();
        let p2 = fib.self_pid(); // cached: must agree without a second resolve
        assert_eq!(p1, p2, "self_pid must be stable (cached after the first)");
        fib.send(collector_for_fiber, 42u32)
            .expect("send to a live pid routes");
        normal_completion()
    };
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("effects"), body).expect("stack alloc"),
    );
    install_send_trace(&mut sched, &fiber_pid, &tracer_pid);

    let (reason, _val) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the fiber must complete after its effects");
    assert!(
        matches!(reason, SchedulerExitReason::Normal),
        "self_pid + send both succeeded"
    );

    let got = (0..200_000)
        .find_map(|_| {
            let _ = sched.run_one();
            take_message(&mut sched, &collector)
        })
        .expect("the collector receives the send");
    assert_eq!(
        dreamvm_etf::owned_to_etf(got).unwrap(),
        erly_etf::Term::SmallInteger(42)
    );
    let trace_events = take_events(&mut sched, &tracer);
    let expected = erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("trace")),
        erly_etf::Term::Pid(fiber_pid.to_erly()),
        erly_etf::Term::Atom(erly_symbols::Atom::known("send")),
        erly_etf::Term::SmallInteger(42),
        erly_etf::Term::Pid(collector.to_erly()),
    ]);
    assert!(
        trace_events.contains(&expected),
        "the ordinary sender event is exact: {trace_events:?}"
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn fiber_send_charges_the_copied_payload_once() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let collector = sched.test_admit_resident(SpawnOpts::default());
    let target = local_pid(&sched, &collector);
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("copy-debit"), move |fib: &mut Fiber| {
            fib.send(target, vec![7_u32; 33]).expect("send succeeds");
            normal_completion()
        })
        .expect("stack alloc"),
    );
    let _ = dreamvm_sched::effect_counters::take();
    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the fiber resumes after its send");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    let receipt = dreamvm_sched::effect_counters::take();
    assert_eq!(receipt.native_copy_receipts, 1);
    assert_eq!(receipt.native_copy_reductions, 1);
    let got = (0..200_000)
        .find_map(|_| {
            let _ = sched.run_one();
            take_message(&mut sched, &collector)
        })
        .expect("the collector receives the send");
    assert_eq!(
        dreamvm_etf::owned_to_etf(got).unwrap(),
        erly_etf::Term::List {
            elements: vec![erly_etf::Term::SmallInteger(7); 33],
            tail: Box::new(erly_etf::Term::Nil),
        }
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn fiber_send_retries_refused_owned_copy_without_replaying() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let collector = sched.test_admit_resident(SpawnOpts::default());
    let target = local_pid(&sched, &collector);
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("copy-refusal"), move |fib: &mut Fiber| {
            dreamvm_term::storage_access_observation::refuse_next_detach_child_work_allocation();
            fib.send(target, vec![7_u32; 33])
                .expect("send survives allocation refusal");
            normal_completion()
        })
        .expect("stack alloc"),
    );
    let _ = dreamvm_sched::effect_counters::take();
    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the original Fiber resumes after refusal");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert!(
        dreamvm_term::storage_access_observation::take_detach_child_work_refusal(),
        "the real send reaches the armed child-work allocation"
    );
    let receipt = dreamvm_sched::effect_counters::take();
    assert_eq!(receipt.native_copy_receipts, 1);
    assert_eq!(receipt.native_copy_reductions, 1);
    let got = (0..200_000)
        .find_map(|_| {
            let _ = sched.run_one();
            take_message(&mut sched, &collector)
        })
        .expect("the collector receives the original send");
    assert_eq!(
        dreamvm_etf::owned_to_etf(got).unwrap(),
        erly_etf::Term::List {
            elements: vec![erly_etf::Term::SmallInteger(7); 33],
            tail: Box::new(erly_etf::Term::Nil),
        }
    );
    assert!(
        take_message(&mut sched, &collector).is_none(),
        "the send is not replayed"
    );
}

#[cfg(feature = "test-observability")]
#[test]
fn fiber_send_keeps_the_lookup_copy_decision_when_the_receiver_closes() {
    for after_lookup in [false, true] {
        let (mut sched, _sibling_mod) = build_fiber_sched();
        let collector = sched.test_admit_resident(SpawnOpts::default());
        let target = local_pid(&sched, &collector);
        let fiber_pid = spawn_fiber(
            &mut sched,
            FiberFuture::from_body(build("copy-close"), move |fib: &mut Fiber| {
                fib.send(target, vec![7_u32; 33]).expect("send completes");
                normal_completion()
            })
            .expect("stack alloc"),
        );
        let _ = dreamvm_sched::effect_counters::take();
        if after_lookup {
            dreamvm_sched::effect_counters::pause_next_native_send_after_lookup();
        } else {
            dreamvm_sched::effect_counters::pause_next_native_send_before_lookup();
        }
        let mut paused = false;
        for _ in 0..20_000 {
            let _ = sched.run_one();
            if dreamvm_sched::effect_counters::take().native_lookup_pauses == 1 {
                paused = true;
                break;
            }
        }
        assert!(paused, "the Fiber send reaches the actual lookup boundary");
        sched.terminate_process(&collector, ExitReason::Normal);
        let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
            .expect("the fiber resumes after the receiver closes");
        assert!(matches!(reason, SchedulerExitReason::Normal));
        let receipt = dreamvm_sched::effect_counters::take();
        assert_eq!(receipt.native_copy_receipts, 1);
        assert_eq!(receipt.native_copy_reductions, u64::from(after_lookup));
    }
}

#[test]
fn fiber_registered_send_routes_to_the_observed_pid_and_traces_the_name() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let collector = sched.test_admit_resident(SpawnOpts::default());
    let tracer = sched.test_admit_resident(SpawnOpts::default());
    let name = erly_symbols::Atom::known("fiber_registered_collector");
    let name_index = sched
        .atom_table()
        .intern(name.as_str())
        .expect("intern collector name");
    sched
        .test_with_resident_ops(|residents| residents.register_name(name_index, collector.clone()))
        .expect("register collector");

    let tracer_pid = local_pid(&sched, &tracer);
    let expected_name = name.clone();
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("registered-send"), move |fiber| {
            fiber
                .send(expected_name, 43_u32)
                .expect("a registered local name resolves");
            normal_completion()
        })
        .expect("stack alloc"),
    );
    install_send_trace(&mut sched, &fiber_pid, &tracer_pid);

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the registered send resumes its fiber");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    let message = (0..200_000)
        .find_map(|_| {
            let _ = sched.run_one();
            take_message(&mut sched, &collector)
        })
        .expect("the registered collector receives the send");
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).unwrap(),
        erly_etf::Term::SmallInteger(43)
    );
    let trace_events = take_events(&mut sched, &tracer);
    let expected = erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(erly_symbols::Atom::known("trace")),
        erly_etf::Term::Pid(fiber_pid.to_erly()),
        erly_etf::Term::Atom(erly_symbols::Atom::known("send")),
        erly_etf::Term::SmallInteger(43),
        erly_etf::Term::Atom(name),
    ]);
    assert!(
        trace_events.contains(&expected),
        "the registered destination stays in the trace: {trace_events:?}"
    );
}

#[test]

fn fiber_via_send_runs_the_real_resolver_before_common_delivery() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let collector = sched.test_admit_resident(SpawnOpts::default());
    let collector_for_fiber = local_pid(&sched, &collector);
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("via-send"), move |fiber| {
            fiber
                .send(via_probe_dest(collector_for_fiber), 47_u32)
                .expect("the real via resolver returns the collector pid");
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 200_000)
        .expect("the via send resumes after common delivery");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    let message = (0..200_000)
        .find_map(|_| {
            let _ = sched.run_one();
            take_message(&mut sched, &collector)
        })
        .expect("the resolved collector receives the message");
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).unwrap(),
        erly_etf::Term::SmallInteger(47)
    );
}

#[test]

fn fiber_global_call_runs_the_real_resolver_then_monitored_gen_call() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let (server, server_messages) = spawn_call_server(&mut sched);
    let server_for_fiber = local_pid(&sched, &server);
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("global-call"), move |fiber| {
            let pong = fiber
                .call(
                    global_probe_dest(server_for_fiber),
                    Ping { seq: 19 },
                    Timeout::infinity(),
                )
                .expect("the real global resolver starts a monitored gen_call");
            assert_eq!(pong, Pong { seq: 19 });
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let envelope = (0..40_000)
        .find_map(|_| {
            let _ = sched.run_one();
            server_messages
                .lock()
                .expect("call server mailbox poisoned")
                .pop()
        })
        .expect("the resolved gen_call reaches the server");
    let from = match classify_owned::<Ping>(envelope) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 19 });
            from
        }
        other => panic!("expected the resolved gen_call envelope, got {other:?}"),
    };
    let (target, source) = reply_to_local_request(&sched, &fiber, &server, from, Pong { seq: 19 });
    sched
        .host_op_sender()
        .send_selected_reply_source(server.clone(), target, source)
        .unwrap_or_else(|_| panic!("the exact server generation admits its reply"));

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 200_000)
        .expect("the global call resumes on its typed reply");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]

fn fiber_resolver_failure_returns_the_purpose_error_once() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("resolver-failure"), move |fiber| {
            assert!(matches!(
                fiber.send(unavailable_via_dest(), 53_u32),
                Err(ProcessEffectError::UnroutableDestination)
            ));
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 200_000)
        .expect("the unavailable resolver resumes its fiber exactly once");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]

fn exiting_a_fiber_cancels_its_original_resolver() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let resumed = Arc::new(AtomicBool::new(false));
    let resumed_in_body = Arc::clone(&resumed);
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("resolver-cancel"), move |fiber| {
            fiber
                .send(blocking_via_dest(), 59_u32)
                .expect("the blocking resolver would eventually return");
            resumed_in_body.store(true, Ordering::Release);
            normal_completion()
        })
        .expect("stack alloc"),
    );

    (0..40_000)
        .find_map(|_| {
            let _ = sched.run_one();
            sched
                .test_with_resident(&fiber, |process| {
                    process.status == ProcessStatus::Waiting && process.inbox.message_len() == 1
                })
                .filter(|waiting| *waiting)
        })
        .expect("the original resolver reaches receive with its own witness mail");

    sched.terminate_process(&fiber, ExitReason::Kill);
    for _ in 0..40_000 {
        if !sched.test_contains_resident(&fiber) {
            break;
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    assert!(
        !sched.test_contains_resident(&fiber),
        "the original resolver and coroutine physically retire together"
    );
    assert!(
        !resumed.load(Ordering::Acquire),
        "cancellation cannot resume the fiber body"
    );
}

#[test]
fn fiber_via_resolver_contract_matches_pinned_otp() {
    let Ok(otp) = dreamvm_test_toolchain::OtpInstallation::discover() else {
        eprintln!("pinned OTP unavailable; fiber resolver oracle excluded precisely");
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("fiber_via_registry");
    let fixture_stem = fixture.with_extension("");
    let eval = format!(
        "{{module,fiber_via_registry}} = code:load_abs(\"{}\"), \
         P = self(), Values = lists:seq(1, 256), put(caller_state, Values), \
         Same = fiber_via_registry:whereis_name({{P,resolver_probe}}) =:= P, \
         GcSame = fiber_via_registry:whereis_name({{P,{{resolver_gc_probe,caller_state}}}}) =:= P, \
         Mail = receive {{resolver_probe,P,Values}} -> true after 0 -> false end, \
         Missing = fiber_via_registry:whereis_name(undefined_name) =:= undefined, \
         Raised = try fiber_via_registry:whereis_name(invalid_name), false \
                  catch error:function_clause -> true end, \
         io:format(\"~0p~n\", [{{Same,GcSame,Mail,Missing,Raised}}]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(otp.root().join("bin/erl"))
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP resolver oracle");
    assert!(
        output.status.success(),
        "OTP resolver oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "{true,true,true,true,true}\n"
    );
}

#[test]
fn fiber_exit_queues_exact_reason_and_ignores_absent_pid() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let target = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_preserving_membership(&target, |process| {
            process.flags.trap_exit = true;
        })
        .expect("target exists");
    let absent = sched
        .vm_identity_domain()
        .mint_pid((1 << 28) - 23, 0)
        .expect("absent pid remains within OTP's local pid bound");
    let target_for_fiber = local_pid(&sched, &target);
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("exit-effect"), move |fiber| -> TrapCompletion {
            fiber
                .exit(absent, erly_symbols::Atom::known("normal"))
                .expect("an absent local pid is a successful no-op");
            fiber
                .exit(target_for_fiber, 42_i64)
                .expect("queue direct exit");
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber_pid, 200_000).expect("the exit sender completes");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    // Sender completion precedes the receiver's retained signal-fold service.
    let message = (0..200_000)
        .find_map(|_| {
            let _ = sched.run_one();
            take_message(&mut sched, &target)
        })
        .expect("trapping target receives EXIT");
    match classify_owned::<i64>(message) {
        Delivery::Exit { pid, reason } => {
            assert_eq!(pid, fiber_pid);
            assert_eq!(
                dreamvm_etf::owned_to_etf(reason).unwrap(),
                erly_etf::Term::SmallInteger(42)
            );
        }
        other => panic!("expected exact direct EXIT, got {other:?}"),
    }
}

#[test]
fn fatal_fiber_self_exit_does_not_resume_the_body() {
    let (mut sched, _sibling) = build_fiber_sched();
    let resumed = Arc::new(AtomicBool::new(false));
    let resumed_in_body = Arc::clone(&resumed);
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("self-exit"), move |fiber| -> TrapCompletion {
            let own = fiber.self_pid();
            fiber
                .exit(own, erly_symbols::Atom::known("normal"))
                .expect("self exit is accepted");
            resumed_in_body.store(true, Ordering::SeqCst);
            normal_completion()
        })
        .expect("stack alloc"),
    );

    for _ in 0..256 {
        let _ = sched.run_one();
        if !sched.test_with_resident_ops(|residents| residents.is_alive(&fiber_pid)) {
            break;
        }
    }
    assert!(
        !sched.test_with_resident_ops(|residents| residents.is_alive(&fiber_pid)),
        "self exit terminates the fiber"
    );
    assert!(
        !resumed.load(Ordering::SeqCst),
        "a non-trapping self exit must terminate at the effect boundary"
    );
}

#[test]
fn trapping_fiber_self_exit_returns_and_delivers_exit() {
    let (mut sched, _sibling) = build_fiber_sched();
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("self-exit-trapped"), move |fiber| -> TrapCompletion {
            let own = fiber.self_pid();
            fiber
                .exit(own.clone(), erly_symbols::Atom::known("normal"))
                .expect("trapped self exit is accepted");
            match fiber.recv::<i64>() {
                Delivery::Exit { pid, reason } => {
                    assert_eq!(pid, own);
                    assert_eq!(
                        dreamvm_etf::owned_to_etf(reason).unwrap(),
                        erly_etf::Term::Atom(erly_symbols::Atom::known("normal"))
                    );
                }
                other => panic!("expected trapped self EXIT, got {other:?}"),
            }
            normal_completion()
        })
        .expect("stack alloc"),
    );
    sched
        .test_with_resident_mut_preserving_membership(&fiber_pid, |process| {
            process.flags.trap_exit = true;
        })
        .expect("fiber process exists");

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber_pid, 200_000).expect("trapping fiber completes");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_links_monitors_and_demonitors_processes() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let cancelled_target = sched.test_admit_resident(SpawnOpts::default());
    let watched_target = sched.test_admit_resident(SpawnOpts::default());

    let cancelled_for_fiber = local_pid(&sched, &cancelled_target);
    let watched_for_fiber = local_pid(&sched, &watched_target);
    let expected_watched = watched_for_fiber.clone();
    let (first_delivery_tx, first_delivery_rx) = std::sync::mpsc::channel();
    let body = move |fib: &mut Fiber| -> TrapCompletion {
        let cancelled = fib
            .monitor(cancelled_for_fiber)
            .expect("monitor live target");
        assert!(fib.demonitor(&cancelled).expect("demonitor active monitor"));
        assert!(!fib.demonitor(&cancelled).expect("repeat demonitor"));
        fib.link(watched_for_fiber.clone())
            .expect("link live target");
        let watched = fib
            .monitor(watched_for_fiber)
            .expect("monitor linked target");

        match fib.recv::<i64>() {
            Delivery::Exit { pid, .. } => assert_eq!(pid, expected_watched),
            other => panic!("linked EXIT must precede monitor DOWN, got {other:?}"),
        }
        first_delivery_tx
            .send(())
            .expect("report first lifecycle delivery");
        match fib.recv::<i64>() {
            Delivery::Down { mref, .. } => assert_eq!(mref, *watched.as_ref()),
            other => panic!("monitor DOWN must follow linked EXIT, got {other:?}"),
        }
        normal_completion()
    };
    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("lifecycle-effects"), body).expect("stack alloc"),
    );
    sched
        .test_with_resident_mut_preserving_membership(&observer, |process| {
            process.flags.trap_exit = true;
        })
        .expect("observer exists");

    for _ in 0..20_000 {
        let _ = sched.run_one();
        let armed = sched
            .test_with_resident(&observer, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&watched_target))
            })
            .unwrap_or(false);
        if armed {
            break;
        }
    }
    assert!(
        sched
            .test_with_resident(&observer, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&watched_target))
            })
            .unwrap_or(false),
        "fiber lifecycle effects must be armed before targets exit"
    );
    start_exit(&mut sched, &cancelled_target, "cancelled");
    start_exit(&mut sched, &watched_target, "watched");
    // The exact EXIT and DOWN receives below prove the retained owner Service
    // wakes the parked fiber; private nomination queues are not observations.

    let mut saw_first_delivery = false;
    for _ in 0..200_000 {
        let _ = sched.run_one();
        match first_delivery_rx.try_recv() {
            Ok(()) => {
                saw_first_delivery = true;
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("fiber stopped before reporting its first lifecycle delivery")
            }
        }
    }
    assert!(saw_first_delivery, "fiber receives the linked EXIT");
    assert_eq!(
        sched.test_with_resident(&observer, |process| {
            (
                process.status.clone(),
                process.pending_trap.is_some(),
                matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. })),
            )
        }),
        Some((ProcessStatus::TrapWaiting, true, true)),
        "after EXIT the fiber remains parked for the already-queued DOWN"
    );

    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives linked EXIT and monitor DOWN");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_remote_lifecycle_effects_use_distribution_queues() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("remote-lifecycle@host"));
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-lifecycle"), move |fiber| {
            fiber
                .link(remote_for_fiber.clone())
                .expect("distributed runtime accepts a remote link");
            fiber
                .unlink(remote_for_fiber.clone())
                .expect("distributed runtime accepts a remote unlink");
            let monitor = fiber
                .monitor(remote_for_fiber)
                .expect("distributed runtime accepts a remote monitor");
            assert!(
                fiber
                    .demonitor(&monitor)
                    .expect("distributed runtime accepts a remote demonitor")
            );
            let _: Delivery<i64> = fiber.recv();
            normal_completion()
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&observer, |process| {
                matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. }))
            })
            .unwrap_or(false)
        {
            break;
        }
    }
    let (links, unlinks, monitors, demonitors) = {
        let mut outbox = sched.dist_outbox();
        (
            outbox.take_links(),
            outbox.take_unlinks(),
            outbox.take_monitors(),
            outbox.take_demonitors(),
        )
    };
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].local, local_pid(&sched, &observer));
    assert_eq!(links[0].remote, remote);
    assert_eq!(unlinks.len(), 1);
    assert_eq!(unlinks[0].local, local_pid(&sched, &observer));
    assert_eq!(unlinks[0].remote, remote);
    assert_eq!(monitors.len(), 1);
    assert_eq!(monitors[0].watcher, local_pid(&sched, &observer));
    assert_eq!(monitors[0].target, DistMonitorTarget::Pid(remote.clone()));
    assert_eq!(demonitors.len(), 1);
    assert_eq!(demonitors[0].watcher, local_pid(&sched, &observer));
    assert_eq!(demonitors[0].target, DistMonitorTarget::Pid(remote));
    assert_eq!(monitors[0].ref_, demonitors[0].ref_);
    assert!(
        sched
            .test_with_resident(&observer, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| !rare.monitors_out.contains_key(&monitors[0].ref_))
            })
            .unwrap_or(false),
        "demonitor must clear the watcher-side monitor"
    );
}

#[test]
fn fiber_remote_lifecycle_effects_use_an_embedded_wire_identity() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("embedded-lifecycle@host"));
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("embedded-remote-lifecycle"), move |fiber| {
            fiber
                .link(remote_for_fiber.clone())
                .expect("a wire-named embedded VM accepts a remote link");
            fiber
                .unlink(remote_for_fiber.clone())
                .expect("a wire-named embedded VM accepts a remote unlink");
            let monitor = fiber
                .monitor(remote_for_fiber)
                .expect("a wire-named embedded VM accepts a remote monitor");
            assert!(
                fiber
                    .demonitor(&monitor)
                    .expect("a wire-named embedded VM accepts a remote demonitor")
            );
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber completes its remote lifecycle effects");
    assert!(matches!(reason, SchedulerExitReason::Normal));

    assert_eq!(
        sched.test_with_resident_ops(|residents| residents.local_node()),
        erly_symbols::Atom::known("embedded-lifecycle@host")
    );
    let (links, unlinks, monitors, demonitors) = {
        let mut outbox = sched.dist_outbox();
        (
            outbox.take_links(),
            outbox.take_unlinks(),
            outbox.take_monitors(),
            outbox.take_demonitors(),
        )
    };
    assert_eq!(links.len(), 1);
    assert_eq!(unlinks.len(), 1);
    assert_eq!(monitors.len(), 1);
    assert_eq!(demonitors.len(), 1);
    assert_eq!(links[0].local, local_pid(&sched, &observer));
    assert_eq!(links[0].remote, remote);
}

#[test]
fn fiber_treats_its_embedded_wire_pid_as_local() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("embedded-local@host"));
    let assigned = erly_symbols::Atom::known("embedded-local@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let target = sched.test_admit_resident(SpawnOpts::default());
    let from_wire = erly_symbols::Pid::new(assigned, target.id(), target.serial(), 0);
    let wire_local = sched
        .vm_identity_domain()
        .classify_pid(from_wire.clone(), None)
        .expect("exact-current source-erased pid belongs to this scheduler");
    let wire_for_fiber = wire_local.clone();

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("embedded-local-lifecycle"), move |fiber| {
            fiber
                .link(wire_for_fiber.clone())
                .expect("wire pid links to its local process");
            let monitor = fiber
                .monitor(wire_for_fiber.clone())
                .expect("wire pid monitors its local process");
            let _: Delivery<i64> = fiber.recv();
            assert!(fiber.demonitor(&monitor).expect("monitor is active"));
            fiber
                .unlink(wire_for_fiber)
                .expect("wire pid unlinks from its local process");
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let mut armed = false;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        armed = sched
            .test_with_resident(&target, |process| {
                process.rare_opt().is_some_and(|rare| {
                    rare.links.contains(&observer)
                        && rare
                            .monitors_in
                            .values()
                            .any(|watcher| watcher == &observer)
                })
            })
            .unwrap_or(false);
        if armed {
            break;
        }
    }
    assert!(
        armed,
        "link and monitor must be installed on the local target"
    );
    assert!(
        sched
            .test_with_resident(&observer, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&target))
            })
            .unwrap_or(false),
        "local bookkeeping stores the canonical internal pid"
    );

    assert!(sched.test_deliver_owned_message(
        &observer,
        dreamvm_term::OwnedTerm::portable_small(1).unwrap()
    ));
    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber completes local lifecycle cleanup");
    assert!(matches!(reason, SchedulerExitReason::Normal));

    {
        let mut outbox = sched.dist_outbox();
        assert!(outbox.take_links().is_empty());
        assert!(outbox.take_unlinks().is_empty());
        assert!(outbox.take_monitors().is_empty());
        assert!(outbox.take_demonitors().is_empty());
    }
    sched
        .test_with_resident(&wire_local, |target| {
            assert!(target.rare_opt().is_none_or(|rare| {
                !rare.links.contains(&observer)
                    && rare
                        .monitors_in
                        .values()
                        .all(|watcher| watcher != &observer)
            }));
        })
        .expect("wire pid still resolves locally");
}

#[test]
fn fiber_remote_lifecycle_effects_require_distribution() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-lifecycle-native-only"), move |fiber| {
            assert!(matches!(
                fiber.link(remote.clone()),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            assert!(matches!(
                fiber.unlink(remote.clone()),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            assert!(matches!(
                fiber.monitor(remote.clone()),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            assert!(matches!(
                fiber.exit(remote, 42_i64),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives typed distribution errors");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_monitors_nodes_with_a_snapshot_and_typed_deliveries() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("monitor-nodes@host"));
    let _guard = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("monitor-nodes"), move |fiber| {
            let nodes = fiber.monitor_nodes();
            assert!(nodes.iter().any(|node| node.as_str() == "peer@host"));
            match fiber.recv::<i64>() {
                Delivery::NodeUp { node, info } => {
                    assert_eq!(node.as_str(), "new-peer@host");
                    assert_eq!(info.connection_id, Some(9));
                }
                _ => panic!("node monitor must classify nodeup deliveries"),
            }
            normal_completion()
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&observer, |process| !process.flags.monitor_nodes.is_empty())
            .unwrap_or(false)
        {
            break;
        }
    }
    assert!(
        sched
            .test_with_resident(&observer, |process| !process.flags.monitor_nodes.is_empty())
            .unwrap_or(false),
        "fiber must arm node monitoring before the topology event"
    );

    sched
        .dist_inbox_sender()
        .push(dreamvm_resources::DistEvent::NodeUp {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("new-peer@host").unwrap(),
            connection_id: Some(9),
        });
    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives a typed nodeup delivery");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_traps_and_classifies_os_signals() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("trap-signal"), move |fiber| {
            fiber
                .trap_signal(Sig::Winch)
                .expect("BEAM runtime provides signal delivery");
            match fiber.recv::<i64>() {
                Delivery::Signal(Sig::Winch) => {}
                other => panic!("signal subscriber received {other:?}"),
            }
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let mut subscribed_and_parked = false;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&observer, |process| process.fiber_park().is_some())
            .unwrap_or(false)
        {
            subscribed_and_parked = true;
            break;
        }
    }
    assert!(
        subscribed_and_parked,
        "fiber must subscribe and park before the event is injected"
    );

    sched.vm_registries().os_signal_inbox.push("sigwinch");
    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives typed signal delivery");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_remote_send_uses_the_distribution_queue() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-send"), move |fib| {
            fib.send(remote_for_fiber, 42_u32)
                .expect("a remote pid is a routable send target");
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let pending = (0..20_000)
        .find_map(|_| {
            match sched.run_one() {
                RunResult::Exited(pid, reason, _) if pid == fiber_pid => {
                    panic!("remote sender exits before queue publication: {reason:?}");
                }
                RunResult::Exception(pid, error) if pid == fiber_pid => {
                    panic!("remote sender fails before queue publication: {error:?}");
                }
                _ => {}
            }
            let pending = sched.dist_outbox().take_sends();
            (!pending.is_empty()).then_some(pending)
        })
        .expect("the remote send publishes within the existing queue drive bound");
    assert_eq!(pending.len(), 1, "one remote send must be queued");
    let send = pending.into_iter().next().expect("the exact send");
    let (receipt, generation) = send
        .native_fiber_send_receipt()
        .map(|(receipt, generation)| (receipt.clone(), generation))
        .expect("the original fiber send retains its completion receipt");
    let (target, from, payload) = send.into_parts();
    assert_eq!(from, local_pid(&sched, &fiber_pid));
    assert!(
        matches!(&target,
            DistSendTarget::Pid { pid, priority: false } if pid == &remote),
        "the distribution target must preserve the remote pid"
    );
    let (message, token) = payload.into_owned_parts();
    assert!(
        token.is_none(),
        "the ordinary send has no sequence trace token"
    );
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).unwrap(),
        erly_etf::Term::SmallInteger(42)
    );

    // This fixture consumes the original distribution queue instead of a
    // Node driver. Complete its admitted frame using the same qualified
    // receipt that the real driver preserves before consuming wire sources.
    assert!(sched.selected_dist_fiber_receipt_matches(&from, generation, &receipt));
    sched
        .dist_inbox_sender()
        .try_push_one(dreamvm_resources::DistEvent::NativeFiberSendComplete {
            sender: from,
            receipt,
            admitted: true,
        })
        .expect("the original frame completion fits the empty distribution inbox");

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the fiber resumes after queueing the send");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_remote_registered_send_uses_the_distribution_queue() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("remote-registered-send@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node.clone());

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-send"), move |fib| {
            fib.send(destination, 42_u32)
                .expect("a remote {Name, Node} is a routable send target");
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let pending = (0..20_000)
        .find_map(|_| {
            match sched.run_one() {
                RunResult::Exited(pid, reason, value) if pid == fiber_pid => panic!(
                    "registered sender exits before queue publication: reason={reason:?}, value={:?}",
                    dreamvm_etf::owned_to_etf(value)
                ),
                RunResult::Exception(pid, dreamvm_interp::InterpError::OwnedUncaughtException(error))
                    if pid == fiber_pid =>
                {
                    let (class, flags, reason, stacktrace) = error.into_parts();
                    panic!(
                        "registered sender raises before queue publication: class={class:?}, flags={flags:?}, reason={:?}, stacktrace={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stacktrace)
                    );
                }
                RunResult::Exception(pid, error) if pid == fiber_pid => {
                    panic!("registered sender fails before queue publication: {error:?}");
                }
                _ => {}
            }
            let pending = distributed.outbox(&mut sched).take_sends();
            (!pending.is_empty()).then_some(pending)
        })
        .expect("the registered send publishes within the existing queue drive bound");
    assert_eq!(
        pending.len(),
        1,
        "one registered remote send must be queued"
    );
    let send = pending.into_iter().next().expect("the exact send");
    let (receipt, generation) = send
        .native_fiber_send_receipt()
        .map(|(receipt, generation)| (receipt.clone(), generation))
        .expect("the original fiber send retains its completion receipt");
    let (target, from, payload) = send.into_parts();
    assert_eq!(from, local_pid(&sched, &fiber_pid));
    assert!(
        matches!(&target,
            DistSendTarget::RegName { name, node, priority: false }
                if name.atom() == &service && node.atom().as_str() == remote_node.as_str()),
        "the distribution target must preserve the registered name and node"
    );
    let (message, token) = payload.into_owned_parts();
    assert!(
        token.is_none(),
        "the ordinary send has no sequence trace token"
    );
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).unwrap(),
        erly_etf::Term::SmallInteger(42)
    );

    // This fixture consumes the original distribution queue instead of a
    // Node driver. Complete its admitted frame using the same qualified
    // receipt that the real driver preserves before consuming wire sources.
    assert!(sched.selected_dist_fiber_receipt_matches(&from, generation, &receipt));
    sched
        .dist_inbox_sender()
        .try_push_one(dreamvm_resources::DistEvent::NativeFiberSendComplete {
            sender: from,
            receipt,
            admitted: true,
        })
        .expect("the original frame completion fits the empty distribution inbox");

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the fiber resumes after queueing the registered send");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_remote_registered_call_uses_name_monitor_and_reg_send() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node.clone());

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-call"), move |fib| {
            let pong = fib
                .call(destination, Ping { seq: 7 }, Timeout::infinity())
                .expect("a remote registered name is a routable call target");
            assert_eq!(pong, Pong { seq: 7 });
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (mut monitors, mut sends) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    let monitor = monitors.pop().expect("the name-target monitor is queued");
    let send = sends.pop().expect("the registered-name request is queued");
    assert_eq!(monitor.watcher, local_pid(&sched, &fiber_pid));
    assert!(
        matches!(
            &monitor.target,
            DistMonitorTarget::Name { node, name }
                if node.as_str() == remote_node.as_str()
                    && name.as_str() == service.as_str()
        ),
        "the monitor retains its remote registered-name target"
    );

    let (send_target, send_from, request_payload) = send.into_parts();
    assert!(matches!(
        &send_target,
        DistSendTarget::RegName { name, node, priority: false }
            if name.atom() == &service && node.atom().as_str() == remote_node.as_str()
    ));
    assert_eq!(send_from, local_pid(&sched, &fiber_pid));
    let reply_alias =
        remote_request_reply_alias(&sched, &fiber_pid, &monitor.ref_, request_payload, 7);
    inject_remote_pong(&mut sched, &reply_alias, 7);

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 20_000)
        .expect("the registered-name call resumes on its reply");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    let demonitors = distributed.outbox(&mut sched).take_demonitors();
    assert_eq!(demonitors.len(), 1, "reply cleanup queues DEMONITOR_P");
    assert_eq!(demonitors[0].ref_, monitor.ref_);
    assert!(
        matches!(
            &demonitors[0].target,
            DistMonitorTarget::Name { node, name }
                if node.as_str() == remote_node.as_str()
                    && name.as_str() == service.as_str()
        ),
        "DEMONITOR_P must keep the registered name as its wire target"
    );
}

#[test]
fn fiber_remote_registered_call_timeout_cancels_both_unflushed_halves() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let destination = (
        erly_symbols::Atom::known("worker"),
        erly_symbols::NodeName::parse("peer@host").unwrap(),
    );

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-timeout"), move |fib| {
            assert!(matches!(
                fib.call(destination, Ping { seq: 8 }, Duration::from_millis(0)),
                Err(CallError::Timeout)
            ));
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the zero-deadline registered-name call must time out");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    {
        let mut outbox = distributed.outbox(&mut sched);
        assert!(outbox.take_monitors().is_empty());
        assert!(outbox.take_sends().is_empty());
        assert!(outbox.take_demonitors().is_empty());
    }
}

#[test]
fn fiber_remote_registered_call_timeout_after_flush_keeps_name_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node);
    let timeout = Duration::from_millis(100);
    let (entered, started) = std::sync::mpsc::channel();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-timeout-flushed"), move |fib| {
            entered.send(std::time::Instant::now()).unwrap();
            assert!(matches!(
                fib.call(destination, Ping { seq: 10 }, timeout),
                Err(CallError::Timeout)
            ));
            // Stay alive so monitor cleanup can be inspected independently of
            // the watcher-exit path.
            let _ = fib.recv::<u32>();
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (mut monitors, sends) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    let monitor = monitors
        .pop()
        .expect("the admitted name monitor is flushed");
    assert_eq!(sends.len(), 1, "the request was flushed with its monitor");
    let started = started
        .try_recv()
        .expect("the original Fiber entered its call");
    assert!(
        started.elapsed() < timeout,
        "the request is flushed before expiry"
    );
    // Hold the peer reply while the existing owner and wheel run through the
    // positive deadline. The Instant bounds this drive without sleeping.
    while started.elapsed() < timeout {
        let _ = sched.run_one();
    }

    let mut parked_after_timeout = false;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |process| {
                matches!(
                    process.fiber_park(),
                    Some(dreamvm_process::FiberPark::RecvAny { .. })
                )
            })
            .unwrap_or(false)
        {
            parked_after_timeout = true;
            break;
        }
    }
    assert!(
        parked_after_timeout,
        "the original Fiber resumes after cleanup"
    );
    let demonitors = distributed.outbox(&mut sched).take_demonitors();
    assert_eq!(demonitors.len(), 1);
    assert_eq!(demonitors[0].ref_, monitor.ref_);
    assert!(
        matches!(
            &demonitors[0].target,
            DistMonitorTarget::Name { node, name }
                if node.as_str() == "peer@host" && name.as_str() == service.as_str()
        ),
        "timeout after the queue flush must demonitor the original name target"
    );
}

#[test]
fn fiber_remote_registered_call_matches_name_target_down() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node.clone());

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-down"), move |fib| {
            match fib.call(destination, Ping { seq: 9 }, Timeout::infinity()) {
                Err(CallError::ServerDown(reason)) => assert!(
                    dreamvm_etf::owned_to_etf(reason).unwrap()
                        == erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection"))
                ),
                other => panic!("expected noconnection ServerDown, got {other:?}"),
            }
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (mut monitors, _request) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    let monitor = monitors
        .pop()
        .expect("the admitted name monitor is flushed");
    sched
        .dist_inbox_sender()
        .push(dreamvm_resources::DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(fiber_pid.clone()),
            ref_: monitor.ref_.clone(),
            from: dreamvm_resources::DistMonitorObject::Name(service.as_str().to_owned()),
            reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
        });

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the name-target DOWN must resume the fiber");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert!(distributed.outbox(&mut sched).take_demonitors().is_empty());
}

#[test]
fn fiber_remote_call_uses_distribution_monitor_and_send_queues() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("remote-call@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-call"), move |fib| {
            let pong = fib
                .call(remote_for_fiber, Ping { seq: 7 }, Timeout::infinity())
                .expect("a concrete remote pid is a routable call target");
            assert_eq!(pong, Pong { seq: 7 });
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (monitors, sends) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    assert_eq!(monitors.len(), 1, "one distributed monitor must be queued");
    assert_eq!(monitors[0].watcher, local_pid(&sched, &fiber_pid));
    assert_eq!(monitors[0].target, DistMonitorTarget::Pid(remote.clone()));

    assert_eq!(
        sends.len(),
        1,
        "one distributed request send must be queued"
    );
    let (target, from, request_payload) = sends
        .into_iter()
        .next()
        .expect("exact request")
        .into_parts();
    assert_eq!(from, local_pid(&sched, &fiber_pid));
    assert!(
        matches!(&target,
            DistSendTarget::Pid { pid, priority: false } if pid == &remote),
        "the request must target the monitored remote pid"
    );

    let reply_alias =
        remote_request_reply_alias(&sched, &fiber_pid, &monitors[0].ref_, request_payload, 7);
    inject_remote_pong(&mut sched, &reply_alias, 7);

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 20_000)
        .expect("the remote call must resume on its reply");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    let demonitors = distributed.outbox(&mut sched).take_demonitors();
    assert_eq!(demonitors.len(), 1, "reply cleanup must queue DEMONITOR_P");
    assert_eq!(demonitors[0].target, DistMonitorTarget::Pid(remote));
    assert_eq!(demonitors[0].ref_, monitors[0].ref_);
}

#[test]
fn fiber_remote_call_timeout_cancels_unflushed_monitor_and_request() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        43,
        0,
        1,
    ));

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-timeout"), move |fib| {
            assert!(matches!(
                fib.call(remote, Ping { seq: 8 }, Duration::from_millis(0)),
                Err(CallError::Timeout)
            ));
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the zero-deadline call must time out");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert!(
        distributed.outbox(&mut sched).take_monitors().is_empty(),
        "an unflushed monitor must be removed on timeout"
    );
    assert!(
        distributed.outbox(&mut sched).take_sends().is_empty(),
        "an unflushed request must be removed on timeout"
    );
    assert!(
        distributed.outbox(&mut sched).take_demonitors().is_empty(),
        "a monitor that never reached distribution needs no DEMONITOR_P"
    );
}

#[test]
fn fiber_remote_call_timeout_after_flush_queues_demonitor_and_clears_monitor() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        46,
        0,
        1,
    ));
    let timeout = Duration::from_millis(100);
    let (entered, started) = std::sync::mpsc::channel();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-timeout-flushed"), move |fib| {
            entered.send(std::time::Instant::now()).unwrap();
            assert!(matches!(
                fib.call(remote, Ping { seq: 11 }, timeout),
                Err(CallError::Timeout)
            ));
            // Stay alive after cleanup so the test can inspect monitors_out.
            let _ = fib.recv::<u32>();
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (mut monitors, sends) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    let monitor = monitors.pop().expect("remote monitor queued");
    assert_eq!(
        sends.len(),
        1,
        "the request queue is drained with the monitor"
    );
    let started = started
        .try_recv()
        .expect("the original Fiber entered its call");
    assert!(
        started.elapsed() < timeout,
        "the request is flushed before expiry"
    );
    while started.elapsed() < timeout {
        let _ = sched.run_one();
    }

    let mut parked_after_timeout = false;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |proc| {
                matches!(
                    proc.fiber_park(),
                    Some(dreamvm_process::FiberPark::RecvAny { .. })
                )
            })
            .unwrap_or(false)
        {
            parked_after_timeout = true;
            break;
        }
    }
    assert!(
        parked_after_timeout,
        "the fiber must continue after timeout"
    );
    let monitor_ref = local_ref(&sched, &monitor.ref_);
    assert!(
        sched
            .test_with_resident(&fiber_pid, |caller| {
                !caller
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_out.contains_key(&monitor_ref))
            })
            .unwrap_or(false),
        "timeout cleanup must remove the local monitors_out entry"
    );
    let demonitors = distributed.outbox(&mut sched).take_demonitors();
    assert_eq!(demonitors.len(), 1, "one DEMONITOR_P must be queued");
    assert_eq!(demonitors[0].ref_, monitor.ref_);
}

#[test]
fn fiber_remote_call_noconnection_down_clears_without_redundant_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        44,
        0,
        1,
    ));
    let remote_for_body = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-down"), move |fib| {
            match fib.call(remote_for_body, Ping { seq: 9 }, Timeout::infinity()) {
                Err(CallError::ServerDown(reason)) => assert!(
                    dreamvm_etf::owned_to_etf(reason).unwrap()
                        == erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection"))
                ),
                other => panic!("expected noconnection ServerDown, got {other:?}"),
            }
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (mut monitors, _requests) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    let monitor = monitors.pop().expect("remote monitor queued");
    sched
        .dist_inbox_sender()
        .push(dreamvm_resources::DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(fiber_pid.clone()),
            ref_: monitor.ref_.clone(),
            from: dreamvm_resources::DistMonitorObject::Pid(remote),
            reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
        });

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber_pid, 200_000).expect("the DOWN must resume the fiber");
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert!(
        distributed.outbox(&mut sched).take_demonitors().is_empty(),
        "a one-shot DOWN has already deactivated the remote monitor"
    );
}

#[test]
fn fiber_remote_call_surfaces_remote_exit_reason() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        47,
        0,
        1,
    ));
    let remote_for_body = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-exit"), move |fib| {
            match fib.call(remote_for_body, Ping { seq: 12 }, Timeout::infinity()) {
                Err(CallError::ServerDown(reason)) => assert!(
                    dreamvm_etf::owned_to_etf(reason).unwrap()
                        == erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown"))
                ),
                other => panic!("expected remote ServerDown(shutdown), got {other:?}"),
            }
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (mut monitors, _requests) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    let monitor = monitors.pop().expect("remote monitor queued");
    sched
        .dist_inbox_sender()
        .push(dreamvm_resources::DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(fiber_pid.clone()),
            ref_: monitor.ref_.clone(),
            from: dreamvm_resources::DistMonitorObject::Pid(remote),
            reason: dreamvm_resources::SelectedEtfExitReason::abnormal(
                dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
                    &erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown")),
                    sched.vm_identity_domain(),
                    dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
                )
                .expect("compile the exact remote exit reason"),
            ),
        });

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the remote exit DOWN must resume the fiber");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn dropping_parked_remote_call_removes_unflushed_distribution_work() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        45,
        0,
        1,
    ));

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-drop"), move |fib| {
            let _ = fib.call::<Ping>(remote, Ping { seq: 10 }, Timeout::infinity());
            normal_completion()
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |process| process.fiber_park().is_some())
            .unwrap_or(false)
        {
            break;
        }
    }
    sched.terminate_process(&fiber_pid, ExitReason::Kill);
    // The retained owner-exit service commits cleanup at physical close.
    for _ in 0..200_000 {
        if !sched.test_contains_resident(&fiber_pid) {
            break;
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    assert!(
        !sched.test_contains_resident(&fiber_pid),
        "the exact cancelled fiber physically retires"
    );
    assert!(distributed.outbox(&mut sched).take_monitors().is_empty());
    assert!(distributed.outbox(&mut sched).take_sends().is_empty());
}

#[test]
fn dropping_parked_remote_call_after_flush_queues_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        48,
        0,
        1,
    ));

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-drop-flushed"), move |fib| {
            let _ = fib.call::<Ping>(remote, Ping { seq: 13 }, Timeout::infinity());
            normal_completion()
        })
        .expect("stack alloc"),
    );
    let (mut monitors, sends) = claim_remote_calls(&mut sched, &distributed, &fiber_pid, 1);
    let monitor = monitors.pop().expect("remote monitor queued");
    assert_eq!(sends.len(), 1);

    sched.terminate_process(&fiber_pid, ExitReason::Kill);
    // The retained owner-exit service commits cleanup at physical close.
    for _ in 0..200_000 {
        if !sched.test_contains_resident(&fiber_pid) {
            break;
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    assert!(
        !sched.test_contains_resident(&fiber_pid),
        "the exact cancelled fiber physically retires"
    );
    assert!(
        !sched.test_contains_resident(&fiber_pid),
        "the dropped fiber leaves no parked caller"
    );
    let demonitors = distributed.outbox(&mut sched).take_demonitors();
    assert_eq!(demonitors.len(), 1, "one DEMONITOR_P must be queued");
    assert_eq!(demonitors[0].ref_, monitor.ref_);
}

#[test]
fn dropping_parked_multi_call_removes_every_local_monitor() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let first = sched.test_admit_resident(SpawnOpts::default());
    let second = sched.test_admit_resident(SpawnOpts::default());
    let servers = [local_pid(&sched, &first), local_pid(&sched, &second)];

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-drop-local"), move |fiber| {
            let _ = fiber.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
            normal_completion()
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        let monitored = |server: &DreamPid| {
            sched
                .test_with_resident(server, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| !rare.monitors_in.is_empty())
                })
                .unwrap_or(false)
        };
        if monitored(&first) && monitored(&second) {
            break;
        }
    }

    sched.terminate_process(&client, ExitReason::Kill);
    // Owner and child cleanup commit through retained terminal services.
    for _ in 0..20_000 {
        if !sched.test_contains_resident(&client) {
            break;
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    assert!(
        !sched.test_contains_resident(&client),
        "the exact owner physically retires"
    );
    // The watcher's exit retires each monitor by publishing a Demonitor signal
    // (OTP: erts_proc_sig_send_demonitor), which a target folds when it next
    // runs. Drive the scheduler until the targets have handled it.
    for _ in 0..200 {
        if matches!(sched.run_one(), RunResult::Drained) {
            break;
        }
    }
    for server in [&first, &second] {
        assert!(
            sched
                .test_with_resident(server, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| rare.monitors_in.is_empty())
                })
                .unwrap_or(true),
            "dropping the gathering fiber must remove every local monitor"
        );
    }
}

#[test]
fn dropping_parked_remote_multi_call_cancels_unflushed_requests() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let first = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        53,
        0,
        1,
    ));
    let second = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        54,
        0,
        1,
    ));
    let servers = [first, second];

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-drop-remote"), move |fiber| {
            let _ = fiber.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
            normal_completion()
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&client, |process| process.fiber_park().is_some())
            .unwrap_or(false)
        {
            break;
        }
    }

    sched.terminate_process(&client, ExitReason::Kill);
    // The retained owner-exit service commits cleanup at physical close.
    for _ in 0..200_000 {
        if !sched.test_contains_resident(&client) {
            break;
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    assert!(
        !sched.test_contains_resident(&client),
        "the exact cancelled fiber physically retires"
    );
    assert!(distributed.outbox(&mut sched).take_monitors().is_empty());
    assert!(distributed.outbox(&mut sched).take_sends().is_empty());
    assert!(distributed.outbox(&mut sched).take_demonitors().is_empty());
}

#[test]
fn dropping_flushed_remote_multi_call_queues_every_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("remote-multi-drop@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let first = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        55,
        0,
        1,
    ));
    let second = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        56,
        0,
        1,
    ));
    let servers = [first, second];

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-drop-remote-flushed"), move |fiber| {
            let _ = fiber.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
            normal_completion()
        })
        .expect("stack alloc"),
    );
    let (monitors, sends) = claim_remote_calls(&mut sched, &distributed, &client, 2);
    assert_eq!(monitors.len(), 2);
    assert_eq!(sends.len(), 2);

    sched.terminate_process(&client, ExitReason::Kill);
    // The retained owner-exit service publishes monitor cleanup at close.
    for _ in 0..200_000 {
        if !sched.test_contains_resident(&client) {
            break;
        }
        if let RunResult::Drained = sched.run_one() {
            sched.park_for_io_public(1);
        }
    }
    assert!(
        !sched.test_contains_resident(&client),
        "the exact cancelled fiber physically retires"
    );
    let demonitors = distributed.outbox(&mut sched).take_demonitors();
    assert_eq!(demonitors.len(), 2);
    for monitor in monitors {
        assert!(
            demonitors
                .iter()
                .any(|demonitor| demonitor.ref_ == monitor.ref_),
            "every flushed remote monitor needs a matching DEMONITOR_P"
        );
    }
}

/// Answer one canonically detached request through its exact reply capability.
fn answer_envelope<T: Encode + Send + 'static>(
    sched: &mut Scheduler,
    server: &DreamPid,
    client: &DreamPid,
    envelope: dreamvm_term::OwnedTerm,
    reply: T,
) {
    let from = match classify_owned::<Ping>(envelope) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 });
            from
        }
        _ => panic!("the scattered request must classify as Delivery::Call"),
    };
    let (target, source) = reply_to_local_request(sched, client, server, from, reply);
    sched
        .host_op_sender()
        .send_selected_reply_source(server.clone(), target, source)
        .unwrap_or_else(|_| panic!("the exact server generation admits its reply"));
}

#[test]
fn fiber_multi_call_scatters_and_gathers_typed_replies() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 12_000_000);

    // Both actual hosts retain their distinct selected reply capabilities.
    let (s1, s1_messages) = spawn_call_server(&mut sched);
    let (s2, s2_messages) = spawn_call_server(&mut sched);
    let servers = [
        local_pid(&sched, &s1),
        local_pid(&sched, &s2),
        local_pid(&sched, &s1),
    ];
    let expected_servers = servers.clone();

    let body = move |fib: &mut Fiber| -> TrapCompletion {
        let outcomes = fib.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
        let actual: Vec<_> = outcomes
            .into_iter()
            .map(|outcome| {
                let (server, result) = outcome.into_parts();
                (server, result.expect("every server answered"))
            })
            .collect();
        assert_eq!(
            actual,
            vec![
                (expected_servers[0].clone(), Pong { seq: 1 }),
                (expected_servers[1].clone(), Pong { seq: 2 }),
                (expected_servers[2].clone(), Pong { seq: 3 }),
            ],
            "outcomes follow input order even when replies arrive out of order and a pid repeats"
        );
        normal_completion()
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi"), body).expect("stack alloc"),
    );

    // Drive until BOTH servers have their scattered envelope.
    let mut first_server = Vec::new();
    let mut second_server = None;
    for _ in 0..40_000 {
        let _ = sched.run_one();
        if first_server.len() < 2
            && let Some(envelope) = take_call_server_message(&s1_messages)
        {
            first_server.push(envelope);
        }
        if second_server.is_none() {
            second_server = take_call_server_message(&s2_messages);
        }
        if first_server.len() == 2 && second_server.is_some() {
            break;
        }
    }
    assert_eq!(
        first_server.len(),
        2,
        "the scatter reaches both repeated input slots"
    );
    let second = second_server.expect("the scatter reaches the second server");
    let later = first_server.pop().expect("second repeated input");
    let earlier = first_server.pop().expect("first repeated input");

    // Owned envelopes keep each distinct tag while replies arrive out of order.
    answer_envelope(&mut sched, &s1, &client, later, Pong { seq: 3 });
    answer_envelope(&mut sched, &s2, &client, second, Pong { seq: 2 });
    answer_envelope(&mut sched, &s1, &client, earlier, Pong { seq: 1 });

    let (reason, _val) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("the fiber must complete once both replies arrive");
    assert!(
        matches!(reason, SchedulerExitReason::Normal),
        "multi_call gathered every typed reply in input order"
    );
}

#[test]
fn fiber_multi_call_preserves_server_down_reasons_and_decode_errors() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 12_000_000);

    let missing = sched.test_admit_resident(SpawnOpts::default());
    sched.terminate_process(&missing, ExitReason::Normal);
    for _ in 0..1_000 {
        if !sched.test_contains_resident(&missing) {
            break;
        }
        let _ = sched.run_one();
    }
    assert!(
        !sched.test_contains_resident(&missing),
        "the missing input physically retires"
    );
    let doomed = sched.test_admit_resident(SpawnOpts::default());
    let (bad_reply, bad_messages) = spawn_call_server(&mut sched);
    let servers = [
        local_pid(&sched, &missing),
        local_pid(&sched, &doomed),
        local_pid(&sched, &bad_reply),
    ];
    let expected_servers = servers.clone();

    let body = move |fib: &mut Fiber| -> TrapCompletion {
        let mut outcomes = fib
            .multi_call(&servers, Ping { seq: 7 }, Timeout::infinity())
            .into_iter();

        let (server, result) = outcomes.next().expect("missing slot").into_parts();
        assert_eq!(server, expected_servers[0]);
        let Err(CallError::ServerDown(reason)) = result else {
            panic!("a dead local pid must return ServerDown(noproc): {result:?}");
        };
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).unwrap(),
            erly_etf::Term::Atom(erly_symbols::Atom::known("noproc"))
        );

        let (server, result) = outcomes.next().expect("doomed slot").into_parts();
        assert_eq!(server, expected_servers[1]);
        let Err(CallError::ServerDown(reason)) = result else {
            panic!("the exiting server must return its exact reason: {result:?}");
        };
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).unwrap(),
            erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown"))
        );

        let (server, result) = outcomes.next().expect("decode slot").into_parts();
        assert_eq!(server, expected_servers[2]);
        let Err(CallError::Decode { source, .. }) = result else {
            panic!("a mismatched reply must preserve its source: {result:?}");
        };
        assert_eq!(
            dreamvm_etf::owned_to_etf(source).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("wrong_pong")),
                erly_etf::Term::SmallInteger(7),
                erly_etf::Term::SmallInteger(1),
            ]),
        );
        assert!(outcomes.next().is_none());
        normal_completion()
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-errors"), body).expect("stack alloc"),
    );

    let mut bad_envelope = None;
    for _ in 0..40_000 {
        let _ = sched.run_one();
        if bad_envelope.is_none() {
            bad_envelope = take_call_server_message(&bad_messages);
        }
        let doomed_received = sched
            .test_with_resident(&doomed, |p| p.inbox.message_len() != 0)
            .unwrap_or(false);
        let bad_received = bad_envelope.is_some();
        if doomed_received && bad_received {
            break;
        }
    }
    assert!(
        sched
            .test_with_resident(&doomed, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| !rare.monitors_in.is_empty())
            })
            .unwrap_or(false),
        "multi-call must monitor a live server before sending"
    );
    start_exit(&mut sched, &doomed, "shutdown");
    for _ in 0..1_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&client, |process| process.pending_signal_len() == 0)
            .unwrap_or(false)
        {
            break;
        }
    }
    let bad_envelope = bad_envelope.expect("the bad-reply server retains its exact request");
    answer_envelope(
        &mut sched,
        &bad_reply,
        &client,
        bad_envelope,
        WrongPong { seq: 7, extra: 1 },
    );

    let (reason, _) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("every multi-call failure must complete its input slot");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_multi_call_reports_timeout_for_each_unanswered_input() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let silent = sched.test_admit_resident(SpawnOpts::default());
    let silent_for_fiber = local_pid(&sched, &silent);
    let servers = [silent_for_fiber.clone(), silent_for_fiber.clone()];

    let body = move |fib: &mut Fiber| -> TrapCompletion {
        let outcomes = fib.multi_call(&servers, Ping { seq: 7 }, Duration::from_millis(0));
        assert_eq!(outcomes.len(), 2, "a repeated pid still owns two slots");
        for outcome in outcomes {
            let (server, result) = outcome.into_parts();
            assert_eq!(server, silent_for_fiber);
            assert!(matches!(result, Err(CallError::Timeout)));
        }
        normal_completion()
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-timeout"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("the zero-deadline multi-call must complete");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_multi_call_empty_input_completes_immediately() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let body = |fib: &mut Fiber| -> TrapCompletion {
        let outcomes = fib.multi_call::<Ping>(&[], Ping { seq: 7 }, Timeout::infinity());
        assert!(outcomes.is_empty());
        normal_completion()
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-empty"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &client, 20_000)
        .expect("an empty multi-call must not park indefinitely");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_remote_multi_call_preserves_noconnection_as_server_down() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("fiber-remote@host"));
    let distributed = DistributedVmGuard::install(&mut sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        52,
        0,
        1,
    ));
    let expected_remote = remote.clone();

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-remote-down"), move |fib| {
            let outcomes = fib.multi_call(
                std::slice::from_ref(&expected_remote),
                Ping { seq: 7 },
                Timeout::infinity(),
            );
            let (server, result) = outcomes
                .into_iter()
                .next()
                .expect("remote slot")
                .into_parts();
            assert_eq!(server, expected_remote);
            let Err(CallError::ServerDown(reason)) = result else {
                panic!("BEAM distribution failure must be ServerDown: {result:?}");
            };
            assert!(
                dreamvm_etf::owned_to_etf(reason).unwrap()
                    == erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection"))
            );
            normal_completion()
        })
        .expect("stack alloc"),
    );

    let (mut monitors, _requests) = claim_remote_calls(&mut sched, &distributed, &client, 1);
    let monitor = monitors.pop().expect("remote multi-call monitor queued");
    sched
        .dist_inbox_sender()
        .push(dreamvm_resources::DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(client.clone()),
            ref_: monitor.ref_.clone(),
            from: dreamvm_resources::DistMonitorObject::Pid(remote),
            reason: dreamvm_resources::SelectedEtfExitReason::Noconnection,
        });

    let (reason, _) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("noconnection must complete the remote slot");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

#[test]
fn fiber_pg_monitor_subscribes_and_classifies_a_join_delta() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 12_000_000);

    // The actual host owns the pg scope reply, registered for whereis.
    let scope_name = erly_symbols::Atom::from_utf8(b"pg").expect("atom");
    let (scope, scope_messages) = spawn_call_server(&mut sched);
    let scope_index = sched
        .atom_table()
        .intern(scope_name.as_str())
        .expect("intern scope name");
    sched
        .test_with_resident_ops(|residents| residents.register_name(scope_index, scope.clone()))
        .expect("register the scope name");

    // One current member (in the snapshot) + a later joiner.
    let member = sched.test_admit_resident(SpawnOpts::default());
    let joiner = sched.test_admit_resident(SpawnOpts::default());
    let group = erly_symbols::Atom::from_utf8(b"workers").expect("atom");

    let (member_b, joiner_b, scope_b, group_b) = (
        local_pid(&sched, &member),
        local_pid(&sched, &joiner),
        scope_name.clone(),
        group.clone(),
    );
    let body = move |fib: &mut Fiber| -> TrapCompletion {
        let (_sub, members) = fib
            .pg_monitor(scope_b, group_b, Timeout::infinity())
            .expect("pg_monitor returns the snapshot");
        assert_eq!(
            members.len(),
            1,
            "the snapshot carries the one current member"
        );
        assert_eq!(
            members[0], member_b,
            "the member pid decodes from {{Ref,[Pids]}}"
        );
        // The next message is the join delta. It classifies as PgJoin ONLY
        // because pg_monitor armed the PG kernel mask (plain classify -> Foreign).
        match fib.recv::<i64>() {
            Delivery::PgJoin { pids, .. } => {
                assert_eq!(pids.len(), 1);
                assert_eq!(pids[0], joiner_b, "the joiner pid classifies under PgJoin");
                normal_completion()
            }
            _ => panic!("the {{Ref, join, Group, Pids}} delta must classify as PgJoin"),
        }
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("pg"), body).expect("stack alloc"),
    );

    // Drive until the scope receives the subscribe gen_call.
    let mut envelope = None;
    for _ in 0..40_000 {
        let _ = sched.run_one();
        if let Some(t) = take_call_server_message(&scope_messages) {
            envelope = Some(t);
            break;
        }
    }
    let envelope = envelope.expect("pg_monitor's subscribe never reached the scope");

    // Decode the exact OTP request while preserving its admitted reply tag.
    let from = match classify_owned::<(erly_symbols::Atom, (erly_symbols::Atom, erly_symbols::Atom))>(
        envelope,
    ) {
        Delivery::Call { msg, from } => {
            assert_eq!(
                msg,
                (
                    erly_symbols::Atom::known("subscribe"),
                    (erly_symbols::Atom::known("group"), group.clone())
                )
            );
            from
        }
        _ => panic!("pg sends the exact subscribe gen_call"),
    };
    let sub_ref = sched
        .vm_identity_domain()
        .mint_ref([7, 0, 0])
        .expect("the subscription reference belongs to this VM");
    let (target, source) = reply_to_local_request(
        &sched,
        &fiber,
        &scope,
        from,
        (sub_ref.clone(), vec![member.clone()]),
    );
    sched
        .host_op_sender()
        .send_selected_reply_source(scope.clone(), target, source)
        .unwrap_or_else(|_| panic!("the exact scope generation admits its reply"));

    // Drive until pg_monitor returned and the fiber parked on recv-any.
    let mut parked = false;
    for _ in 0..40_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber, |process| {
                matches!(
                    process.fiber_park(),
                    Some(dreamvm_process::FiberPark::RecvAny { .. })
                )
            })
            .unwrap_or(false)
        {
            parked = true;
            break;
        }
    }
    assert!(parked, "the fiber never parked on recv after pg_monitor");

    // Build the ordinary delta at an actual selected fiber destination.
    let delta_group = group.clone();
    let delta_joiner = joiner.clone();
    let delta_ref = sub_ref;
    let delta_producer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("pg-delta-input"), move |_| {
            TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
                let reference = builder.reference(delta_ref)?;
                let join = builder.atom(erly_symbols::Atom::known("join"))?;
                let group = builder.atom(delta_group)?;
                let pid = builder.pid(delta_joiner)?;
                let nil = builder.nil()?;
                let members = builder.cons(pid, nil)?;
                let delta = builder.tuple(&[reference, join, group, members])?;
                builder.select_result(delta)
            }))
        })
        .expect("allocate actual delta producer"),
    );
    let (delta_reason, delta) =
        drive_until_exit(&mut sched, &delta_producer, 20_000).expect("the exact delta is built");
    assert!(matches!(delta_reason, SchedulerExitReason::Normal));
    assert!(
        sched.test_deliver_owned_message(&fiber, delta),
        "the join delta reaches the fiber"
    );

    let (reason, _val) =
        drive_until_exit(&mut sched, &fiber, 200_000).expect("the fiber must complete");
    assert!(
        matches!(reason, SchedulerExitReason::Normal),
        "pg_monitor snapshot + PgJoin classify both held"
    );
}

/// `start_timer_at` / `send_after_at` take an ABSOLUTE deadline on the same
/// monotonic clock `Fiber::monotonic_time_ms` reports, the `{abs, true}` option
/// of `erlang:start_timer/4` and `erlang:send_after/4`.
///
/// The point of the absolute form is that a periodic body re-arming
/// `deadline += period` does not accumulate the drift a fresh `now + period`
/// collects, so the test pins two things: a deadline in the future fires (the
/// fiber must actually receive, not merely arm), and a deadline already in the
/// past fires at the next sweep rather than being rejected or waiting forever.
#[test]
fn fiber_absolute_deadline_timers_fire() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> TrapCompletion {
        let own = fiber.self_pid();

        // A deadline in the past: OTP clamps a past-due absolute timeout to
        // "immediately" rather than refusing it.
        let past = fiber.monotonic_time_ms().saturating_sub(10_000);
        fiber
            .send_after_at(own.clone(), past, 1_u64)
            .expect("a self-addressed absolute timer is local");
        assert!(
            matches!(fiber.recv::<u64>(), Delivery::Info(1)),
            "a past absolute deadline must fire at the next sweep"
        );

        // A deadline shortly in the future, in the wrapped `{timeout, Ref, Msg}`
        // shape. Blocking on the receive is the assertion that it arrives.
        let soon = fiber.monotonic_time_ms() + 2;
        let timer = fiber
            .start_timer_at(own, soon, 2_u64)
            .expect("a self-addressed absolute timer is local");
        loop {
            if let Delivery::Foreign(term) = fiber.recv::<u64>() {
                let envelope =
                    dreamvm_etf::owned_to_etf(term).expect("project the received timer envelope");
                let erly_etf::Term::Tuple(parts) = &envelope else {
                    continue;
                };
                if parts.len() == 3
                    && parts[1] == erly_etf::Term::Reference(timer.to_erly())
                    && parts[2] == erly_etf::Term::SmallInteger(2)
                {
                    break;
                }
            }
        }
        normal_completion()
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("abs-deadline"), body).expect("stack alloc"),
    );

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber receives both absolute timers");
    assert!(matches!(reason, SchedulerExitReason::Normal));
}

/// Foreign owned graphs remain invalid even though foreign local PID scalars
/// can be encoded as external identities. A permanent graph refusal must close
/// the fiber and retire the original source instead of replaying its build.
#[test]
fn fiber_foreign_owned_resource_build_terminates_without_replay() {
    use std::any::Any;
    use std::convert::Infallible;
    use std::sync::atomic::AtomicUsize;

    struct RetirementProbe(Arc<AtomicUsize>);
    impl dreamvm_term::ErasedResource for RetirementProbe {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn Any {
            self
        }
    }
    impl Drop for RetirementProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct ForeignGraph {
        owner: dreamvm_term::OwnedTerm,
        encodes: Arc<AtomicUsize>,
    }
    impl Encode for ForeignGraph {
        fn owned_role_count(&self) -> usize {
            1
        }
        fn encode<'build>(
            &self,
            context: &mut dreamvm_nif::EncodeContext<'build, '_>,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
        {
            self.encodes.fetch_add(1, Ordering::SeqCst);
            context.owned_role(self.owner.clone())
        }
    }

    std::thread::Builder::new()
        .name("foreign-fiber-build".to_owned())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let drops = Arc::new(AtomicUsize::new(0));
            let encodes = Arc::new(AtomicUsize::new(0));
            let resumed = Arc::new(AtomicBool::new(false));
            let mut foreign = Scheduler::new(AtomTable::default(), BifTable::new())
                .expect("qualified test VM clock");
            let resource = dreamvm_term::ResourceRef::from_erased(
                Arc::new(RetirementProbe(Arc::clone(&drops))),
                "fiber_effects::RetirementProbe",
            );
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let resource = builder.resource(resource)?;
                builder.select_result(resource)
            })
            .expect("prepare the foreign resource graph");
            let (owner, incident) = foreign
                .test_with_resident_ops(|residents| {
                    residents.with_term_domain_lease(|lease| {
                        dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                            lease,
                            plan,
                            |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                        )
                    })
                })
                .expect("publish the resource in its genuine foreign VM");
            assert!(!incident);
            let (mut scheduler, _) = build_fiber_sched();
            let source = ForeignGraph {
                owner,
                encodes: Arc::clone(&encodes),
            };
            let body_resumed = Arc::clone(&resumed);
            let fiber = spawn_fiber(
                &mut scheduler,
                FiberFuture::from_body(build("foreign-owned-build"), move |fiber| {
                    let own = fiber.self_pid();
                    let _ = fiber.send(own, source);
                    body_resumed.store(true, Ordering::SeqCst);
                    normal_completion()
                })
                .expect("construct the genuine fiber"),
            );
            let mut terminal_seen = false;
            for _ in 0..64 {
                match scheduler.run_one() {
                    RunResult::Exception(
                        pid,
                        dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                    ) if pid == fiber => {
                        assert_eq!(exception.class(), dreamvm_error::Class::Exit);
                        assert!(
                            exception
                                .reason()
                                .as_portable_atom()
                                .is_some_and(|atom| atom.as_str() == "system_limit")
                        );
                        terminal_seen = true;
                        break;
                    }
                    RunResult::Drained
                    | RunResult::ResidentActionWait(_)
                    | RunResult::ProfileDeliveryWait
                    | RunResult::TraceLifecycleWait => scheduler.park_for_io_public(1),
                    RunResult::ProcessCapacityWait(wait) => {
                        scheduler.park_for_process_capacity(wait)
                    }
                    RunResult::Exception(pid, error) => {
                        panic!("unexpected owner fault {pid:?}: {error:?}")
                    }
                    _ => {}
                }
            }
            assert!(
                terminal_seen,
                "permanent source refusal must terminate within the owner-slot bound"
            );
            assert!(!scheduler.is_alive(&fiber));
            assert!(scheduler.test_with_resident(&fiber, |_| ()).is_none());
            assert_eq!(encodes.load(Ordering::SeqCst), 1);
            assert!(!resumed.load(Ordering::SeqCst));
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            drop(foreign);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        })
        .expect("spawn the canonical BEAM stack")
        .join()
        .expect("foreign source refusal remains process-local");
}
